package app.pact

import android.accessibilityservice.AccessibilityService
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.PowerManager
import android.os.SystemClock
import android.util.Log
import android.view.accessibility.AccessibilityEvent
import uniffi.pact_android.PactAgent
import uniffi.pact_android.Phone
import uniffi.pact_android.Screen

/**
 * Runs Pact. Android keeps an accessibility service running for as long as
 * it's switched on, from boot, without a notification of its own. It sees
 * which app is in front, can go back to the home screen and lock the phone.
 */
class PactService : AccessibilityService() {
    private var agent: PactAgent? = null
    private var loop: Thread? = null
    @Volatile private var stopping = false
    @Volatile private var stopped = false
    /** The app in front, from window events, for when the active window can't be read. */
    @Volatile private var lastPackage = ""
    private lateinit var apps: SystemApps
    private var notificationsWereOn = true
    private var lastCheck = 0L

    private val shutdown = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            stopAgent("the phone is shutting down", expected = true)
        }
    }

    override fun onServiceConnected() {
        apps = SystemApps(this)
        Messages.setUp(this)
        registerReceiver(shutdown, IntentFilter(Intent.ACTION_SHUTDOWN))
        startAgent()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent) {
        if (event.eventType == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            event.packageName?.toString()?.let { lastPackage = it }
        }
    }

    override fun onInterrupt() {}

    override fun onUnbind(intent: Intent?): Boolean {
        if (Updates.installing(this)) {
            stopAgent("updating to a new version", expected = true)
        } else {
            stopAgent("Pact's accessibility service was turned off", expected = false)
        }
        return super.onUnbind(intent)
    }

    override fun onDestroy() {
        if (Updates.installing(this)) {
            stopAgent("updating to a new version", expected = true)
        } else {
            stopAgent("the app was stopped", expected = false)
        }
        runCatching { unregisterReceiver(shutdown) }
        super.onDestroy()
    }

    private fun startAgent() {
        if (agent != null) return
        val created = try {
            PactAgent(dataDir(this), Bridge())
        } catch (error: Exception) {
            Log.e(TAG, "could not start Pact", error)
            return
        }
        agent = created
        stopping = false
        loop = Thread({
            while (!stopping) {
                val started = SystemClock.elapsedRealtime()
                try {
                    created.tick()
                    created.takeUpdate()?.let { Updates.ready(this, it) }
                    checkPermissions(created)
                } catch (error: Exception) {
                    Log.e(TAG, "tick failed", error)
                }
                val left = TICK_MS - (SystemClock.elapsedRealtime() - started)
                if (left > 0) {
                    try {
                        Thread.sleep(left)
                    } catch (_: InterruptedException) {
                        return@Thread
                    }
                }
            }
        }, "pact").also { it.start() }
    }

    /** Reports once, and only once, why Pact stops. */
    @Synchronized
    private fun stopAgent(reason: String, expected: Boolean) {
        if (stopped) return
        stopped = true
        stopping = true
        loop?.interrupt()
        loop?.join(2000)
        agent?.let { a ->
            // The final report needs the network, which the main thread can't use.
            val last = Thread { runCatching { a.stop(reason, expected) } }
            last.start()
            last.join(5000)
        }
    }

    /** Turned-off notifications would hide every warning: say so on the dashboard. */
    private fun checkPermissions(agent: PactAgent) {
        val now = SystemClock.elapsedRealtime()
        if (now - lastCheck < CHECK_MS) return
        lastCheck = now
        val on = getSystemService(NotificationManager::class.java).areNotificationsEnabled()
        if (!on && notificationsWereOn) {
            agent.reportProblem("Pact can't show its warnings: notifications are off for the app")
        }
        notificationsWereOn = on
    }

    private fun frontApp(): String {
        val active = runCatching { rootInActiveWindow?.packageName?.toString() }.getOrNull()
        return active ?: lastPackage
    }

    private inner class Bridge : Phone {
        override fun screen(): Screen {
            val power = getSystemService(PowerManager::class.java)
            val keyguard = getSystemService(KeyguardManager::class.java)
            // Screen off or locked: nobody is using it.
            if (!power.isInteractive || keyguard.isKeyguardLocked) {
                return Screen("", IDLE_WHEN_OFF)
            }
            val app = frontApp()
            return Screen(if (apps.counts(app)) app else "", 0uL)
        }

        override fun sendHome(app: String): Boolean {
            if (apps.neverClosed(app)) return false
            if (frontApp() == app) {
                return performGlobalAction(GLOBAL_ACTION_HOME)
            }
            return true
        }

        override fun notify(text: String, label: String?, url: String?) {
            Messages.show(this@PactService, text, label, url)
        }

        override fun lock() {
            performGlobalAction(GLOBAL_ACTION_LOCK_SCREEN)
        }
    }

    companion object {
        private const val TAG = "Pact"
        private const val TICK_MS = 1000L
        private const val CHECK_MS = 60_000L
        private const val IDLE_WHEN_OFF = 86_400uL
    }
}
