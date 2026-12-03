package ai.mapai.mobile

import ai.mapai.mobile.data.Pairing
import ai.mapai.mobile.data.Phase
import ai.mapai.mobile.service.RunWatchService
import ai.mapai.mobile.ui.ChatListScreen
import ai.mapai.mobile.ui.ChatScreen
import ai.mapai.mobile.ui.ImageLoader
import ai.mapai.mobile.ui.MapAiTheme
import ai.mapai.mobile.ui.PairScreen
import ai.mapai.mobile.ui.QuestionDialog
import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.core.content.ContextCompat
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {

    private val app get() = application as MapAiApp

    /** Chat to open, from a notification tap. */
    private val requestedChat = MutableStateFlow<Long?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // A rotation or a launch from Recents replays the original intent:
        // re-pairing there would undo "Ghép nối lại" or reset the socket.
        val fromHistory = intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        if (savedInstanceState == null && !fromHistory) handle(intent)
        val images = ImageLoader(this, app.connection::image)
        setContent { MapAiTheme { App(app, images, requestedChat) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handle(intent)
    }

    private fun handle(intent: Intent) {
        intent.data?.toString()?.let(Pairing::parse)?.let(app::pair)
        intent.getLongExtra(Notifications.EXTRA_CHAT, -1).takeIf { it >= 0 }?.let { requestedChat.value = it }
        // Consumed: a later recreation must not apply it again.
        intent.data = null
        intent.removeExtra(Notifications.EXTRA_CHAT)
    }
}

@Composable
private fun App(app: MapAiApp, images: ImageLoader, requestedChat: MutableStateFlow<Long?>) {
    val connection = app.connection
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val snackbar = remember { SnackbarHostState() }

    val pairing by app.pairing.collectAsStateWithLifecycle()
    val phase by connection.phase.collectAsStateWithLifecycle()
    val computer by connection.computer.collectAsStateWithLifecycle()
    val chats by connection.chats.collectAsStateWithLifecycle()
    val notice by connection.notice.collectAsStateWithLifecycle()
    val open by connection.open.collectAsStateWithLifecycle()
    val requested by requestedChat.collectAsStateWithLifecycle()
    val questions by connection.questions.collectAsStateWithLifecycle()
    var openId by rememberSaveable { mutableStateOf<Long?>(null) }

    LaunchedEffect(Unit) { connection.errors.collect { snackbar.showSnackbar(it) } }
    LaunchedEffect(Unit) { connection.created.collect { openId = it } }
    LaunchedEffect(Unit) {
        connection.closed.collect { gone ->
            if (openId == gone) {
                openId = null
                snackbar.showSnackbar("Cuộc trò chuyện này đã bị xóa trên máy tính.")
            }
        }
    }
    LaunchedEffect(requested) {
        requested?.let { openId = it; requestedChat.value = null }
    }
    LaunchedEffect(phase) {
        // A rotated pairing code sends the user back to the list to re-pair.
        if (phase == Phase.Unauthorized) openId = null
    }
    LaunchedEffect(openId, pairing) {
        val id = openId
        if (id != null && pairing != null) connection.openChat(id) else connection.closeChat()
    }

    val notifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {}
    fun askForNotifications() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            notifications.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
    }

    questions.firstOrNull()?.let { question ->
        QuestionDialog(question, questions.size) { decision -> connection.answer(question.id, decision) }
    }

    val id = openId
    when {
        pairing == null -> PairScreen(error = null, onPair = app::pair)
        id == null -> ChatListScreen(
            chats = chats,
            phase = phase,
            computer = computer ?: pairing?.name,
            notice = notice,
            snackbar = snackbar,
            onOpen = { openId = it },
            onNewChat = { connection.newChat(like = chats.firstOrNull()?.id) },
            onRepair = app::unpair,
        )
        else -> ChatScreen(
            summary = chats.find { it.id == id },
            chat = open?.takeIf { it.id == id },
            phase = phase,
            snackbar = snackbar,
            images = images,
            onBack = { openId = null },
            onSend = { text, uris, done ->
                scope.launch {
                    val encoded = runCatching { uris.map { images.encode(it) } }.getOrElse {
                        snackbar.showSnackbar("Không đọc được ảnh đã chọn.")
                        done(false)
                        return@launch
                    }
                    val sent = connection.sendMessage(id, text, encoded)
                    if (sent) {
                        askForNotifications()
                        RunWatchService.start(context)
                    }
                    done(sent)
                }
            },
            onStop = { connection.stop(id) },
            onUnqueue = { connection.unqueue(id, it) },
            onLoadOlder = connection::loadOlder,
        )
    }
}
