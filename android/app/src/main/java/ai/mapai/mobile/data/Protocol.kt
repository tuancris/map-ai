package ai.mapai.mobile.data

import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/** Mirror of `src/remote/protocol.rs` in the desktop app. */
const val PROTOCOL_VERSION = 2

val ProtocolJson = Json {
    ignoreUnknownKeys = true
    classDiscriminator = "type"
}

@Serializable
data class ChatSummary(
    val id: Long,
    val title: String,
    val agent: String,
    val folder: String? = null,
    val pinned: Boolean = false,
    val running: Boolean = false,
    val blocked: Boolean = false,
    val queued: Int = 0,
    val turns: Int = 0,
)

@Serializable
data class FileChange(val path: String, val added: Int, val removed: Int)

@Serializable
data class Turn(
    val prompt: String,
    val answer: String = "",
    val tools: List<String> = emptyList(),
    val status: String? = null,
    val images: Int = 0,
    val files: List<FileChange> = emptyList(),
)

@Serializable
data class ChatView(
    val id: Long,
    val title: String,
    val agent: String,
    val folder: String? = null,
    val running: Boolean = false,
    val blocked: Boolean = false,
    val queued: List<String> = emptyList(),
    @SerialName("send_now_revision") val sendNowRevision: String? = null,
    /** Index of `turns[0]` in the full history on the computer. */
    val first: Int = 0,
    val turns: List<Turn> = emptyList(),
    val settings: ChatSettings? = null,
)

@Serializable
data class ChatSettings(
    val account: ChatAccount,
    val accounts: List<ChatAccount>,
    val model: String,
    @SerialName("default_model") val defaultModel: String,
    val models: List<ChatModel>?,
    @SerialName("model_status") val modelStatus: String?,
    @SerialName("can_refresh") val canRefresh: Boolean,
    val editable: Boolean,
    val loading: Boolean,
)

@Serializable
data class ChatAccount(
    val provider: String,
    val agent: String,
    val profile: String,
    val label: String,
    @SerialName("signed_out") val signedOut: Boolean,
)

@Serializable
data class ChatModel(val id: String, val label: String)

/** A saved-server command an agent wants to run; the user must allow it. */
@Serializable
data class Question(
    val id: Long,
    val chat: Long,
    @SerialName("chat_title") val chatTitle: String = "",
    /** `ssh` or `db`. */
    val kind: String,
    val target: String,
    val command: String,
    /** SQL that Map AI considers read-only. */
    @SerialName("read_only") val readOnly: Boolean = false,
)

@Serializable
data class SavedHost(val id: Long, val title: String, val target: String, val group: String)

@Serializable
data class SavedDatabase(
    val id: Long,
    val title: String,
    val subtitle: String,
    val engine: String,
    val database: String,
    @SerialName("read_only") val readOnly: Boolean,
)

@Serializable
data class QueryResult(
    val sets: List<QuerySet>,
    val notices: List<String>,
    @SerialName("elapsed_ms") val elapsedMs: Long,
    val cut: Boolean,
)

@Serializable
data class QuerySet(
    val columns: List<String>,
    val numeric: List<Boolean>,
    val rows: List<List<String?>>,
    val affected: Long?,
    val command: String,
    val more: Boolean,
)

@Serializable
sealed interface Incoming {
    @Serializable @SerialName("hello")
    data class Hello(val version: Int, val computer: String) : Incoming

    @Serializable @SerialName("chats")
    data class Chats(val chats: List<ChatSummary>, val notice: String? = null) : Incoming

    @Serializable @SerialName("chat")
    data class Chat(val chat: ChatView) : Incoming

    @Serializable @SerialName("chat_configured")
    data class ChatConfigured(val request: Long, val error: String? = null) : Incoming

    @Serializable @SerialName("delta")
    data class Delta(val chat: Long, val turn: Int, val text: String) : Incoming

    @Serializable @SerialName("answer")
    data class Answer(val chat: Long, val turn: Int, val text: String) : Incoming

    @Serializable @SerialName("tool")
    data class Tool(val chat: Long, val turn: Int, val text: String) : Incoming

    @Serializable @SerialName("status")
    data class Status(val chat: Long, val turn: Int, val text: String? = null) : Incoming

    @Serializable @SerialName("files")
    data class Files(val chat: Long, val turn: Int, val files: List<FileChange>) : Incoming

    @Serializable @SerialName("created")
    data class Created(val chat: Long) : Incoming

    /** A turn picture, base64; `null` when the computer no longer has it. */
    @Serializable @SerialName("image")
    data class Image(val chat: Long, val turn: Int, val index: Int, val data: String? = null) : Incoming

    /** Every question waiting on the computer (empty when none). */
    @Serializable @SerialName("questions")
    data class Questions(val questions: List<Question>) : Incoming

    @Serializable @SerialName("ssh_hosts")
    data class SshHosts(val hosts: List<SavedHost>) : Incoming

    @Serializable @SerialName("ssh_history")
    data class SshHistory(val host: Long, val commands: List<String>) : Incoming

    @Serializable @SerialName("ssh_result")
    data class SshResult(
        val job: Long,
        val host: Long,
        val output: String,
        val status: String?,
        val cwd: String?,
        val cut: Boolean,
        val stopped: String?,
        val error: String?,
    ) : Incoming

    @Serializable @SerialName("db_connections")
    data class DbConnections(val connections: List<SavedDatabase>) : Incoming

    @Serializable @SerialName("db_result")
    data class DbResult(val job: Long, val result: QueryResult?, val error: String?) : Incoming

    @Serializable @SerialName("job_question")
    data class JobQuestion(val job: Long, val kind: String, val target: String, val command: String) : Incoming

    @Serializable @SerialName("job_error")
    data class JobError(val job: Long, val message: String) : Incoming

    @Serializable @SerialName("error")
    data class Error(val message: String) : Incoming
}

/** Commands understood by the desktop bridge. */
object Commands {
    fun open(chat: Long, turns: Int) = buildJsonObject {
        put("type", "open"); put("chat", chat); put("turns", turns)
    }.toString()

    fun close() = """{"type":"close"}"""

    fun send(chat: Long, text: String, images: List<String>) = buildJsonObject {
        put("type", "send"); put("chat", chat); put("text", text)
        put("images", JsonArray(images.map(::JsonPrimitive)))
    }.toString()

    fun configureChat(chat: Long, request: Long, change: JsonObject) = buildJsonObject {
        put("type", "configure_chat")
        put("chat", chat)
        put("request", request)
        put("change", change)
    }.toString()

    fun chatChange(type: String, account: ChatAccount, model: String? = null) = buildJsonObject {
        put("type", type)
        put("provider", account.provider)
        put("profile", account.profile)
        model?.let { put("model", it) }
    }

    fun image(chat: Long, turn: Int, index: Int) = buildJsonObject {
        put("type", "image"); put("chat", chat); put("turn", turn); put("index", index)
    }.toString()

    fun stop(chat: Long) = buildJsonObject { put("type", "stop"); put("chat", chat) }.toString()

    fun unqueue(chat: Long, index: Int) = buildJsonObject {
        put("type", "unqueue"); put("chat", chat); put("index", index)
    }.toString()

    fun sendNow(chat: Long, index: Int, revision: String) = buildJsonObject {
        put("type", "send_now")
        put("chat", chat)
        put("index", index)
        put("revision", revision)
    }.toString()

    /** [decision] is `allow`, `allow_reads` or `deny`. */
    fun answer(id: Long, decision: String) = buildJsonObject {
        put("type", "answer"); put("id", id); put("decision", decision)
    }.toString()

    fun sshHosts() = """{"type":"ssh_hosts"}"""

    fun sshHistory(host: Long) = buildJsonObject {
        put("type", "ssh_history")
        put("host", host)
    }.toString()

    fun runSsh(job: Long, host: Long, command: String, cwd: String) = buildJsonObject {
        put("type", "ssh_run")
        put("job", job)
        put("host", host)
        put("command", command)
        put("cwd", cwd)
    }.toString()

    fun dbConnections() = """{"type":"db_connections"}"""

    fun runDb(job: Long, connection: Long, database: String, sql: String) = buildJsonObject {
        put("type", "db_run")
        put("job", job)
        put("connection", connection)
        put("database", database)
        put("sql", sql)
    }.toString()

    fun approveJob(job: Long, allow: Boolean) = buildJsonObject {
        put("type", "approve_job")
        put("job", job)
        put("allow", allow)
    }.toString()

    fun cancelJob(job: Long) = buildJsonObject {
        put("type", "cancel")
        put("job", job)
    }.toString()

    fun newChat(like: Long?) = buildJsonObject {
        put("type", "new_chat"); like?.let { put("like", it) }
    }.toString()
}

/** Applies a streamed event to the open chat, mirroring `MapAi::poll`. */
fun ChatView.apply(event: Incoming): ChatView {
    fun edit(chat: Long, index: Int, change: (Turn) -> Turn): ChatView {
        val at = index - first
        if (chat != id || at !in turns.indices) return this
        return copy(turns = turns.toMutableList().also { it[at] = change(it[at]) })
    }
    return when (event) {
        is Incoming.Delta -> edit(event.chat, event.turn) { it.copy(answer = it.answer + event.text) }
        is Incoming.Answer -> edit(event.chat, event.turn) { it.copy(answer = event.text) }
        is Incoming.Tool -> edit(event.chat, event.turn) {
            it.copy(tools = (it.tools + event.text.take(400)).takeLast(30))
        }
        is Incoming.Status -> edit(event.chat, event.turn) { it.copy(status = event.text) }
        is Incoming.Files -> edit(event.chat, event.turn) { it.copy(files = event.files) }
        else -> this
    }
}

/** A fresh snapshot keeps older turns the phone already loaded. */
fun ChatView.merge(previous: ChatView?): ChatView {
    if (previous == null || previous.id != id || previous.first >= first) return this
    val gap = first - previous.first
    if (previous.turns.size < gap) return this
    val keep = previous.turns.take(gap)
    return copy(first = previous.first, turns = keep + turns)
}
