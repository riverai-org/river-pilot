package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadStore
import android.app.Application
import android.text.format.Formatter
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class SettingsOverviewTest : RiverPilotJourneyBase() {
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    @Test
    fun groupedOverviewOpensComputerRoutesAndKeepsRecoveryOffTheMainPage() {
        connect()
        host.publishMacs(includeSecond = true)
        settled { model.store.hosts.value.count { it.hasCurrentSnapshot } == 2 }
        compose.onNodeWithTag("settings").performClick()
        val computers = compose.onNodeWithTag("settings-computers").assertIsDisplayed()
        val alerts = compose.onNodeWithTag("settings-notifications").assertIsDisplayed()
        val appearance = compose.onNodeWithTag("settings-appearance").assertIsDisplayed()
        assertTrue(
            computers.getUnclippedBoundsInRoot().bottom <= alerts.getUnclippedBoundsInRoot().top
        )
        assertTrue(
            alerts.getUnclippedBoundsInRoot().bottom <= appearance.getUnclippedBoundsInRoot().top
        )
        compose.onNodeWithTag("settings-drafts").assertDoesNotExist()
        compose.onNodeWithTag("settings-reconnect").assertDoesNotExist()
        compose.onNodeWithTag("pure-black").assertDoesNotExist()
        compose.onNodeWithTag("thread-alerts").assertDoesNotExist()
        computers.performClick()
        val primary = compose.onNodeWithText("Ada's MacBook Pro")
        val linked = compose.onNodeWithText("Mac mini")
        primary.assertTextContains(
            app.getString(R.string.settings_paired_directly),
            substring = true,
        )
        linked.assertTextContains(app.getString(R.string.settings_via_computer), substring = true)
        val reconnect = compose.onNodeWithTag("settings-reconnect").assertIsDisplayed()
        reconnect.assertTextContains(app.getString(R.string.settings_reconnect_all))
        compose.onNodeWithTag("settings-appearance").assertDoesNotExist()
        host.publishMacs(includeSecond = false)
        settled { model.store.hosts.value.any { it.name == "Mac mini" && !it.online } }
        compose
            .onNodeWithText(app.getString(R.string.settings_via_computer), substring = true)
            .assertDoesNotExist()
        primary.assertTextContains(app.getString(R.string.settings_online), substring = true)
    }

    @Test
    fun aggregateOverviewDoesNotShowOneComputersSyncTimeOrUsageAsTheWholeFleet() {
        connect()
        host.publishMacs(includeSecond = true)
        settled { model.store.hosts.value.count { it.hasCurrentSnapshot } == 2 }
        val summary = compose.onNodeWithTag("settings-computers")
        val sync = compose.onNodeWithText("Last synced", substring = true)
        val connected = app.resources.getQuantityString(R.plurals.settings_connected_count, 2, 2, 2)
        for (selection in listOf("", ThreadGrouping.ALL_HOSTS)) {
            compose.runOnIdle {
                model.chooseOrderingHost(selection)
                model.showSettings = true
            }
            summary.assertTextContains(app.getString(R.string.sidebar_all_computers))
            summary.assertTextContains(connected)
            compose.onNodeWithTag("settings-usage").assertDoesNotExist()
            sync.assertDoesNotExist()
        }
        compose.onNodeWithTag("settings-storage").performScrollTo().performClick()
        compose.onNodeWithTag("connection-details").assertTextContains(connected)
        backOnTheSheet()
        summary.performClick()
        compose.onNodeWithTag("settings-computer-${host.id}").performClick()
        backOnTheSheet()
        summary.assertTextContains("Ada's MacBook Pro")
        sync.performScrollTo().assertIsDisplayed()
        summary.performScrollTo().performClick()
        compose.onNodeWithTag("settings-computer-all").performClick()
        backOnTheSheet()
        summary.assertTextContains(connected)
        sync.assertDoesNotExist()
        assertTrue(model.isUnifiedSidebar)
    }

    @Test
    @Config(qualifiers = "w320dp-h480dp")
    fun backRestoresTheScrolledOverviewAndAboutKeepsItsOwnBackStack() {
        connect()
        compose.onNodeWithTag("settings").performClick()
        val about = compose.onNodeWithTag("settings-about").performScrollTo().assertIsDisplayed()
        val start = about.getUnclippedBoundsInRoot().top
        about.performClick()
        compose.onNodeWithTag("third-party-licenses").performScrollTo().performClick()
        compose.onNodeWithTag("third-party-notices").assertExists()
        backOnTheSheet()
        compose.onNodeWithTag("third-party-licenses").assertIsDisplayed()
        compose.onNodeWithTag("settings-back").performClick()
        assertEquals(start, about.assertIsDisplayed().getUnclippedBoundsInRoot().top)
        backOnTheSheet()
        compose.onNodeWithTag("settings").assertIsDisplayed()
    }

    @Test
    fun activeProxyTakesPrecedenceOverThePairedEndpointsLastKnownPath() {
        val open = ConnectionState.Open
        assertEquals(
            R.string.settings_direct,
            settingsConnectionType(true, open, IrohPath.Kind.Direct),
        )
        assertEquals(
            R.string.settings_relayed,
            settingsConnectionType(true, open, IrohPath.Kind.Relayed),
        )
        assertEquals(
            R.string.settings_via_computer,
            settingsConnectionType(true, ConnectionState.Offline("down"), IrohPath.Kind.Direct),
        )
        assertEquals(
            R.string.settings_paired_directly,
            settingsConnectionType(true, open, IrohPath.Kind.None),
        )
    }

    @Test
    fun diagnosticsShowsSavedBytesAndKeepsPendingSendsSeparate() {
        connect(commands = true)
        host.publishOffline()
        settled { model.store.host(host.id)?.online == false }
        val flush = compose.runOnIdle { model.store.flushCache() }
        settled { flush?.isCompleted != false }
        val bytes = runBlocking { model.store.savedCacheBytes() }
        assertTrue(bytes > 0)
        compose.runOnIdle { model.showSettings = true }
        val send =
            compose.runOnIdle { model.store.send(host.id, host.runningThread, "Draft", "one") }
        settled { send.isCompleted }
        val details =
            compose.onNodeWithText(app.getString(R.string.settings_advanced)).performScrollTo()
        details
            .assertIsDisplayed()
            .assertTextContains(app.getString(R.string.settings_pending_count, 1))
        details.performClick()
        compose.onNodeWithTag("outbox-count").assertTextContains("1")
        val usage =
            app.getString(
                R.string.settings_cache_usage,
                Formatter.formatFileSize(app, bytes),
                Formatter.formatFileSize(app, ThreadStore.CACHE_BUDGET_BYTES),
            )
        settled { compose.onAllNodesWithText(usage).fetchSemanticsNodes().isNotEmpty() }
        compose.onNodeWithText(usage).assertIsDisplayed()
        compose.onNodeWithTag("copy-diagnostics").performScrollTo().assertIsDisplayed()
        compose.onNodeWithTag("connection-details").performScrollTo().performClick()
        compose.onNodeWithTag("connection-details-list").assertIsDisplayed()
        backOnTheSheet()
        compose.onNodeWithTag("outbox-count").assertTextContains("1")
        backOnTheSheet()
        compose.onNodeWithTag("settings-storage").assertIsDisplayed()
        assertTrue(host.sends.isEmpty())
    }
}
