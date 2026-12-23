package ai.river.pilot.ui

import ai.river.pilot.kit.Item
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.NewThreadOptions
import ai.river.pilot.kit.QueuedThread
import android.app.Application
import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.platform.UriHandler
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performFirstLinkClick
import androidx.compose.ui.test.performSemanticsAction
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CompletableDeferred
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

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
            RiverPilotTheme {
                TranscriptError(error) { throw AssertionError("Unexpected host read") }
            }
        }
        compose.onNodeWithText("This turn stopped with an error.").assertIsDisplayed()
        compose.onNodeWithText(error.text).assertIsDisplayed()
        compose.onNodeWithText("Show all").assertDoesNotExist()
        compose.onNodeWithTag("error-e").performSemanticsAction(SemanticsActions.OnLongClick)
        compose.onNodeWithText("Copy the error").performClick()
        compose.runOnIdle { assertEquals(error.text, copied()) }
    }

    /** Whoever has only the phone reads what to run on the computer, without a tap. */
    @Test
    @Config(qualifiers = "w360dp-h640dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun aHostsWayOutIsReadWithoutATap() {
        val daemon = "~/.local/share/river-pilot/daemon/current/river-pilot-daemon"
        val said =
            listOf(
                "No model provider is configured; add one in Settings, or sign in with `$daemon sign-in code hosted`",
                "Sign in to Hosted in Settings, or with `$daemon sign-in code hosted`, to use this provider",
                "refreshing a rejected sign-in: Your Hosted session has ended. Sign in to Hosted again in Settings, or with `$daemon sign-in code hosted`.",
                "Review data sharing before you try again, in Settings or with `$daemon sign-in sharing hosted`.",
            )
        var shown by mutableStateOf(said.first())
        compose.setContent {
            RiverPilotTheme {
                Column(Modifier.padding(horizontal = 20.dp)) {
                    TranscriptError(error.copy(text = shown)) { error("Unexpected read") }
                }
            }
        }
        for (text in said) {
            compose.runOnIdle { shown = text }
            compose.onNodeWithText(text).assertIsDisplayed()
            assertFalse(text, layout("host-error").hasVisualOverflow)
            compose.onNodeWithText("Show all").assertDoesNotExist()
        }
    }

    @Test
    fun thePageToAppealOnOpensWithATap() {
        val page = "https://svc.example/appeal"
        val said = "Your Example account is blocked. If you think this is a mistake, submit an appeal: $page"
        val opened = mutableListOf<String>()
        var clipped by mutableStateOf<String?>(null)
        compose.setContent {
            RiverPilotTheme {
                val handler = object : UriHandler { override fun openUri(uri: String) { opened += uri } }
                CompositionLocalProvider(LocalUriHandler provides handler) {
                    HostError(clipped ?: said, readAll = if (clipped != null) ({}) else null)
                }
            }
        }
        compose.onNodeWithText(said).assertIsDisplayed()
        compose.onNode(hasTestTag("host-error")).performFirstLinkClick()
        assertEquals(listOf(page), opened)
        // Cut short, the address may be another page's.
        for (cut in listOf(said, "$said.")) {
            compose.runOnIdle { clipped = cut }
            assertTrue(layout("host-error").layoutInput.text.getLinkAnnotations(0, cut.length).isEmpty())
        }
    }

    @Test
    fun aLongErrorOpensInFull() {
        val lines = (1..40).joinToString("\n") { "line $it" }
        compose.setContent {
            RiverPilotTheme {
                // As in the conversation, which scrolls: only the line limit cuts it.
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    TranscriptError(error.copy(text = lines)) { error("Unexpected read") }
                }
            }
        }
        assertTrue(layout("host-error").hasVisualOverflow)
        compose.onNodeWithText("Show all").performClick()
        assertFalse(layout("host-error").hasVisualOverflow)
        assertEquals(40, layout("host-error").lineCount)
        compose.onNodeWithText("Show all").assertDoesNotExist()
    }

    @Test
    fun aClippedErrorIsReadFromTheHostToOpenInFull() {
        val full = error.text + "\nRun the sign-in again on the computer."
        var reads = 0
        compose.setContent {
            RiverPilotTheme {
                TranscriptError(error.copy(textBytes = full.length.toLong())) {
                    if (++reads == 1) error("Host offline")
                    full
                }
            }
        }
        compose.onNodeWithText(error.text + "…").assertIsDisplayed()
        compose.onNodeWithText("Show all").performClick()
        compose.onNodeWithText("Couldn’t load the full error. Try again.").assertIsDisplayed()
        compose.onNodeWithText("Show all").performClick()
        compose.onNodeWithText(full).assertIsDisplayed()
        compose.onNodeWithText("Show all").assertDoesNotExist()
        compose.onNodeWithText("Couldn’t load the full error. Try again.").assertDoesNotExist()
        assertEquals(2, reads)
    }

    @Test
    fun aQueuedStartSaysWhyTheComputerRefusedIt() {
        val start = NewThreadOptions("desktop").request("one", "Later", emptyList())
        var row by mutableStateOf(QueuedThread(start, failed = true, refusal = "No such folder."))
        compose.setContent { RiverPilotTheme { QueuedStart(row, "Desktop", false, {}, {}) } }
        compose.onNodeWithText("No such folder.").assertIsDisplayed()
        // Waiting again after a retry, it says nothing of the refusal before.
        compose.runOnIdle { row = row.copy(failed = false) }
        compose.onNodeWithText("No such folder.").assertDoesNotExist()
    }

    private fun layout(tag: String): TextLayoutResult {
        val found = mutableListOf<TextLayoutResult>()
        compose.onNodeWithTag(tag).performSemanticsAction(SemanticsActions.GetTextLayoutResult) {
            it(found)
        }
        return found.single()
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
