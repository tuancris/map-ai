package ai.mapai.mobile.service

import ai.mapai.mobile.MapAiApp
import ai.mapai.mobile.Notifications
import ai.mapai.mobile.ui.questionHeading
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Runs only while an agent the user started from the phone is working.
 * Being a foreground service keeps the socket alive with the screen off,
 * so the phone learns the moment the turn ends and can notify. Stops itself
 * once nothing is running.
 */
class RunWatchService : LifecycleService() {

    private var watch: Job? = null
    private var questionWatch: Job? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
        ServiceCompat.startForeground(
            this,
            NOTIFICATION_ID,
            Notifications.working(this, 1),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
        )
        if (watch?.isActive != true) watch = lifecycleScope.launch { watchRuns() }
        if (questionWatch?.isActive != true) questionWatch = lifecycleScope.launch { watchQuestions() }
        return START_NOT_STICKY
    }

    private suspend fun watchRuns() {
        val app = application as MapAiApp
        val connection = app.connection
        var running = emptySet<Long>()
        // The run may take a moment to start on the computer.
        val grace = lifecycleScope.launch {
            delay(START_GRACE_MS)
            if (running.isEmpty()) stopSelf()
        }
        connection.chats.collect { chats ->
            val now = chats.filter { it.running }.map { it.id }.toSet()
            for (id in running - now) {
                val chat = chats.find { it.id == id } ?: continue
                if (!app.inForeground) {
                    val turn = connection.open.value?.takeIf { it.id == id }?.turns?.lastOrNull()
                    val failed = turn?.status != null
                    val preview = (turn?.status ?: turn?.answer)?.let(::preview)
                    Notifications.done(this, id, chat.title, preview, failed)
                }
            }
            running = now
            if (now.isNotEmpty()) {
                grace.cancel()
                ServiceCompat.startForeground(
                    this,
                    NOTIFICATION_ID,
                    Notifications.working(this, now.size),
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
                )
            } else if (!grace.isActive) {
                stopSelf()
            }
        }
    }

    /** An agent waiting for approval stalls the run: tell the user at once. */
    private suspend fun watchQuestions() {
        val app = application as MapAiApp
        var shown = emptySet<Long>()
        app.connection.questions.collect { questions ->
            val ids = questions.map { it.id }.toSet()
            val first = questions.firstOrNull()
            when {
                first == null -> Notifications.clearQuestion(this)
                !app.inForeground && (ids - shown).isNotEmpty() ->
                    Notifications.question(this, questions.size, questionHeading(first), first.command)
            }
            shown = ids
        }
    }

    /** Android 15 caps data-sync services at 6 hours; stop instead of crashing. */
    override fun onTimeout(startId: Int, fgsType: Int) {
        stopSelf()
    }

    private fun preview(text: String) =
        text.replace(Regex("[`*#>|_]+"), "").replace(Regex("\\s+"), " ").trim().take(240)

    companion object {
        /** Far from chat ids, which double as "done" notification ids. */
        private const val NOTIFICATION_ID = Int.MAX_VALUE
        private const val START_GRACE_MS = 30_000L

        fun start(context: Context) {
            try {
                ContextCompat.startForegroundService(context, Intent(context, RunWatchService::class.java))
            } catch (e: IllegalStateException) {
                // The app went to the background while photos were encoding;
                // Android forbids starting from there. The message is still sent,
                // only the "done" notification is skipped.
            }
        }
    }
}
