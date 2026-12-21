package ai.river.pilot.ui

import android.app.Application
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.mutableStateOf
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsNotEnabled
import androidx.compose.ui.test.assertIsNotSelected
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.assertTextContains
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollTo
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.jsonObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class SidebarReviewJourneyTest : RiverPilotJourneyBase() {
    @Test
    fun closeLeavesReviewWithoutResolvingOrReopeningTheRequest() {
        connect()
        openInbox()
        val close = compose.onNodeWithTag("needs-close")
        accessibleTarget(close)
        compose.onNodeWithTag("needs-all").assertDoesNotExist()
        compose.onNodeWithTag("inbox-q1").performClick()
        accessibleTarget(compose.onNodeWithTag("needs-all"))
        accessibleTarget(close)
        close.performClick()
        waitFor("thread-list")
        openInbox()
        compose.onNodeWithTag("inbox-q1").assertIsDisplayed()
        compose.onNodeWithTag("needs-focus").assertDoesNotExist()
        assertTrue(host.answers.isEmpty())
        assertTrue(host.approvals.isEmpty())
    }

    @Test
    fun sidebarOpensTheCurrentWarpEditorAndKeepsNativePlacementSelection() {
        connect()
        val warp = checkNotNull(model.store.host(host.id)).warps.single()
        val options = compose.onNodeWithTag("sidebar-options")
        options.performClick()
        compose.onNodeWithText("Active").assertIsSelected()
        compose.onNodeWithText("Backlog").assertIsNotSelected()
        val arrange = compose.onNodeWithTag("sidebar-arrange-${host.id}")
        arrange.performClick()
        val name = compose.onNodeWithTag("warp-name-${warp.id}")
        name.assertTextContains(warp.name)
        compose.onNodeWithText("Done").performClick()
        name.assertDoesNotExist()
        options.performClick()
        compose.onNodeWithText("Retired").performScrollTo().performClick()
        options.performClick()
        compose.onNode(hasText("Retired") and hasClickAction()).assertIsSelected()
        arrange.assertDoesNotExist()
    }

    @Test
    fun offlineSidebarDoesNotOfferAnotherComputersWarpEditor() {
        connect()
        host.publishMacs(includeSecond = true)
        settled { model.store.host(host.secondHost)?.hasCurrentSnapshot == true }
        compose.runOnIdle { model.chooseOrderingHost(host.secondHost) }
        val options = compose.onNodeWithTag("sidebar-options")
        options.performClick()
        val arrange = compose.onNodeWithTag("sidebar-arrange-${host.secondHost}")
        arrange.assertIsDisplayed()
        compose.onNodeWithTag("sidebar-arrange-${host.id}").assertDoesNotExist()
        host.publishMacs(includeSecond = false)
        settled { model.store.host(host.secondHost)?.online == false }
        arrange.assertDoesNotExist()
        compose.onNodeWithTag("sidebar-arrange-${host.id}").assertDoesNotExist()
        compose.onNodeWithTag("needs-inbox").assertIsDisplayed()
    }

    @Test
    fun linkedWarpKeepsItsPlaceWithoutOfferingRenameOnTheWrongComputer() {
        connect()
        val warp = checkNotNull(model.store.host(host.id)).warps.single()
        host.snapshotOverride = { owner, base ->
            if (owner == host.secondHost) JsonObject(base + ("warps" to JsonArray(emptyList())))
            else base
        }
        host.publishMacs(includeSecond = true)
        settled { model.store.host(host.secondHost)?.hasCurrentSnapshot == true }
        assertTrue(checkNotNull(model.store.host(host.secondHost)).warps.isEmpty())
        compose.runOnIdle { model.chooseOrderingHost(host.secondHost) }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("sidebar-arrange-${host.secondHost}").performClick()
        compose
            .onNodeWithTag("warp-name-${warp.id}")
            .assertTextContains(warp.name)
            .assertIsNotEnabled()
        compose.onNodeWithText("Done").performClick()
        assertTrue(host.actions.isEmpty())
    }

    @Test
    fun unsupportedSidebarCannotEditWarps() {
        connect()
        host.snapshotOverride = { _, base ->
            val caps =
                base.getValue("capabilities").jsonObject + ("warpEdits" to JsonPrimitive(false))
            JsonObject(base + ("capabilities" to JsonObject(caps)))
        }
        compose.runOnIdle { model.store.resync(host.id) }
        settled { model.store.host(host.id)?.snapshot?.capabilities?.warpEdits == false }
        compose.onNodeWithTag("sidebar-options").performClick()
        compose.onNodeWithTag("sidebar-arrange-${host.id}").assertDoesNotExist()
        compose.onNodeWithTag("needs-inbox").assertIsDisplayed()
    }

    @Test
    fun savedWarpIndicesUseTheSameColorsAcrossThemesAndWrapAtThePaletteBoundary() {
        val dark = mutableStateOf(false)
        var colors = emptyList<Color>()
        compose.setContent {
            RiverPilotTheme(dark = dark.value) {
                val resolved = listOf(0, 4, 2, -4, 14, Int.MIN_VALUE).map { StatusColors.warp(it) }
                SideEffect { colors = resolved }
            }
        }
        compose.runOnIdle {
            assertEquals(
                listOf(Color(0xFF4675A4), Color(0xFF9F5B5C), Color(0xFF966634)),
                colors.take(3),
            )
            assertEquals(colors[1], colors[3])
            assertEquals(colors[0], colors[4])
            assertEquals(colors[2], colors[5])
            dark.value = true
        }
        compose.runOnIdle {
            assertEquals(
                listOf(Color(0xFF8AB5E3), Color(0xFFE09D9C), Color(0xFFD5A77B)),
                colors.take(3),
            )
        }
    }
}
