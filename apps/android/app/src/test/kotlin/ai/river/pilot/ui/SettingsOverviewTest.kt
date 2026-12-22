package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.AppTab
import ai.river.pilot.R
import ai.river.pilot.kit.ConnectionState
import ai.river.pilot.kit.IrohPath
import ai.river.pilot.kit.ThreadGrouping
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageEvent.Screen
import android.app.Application
import android.os.Parcel
import android.text.format.Formatter
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.LocalSaveableStateRegistry
import androidx.compose.runtime.saveable.SaveableStateRegistry
import androidx.compose.runtime.setValue
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertHasClickAction
import androidx.compose.ui.test.assertHasNoClickAction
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
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class SettingsOverviewTest : RiverPilotJourneyBase() {
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    @Test
    fun oldComputersTaskRestoresOverview() =
        restoreOldPage("Computers", SettingsPage.Overview, "settings-computers")

    @Test
    fun oldThreadsTaskRestoresAppearance() =
        restoreOldPage("Threads", SettingsPage.Appearance, "pure-black")

    private fun restoreOldPage(name: String, destination: SettingsPage, control: String) {
        val settings = AppModel(app)
        try {
            // A different entry makes a silently dropped Compose state fail both cases.
            settings.settingsEntry = SettingsPage.Drafts
            var registry by
                mutableStateOf<SaveableStateRegistry?>(SaveableStateRegistry(null) { true })
            compose.setContent {
                registry?.let {
                    CompositionLocalProvider(LocalSaveableStateRegistry provides it) {
                        RiverPilotTheme { SettingsScreen(settings, onDone = {}) }
                    }
                }
            }
            fun savedPage() =
                checkNotNull(registry).performSave().entries.single { entry ->
                    (entry.value.firstOrNull() as? MutableState<*>)?.value is SettingsPage
                }
            val key = compose.runOnIdle { savedPage().key }
            compose.runOnIdle { registry = null }
            compose.waitForIdle()
            // Pre-update rememberSaveable persisted a parcelable MutableState containing the enum,
            // not its name. Android must be able to decode it before any saver gets control.
            val parcel = Parcel.obtain()
            val restored =
                try {
                    parcel.writeValue(mutableStateOf(SettingsPage.valueOf(name)))
                    parcel.setDataPosition(0)
                    parcel.readValue(SettingsPage::class.java.classLoader) as MutableState<*>
                } finally {
                    parcel.recycle()
                }
            compose.runOnIdle {
                registry = SaveableStateRegistry(mapOf(key to listOf(restored))) { true }
            }
            compose.onNodeWithTag(control).performScrollTo().assertIsDisplayed()
            compose.runOnIdle {
                assertEquals(destination, (savedPage().value.first() as MutableState<*>).value)
            }
        } finally {
            runBlocking { settings.close() }
        }
    }

    @Test
    fun usageFollowsVisibleDestinationsRatherThanRecompositionOrHiddenTabs() {
        connect(captureUsage = true)
        compose.runOnIdle { model.select(AppTab.Docs) }
        compose.runOnIdle { model.select(AppTab.Docs) }
        compose.runOnIdle { model.showSettings = true }
        compose.onNodeWithTag("settings-appearance").performClick()
        backOnTheSheet()
        backOnTheSheet()
        compose.waitForIdle()
        val screens = usageEvents.filterIsInstance<UsageEvent.ViewOpened>()
        assertEquals(
            listOf(
                Screen.Threads,
                Screen.Docs,
                Screen.Settings,
                Screen.Appearance,
                Screen.Settings,
                Screen.Docs,
            ),
            screens.map { it.screen },
        )
    }

    @Test
    @Config(qualifiers = "w900dp-h891dp")
    fun splitNavigationDoesNotRecountTheStationaryList() {
        connect(captureUsage = true)
        open(host.runningThread)
        compose.runOnIdle { model.back() }
        compose.waitForIdle()
        assertEquals(
            listOf(
                UsageEvent.AppOpened,
                UsageEvent.ViewOpened(Screen.Threads),
                UsageEvent.ViewOpened(Screen.Thread),
            ),
            usageEvents,
        )
    }

    @Test
    fun compactOverviewOpensEachComputersRouteAbovePreferences() {
        connect()
        host.publishMacs(includeSecond = true)
        settled { model.store.hosts.value.count { it.hasCurrentSnapshot } == 2 }
        compose.onNodeWithTag("settings").performClick()
        val computers = compose.onNodeWithTag("settings-computers").assertIsDisplayed()
        val alerts = compose.onNodeWithTag("settings-notifications").assertIsDisplayed()
        val appearance = compose.onNodeWithTag("settings-appearance").assertIsDisplayed()
        val storage = compose.onNodeWithTag("settings-storage").assertIsDisplayed()
        listOf(computers, appearance, alerts, storage).zipWithNext { first, second ->
            assertTrue(
                first.getUnclippedBoundsInRoot().bottom <= second.getUnclippedBoundsInRoot().top
            )
        }
        compose.onNodeWithTag("settings-threads").assertDoesNotExist()
        compose.onNodeWithTag("settings-drafts").assertDoesNotExist()
        compose.onNodeWithTag("pure-black").assertDoesNotExist()
        compose.onNodeWithTag("thread-alerts").assertDoesNotExist()
        computers.assertHasNoClickAction()
        val primary = compose.onNodeWithText("Ada's MacBook Pro")
        val linked = compose.onNodeWithText("Mac mini")
        compose.onNodeWithText("Last synced", substring = true).assertDoesNotExist()
        primary.assertTextContains("Online").performClick()
        compose
            .onNodeWithText(app.getString(R.string.settings_paired_directly), substring = true)
            .assertIsDisplayed()
        compose.onNodeWithText("Last synced", substring = true).assertIsDisplayed()
        backOnTheSheet()
        linked.assertTextContains("Online").performClick()
        compose
            .onNodeWithText(app.getString(R.string.settings_via_computer), substring = true)
            .assertIsDisplayed()
        compose.onNodeWithText("Forget computer…").assertDoesNotExist()
        backOnTheSheet()
        val reconnect = compose.onNodeWithTag("settings-reconnect").assertIsDisplayed()
        reconnect.assertTextContains(app.getString(R.string.settings_reconnect_all))
        compose.onNodeWithTag("computer-actions-${host.secondHost}").assertDoesNotExist()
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
        val connected = app.resources.getQuantityString(R.plurals.settings_connected_count, 2, 2, 2)
        for (selection in listOf("", host.id, ThreadGrouping.ALL_HOSTS)) {
            compose.runOnIdle {
                model.chooseOrderingHost(selection)
                model.showSettings = true
            }
            for (id in listOf(host.id, host.secondHost)) {
                compose
                    .onNodeWithTag("settings-computer-$id")
                    .assertIsDisplayed()
                    .assertHasClickAction()
                    .assert(SemanticsMatcher.keyNotDefined(SemanticsProperties.Selected))
                    .assertTextContains("Online")
            }
            compose.onNodeWithTag("settings-computer-all").assertDoesNotExist()
            compose.onNodeWithText("Usage").assertDoesNotExist()
            compose.onNodeWithText("Last synced", substring = true).assertDoesNotExist()
        }
        compose.onNodeWithTag("settings-storage").performScrollTo().performClick()
        compose.onNodeWithTag("connection-details").assertTextContains(connected)
        backOnTheSheet()
        compose.onNodeWithTag("forget-computer-${host.id}").assertDoesNotExist()
        compose.onNodeWithTag("settings-computer-${host.id}").performScrollTo().performClick()
        compose.onNodeWithTag("forget-computer-${host.id}").performClick()
        compose.onNodeWithText("Keep").performClick()
        compose.onNodeWithTag("forget-computer-confirm").assertDoesNotExist()
        backOnTheSheet()
        compose.onNodeWithTag("settings-computers").assertIsDisplayed()
        assertEquals(ThreadGrouping.ALL_HOSTS, model.orderingHost)
        backOnTheSheet()
        compose.onNodeWithTag("sidebar-host").assertIsDisplayed()
        assertTrue(model.isUnifiedSidebar)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun settingsPushSlidesTheNewPageInAndBackRevealsItsParentInPlace() {
        connect()
        compose.onNodeWithTag("settings").performClick()
        val storage = compose.onNodeWithTag("settings-storage").performScrollTo()
        val back = compose.onNodeWithTag("settings-back")
        fun left() = back.fetchSemanticsNode().boundsInRoot.left
        val resting = left()
        compose.mainClock.autoAdvance = false
        try {
            for (row in listOf(storage, compose.onNodeWithTag("connection-details"))) {
                row.performClick()
                compose.mainClock.advanceTimeBy(96)
                row.assertDoesNotExist()
                assertTrue(
                    "The incoming Settings page should still be sliding in",
                    left() > resting,
                )
                compose.mainClock.advanceTimeBy(300)
                assertEquals(resting, left(), 0.01f)
            }
            for (row in listOf(compose.onNodeWithTag("connection-details"), storage)) {
                back.performClick()
                compose.mainClock.advanceTimeBy(96)
                row.assertIsDisplayed()
                assertEquals(resting, left(), 0.01f)
                compose.mainClock.advanceTimeBy(300)
            }
        } finally {
            compose.mainClock.autoAdvance = true
        }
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
