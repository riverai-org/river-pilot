package ai.river.pilot

import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.UsageEvent
import ai.river.pilot.kit.UsageSink
import ai.river.pilot.kit.base64Url
import ai.river.pilot.ui.fastRelayTiming
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.SystemClock
import android.view.View
import java.time.Duration
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowSystemClock

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = RiverPilotApplication::class, qualifiers = "w411dp-h891dp")
class MainActivityTest {
    private val app
        get() = RuntimeEnvironment.getApplication() as RiverPilotApplication

    private lateinit var model: AppModel
    private val events = mutableListOf<UsageEvent>()
    private var flushes = 0
    private var clients = 0
    private val parsedLinks = mutableListOf<String>()

    private fun fakeLink(host: String, name: String) =
        PairingLink(
            RiverPilotAddress.Iroh(
                "a".repeat(64),
                listOf("https://relay.example/"),
                Lookup.Public,
                listOf("192.0.2.1:7842"),
            ),
            ByteArray(32) { 1 }.base64Url(),
            host,
            name,
        )

    @Before
    fun setUp() {
        parsedLinks.clear()
        model =
            AppModel(
                app,
                network = {},
                createUsage = {
                    clients++
                    object : UsageSink {
                        override fun track(event: UsageEvent) {
                            events.add(event)
                        }

                        override fun backgrounded() {
                            flushes++
                        }
                    }
                },
                parseLink = { raw ->
                    parsedLinks.add(raw)
                    fakeLink("host-1", "Ada's Mac")
                },
                timing = fastRelayTiming,
            )
        app.modelOverride = model
    }

    @After
    fun tearDown() {
        app.modelOverride = null
        runBlocking { model.close() }
    }

    @Test
    fun backgroundRefreshDoesNotActivateUsageAndForegroundTransitionsCountOnce() {
        assertEquals("", BuildConfig.USAGE_TOKEN)
        assertNull(app.refreshModel.usage)
        assertEquals(0, clients)
        model.backgrounded()
        assertEquals(0, flushes)
        model.foregrounded()
        model.foregrounded()
        model.backgrounded()
        model.backgrounded()
        model.foregrounded()
        assertEquals(1, clients)
        assertEquals(1, flushes)
        assertEquals(listOf(UsageEvent.AppOpened, UsageEvent.AppForegrounded), events)
        val appearance = Appearance.entries.first { it != model.appearance }
        val palette = PaletteChoice.entries.first { it != model.palette }
        val black = !model.pureBlack
        repeat(2) {
            model.chooseAppearance(appearance)
            model.choosePalette(palette)
            model.choosePureBlack(black)
        }
        assertEquals(
            UsageEvent.ThemeSetting.entries.map { UsageEvent.ThemeChanged(it) },
            events.drop(2),
        )
    }

    @Test
    fun firstDrawIsReleasedAsSoonAsReadyAndCannotWaitPastTheDeadline() {
        val ready = View(app)
        var loading = true
        val start = SystemClock.uptimeMillis()
        val launcher = Intent(Intent.ACTION_MAIN)
        ready.holdStartupSplash(start, true, launcher) { loading }
        // dispatchOnPreDraw returns true if a listener cancelled this draw.
        assertTrue(ready.viewTreeObserver.dispatchOnPreDraw())
        loading = false
        assertFalse(ready.viewTreeObserver.dispatchOnPreDraw())
        loading = true
        assertFalse(ready.viewTreeObserver.dispatchOnPreDraw())

        val stalled = View(app)
        stalled.holdStartupSplash(start, true, launcher) { true }
        ShadowSystemClock.advanceBy(Duration.ofMillis(399))
        assertTrue(stalled.viewTreeObserver.dispatchOnPreDraw())
        ShadowSystemClock.advanceBy(Duration.ofMillis(1))
        assertFalse(stalled.viewTreeObserver.dispatchOnPreDraw())
    }

    @Test
    fun warmLaunchesAndExternalDestinationsNeverHoldTheFirstFrame() {
        val view = View(app)
        val start = SystemClock.uptimeMillis()
        view.holdStartupSplash(start, false, Intent(Intent.ACTION_MAIN)) { true }
        view.holdStartupSplash(start, true, Intent(Intent.ACTION_VIEW)) { true }
        view.holdStartupSplash(start, true, Intent("ai.river.pilot.OPEN_THREAD.test")) { true }
        view.holdStartupSplash(start, true, Intent(Intent.ACTION_MAIN)) { false }
        assertFalse(view.viewTreeObserver.dispatchOnPreDraw())
    }

    @Test
    fun freshPairIntentOffersLinkWhileNonMatchingIntentIsIgnored() {
        val ignoredIntent =
            Intent(Intent.ACTION_VIEW, Uri.parse("https://example.com/pair?code=123"))
        val ignoredController = Robolectric.buildActivity(MainActivity::class.java, ignoredIntent)
        ignoredController.create().destroy()
        assertNull(model.offeredLink)
        assertEquals(emptyList<String>(), parsedLinks)

        val pairUri = "river-pilot://pair?v=2&code=abc"
        val pairIntent = Intent(Intent.ACTION_VIEW, Uri.parse(pairUri))
        val pairController = Robolectric.buildActivity(MainActivity::class.java, pairIntent)
        pairController.create().destroy()
        assertEquals(listOf(pairUri), parsedLinks)
        assertEquals("Ada's Mac", model.offeredLink?.name)
    }

    @Test
    fun onNewIntentOffersPairLinkAndRecreationRestoresNavigationWithoutReofferingLaunchIntent() {
        val launchUri = "river-pilot://pair?v=2&code=first"
        val launchIntent = Intent(Intent.ACTION_VIEW, Uri.parse(launchUri))
        val controller = Robolectric.buildActivity(MainActivity::class.java, launchIntent)
        controller.create()
        assertEquals(listOf(launchUri), parsedLinks)
        model.offeredLink = null

        val key = ThreadKey("host-1", "thread-42")
        model.select(AppTab.Search)
        model.open(key)
        val saved = Bundle()
        controller.saveInstanceState(saved).destroy()
        model.restoreNavigation(Bundle())
        assertEquals(AppTab.Threads, model.selectedTab)
        assertNull(model.route)

        // Recreate with savedInstanceState: navigation restores, and the launch intent is NOT
        // offered again.
        val recreated = Robolectric.buildActivity(MainActivity::class.java, launchIntent)
        recreated.create(saved)
        assertEquals(listOf(launchUri), parsedLinks)
        assertNull(model.offeredLink)
        assertEquals(AppTab.Search, model.selectedTab)
        assertEquals(key, model.route)

        // Delivering a new pairing intent to the live activity offers the new link.
        val secondUri = "river-pilot://pair?v=2&code=second"
        recreated.newIntent(Intent(Intent.ACTION_VIEW, Uri.parse(secondUri)))
        assertEquals(listOf(launchUri, secondUri), parsedLinks)
        assertEquals("Ada's Mac", model.offeredLink?.name)
        recreated.destroy()
        assertEquals(0, clients) // Created and restored but never visible.
    }
}
