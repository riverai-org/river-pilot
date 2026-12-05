package ai.river.pilot.ui

import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performSemanticsAction
import kotlinx.coroutines.CompletableDeferred
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class TranscriptErrorTest {
    @get:Rule val compose = createComposeRule()
    private val error =
        Item(
            id = "e",
            threadId = "t",
            kind = ItemKind.Error,
            state = ItemState.Complete,
            text = "The preview workspace was unavailable.",
        )
    private val clipboard
        get() = RuntimeEnvironment.getApplication().getSystemService(ClipboardManager::class.java)

    private fun copied() = clipboard.primaryClip?.getItemAt(0)?.text?.toString()

    @Test
    fun longPressCopiesACompleteErrorWithoutReadingTheHost() {
        compose.setContent {
            RiverPilotTheme { TranscriptError(error) { throw AssertionError("Unexpected host read") } }
        }
        compose.onNodeWithText("This turn stopped with an error.").assertIsDisplayed()
        compose.onNodeWithText(error.text, useUnmergedTree = true).assertDoesNotExist()
        compose.onNodeWithTag("error-e").performSemanticsAction(SemanticsActions.OnLongClick)
        compose.onNodeWithText("Copy the error").performClick()
        compose.runOnIdle { assertEquals(error.text, copied()) }
    }

    @Test
    fun talkBackCopyRetriesAndNeverCopiesTheClippedPrefix() {
        val full = error.text + "\nThe next step could not be started."
        val pending = CompletableDeferred<String>()
        var reads = 0
        compose.setContent {
            RiverPilotTheme {
                TranscriptError(error.copy(textBytes = full.length.toLong())) {
                    if (++reads == 1) error("Host offline")
                    pending.await()
                }
            }
        }
        compose.runOnIdle { clipboard.setPrimaryClip(ClipData.newPlainText("Before", "Before")) }
        val status = compose.onNodeWithTag("error-e")
        fun copyFromTalkBack() {
            val copy =
                status.fetchSemanticsNode().config[SemanticsActions.CustomActions].single {
                    it.label == "Copy the error"
                }
            compose.runOnIdle { assertTrue(copy.action()) }
        }
        copyFromTalkBack()
        compose.onNodeWithText("Couldn’t copy the full error. Try again.").assertIsDisplayed()
        copyFromTalkBack()
        compose.onNodeWithText("Copying the full error…").assertIsDisplayed()
        compose.runOnIdle { assertEquals("Before", copied()) }
        pending.complete(full)
        compose.waitUntil { copied() == full }
        compose.onNodeWithText(full, useUnmergedTree = true).assertDoesNotExist()
        assertEquals(2, reads)
    }
}
