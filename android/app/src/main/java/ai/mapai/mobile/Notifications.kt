package ai.mapai.mobile

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

object Notifications {
    const val WORKING = "working"
    const val DONE = "done"
    const val QUESTION = "question"
    /** Far from chat ids, which double as "done" notification ids. */
    private const val QUESTION_ID = Int.MAX_VALUE - 1
    const val EXTRA_CHAT = "chat"

    fun createChannels(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.createNotificationChannels(
            listOf(
                NotificationChannel(WORKING, "Agent đang làm việc", NotificationManager.IMPORTANCE_LOW).apply {
                    description = "Giữ kết nối với máy tính trong lúc agent chạy."
                    setShowBadge(false)
                },
                NotificationChannel(DONE, "Agent trả lời xong", NotificationManager.IMPORTANCE_HIGH).apply {
                    description = "Báo khi một cuộc trò chuyện chạy xong."
                },
                NotificationChannel(QUESTION, "Agent cần bạn cho phép", NotificationManager.IMPORTANCE_HIGH).apply {
                    description = "Agent muốn chạy lệnh trên máy chủ SSH hoặc CSDL đã lưu."
                },
            ),
        )
    }

    fun openChat(context: Context, chat: Long?): PendingIntent {
        val intent = Intent(context, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .apply { chat?.let { putExtra(EXTRA_CHAT, it) } }
        return PendingIntent.getActivity(
            context,
            chat?.toInt() ?: 0,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    fun working(context: Context, running: Int) = NotificationCompat.Builder(context, WORKING)
        .setSmallIcon(R.drawable.ic_stat_mapai)
        .setContentTitle("Agent đang làm việc")
        .setContentText(if (running > 1) "$running cuộc trò chuyện đang chạy" else "Map AI sẽ báo khi xong")
        .setContentIntent(openChat(context, null))
        .setOngoing(true)
        .setSilent(true)
        .build()

    fun done(context: Context, chat: Long, title: String, preview: String?, failed: Boolean) {
        if (!canNotify(context)) return
        val notification = NotificationCompat.Builder(context, DONE)
            .setSmallIcon(R.drawable.ic_stat_mapai)
            .setContentTitle(if (failed) "Chưa xong: $title" else title)
            .setContentText(preview ?: "Agent đã trả lời xong.")
            .setStyle(NotificationCompat.BigTextStyle().bigText(preview ?: "Agent đã trả lời xong."))
            .setContentIntent(openChat(context, chat))
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .build()
        NotificationManagerCompat.from(context).notify(chat.toInt(), notification)
    }

    /** One notification for all waiting questions; tapping opens the dialog. */
    fun question(context: Context, count: Int, heading: String, command: String) {
        if (!canNotify(context)) return
        val text = command.replace(Regex("\\s+"), " ").take(200)
        val notification = NotificationCompat.Builder(context, QUESTION)
            .setSmallIcon(R.drawable.ic_stat_mapai)
            .setContentTitle(if (count > 1) "$heading (+${count - 1})" else heading)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setContentIntent(openChat(context, null))
            .setAutoCancel(true)
            .setCategory(NotificationCompat.CATEGORY_REMINDER)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .build()
        NotificationManagerCompat.from(context).notify(QUESTION_ID, notification)
    }

    fun clearQuestion(context: Context) = NotificationManagerCompat.from(context).cancel(QUESTION_ID)

    private fun canNotify(context: Context) =
        Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
}
