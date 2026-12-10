package app.pact

import android.content.ComponentName
import android.content.Context
import android.media.session.MediaController
import android.media.session.MediaSessionManager
import android.media.session.PlaybackState
import android.service.notification.NotificationListenerService
import android.provider.Settings

/**
 * Apps playing video or sound in the background, from Android's media
 * sessions. Android only shows them to an app with notification access;
 * Pact doesn't read notifications, it only needs that access for this.
 */
object Media {
    private fun component(context: Context) = ComponentName(context, PactMedia::class.java)

    fun allowed(context: Context): Boolean {
        val enabled = Settings.Secure.getString(context.contentResolver, "enabled_notification_listeners")
            ?: return false
        val me = component(context)
        return enabled.split(':').any { ComponentName.unflattenFromString(it) == me }
    }

    private fun sessions(context: Context): List<MediaController> = runCatching {
        context.getSystemService(MediaSessionManager::class.java).getActiveSessions(component(context))
    }.getOrDefault(emptyList())

    private fun MediaController.isPlaying() = playbackState?.state == PlaybackState.STATE_PLAYING

    /** The packages playing now. */
    fun playing(context: Context): List<String> =
        sessions(context).filter { it.isPlaying() }.map { it.packageName }.distinct()

    /** Pauses what `pkg` plays; says whether anything was playing. */
    fun pause(context: Context, pkg: String): Boolean {
        val playing = sessions(context).filter { it.packageName == pkg && it.isPlaying() }
        playing.forEach { runCatching { it.transportControls.pause() } }
        return playing.isNotEmpty()
    }
}

/** Only there so Android lets Pact see media sessions: it ignores notifications. */
class PactMedia : NotificationListenerService()
