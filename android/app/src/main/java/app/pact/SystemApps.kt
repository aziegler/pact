package app.pact

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.provider.Telephony
import android.telecom.TelecomManager

/**
 * Apps Pact leaves alone. The home screen, system UI, settings and installers
 * aren't counted: they're how the phone is run, and how Pact itself is set
 * up. Calls and messages are counted if they're in a group, but never closed.
 */
class SystemApps(context: Context) {
    private val notCounted: Set<String>
    private val keptOpen: Set<String>

    init {
        val packages = context.packageManager
        val homes = packages
            .queryIntentActivities(
                Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME),
                PackageManager.MATCH_DEFAULT_ONLY,
            )
            .map { it.activityInfo.packageName }
        notCounted = setOf(
            context.packageName,
            "android",
            "com.android.systemui",
            "com.android.settings",
            "com.android.permissioncontroller",
            "com.google.android.permissioncontroller",
            "com.android.packageinstaller",
            "com.google.android.packageinstaller",
        ) + homes
        val dialer = context.getSystemService(TelecomManager::class.java)?.defaultDialerPackage
        val sms = Telephony.Sms.getDefaultSmsPackage(context)
        keptOpen = notCounted + listOfNotNull(
            dialer,
            sms,
            "com.android.phone",
            "com.android.emergency",
            "com.google.android.dialer",
        )
    }

    fun counts(app: String) = app.isNotEmpty() && app !in notCounted

    fun neverClosed(app: String) = app in keptOpen
}
