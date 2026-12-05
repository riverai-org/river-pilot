package ai.river.pilot

import ai.river.pilot.ui.RiverPilotTheme
import ai.river.pilot.ui.RootScreen
import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.runtime.LaunchedEffect

class MainActivity : ComponentActivity() {
    private val model
        get() = (application as RiverPilotApplication).model

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Only a fresh start follows a pairing link; a restored activity has used it, and comes
        // back to the screens it showed.
        if (savedInstanceState == null) {
            pairingLink(intent)?.let(model::offer)
        } else {
            savedInstanceState.getBundle("navigation")?.let(model::restoreNavigation)
        }
        setContent {
            val dark = when (model.appearance) {
                Appearance.System -> isSystemInDarkTheme()
                Appearance.Light -> false
                Appearance.Dark -> true
            }
            LaunchedEffect(dark) {
                val style = SystemBarStyle.auto(Color.TRANSPARENT, Color.TRANSPARENT) { dark }
                enableEdgeToEdge(statusBarStyle = style, navigationBarStyle = style)
            }
            RiverPilotTheme(dark) { RootScreen(model) }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBundle("navigation", model.saveNavigation())
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        pairingLink(intent)?.let(model::offer)
    }

    /** A `river-pilot://pair?…` link another app (a QR scanner, a browser) opened River Pilot with. */
    private fun pairingLink(intent: Intent?): String? =
        intent?.takeIf { it.action == Intent.ACTION_VIEW }?.data?.takeIf { it.scheme == "river-pilot" && it.host == "pair" }?.toString()
}
