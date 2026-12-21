package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.Appearance
import ai.river.pilot.PaletteChoice
import android.app.Application
import android.content.Context
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsEnabled
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsOff
import androidx.compose.ui.test.assertIsOn
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToIndex
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class PreferencesParityTest {
    @get:Rule val compose = createComposeRule()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private val models = mutableListOf<AppModel>()

    private fun createModel() = AppModel(app).also(models::add)

    @After
    fun close() {
        runBlocking { models.forEach { it.close() } }
    }

    private var surface = Color.Unspecified
    private var list = Color.Unspecified
    private var chat = Color.Unspecified
    private var accent = Color.Unspecified
    private var fontScale = 0f
    private val systemScale = mutableFloatStateOf(1f)

    private fun settings(model: AppModel) {
        compose.setContent {
            CompositionLocalProvider(
                LocalDensity provides Density(LocalDensity.current.density, systemScale.floatValue)
            ) {
                RiverPilotTheme(
                    dark = model.appearance == Appearance.Dark,
                    palette = model.palette,
                    pureBlack = model.pureBlack,
                    readingPercent = model.readingPercent,
                ) {
                    val scheme = MaterialTheme.colorScheme
                    val page = RiverPilotPalette.page
                    val canvas = ConversationColors.page
                    val density = LocalDensity.current
                    SideEffect {
                        surface = scheme.surface
                        list = page
                        chat = canvas
                        accent = scheme.primary
                        fontScale = density.fontScale
                    }
                    SettingsScreen(model) {}
                }
            }
        }
    }

    @Test
    fun palettesAndBlackGroundsFollowModeIndependentlyAndSurviveRecreation() {
        app.getSharedPreferences("river-pilot", Context.MODE_PRIVATE)
            .edit()
            .putString("appearance", "Light")
            .apply()
        val model = createModel()
        settings(model)
        compose.onNodeWithTag("settings-appearance").performScrollTo().performClick()
        compose.onNodeWithTag("palette-Default").assertIsSelected()
        val initial = list
        compose
            .onNodeWithTag("palette-picker")
            .performScrollTo()
            .performScrollToIndex(PaletteChoice.Sakura.ordinal)
        compose.onNodeWithTag("palette-Sakura").performClick().assertIsSelected()
        assertNotEquals(initial, list)
        assertEquals(Color(0xFFFBE0EA), list)
        assertEquals(Color(0xFFFFF3F7), chat)
        assertEquals(Color(0xFFB63174), accent)
        compose.onNodeWithTag("pure-black").assertIsOff().performClick().assertIsOn()
        assertEquals(Appearance.Light, model.appearance)
        assertEquals(Color(0xFFFFF3F7), surface)
        compose.onNodeWithText("Light").performScrollTo().performClick()
        compose.onNodeWithText("Dark").performClick()
        compose.waitForIdle()
        assertEquals(listOf(Color.Black, Color.Black, Color.Black), listOf(surface, list, chat))
        assertEquals(Color(0xFFFF5FA9), accent)
        val restored = createModel()
        assertEquals(Appearance.Dark, restored.appearance)
        assertEquals(PaletteChoice.Sakura, restored.palette)
        assertTrue(restored.pureBlack)
        compose.onNodeWithTag("pure-black").performClick().assertIsOff()
        assertEquals(Color(0xFF100E10), chat)
        assertEquals(Appearance.Dark, model.appearance)
    }

    @Test
    fun eachSwatchAppliesItsLightAndDarkColors() {
        val model = createModel()
        settings(model)
        compose.onNodeWithTag("settings-appearance").performScrollTo().performClick()
        val picker = compose.onNodeWithTag("palette-picker").performScrollTo()
        for (choice in PaletteChoice.entries.drop(1)) {
            picker.performScrollToIndex(choice.ordinal)
            compose
                .onNodeWithTag("palette-${choice.name}")
                .assertIsNotSelected()
                .performClick()
                .assertIsSelected()
            for (dark in listOf(true, false)) {
                compose.runOnIdle {
                    model.chooseAppearance(if (dark) Appearance.Dark else Appearance.Light)
                }
                compose.waitForIdle()
                val preview = choice.colors(dark, false)
                assertEquals(preview.page, list)
                assertEquals(preview.canvas, chat)
                assertEquals(preview.accent, accent)
            }
        }
    }

    @Test
    fun readingSliderScalesSampleAndAppRelativeToTheSystemSetting() {
        systemScale.floatValue = 1.5f
        val model = createModel()
        settings(model)
        compose.onNodeWithTag("settings-appearance").performScrollTo().performClick()
        fun sampleScale(): Float {
            val layouts = mutableListOf<TextLayoutResult>()
            compose.onNodeWithTag("reading-sample").performScrollTo().performSemanticsAction(
                SemanticsActions.GetTextLayoutResult
            ) {
                it(layouts)
            }
            return layouts.single().layoutInput.density.fontScale
        }
        assertEquals(1.5f, sampleScale(), 0.001f)
        compose.onNodeWithTag("reading-size").performSemanticsAction(SemanticsActions.SetProgress) {
            assertTrue(it(120f))
        }
        assertEquals(1.8f, sampleScale(), 0.001f)
        assertEquals(1.8f, fontScale, 0.001f)
        assertEquals(120, createModel().readingPercent)
        compose.runOnIdle { systemScale.floatValue = 1f }
        assertEquals(1.2f, sampleScale(), 0.001f)
        assertEquals(1.2f, fontScale, 0.001f)
    }

    @Test
    fun publisherPagesOpenOnlyOnTapAndMissingLinksAreOmitted() {
        val opened = mutableListOf<String>()
        val handler =
            object : UriHandler {
                override fun openUri(uri: String) {
                    opened.add(uri)
                }
            }
        compose.setContent {
            CompositionLocalProvider(LocalUriHandler provides handler) {
                RiverPilotTheme {
                    SettingsSection {
                        PublisherPage("Privacy", "", "privacy-policy")
                        PublisherPage("Support", "https://example.org/support", "support")
                    }
                }
            }
        }
        compose.onNodeWithTag("privacy-policy").assertDoesNotExist()
        assertTrue(opened.isEmpty())
        compose.onNodeWithTag("support").performClick()
        assertEquals(listOf("https://example.org/support"), opened)
    }

    @Test
    fun emptyCacheCannotBeCleared() {
        settings(createModel())
        compose.onNodeWithText("Storage & diagnostics").performScrollTo().performClick()
        compose.onNodeWithTag("outbox-count").assertTextContains("0")
        compose.onNodeWithTag("clear-cache").assertIsNotEnabled()
        compose.onNodeWithTag("clear-cache-confirm").assertDoesNotExist()
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class PreferencesParityCacheTest : RiverPilotJourneyBase() {
    // The settings row can hold the cache lock until its main-thread continuation runs.
    private fun savedBytes(): Long {
        val size = CoroutineScope(Dispatchers.IO).async { model.store.savedCacheBytes() }
        settled { size.isCompleted }
        return runBlocking { size.await() }
    }

    @Test
    fun countFollowsOfflineSendsAcrossThreadsAndOnlyConfirmationClearsTheCache() {
        connect(commands = true)
        host.publishOffline()
        settled { model.store.host(host.id)?.online == false }
        val flush = compose.runOnIdle { model.store.flushCache() }
        settled { flush?.isCompleted != false }
        val bytes = savedBytes()
        assertTrue(bytes > 0)
        compose.onNodeWithTag("settings").performClick()
        compose.onNodeWithText("Storage & diagnostics").performScrollTo().performClick()
        val count = compose.onNodeWithTag("outbox-count").assertTextContains("0")
        fun queue(thread: String, request: String) {
            val write = compose.runOnIdle { model.store.send(host.id, thread, "Offline", request) }
            settled { write.isCompleted }
        }
        queue(host.runningThread, "one")
        queue(host.runningThread, "two")
        count.assertTextContains("2")
        val clear = compose.onNodeWithTag("clear-cache").assertIsEnabled()
        clear.performClick()
        compose.onNodeWithTag("clear-cache-confirm").assertExists()
        compose.onNodeWithText("Cancel").performClick()
        assertEquals(bytes, savedBytes())
        clear.performClick()
        queue(host.waitingThread, "three")
        compose.onNodeWithText("Waiting to send: 3", substring = true).assertExists()
        val queued = model.store.pending.value
        assertEquals(2, queued.size)
        assertTrue(queued.values.flatten().all { it.commandId != null })
        compose.onNodeWithTag("clear-cache-confirm").performClick()
        settled { model.cacheClearJob?.isCompleted == true }
        assertEquals(0L, savedBytes())
        assertEquals(queued, model.store.pending.value)
        count.assertTextContains("3")
        clear.assertIsNotEnabled()
        assertTrue(host.sends.isEmpty())
    }
}
