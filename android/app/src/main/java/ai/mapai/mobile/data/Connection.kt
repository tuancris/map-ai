package ai.mapai.mobile.data

import android.os.SystemClock
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonObject
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import java.util.concurrent.TimeUnit

enum class Phase { Idle, Connecting, Online, Offline, Unauthorized }

/**
 * One WebSocket to the computer, shared by the whole app.
 *
 * Messages are parsed on OkHttp's thread and applied in order on the scope's
 * (main) dispatcher, so the UI reads plain immutable state. A dropped link is
 * retried with backoff; on reconnect the open chat is requested again, so a
 * phone that lost 4G for a minute catches up from a fresh snapshot.
 */
class Connection(
    private val scope: CoroutineScope,
    /** Milliseconds that keep counting while the phone sleeps. */
    private val clock: () -> Long = SystemClock::elapsedRealtime,
) {

    private val client = OkHttpClient.Builder()
        .connectTimeout(10, TimeUnit.SECONDS)
        .readTimeout(0, TimeUnit.MILLISECONDS)
        .pingInterval(25, TimeUnit.SECONDS)
        .build()

    private val _phase = MutableStateFlow(Phase.Idle)
    val phase: StateFlow<Phase> = _phase.asStateFlow()

    private val _computer = MutableStateFlow<String?>(null)
    val computer: StateFlow<String?> = _computer.asStateFlow()

    private val _chats = MutableStateFlow<List<ChatSummary>>(emptyList())
    val chats: StateFlow<List<ChatSummary>> = _chats.asStateFlow()

    private val _notice = MutableStateFlow<String?>(null)
    val notice: StateFlow<String?> = _notice.asStateFlow()

    private val _open = MutableStateFlow<ChatView?>(null)
    val open: StateFlow<ChatView?> = _open.asStateFlow()

    private val _chatConfiguration = MutableStateFlow<Long?>(null)
    val chatConfiguration = _chatConfiguration.asStateFlow()
    private var configurationTimeout: Job? = null
    private var nextConfiguration = 0L

    /** Commands agents want to run on saved servers, oldest first. */
    private val _questions = MutableStateFlow<List<Question>>(emptyList())
    val questions: StateFlow<List<Question>> = _questions.asStateFlow()

    private val _workspaceVersion = MutableStateFlow(0)
    val workspaceVersion = _workspaceVersion.asStateFlow()

    private val _hosts = MutableStateFlow<List<SavedHost>?>(null)
    val hosts = _hosts.asStateFlow()

    private val _databases = MutableStateFlow<List<SavedDatabase>?>(null)
    val databases = _databases.asStateFlow()

    private val _history = MutableStateFlow<Incoming.SshHistory?>(null)
    val history = _history.asStateFlow()

    private val _job = MutableStateFlow<Long?>(null)
    val job = _job.asStateFlow()

    private val _jobQuestion = MutableStateFlow<Incoming.JobQuestion?>(null)
    val jobQuestion = _jobQuestion.asStateFlow()

    private val _sshResult = MutableStateFlow<Incoming.SshResult?>(null)
    val sshResult = _sshResult.asStateFlow()

    private val _dbResult = MutableStateFlow<Incoming.DbResult?>(null)
    val dbResult = _dbResult.asStateFlow()

    private var nextJob = 0L
    private val _errors = MutableSharedFlow<String>(extraBufferCapacity = 8)
    val errors: SharedFlow<String> = _errors

    private val _created = MutableSharedFlow<Long>(extraBufferCapacity = 1)
    val created: SharedFlow<Long> = _created

    /** The open chat was deleted on the computer: the UI goes back to the list. */
    private val _closed = MutableSharedFlow<Long>(extraBufferCapacity = 1)
    val closed: SharedFlow<Long> = _closed

    /** Picture requests waiting for the computer, touched only on the main thread. */
    private val images = HashMap<ImageKey, CompletableDeferred<String?>>()

    private val inbox = Channel<Pair<WebSocket, Incoming>>(Channel.UNLIMITED)
    private var pairing: Pairing? = null
    @Volatile private var socket: WebSocket? = null
    private var retry: Job? = null
    private var attempt = 0
    /** Chat the user is looking at, re-opened after every reconnect. */
    private var viewing: Long? = null
    private var viewingTurns = INITIAL_TURNS
    /**
     * When the computer last spoke. It sends a heartbeat every 20 s, so a
     * longer silence means 4G or Doze killed the link without closing it.
     */
    @Volatile private var lastHeard = 0L

    init {
        scope.launch {
            for ((source, message) in inbox) {
                if (source === socket && _phase.value == Phase.Online) handle(message)
            }
        }
    }

    fun connect(pairing: Pairing) {
        if (this.pairing != pairing) clearWorkspace()
        this.pairing = pairing
        attempt = 0
        reconnect()
    }

    fun disconnect() {
        pairing = null
        retry?.cancel()
        socket?.close(1000, null)
        socket = null
        clearWorkspace()
        _phase.value = Phase.Idle
        _chats.value = emptyList()
        _open.value = null
        _computer.value = null
        _questions.value = emptyList()
    }

    /** Called when the app returns to the foreground: skip the backoff wait. */
    fun wake() {
        if (_phase.value == Phase.Offline || stale()) {
            attempt = 0
            reconnect()
        }
    }

    fun openChat(chat: Long, turns: Int = INITIAL_TURNS) {
        if (viewing != chat) _open.value = null
        viewing = chat
        viewingTurns = turns
        // Offline is fine: onOpen re-sends it after reconnecting.
        send(Commands.open(chat, turns), quiet = true)
    }

    fun loadOlder() {
        val chat = viewing ?: return
        val loaded = _open.value?.turns?.size ?: INITIAL_TURNS
        openChat(chat, loaded + INITIAL_TURNS)
    }

    fun closeChat() {
        if (viewing == null) return
        viewing = null
        _open.value = null
        send(Commands.close(), quiet = true)
    }

    fun sendMessage(chat: Long, text: String, images: List<String>): Boolean {
        val settings = _open.value?.takeIf { it.id == chat }?.settings
        if (_chatConfiguration.value != null || settings?.let { it.loading && it.model.isNotEmpty() } == true) {
            _errors.tryEmit("Hãy đợi máy tính tải xong lựa chọn tài khoản và model.")
            return false
        }
        return send(Commands.send(chat, text, images))
    }

    fun configureChat(chat: Long, change: JsonObject) {
        if (_chatConfiguration.value != null || _open.value?.takeIf { it.id == chat }?.settings == null) return
        val request = ++nextConfiguration
        if (!send(Commands.configureChat(chat, request, change))) return
        _chatConfiguration.value = request
        configurationTimeout = scope.launch {
            delay(10_000)
            _chatConfiguration.value = null
            _errors.tryEmit("Máy tính chưa xác nhận thay đổi. Hãy kiểm tra lựa chọn hiện tại.")
            if (viewing == chat) openChat(chat, viewingTurns)
        }
    }

    /**
     * Downloads picture [index] of turn [turn] as base64. Returns null when
     * offline, when the computer lost the file, or after [IMAGE_TIMEOUT_MS].
     */
    suspend fun image(chat: Long, turn: Int, index: Int): String? = withContext(Dispatchers.Main.immediate) {
        val key = ImageKey(chat, turn, index)
        val request = images[key] ?: CompletableDeferred<String?>().also { request ->
            if (!send(Commands.image(chat, turn, index), quiet = true)) return@withContext null
            images[key] = request
        }
        withTimeoutOrNull(IMAGE_TIMEOUT_MS) { request.await() }.also {
            if (images[key] === request && !request.isCompleted) images.remove(key)?.complete(null)
        }
    }

    fun stop(chat: Long) = send(Commands.stop(chat))

    fun unqueue(chat: Long, index: Int) = send(Commands.unqueue(chat, index))

    fun sendNow(chat: Long, index: Int, revision: String) = send(Commands.sendNow(chat, index, revision))

    fun newChat(like: Long?) = send(Commands.newChat(like))

    /** Answers a question; it disappears once the computer confirms. */
    fun answer(id: Long, decision: String): Boolean {
        val sent = send(Commands.answer(id, decision))
        if (sent) _questions.update { list -> list.filter { it.id != id } }
        return sent
    }

    fun loadSshHosts() = send(Commands.sshHosts())
    fun loadSshHistory(host: Long) = send(Commands.sshHistory(host))
    fun loadDatabases() = send(Commands.dbConnections())

    fun runSsh(host: Long, command: String, cwd: String): Long? =
        startJob { Commands.runSsh(it, host, command, cwd) }

    fun runDb(connection: Long, database: String, sql: String): Long? =
        startJob { Commands.runDb(it, connection, database, sql) }

    fun approveJob(job: Long, allow: Boolean) {
        if (_jobQuestion.value?.job == job && send(Commands.approveJob(job, allow))) {
            _jobQuestion.value = null
        }
    }

    fun cancelJob(job: Long) = send(Commands.cancelJob(job))

    private fun startJob(command: (Long) -> String): Long? {
        if (_job.value != null || _workspaceVersion.value < 2) return null
        val id = ++nextJob
        if (!send(command(id))) return null
        _job.value = id
        return id
    }

    private fun finishJob() {
        _job.value = null
        _jobQuestion.value = null
    }

    private fun loseWorkspaceLink() {
        finishChatConfiguration()
        if (_job.value != null) {
            _errors.tryEmit("Mất kết nối trước khi nhận kết quả. Hãy kiểm tra trạng thái lệnh trước khi chạy lại.")
        }
        finishJob()
        _workspaceVersion.value = 0
    }

    private fun finishChatConfiguration() {
        configurationTimeout?.cancel()
        configurationTimeout = null
        _chatConfiguration.value = null
    }

    private fun clearWorkspace() {
        loseWorkspaceLink()
        _hosts.value = null
        _databases.value = null
        _history.value = null
        _sshResult.value = null
        _dbResult.value = null
    }

    private fun send(text: String, quiet: Boolean = false): Boolean {
        // A dead socket still accepts writes and drops them later; reconnect
        // instead, so the composer keeps the message for another try.
        if (stale()) {
            attempt = 0
            reconnect()
        }
        val sent = _phase.value == Phase.Online && socket?.send(text) == true
        if (!sent && !quiet) _errors.tryEmit("Chưa kết nối được tới máy tính. Thử lại sau giây lát.")
        return sent
    }

    private fun stale() =
        _phase.value == Phase.Online && clock() - lastHeard > SILENCE_MS

    private fun reconnect() {
        val pairing = pairing ?: return
        retry?.cancel()
        socket?.cancel()
        loseWorkspaceLink()
        _phase.value = Phase.Connecting
        val request = Request.Builder()
            .url(pairing.url)
            .header("Authorization", "Bearer ${pairing.token}")
            .build()
        socket = client.newWebSocket(request, Listener())
    }

    private fun scheduleRetry() {
        if (pairing == null) return
        val wait = BACKOFF_MS[minOf(attempt, BACKOFF_MS.lastIndex)]
        attempt++
        retry?.cancel()
        retry = scope.launch {
            delay(wait)
            reconnect()
        }
    }

    private fun handle(message: Incoming) {
        when (message) {
            is Incoming.Hello -> {
                _computer.value = message.computer
                _workspaceVersion.value = message.version
                if (message.version > PROTOCOL_VERSION) {
                    _errors.tryEmit("Map AI trên máy tính mới hơn app này. Hãy cập nhật app.")
                }
            }
            is Incoming.Chats -> {
                _chats.value = message.chats.sortedWith(
                    compareByDescending<ChatSummary> { it.pinned }.thenByDescending { it.id },
                )
                _notice.value = message.notice
                val gone = viewing?.takeIf { id -> message.chats.none { it.id == id } }
                if (gone != null) {
                    closeChat()
                    _closed.tryEmit(gone)
                }
            }
            is Incoming.Chat -> if (message.chat.id == viewing) {
                _open.update { message.chat.merge(it) }
            }
            is Incoming.ChatConfigured -> if (_chatConfiguration.value == message.request) {
                finishChatConfiguration()
                message.error?.let { _errors.tryEmit(it) }
            }
            is Incoming.Image -> images.remove(ImageKey(message.chat, message.turn, message.index))
                ?.complete(message.data)
            is Incoming.Created -> _created.tryEmit(message.chat)
            is Incoming.Questions -> _questions.value = message.questions
            is Incoming.SshHosts -> _hosts.value = message.hosts
            is Incoming.SshHistory -> _history.value = message
            is Incoming.DbConnections -> _databases.value = message.connections
            is Incoming.JobQuestion -> if (_job.value == message.job) {
                _jobQuestion.value = message
            }
            is Incoming.JobError -> if (_job.value == message.job) {
                finishJob()
                _errors.tryEmit(message.message)
            }
            is Incoming.SshResult -> if (_job.value == message.job) {
                _sshResult.value = message
                finishJob()
                loadSshHistory(message.host)
            }
            is Incoming.DbResult -> if (_job.value == message.job) {
                _dbResult.value = message
                finishJob()
            }
            is Incoming.Error -> _errors.tryEmit(message.message)
            else -> _open.update { it?.apply(message) }
        }
    }

    /** The answers died with the socket: let the viewers show "tap to retry". */
    private fun dropImageRequests() {
        images.values.forEach { it.complete(null) }
        images.clear()
    }

    private data class ImageKey(val chat: Long, val turn: Int, val index: Int)

    private inner class Listener : WebSocketListener() {
        override fun onOpen(webSocket: WebSocket, response: Response) = onMain(webSocket) {
            attempt = 0
            lastHeard = clock()
            _phase.value = Phase.Online
            viewing?.let { send(Commands.open(it, viewingTurns), quiet = true) }
        }

        override fun onMessage(webSocket: WebSocket, text: String) {
            if (webSocket !== socket) return
            lastHeard = clock()
            if (text == HEARTBEAT) return
            val message = runCatching { ProtocolJson.decodeFromString<Incoming>(text) }.getOrNull()
            if (message != null) inbox.trySend(webSocket to message)
        }

        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(1000, null)
        }

        override fun onClosed(webSocket: WebSocket, code: Int, reason: String) = onMain(webSocket) {
            dropImageRequests()
            loseWorkspaceLink()
            // The computer re-sends the waiting questions after reconnecting.
            _questions.value = emptyList()
            _phase.value = Phase.Offline
            scheduleRetry()
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = onMain(webSocket) {
            dropImageRequests()
            loseWorkspaceLink()
            _questions.value = emptyList()
            if (response?.code == 401) {
                _phase.value = Phase.Unauthorized
            } else {
                _phase.value = Phase.Offline
                scheduleRetry()
            }
        }

        /** Ignores callbacks from sockets we already replaced. */
        private fun onMain(webSocket: WebSocket, block: () -> Unit) {
            scope.launch { if (webSocket === socket) block() }
        }
    }

    companion object {
        const val INITIAL_TURNS = 30
        private const val IMAGE_TIMEOUT_MS = 60_000L
        private val BACKOFF_MS = longArrayOf(1_000, 2_000, 4_000, 8_000, 15_000)
        /** Two missed heartbeats from the computer. */
        private const val SILENCE_MS = 45_000L
        /** Must match `HEARTBEAT` in the desktop's `remote/server.rs`. */
        const val HEARTBEAT = """{"type":"ping"}"""
    }
}
