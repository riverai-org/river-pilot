package ai.river.pilot.ui

import ai.river.pilot.BuildConfig
import android.app.Application
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.ContextWrapper
import android.content.Intent
import androidx.activity.ComponentActivity
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.ExternalResource
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class PlayStoreUpdatesTest {
    // Register the Compose host only in Robolectric; Play's shipping manifest stays unchanged.
    @get:Rule(order = 0)
    val testActivity =
        object : ExternalResource() {
            override fun before() {
                val app = RuntimeEnvironment.getApplication()
                shadowOf(app.packageManager)
                    .addActivityIfNotPresent(ComponentName(app, ComponentActivity::class.java))
                    .theme = android.R.style.Theme_Material_Light_NoActionBar
            }
        }

    @get:Rule(order = 1) val compose = createComposeRule()

    private class StoreContext(val playAvailable: Boolean, val browserAvailable: Boolean) :
        ContextWrapper(RuntimeEnvironment.getApplication()) {
        val attempts = mutableListOf<Intent>()

        override fun startActivity(intent: Intent) {
            attempts.add(Intent(intent))
            val available = if (intent.`package` != null) playAvailable else browserAvailable
            if (!available) throw ActivityNotFoundException()
        }
    }

    private fun assertListing(intent: Intent) {
        assertEquals(Intent.ACTION_VIEW, intent.action)
        assertEquals("https", intent.data?.scheme)
        assertEquals("play.google.com", intent.data?.host)
        assertEquals("/store/apps/details", intent.data?.path)
        assertEquals(BuildConfig.APPLICATION_ID, intent.data?.getQueryParameter("id"))
    }

    @Test
    fun storeOpensOnlyWhenExplicitlyTappedEvenInSampleMode() {
        val context = StoreContext(playAvailable = true, browserAvailable = true)
        compose.setContent {
            CompositionLocalProvider(LocalContext provides context) {
                AppLinks(sample = true) {
                    RiverPilotTheme { SettingsSection { PlayUpdatesSettingsRow() } }
                }
            }
        }
        assertTrue(context.attempts.isEmpty())
        compose.onNodeWithTag("open-play-updates").performClick()
        assertEquals(1, context.attempts.size)
        assertListing(context.attempts.single())
        assertEquals("com.android.vending", context.attempts.single().`package`)
    }

    @Test
    fun unavailablePlayAppFallsBackToTheSameHttpsListing() {
        val context = StoreContext(playAvailable = false, browserAvailable = true)
        assertTrue(openPlayStore(context))
        assertEquals(2, context.attempts.size)
        context.attempts.forEach(::assertListing)
        assertEquals("com.android.vending", context.attempts.first().`package`)
        assertNull(context.attempts.last().`package`)
        assertEquals(context.attempts.first().data, context.attempts.last().data)
    }

    @Test
    fun unavailableHandlersLeaveTheListingAddressAccessible() {
        val context = StoreContext(playAvailable = false, browserAvailable = false)
        compose.setContent {
            CompositionLocalProvider(LocalContext provides context) {
                RiverPilotTheme { SettingsSection { PlayUpdatesSettingsRow() } }
            }
        }
        compose.onNodeWithTag("open-play-updates").performClick()
        compose.onNodeWithText(context.attempts.last().data.toString()).assertExists()
    }
}
