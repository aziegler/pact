package app.pact

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import java.io.File
import java.util.concurrent.atomic.AtomicInteger

/** Where the shared agent keeps its rules, usage and log. */
fun dataDir(context: Context): String = File(context.filesDir, "pact").absolutePath

/** Pact's warnings, as notifications that pop up on screen. */
object Messages {
    private const val CHANNEL = "messages"
    private val next = AtomicInteger(1)

    fun setUp(context: Context) {
        val channel = NotificationChannel(CHANNEL, "Pact messages", NotificationManager.IMPORTANCE_HIGH)
        channel.description = "Time limits and night mode"
        context.getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
    }

    /** Tapping opens `url`, or else Pact's screen, with `action` if given. */
    fun show(context: Context, text: String, label: String?, url: String?, action: String? = null) {
        val id = next.getAndIncrement()
        val open = if (url != null) {
            Intent(Intent.ACTION_VIEW, Uri.parse(url))
        } else {
            Intent(context, MainActivity::class.java).setAction(action)
        }.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val pending = PendingIntent.getActivity(
            context,
            id,
            open,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val builder = Notification.Builder(context, CHANNEL)
            .setSmallIcon(R.drawable.icon)
            .setContentTitle("Pact")
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setCategory(Notification.CATEGORY_REMINDER)
        if (label != null && url != null) {
            builder.addAction(Notification.Action.Builder(null, label, pending).build())
        }
        context.getSystemService(NotificationManager::class.java).notify(id, builder.build())
    }
}
