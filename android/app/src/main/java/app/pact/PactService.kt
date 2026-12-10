package app.pact

import android.accessibilityservice.AccessibilityService
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.Uri
import android.os.PowerManager
import android.provider.Browser
import android.os.SystemClock
import android.util.Log
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import uniffi.pact_android.PactAgent
import uniffi.pact_android.Phone
import uniffi.pact_android.Screen
import uniffi.pact_android.siteOf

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
    private var batteryWasUnrestricted = true
    private var mediaWasAllowed = true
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
        val media = Media.allowed(this)
        if (!media && mediaWasAllowed) {
            agent.reportProblem("Pact can't see apps playing in the background: notification access is off for it")
        }
        mediaWasAllowed = media
        val unrestricted = Battery.unrestricted(this)
        if (!unrestricted && batteryWasUnrestricted) {
            agent.reportProblem("Android may stop Pact to save battery: allow it to run in the background in the Pact app")
        }
        batteryWasUnrestricted = unrestricted
        val on = getSystemService(NotificationManager::class.java).areNotificationsEnabled()
        if (!on && notificationsWereOn) {
            agent.reportProblem("Pact can't show its warnings: notifications are off for the app")
        }
        notificationsWereOn = on
    }

    /**
     * Apps playing outside the front, as Pact counts them: picture-in-picture
     * windows, and media playing in the background. A browser's stands for
     * its last site.
     */
    private fun playingPrograms(includeWindows: Boolean): List<String> {
        val found = linkedSetOf<String>()
        if (includeWindows) {
            runCatching {
                for (window in windows) {
                    if (window.isInPictureInPictureMode) {
                        window.root?.packageName?.toString()?.let { found += it }
                    }
                }
            }
        }
        found += Media.playing(this)
        return found
            .filter { apps.counts(it) }
            .map { pkg -> if (pkg == siteBrowser) site ?: pkg else pkg }
            .distinct()
    }

    private fun frontApp(): String {
        val active = runCatching { rootInActiveWindow?.packageName?.toString() }.getOrNull()
        return active ?: lastPackage
    }

    /** The site the limit page was last opened for, and when. */
    private var pageFor = ""
    private var pageAt = 0L

    /** The browser whose site is remembered, and that site. */
    private var siteBrowser = ""
    private var site: String? = null
    private var frontAt = 0L
    private var front = ""

    /**
     * What's in front, as Pact counts it: the site in a browser's address
     * bar, such as `youtube.com`, or else the app. When the address bar
     * can't be seen, as with a full-screen video, the browser's last site
     * carries on.
     */
    @Synchronized
    private fun frontProgram(): String {
        val now = SystemClock.elapsedRealtime()
        if (now - frontAt < FRONT_MS) return front
        frontAt = now
        val app = frontApp()
        front = if (app in BROWSERS) {
            when (val bar = runCatching { addressBar(app) }.getOrNull()) {
                null -> if (siteBrowser == app) site ?: app else app
                else -> {
                    siteBrowser = app
                    site = siteOf(bar)
                    site ?: app
                }
            }
        } else {
            siteBrowser = ""
            site = null
            app
        }
        return front
    }

    /**
     * What the browser's address bar shows, or null when it isn't on
     * screen. While someone types in it, what they type isn't a site: the
     * last one carries on. Web pages aren't searched, only the browser's
     * own views.
     */
    private fun addressBar(app: String): String? {
        // The browser's windows: a menu or tip in front is a window of its own.
        val roots = windows
            .filter { it.type == AccessibilityWindowInfo.TYPE_APPLICATION }
            .mapNotNull { it.root }
            .filter { it.packageName?.toString() == app }
            .ifEmpty { listOfNotNull(rootInActiveWindow).filter { it.packageName?.toString() == app } }
        val ids = setOf("$app:id/url_bar", "$app:id/mozac_browser_toolbar_url_view", FIREFOX_URL)
        val queue = ArrayDeque<AccessibilityNodeInfo>()
        queue.addAll(roots)
        var seen = 0
        while (queue.isNotEmpty() && seen < MAX_NODES) {
            val node = queue.removeFirst()
            seen++
            if (node.viewIdResourceName in ids) {
                if (node.isFocused) return null
                val shown = node.text?.toString()?.takeIf { it.isNotBlank() }
                    ?: node.contentDescription?.toString()
                return shown ?: ""
            }
            if (node.className?.toString() == WEB_PAGE) continue
            for (i in 0 until node.childCount) {
                node.getChild(i)?.let { queue.add(it) }
            }
        }
        return null
    }

    /**
     * Opens `page` in `browser`, in place of the site in front. Chrome reuses
     * the tab it opened for Pact last time; the site's own tab stays open
     * behind it.
     */
    private fun showPage(browser: String, page: String): Boolean {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(page))
            .setPackage(browser)
            .putExtra(Browser.EXTRA_APPLICATION_ID, packageName)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        // Shown at once: the next look at the screen finds the page.
        frontAt = 0L
        return runCatching { startActivity(intent) }
            .onFailure { Log.w(TAG, "could not open the limit page", it) }
            .isSuccess
    }

    private inner class Bridge : Phone {
        override fun screen(): Screen {
            val power = getSystemService(PowerManager::class.java)
            val keyguard = getSystemService(KeyguardManager::class.java)
            // Screen off or locked: nobody is using it.
            if (!power.isInteractive || keyguard.isKeyguardLocked) {
                return Screen("", IDLE_WHEN_OFF, playingPrograms(includeWindows = false))
            }
            val app = frontApp()
            return Screen(if (apps.counts(app)) frontProgram() else "", 0uL, playingPrograms(includeWindows = true))
        }

        override fun stopPlaying(app: String): Boolean {
            if (apps.neverClosed(app)) return false
            // A site plays in the browser it was last seen in.
            val pkg = if (app == site && siteBrowser.isNotEmpty()) siteBrowser else app
            return Media.pause(this@PactService, pkg)
        }

        override fun sendHome(app: String, page: String?): Boolean {
            if (apps.neverClosed(app)) return false
            if (frontProgram() != app) return true
            val browser = frontApp()
            if (page != null && browser in BROWSERS && browser != app) {
                val since = SystemClock.elapsedRealtime() - pageAt
                when {
                    // Opened a moment ago: give the browser time to show it.
                    pageFor == app && since < PAGE_WAIT_MS -> return true
                    // The browser kept the site in front: leave it instead.
                    pageFor == app && since < PAGE_AGAIN_MS -> {}
                    showPage(browser, page) -> {
                        pageFor = app
                        pageAt = SystemClock.elapsedRealtime()
                        return true
                    }
                }
            }
            return performGlobalAction(GLOBAL_ACTION_HOME)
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
        private const val FRONT_MS = 500L
        private const val PAGE_WAIT_MS = 3_000L
        private const val PAGE_AGAIN_MS = 15_000L
        private const val MAX_NODES = 600
        private const val WEB_PAGE = "android.webkit.WebView"
        /** Firefox's address bar, a Compose view named by its test tag. */
        private const val FIREFOX_URL = "ADDRESSBAR_URL_BOX"
        /** Browsers whose address bar Pact reads: Chrome and Firefox. */
        private val BROWSERS = setOf(
            "com.android.chrome",
            "com.chrome.beta",
            "com.chrome.dev",
            "com.chrome.canary",
            "org.mozilla.firefox",
            "org.mozilla.firefox_beta",
            "org.mozilla.fenix",
        )
    }
}
