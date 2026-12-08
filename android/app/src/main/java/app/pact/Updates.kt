package app.pact

import android.app.Activity
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build
import java.io.File
import uniffi.pact_android.ReadyUpdate
import uniffi.pact_android.buildNumber

/**
 * Newer builds, downloaded and checked by the agent (signed release list,
 * matching file). Android also refuses an APK not signed like this app.
 * Installing asks the person on the phone to confirm.
 */
object Updates {
    private const val PREFS = "updates"
    const val ACTION_INSTALL = "app.pact.INSTALL_UPDATE"
    const val ACTION_STATUS = "app.pact.UPDATE_STATUS"

    /** Remembers the update and says so once. */
    fun ready(context: Context, update: ReadyUpdate) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putLong("build", update.build.toLong())
            .putString("apk", update.apk)
            .apply()
        Messages.show(
            context,
            "A new version of Pact is ready. Tap to install it.",
            null,
            null,
            action = ACTION_INSTALL,
        )
    }

    /** The APK to install, if newer than this build and still there. */
    fun pending(context: Context): File? {
        val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val build = prefs.getLong("build", 0)
        val apk = prefs.getString("apk", null)?.let(::File) ?: return null
        return apk.takeIf { build > buildNumber().toLong() && it.exists() }
    }

    fun allowed(context: Context) = context.packageManager.canRequestPackageInstalls()

    /** Whether an install started in the last few minutes: Android then
     * stops the service to replace the app, which isn't someone turning it off. */
    fun installing(context: Context): Boolean {
        val started = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getLong("installing", 0)
        return System.currentTimeMillis() - started < 3 * 60_000L
    }

    /** Hands the APK to Android, which asks to confirm, then installs. */
    fun install(activity: Activity, apk: File) {
        activity.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putLong("installing", System.currentTimeMillis())
            .commit()
        val installer = activity.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
        if (Build.VERSION.SDK_INT >= 31) {
            params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
        }
        val id = installer.createSession(params)
        installer.openSession(id).use { session ->
            apk.inputStream().use { input ->
                session.openWrite("pact", 0, apk.length()).use { output ->
                    input.copyTo(output)
                    session.fsync(output)
                }
            }
            // The result comes back to MainActivity, which shows Android's
            // confirmation if one is needed.
            val status = Intent(activity, MainActivity::class.java).setAction(ACTION_STATUS)
            val pending = PendingIntent.getActivity(
                activity,
                0,
                status,
                PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
            session.commit(pending.intentSender)
        }
    }

    /** Android's answer about an install; a message to show, if any. */
    fun result(activity: Activity, intent: Intent): String? {
        return when (intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                @Suppress("DEPRECATION")
                val confirm = intent.getParcelableExtra<Intent>(Intent.EXTRA_INTENT)
                confirm?.let { activity.startActivity(it) }
                null
            }
            PackageInstaller.STATUS_SUCCESS -> "Updated."
            else -> "The update wasn't installed: " +
                (intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "cancelled")
        }
    }
}
