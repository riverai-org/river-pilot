package ai.river.pilot.ui

import android.app.Application
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsFocused
import androidx.compose.ui.test.click
import androidx.compose.ui.test.isPopup
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.requestFocus
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.performClick
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

class PilotMenuTest {
    private val window = IntSize(400, 800)
    private val position = MenuPosition(gap = 6, margin = 12, insets = IntRect(0, 24, 0, 32))

    @Test
    fun buttonMenusCoverThePaintedTriggerAndKeepTheShadowInTheSafeWindow() {
        val menu = IntSize(280, 158)
        for (direction in LayoutDirection.entries) {
            for (x in listOf(14, 338)) for (y in listOf(34, 710)) {
                val anchor = IntRect(x, y, x + 48, y + 48)
                var local = IntRect.Zero
                val provider = position.copy(
                    button = MenuButton.Attach, container = window, onButton = { local = it },
                )
                val offset = provider.calculatePosition(anchor, IntSize(400, 744), direction, menu)
                assertEquals(IntRect(x + 5, y + 5, x + 43, y + 43), local.translate(offset + IntOffset(12, 12)))
                assertTrue(local.left >= 0 && local.top >= 0)
                assertTrue(local.right <= menu.width - 24 && local.bottom <= menu.height - 24)
                assertTrue(offset.y >= 24 && offset.y + menu.height <= 768)
            }
        }
    }

    @Test
    fun keyboardResizeOnNarrowWindowUsesOnlyOneSetOfInsets() {
        val menu = IntSize(320, 304)
        val provider = position.copy(button = MenuButton.Attach, container = IntSize(320, 800))
        // The provider's visible frame already omits the keyboard and status bar.
        for (ime in listOf(32, 318)) {
            val bottom = 800 - ime
            val point = provider.copy(insets = IntRect(0, 24, 0, ime)).calculatePosition(
                IntRect(16, bottom - 64, 64, bottom - 16), IntSize(320, bottom - 24), LayoutDirection.Ltr, menu,
            )
            assertEquals(IntOffset(0, bottom - 21 + 12 - menu.height), point)
        }
    }

    @Test
    fun topRightAndBottomRightMenusAlignTheirCardWithTheTrigger() {
        val menu = IntSize(300, 340)
        val top = IntRect(340, 28, 384, 72)
        val bottom = IntRect(340, 700, 384, 744)
        assertEquals(
            IntOffset(96, 66),
            position.calculatePosition(top, window, LayoutDirection.Ltr, menu),
        )
        assertEquals(
            IntOffset(96, 366),
            position.calculatePosition(bottom, window, LayoutDirection.Ltr, menu),
        )
    }

    @Test
    fun expansionOriginTracksTheButtonWhenFlippedMirroredOrClamped() {
        var origin = TransformOrigin.Center
        val provider = position.copy(onOrigin = { origin = it })
        val menu = IntSize(300, 340)
        provider.calculatePosition(IntRect(340, 28, 384, 72), window, LayoutDirection.Ltr, menu)
        assertEquals(TransformOrigin(254f / 276, 0f), origin)
        provider.calculatePosition(IntRect(16, 700, 60, 744), window, LayoutDirection.Rtl, menu)
        assertEquals(TransformOrigin(22f / 276, 1f), origin)
        provider.calculatePosition(
            IntRect(156, 300, 200, 344),
            window,
            LayoutDirection.Ltr,
            IntSize(400, 744),
        )
        assertEquals(TransformOrigin(166f / 376, 286f / 720), origin)
    }

    @Test
    fun menuMirrorsItsPreferredEdgeAndClampsLongListsInsideSystemBars() {
        val trigger = IntRect(156, 300, 200, 344)
        val small = IntSize(120, 96)
        assertEquals(144, position.calculatePosition(trigger, window, LayoutDirection.Ltr, small).x)
        assertEquals(92, position.calculatePosition(trigger, window, LayoutDirection.Rtl, small).x)
        val tall = IntSize(400, 744)
        assertEquals(
            IntOffset(0, 24),
            position.calculatePosition(trigger, window, LayoutDirection.Rtl, tall),
        )
    }
}

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w400dp-h800dp")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class PilotMenuAnimationTest {
    @get:Rule val compose = createComposeRule()

    @Test
    fun buttonMenuReversesInPlaceAndRestoresTheTriggerAfterOneAction() {
        val open = mutableStateOf(false)
        val second = mutableStateOf(false)
        var actions = 0
        compose.setContent {
            RiverPilotTheme {
                Box(Modifier.fillMaxSize().padding(16.dp), contentAlignment = Alignment.BottomStart) {
                    PilotMenu(open.value, { open.value = false }, page = second.value, source = MenuButton.Attach, button = {
                        Box(Modifier.size(48.dp).focusProperties { canFocus = true }.clickable { open.value = true }.testTag("trigger"))
                    }) {
                        PilotMenuItem(null, "Action", Modifier.testTag("action")) {
                            actions++
                            open.value = false
                        }
                    }
                }
            }
        }
        val trigger = compose.onNodeWithTag("trigger")
        val action = compose.onNodeWithTag("action")
        trigger.requestFocus()
        val initial = trigger.assertIsFocused().fetchSemanticsNode()
        val original = initial.boundsInRoot
        val centerOnScreen = initial.positionOnScreen + (original.center - original.topLeft)
        compose.mainClock.autoAdvance = false
        trigger.performClick()
        compose.mainClock.advanceTimeBy(96)
        trigger.assertDoesNotExist()
        // The source is now inside the last row. A second tap there is not an action.
        val popup = compose.onNode(isPopup())
        val originalCenter = centerOnScreen - popup.fetchSemanticsNode().positionOnScreen
        popup.performTouchInput { click(originalCenter) }
        assertEquals(0, actions)
        assertTrue(open.value)
        action.assertDoesNotExist()
        compose.runOnUiThread { open.value = false }
        compose.mainClock.advanceTimeBy(64)
        action.assertDoesNotExist()
        compose.runOnUiThread { open.value = true }
        compose.mainClock.advanceTimeBy(300)
        val full = action.assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        assertTrue("Second tap $originalCenter should land inside $full", full.contains(originalCenter))
        compose.runOnUiThread { second.value = true }
        compose.mainClock.advanceTimeByFrame()
        assertEquals(full, action.fetchSemanticsNode().boundsInRoot)
        action.performClick()
        assertEquals(1, actions)
        compose.mainClock.advanceTimeBy(64)
        action.assertDoesNotExist()
        compose.mainClock.advanceTimeBy(200)
        compose.mainClock.autoAdvance = true
        assertEquals(original, trigger.assertIsFocused().fetchSemanticsNode().boundsInRoot)
        assertEquals(1, actions)
    }

    @Test
    fun opensFromTopRightWithoutReplayingOnPageChange() {
        val open = mutableStateOf(false)
        val second = mutableStateOf(false)
        compose.setContent {
            RiverPilotTheme {
                Box(Modifier.fillMaxSize().padding(16.dp), contentAlignment = Alignment.TopEnd) {
                    Box(Modifier.size(44.dp)) {
                        PilotMenu(open.value, { open.value = false }, page = second.value) {
                            PilotMenuItem(null, "Action", Modifier.testTag("action")) {
                                open.value = false
                            }
                        }
                    }
                }
            }
        }
        compose.mainClock.autoAdvance = false
        compose.runOnUiThread { open.value = true }
        compose.mainClock.advanceTimeByFrame()
        compose.waitForIdle()
        compose.mainClock.advanceTimeBy(80)
        val action = compose.onNodeWithTag("action", useUnmergedTree = true)
        val growing = action.fetchSemanticsNode().boundsInRoot
        compose.mainClock.advanceTimeBy(300)
        val full = action.assertIsDisplayed().fetchSemanticsNode().boundsInRoot
        assertTrue(growing.width > 0 && growing.width < full.width)
        assertTrue(growing.height > 0 && growing.height < full.height)
        assertTrue(growing.left - full.left > full.right - growing.right)
        assertTrue(full.bottom - growing.bottom > growing.top - full.top)
        compose.runOnUiThread { second.value = true }
        compose.mainClock.advanceTimeByFrame()
        assertEquals(full, action.fetchSemanticsNode().boundsInRoot)
        action.performClick()
        compose.mainClock.advanceTimeBy(112)
        val shrinking = action.fetchSemanticsNode().boundsInRoot
        assertTrue(shrinking.width > 0 && shrinking.width < full.width)
        assertTrue(shrinking.height > 0 && shrinking.height < full.height)
        assertTrue(shrinking.left - full.left > full.right - shrinking.right)
        assertTrue(full.bottom - shrinking.bottom > shrinking.top - full.top)
        compose.mainClock.advanceTimeBy(200)
        compose.mainClock.autoAdvance = true
        action.assertDoesNotExist()
    }
}
