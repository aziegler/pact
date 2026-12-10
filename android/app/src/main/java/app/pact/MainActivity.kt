package app.pact

import android.Manifest
import android.app.Activity
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Typeface
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.text.InputType
import android.view.View
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import uniffi.pact_android.buildNumber
import uniffi.pact_android.builtInServer
import uniffi.pact_android.enroll
import uniffi.pact_android.isEnrolled
import uniffi.pact_android.status
import uniffi.pact_android.version

/**
 * Setting up Pact: pairing with the server, then the two permissions it
 * needs, then what it currently knows. Everything else happens in
 * [PactService].
 */
class MainActivity : Activity() {
    private lateinit var column: LinearLayout
    /** The last word from an install, until the screen is drawn again. */
    private var updateNote: String? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        column = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(24), dp(20), dp(24))
        }
        setContentView(ScrollView(this).apply { addView(column) })
        handle(intent)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        handle(intent)
        render()
    }

    /** From the "update ready" notification, or Android's install result. */
    private fun handle(intent: Intent?) {
        when (intent?.action) {
            Updates.ACTION_INSTALL -> {
                val apk = Updates.pending(this)
                if (apk != null && Updates.allowed(this)) startInstall(apk)
            }
            Updates.ACTION_STATUS -> updateNote = Updates.result(this, intent)
        }
    }

    private fun startInstall(apk: java.io.File) {
        updateNote = try {
            Updates.install(this, apk)
            "Installing…"
        } catch (error: Exception) {
            "Could not start the update: ${error.message}"
        }
    }

    override fun onResume() {
        super.onResume()
        render()
    }

    private fun render() {
        column.removeAllViews()
        heading("Pact", 26f)
        val dir = dataDir(this)

        heading("1. Pair with the server")
        if (isEnrolled(dir)) {
            text("Paired. To move to another server or device name, enter a new code from the Devices page.")
        } else {
            text("On the dashboard's Devices page, add this phone and enter its code here.")
        }
        val server = field("Server", builtInServer(), InputType.TYPE_TEXT_VARIATION_URI)
        val code = field("Pairing code", "", InputType.TYPE_TEXT_FLAG_CAP_CHARACTERS)
        val result = text("")
        button("Pair") {
            result.text = "Pairing…"
            Thread {
                val message = try {
                    "Paired as \"${enroll(dir, server.text.toString().trim(), code.text.toString().trim())}\"."
                } catch (error: Exception) {
                    "Could not pair: ${error.message}"
                }
                runOnUiThread {
                    result.text = message
                    if (message.startsWith("Paired")) render()
                }
            }.start()
        }

        heading("2. Notifications")
        if (notificationsAllowed()) {
            text("On: warnings will show.")
        } else {
            text("Off: Pact can't warn before a limit or night mode.")
            button("Allow notifications") {
                if (Build.VERSION.SDK_INT >= 33) {
                    requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 1)
                } else {
                    openAppSettings()
                }
            }
        }

        heading("3. Turn on the Pact service")
        if (serviceOn()) {
            text("On: Pact is counting and reporting.")
        } else {
            text(
                "In Accessibility settings, open \"Installed apps\" (or \"Downloaded apps\") › Pact, and turn it on. " +
                    "It lets Pact see which app is in front, go back to the home screen when a limit is reached, " +
                    "and lock the phone at night.",
            )
            button("Open Accessibility settings") {
                startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }
            text(
                "If the switch is greyed out (\"Restricted setting\"): open App info, tap ⋮ at the top right, " +
                    "choose \"Allow restricted settings\", then try again.",
            )
            button("Open App info") { openAppSettings() }
        }

        heading("4. Keep Pact running")
        if (Battery.unrestricted(this)) {
            text("On: Android won't stop Pact to save battery.")
        } else {
            text(
                "Android may stop Pact to save battery, and then it counts nothing until it's opened again. " +
                    "Allow it to run in the background.",
            )
            button("Allow") { Battery.ask(this) }
        }
        if (Build.MANUFACTURER.equals("samsung", ignoreCase = true)) {
            text(
                "On Samsung phones, also check Settings › Battery › Background usage limits: Pact must not be " +
                    "in \"Sleeping apps\" or \"Deep sleeping apps\". Adding it to \"Never sleeping apps\" is safest.",
            )
        }

        heading("5. Videos in the background")
        if (Media.allowed(this)) {
            text("On: videos and sound playing in the background or in a small window count too.")
        } else {
            text(
                "So that a video playing in the background or in a small window counts, Pact needs notification " +
                    "access. It doesn't read notifications: Android only shows which apps are playing to apps " +
                    "with that access. Turn on Pact in the list.",
            )
            button("Open notification access") {
                startActivity(Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS))
            }
            text("If it's greyed out (\"Restricted setting\"), allow restricted settings in App info first, as for step 3.")
        }

        heading("6. Updates")
        val apk = Updates.pending(this)
        when {
            !Updates.allowed(this) -> {
                text("To update itself, Pact needs permission to install apps. Turn on \"Allow from this source\".")
                button("Open settings") {
                    startActivity(
                        Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")),
                    )
                }
            }
            apk != null -> {
                text("A new version is ready.")
                button("Install update") {
                    startInstall(apk)
                    render()
                }
            }
            else -> text("Up to date. New versions are downloaded automatically and installed after you confirm.")
        }
        updateNote?.let { text(it) }

        heading("Status")
        text(status(dir)).typeface = Typeface.MONOSPACE
        text("Build ${buildNumber()} (${version().take(7)})").alpha = 0.6f
    }

    private fun notificationsAllowed() =
        Build.VERSION.SDK_INT < 33 ||
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun serviceOn(): Boolean {
        val enabled = Settings.Secure.getString(contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES)
            ?: return false
        val me = ComponentName(this, PactService::class.java)
        return enabled.split(':').any { ComponentName.unflattenFromString(it) == me }
    }

    private fun openAppSettings() {
        startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<String>, grantResults: IntArray) {
        render()
    }

    private fun heading(title: String, size: Float = 19f) = TextView(this).apply {
        text = title
        textSize = size
        typeface = Typeface.DEFAULT_BOLD
        setPadding(0, dp(18), 0, dp(6))
        column.addView(this)
    }

    private fun text(content: String) = TextView(this).apply {
        text = content
        textSize = 15f
        setPadding(0, dp(4), 0, dp(4))
        column.addView(this)
    }

    private fun field(hint: String, value: String, type: Int) = EditText(this).apply {
        this.hint = hint
        setText(value)
        inputType = InputType.TYPE_CLASS_TEXT or type
        column.addView(this)
    }

    private fun button(label: String, action: (View) -> Unit) = Button(this).apply {
        text = label
        setOnClickListener(action)
        column.addView(this)
    }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).toInt()
}
