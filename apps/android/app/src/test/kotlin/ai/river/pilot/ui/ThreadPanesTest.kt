package ai.river.pilot.ui

import android.app.Application
import android.graphics.Rect
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Text
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.assertWidthIsEqualTo
import androidx.compose.ui.test.getUnclippedBoundsInRoot
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performKeyInput
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.test.performTextInput
import androidx.compose.ui.test.performTouchInput
import androidx.compose.ui.test.pressKey
import androidx.compose.ui.test.swipe
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.width
import androidx.window.layout.FoldingFeature
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w1000dp-h850dp-mdpi")
class ThreadPanesTest : RiverPilotJourneyBase() {
    private val divider
        get() = compose.onNodeWithTag("split-divider")

    private val detail
        get() = compose.onNodeWithTag("detail-pane")

    private val list
        get() = compose.onNodeWithTag("thread-list")

    @Test
    fun dragAndAccessibleResizeKeepTheOpenDraftAndRespectBothMinimums() {
        connect()
        val key = open(host.waitingThread)
        val composer = compose.onNodeWithTag("composer")
        composer.performTextInput("draft")
        val before = list.getUnclippedBoundsInRoot().width
        divider.performTouchInput { swipe(center, center + Offset(100f, 0f)) }
        assertTrue(list.getUnclippedBoundsInRoot().width > before + 50.dp)
        assertTrue(haptics.isEmpty())
        divider.performSemanticsAction(SemanticsActions.SetProgress) { assertTrue(it(1000f)) }
        detail.assertWidthIsEqualTo(360.dp)
        divider.performSemanticsAction(SemanticsActions.SetProgress) { assertTrue(!it(1000f)) }
        assertEquals(listOf(HapticFeedbackType.SegmentTick), haptics)
        divider.performSemanticsAction(SemanticsActions.SetProgress) { assertTrue(it(0f)) }
        list.assertWidthIsEqualTo(340.dp)
        divider.performSemanticsAction(SemanticsActions.RequestFocus)
        divider.performKeyInput { pressKey(Key.DirectionRight) }
        list.assertWidthIsEqualTo(360.dp)
        compose.runOnIdle { model.showSettings = true }
        divider.assertDoesNotExist()
        compose.runOnIdle { model.showSettings = false }
        list.assertWidthIsEqualTo(360.dp)
        composer.assertTextContains("draft")
        assertEquals(key, model.route)
    }

    @Test
    @Config(qualifiers = "w411dp-h891dp")
    fun narrowRootNavigatesOneScreenAtATime() {
        connect()
        divider.assertDoesNotExist()
        detail.assertDoesNotExist()
        list.assertIsDisplayed()
        open(host.waitingThread)
        list.assertDoesNotExist()
        compose.onNodeWithTag("composer").assertIsDisplayed()
        compose.runOnIdle { model.back() }
        list.assertIsDisplayed()
        detail.assertDoesNotExist()
    }

    private var fold by mutableStateOf<FoldingFeature?>(null)
    private var width by mutableStateOf(960.dp)
    private var direction by mutableStateOf(LayoutDirection.Ltr)
    private var detailOpen by mutableStateOf(true)

    private fun panes() {
        compose.setContent {
            CompositionLocalProvider(LocalLayoutDirection provides direction) {
                Box(Modifier.padding(horizontal = 20.dp, vertical = 40.dp).size(width, 680.dp)) {
                    ThreadPanes(
                        allowSplit = true,
                        detailOpen = detailOpen,
                        preferredWidth = rememberSaveable { mutableFloatStateOf(0f) },
                        features = listOfNotNull(fold),
                        list = { Box(Modifier.fillMaxSize().testTag("thread-list")) },
                        detail = { Text(remember { "opened at ${width.value.toInt()}" }) },
                    )
                }
            }
        }
    }

    @Test
    fun narrowAndFoldTransitionsKeepTheDetailAndRestoreTheAdjustedWidth() {
        panes()
        divider.performSemanticsAction(SemanticsActions.SetProgress) { it(502f) }
        list.assertWidthIsEqualTo(502.dp)
        compose.runOnIdle { width = 840.dp }
        detail.assertWidthIsEqualTo(360.dp)
        compose.runOnIdle { width = 839.dp }
        list.assertDoesNotExist()
        divider.assertDoesNotExist()
        detail.assertWidthIsEqualTo(839.dp)
        compose.onNodeWithText("opened at 960").assertIsDisplayed()
        compose.runOnIdle {
            width = 960.dp
            fold = Fold(Rect(450, 0, 472, 850))
        }
        divider.assertDoesNotExist()
        assertEquals(450.dp, list.getUnclippedBoundsInRoot().right)
        assertEquals(472.dp, detail.getUnclippedBoundsInRoot().left)
        compose.runOnIdle { fold = Fold(Rect(500, 0, 500, 850)) }
        assertEquals(500.dp, list.getUnclippedBoundsInRoot().right)
        assertEquals(500.dp, detail.getUnclippedBoundsInRoot().left)
        compose.runOnIdle { fold = Fold(Rect(500, 0, 500, 850), isSeparating = false) }
        divider.assertIsDisplayed()
        list.assertWidthIsEqualTo(502.dp)
    }

    @Test
    fun unusableSideAndTabletopChooseTheLargerUnobstructedRegion() {
        fold = Fold(Rect(225, 0, 245, 850))
        panes()
        list.assertDoesNotExist()
        divider.assertDoesNotExist()
        assertEquals(245.dp, detail.getUnclippedBoundsInRoot().left)
        compose.runOnIdle { detailOpen = false }
        assertEquals(245.dp, list.getUnclippedBoundsInRoot().left)
        compose.runOnIdle { fold = Fold(Rect(0, 255, 1000, 265)) }
        detail.assertDoesNotExist()
        assertEquals(265.dp, list.getUnclippedBoundsInRoot().top)
    }

    @Test
    fun rtlUsesTheRightSideOfTheHingeAndReversesTheArrowStep() {
        fold = Fold(Rect(450, 0, 472, 850))
        direction = LayoutDirection.Rtl
        panes()
        assertEquals(472.dp, list.getUnclippedBoundsInRoot().left)
        assertEquals(450.dp, detail.getUnclippedBoundsInRoot().right)
        compose.runOnIdle { fold = null }
        val widthBefore = list.getUnclippedBoundsInRoot().width
        divider.performSemanticsAction(SemanticsActions.RequestFocus)
        divider.performKeyInput { pressKey(Key.DirectionLeft) }
        list.assertWidthIsEqualTo(widthBefore + 20.dp)
    }

    private class Fold(override val bounds: Rect, override val isSeparating: Boolean = true) :
        FoldingFeature {
        override val orientation =
            if (bounds.width() < bounds.height()) FoldingFeature.Orientation.VERTICAL
            else FoldingFeature.Orientation.HORIZONTAL
        override val state =
            if (isSeparating) FoldingFeature.State.HALF_OPENED else FoldingFeature.State.FLAT
        override val occlusionType =
            if (bounds.isEmpty) FoldingFeature.OcclusionType.NONE
            else FoldingFeature.OcclusionType.FULL
    }
}
