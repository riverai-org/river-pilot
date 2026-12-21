package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.THREAD_ALERT_CHANNEL
import ai.river.pilot.ThreadAlertChoice
import android.Manifest
import android.app.Application
import android.app.NotificationManager
import android.provider.Settings
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class ThreadAlertSettingsTest : RiverPilotJourneyBase() {
    @Test
    fun threadMenuReflectsEachChoiceWithoutTurningOnNotifications() {
        connect()
        val key = open(host.runningThread)
        fun menu() {
            compose.onNodeWithTag("thread-menu").performClick()
            compose.onNodeWithTag("menu-thread-alerts").performScrollTo().performClick()
        }
        menu()
        compose.onNodeWithTag("thread-alert-Default").assertIsSelected()
        compose.onNodeWithTag("thread-alert-Mute").performClick()
        assertEquals(ThreadAlertChoice.Mute, model.alerts.choice(key))
        menu()
        compose.onNodeWithTag("thread-alert-Mute").assertIsSelected()
        compose.onNodeWithTag("thread-alert-Always").performClick()
        assertFalse(model.alerts.enabled)
        menu()
        compose.onNodeWithTag("thread-alert-Always").assertIsSelected()
        compose.onNodeWithTag("thread-alert-Default").performClick()
        assertEquals(ThreadAlertChoice.Default, model.alerts.choice(key))
        assertEquals(key, model.route)
    }

    @Test
    fun androidPermissionAndAppBlockRefreshOnReturnWithoutOptingIn() {
        val app = RuntimeEnvironment.getApplication() as Application
        val owner =
            object : LifecycleOwner {
                override val lifecycle = LifecycleRegistry(this)
            }
        fun resume() =
            compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.RESUMED }
        fun pause() =
            compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.STARTED }
        shadowOf(app).denyPermissions(Manifest.permission.POST_NOTIFICATIONS)
        resume()
        connect(owner = owner)
        compose.onNodeWithTag("settings").performClick()
        compose.onNodeWithTag("settings-notifications").performScrollTo().performClick()
        val master = compose.onNodeWithTag("thread-alerts")
        val blocked = app.getString(R.string.settings_alerts_not_allowed)
        val fix = compose.onNodeWithText(app.getString(R.string.thread_alerts_blocked))
        master.assertIsDisplayed().assertIsOff().assertTextContains(blocked)
        fix.performClick()
        val intent = shadowOf(app).nextStartedActivity
        assertEquals(Settings.ACTION_APP_NOTIFICATION_SETTINGS, intent.action)
        assertEquals(app.packageName, intent.getStringExtra(Settings.EXTRA_APP_PACKAGE))

        pause()
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        resume()
        master.assertIsOff().assertTextContains(app.getString(R.string.settings_alerts_allowed))
        fix.assertDoesNotExist()

        pause()
        shadowOf(checkNotNull(app.getSystemService(NotificationManager::class.java)))
            .setNotificationsEnabled(false)
        resume()
        master.assertIsOff().assertTextContains(blocked)
        fix.assertIsDisplayed()
    }

    @Test
    fun androidSettingsStayAccessibleAfterOptInAndBadgesUseTheThreadChannel() {
        val app = RuntimeEnvironment.getApplication() as Application
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        connect()
        compose.runOnIdle { model.showSettings = true }
        compose.onNodeWithTag("settings-notifications").performClick()
        compose.onNodeWithTag("thread-alerts").performClick()
        compose.onNodeWithTag("notify-badge").performScrollTo().performClick()
        val badge = shadowOf(app).nextStartedActivity
        assertEquals(Settings.ACTION_CHANNEL_NOTIFICATION_SETTINGS, badge.action)
        assertEquals(app.packageName, badge.getStringExtra(Settings.EXTRA_APP_PACKAGE))
        assertEquals(THREAD_ALERT_CHANNEL, badge.getStringExtra(Settings.EXTRA_CHANNEL_ID))
        compose.onNodeWithTag("notify-permission").performScrollTo().performClick()
        assertEquals(
            Settings.ACTION_APP_NOTIFICATION_SETTINGS,
            shadowOf(app).nextStartedActivity.action,
        )
    }

    @Test
    fun overviewDistinguishesNoCategoriesFromThreadOverrides() {
        val app = RuntimeEnvironment.getApplication() as Application
        shadowOf(app).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        connect()
        val key = open(host.runningThread)
        compose.runOnIdle {
            model.back()
            model.alerts.choose(true)
            model.alerts.categories(false, false)
            model.showSettings = true
        }
        val summary = compose.onNodeWithTag("settings-notifications")
        summary.assertTextContains(app.getString(R.string.settings_notifications_off))
        backOnTheSheet()
        compose.runOnIdle {
            model.alerts.choose(key, ThreadAlertChoice.Always)
            model.showSettings = true
        }
        summary.assertTextContains(app.getString(R.string.settings_notifications_overrides))
    }

    @Test
    fun defaultsCanBeChangedIndependentlyAndSurviveTurningOffTheMaster() {
        shadowOf(RuntimeEnvironment.getApplication() as Application)
            .grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
        connect()
        compose.runOnIdle { model.showSettings = true }
        compose.onNodeWithTag("settings-notifications").performScrollTo().performClick()
        val master = compose.onNodeWithTag("thread-alerts")
        val needs = compose.onNodeWithTag("notify-needs-you")
        val replies = compose.onNodeWithTag("notify-replies")
        master.performScrollTo().assertIsOff().performClick()
        replies.performScrollTo().assertIsDisplayed().assertIsOn().performClick()
        needs.assertIsOn().performClick()
        replies.assertIsOff().performClick()
        needs.assertIsOff()
        master.performScrollTo().assertIsOn().performClick()
        needs.assertDoesNotExist()
        master.assertIsOff().performClick()
        needs.performScrollTo().assertIsOff()
        replies.performScrollTo().assertIsOn()
    }
}
