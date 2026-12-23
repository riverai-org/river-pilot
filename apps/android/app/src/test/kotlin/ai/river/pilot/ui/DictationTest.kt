package ai.river.pilot.ui

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.UsageEvent
import android.Manifest.permission.RECORD_AUDIO
import android.app.Application
import android.graphics.Bitmap
import android.os.Bundle
import android.speech.RecognitionSupport
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.view.WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
import androidx.activity.ComponentActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.width
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.test.*
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.LifecycleRegistry
import androidx.test.runner.lifecycle.ActivityLifecycleMonitorRegistry
import androidx.test.runner.lifecycle.Stage
import java.io.ByteArrayOutputStream
import java.time.Duration
import java.util.Locale
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadow.api.Shadow
import org.robolectric.shadows.ShadowDialog
import org.robolectric.shadows.ShadowSpeechRecognizer
import org.robolectric.shadows.ShadowSystemClock
import org.robolectric.shadows.ShadowViewRootImpl

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w320dp-h760dp")
class DictationTest : RiverPilotJourneyBase() {
    private val mic
        get() = compose.onNodeWithTag("dictate")

    private val done
        get() = compose.onNodeWithTag("dictation-done")

    private val cancel
        get() = compose.onNodeWithTag("dictation-cancel")

    private val field
        get() = compose.onNodeWithTag("composer")

    private val preview
        get() = compose.onNodeWithTag("dictation-preview")

    private val speech
        get() = shadowOf(ShadowSpeechRecognizer.getLatestSpeechRecognizer())

    private fun prepare(granted: Boolean = true, owner: LifecycleOwner? = null) {
        ShadowSpeechRecognizer.setIsOnDeviceRecognitionAvailable(true)
        val app = shadowOf(RuntimeEnvironment.getApplication() as Application)
        if (granted) app.grantPermissions(RECORD_AUDIO) else app.denyPermissions(RECORD_AUDIO)
        connect(owner = owner, captureUsage = true)
        open(host.runningThread)
        settled { ShadowSpeechRecognizer.getLatestSpeechRecognizer() != null }
        mic.assertDoesNotExist()
    }

    private fun running(granted: Boolean = true, owner: LifecycleOwner? = null) {
        prepare(granted, owner)
        val initial = compose.onNodeWithTag("stop").getUnclippedBoundsInRoot()
        compose.runOnIdle {
            speech.triggerSupportResult(
                RecognitionSupport.Builder()
                    .addInstalledOnDeviceLanguage(Locale.getDefault().toLanguageTag())
                    .build()
            )
        }
        waitFor("dictate")
        assertEquals(initial, compose.onNodeWithTag("stop").getUnclippedBoundsInRoot())
    }

    @Test
    @Config(qualifiers = "+en-rCA")
    fun aRegionalFallbackDictatesWithTheInstalledTag() {
        prepare()
        assertEquals("en-CA", Locale.getDefault().toLanguageTag())
        val service = speech
        compose.runOnIdle {
            service.triggerSupportResult(
                RecognitionSupport.Builder().addInstalledOnDeviceLanguage("en-US").build()
            )
        }
        waitFor("dictate")
        mic.performClick()
        compose.runOnIdle {
            assertEquals(
                "en-US",
                service.lastRecognizerIntent.getStringExtra(RecognizerIntent.EXTRA_LANGUAGE),
            )
        }
        cancel.performClick()
    }

    @Test
    fun aProviderWithoutSupportQueriesCanStillDictateOnDevice() {
        prepare()
        val service = speech
        compose.runOnIdle {
            service.triggerSupportError(SpeechRecognizer.ERROR_CANNOT_CHECK_SUPPORT)
        }
        waitFor("dictate")
        mic.performClick()
        compose.runOnIdle { service.triggerOnPartialResults(result("hello")) }
        preview.assertTextEquals("hello")
        cancel.performClick()
    }

    private fun result(text: String) =
        Bundle().apply {
            putStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION, arrayListOf(text))
        }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    @Config(qualifiers = "+en-rUS")
    fun meterKeepsMovingBetweenSparseOrMissingLevelCallbacks() {
        ShadowSpeechRecognizer.setIsOnDeviceRecognitionAvailable(true)
        val recognizer =
            compose.runOnUiThread {
                SpeechRecognizer.createOnDeviceSpeechRecognizer(RuntimeEnvironment.getApplication())
            }
        val voice = Dictation(mutableMapOf(), Locale.US)
        val session = voice.Session(recognizer, "en-US", false)
        session.onReadyForSpeech(null)
        val clock = compose.mainClock
        clock.autoAdvance = false
        compose.setContent {
            Box(Modifier.width(160.dp).background(Color.White).testTag("meter")) {
                DictationMeter(session)
            }
        }
        val meter = compose.onNodeWithTag("meter")
        fun frame(): Bitmap {
            clock.advanceTimeByFrame()
            return meter.captureToImage().asAndroidBitmap()
        }

        // Only bars reach the right half, not the recording dot or the timer.
        fun Bitmap.barHeight() =
            (0 until height).count { y ->
                (width / 2 until width).any { x -> getPixel(x, y) != android.graphics.Color.WHITE }
            }

        fun movingHeight(): Int {
            var previous = frame()
            repeat(10) {
                val next = frame()
                assertFalse("Frozen on frame $it", previous.sameAs(next))
                previous = next
            }
            return previous.barHeight()
        }

        fun advance(millis: Long) {
            ShadowSystemClock.advanceBy(Duration.ofMillis(millis))
            clock.advanceTimeBy(millis)
        }

        try {
            advance(800)
            val quiet = movingHeight()
            assertTrue(quiet > 0)
            // The recognizer reports steady speech once per second, then stops reporting.
            compose.runOnUiThread { session.onRmsChanged(9f) }
            advance(1000)
            compose.runOnUiThread { session.onRmsChanged(9f) }
            advance(500)
            val speaking = movingHeight()
            assertTrue(
                "Speech ($speaking) should stand out from idle ($quiet)",
                speaking > quiet * 2,
            )
            advance(1600)
            assertTrue("Stale levels should fade", movingHeight() <= quiet + 1)
        } finally {
            compose.runOnUiThread { recognizer.destroy() }
        }
    }

    @Test
    fun livePreviewIsLocalUntilTheEditedFinalSteersTheRunningTurn() {
        running()
        field.performTextInput("Keep")
        val stop = compose.onNodeWithTag("stop")
        val send = compose.onNodeWithTag("send")
        val position = mic.getUnclippedBoundsInRoot()
        assertTrue(stop.getUnclippedBoundsInRoot().right <= position.left)
        assertTrue(position.right <= send.getUnclippedBoundsInRoot().left)
        mic.performTouchInput { click() }
        preview.assertIsDisplayed()
        send.assertIsNotEnabled()
        compose.onNodeWithTag("dictation-done").assertIsNotEnabled()
        val listening = speech
        assertTrue(
            listening.lastRecognizerIntent.getBooleanExtra(
                RecognizerIntent.EXTRA_PARTIAL_RESULTS,
                false,
            )
        )
        compose.runOnIdle {
            listening.triggerOnReadyForSpeech(Bundle())
            listening.triggerOnPartialResults(result("draft"))
        }
        preview.assertTextEquals("draft")
        compose.runOnIdle { repeat(120) { listening.triggerOnRmsChanged(it % 12f) } }
        preview.assertTextEquals("draft")
        compose.onNodeWithTag("dictation-done").performTouchInput { click() }
        preview.assertTextEquals("Transcribing…")
        compose.runOnIdle { listening.triggerOnResults(result("these changes")) }
        field.assertTextContains("Keep these changes")
        assertEquals(
            listOf(HapticFeedbackType.GestureThresholdActivate, HapticFeedbackType.GestureEnd),
            haptics,
        )
        assertTrue(listening.isDestroyed)
        assertTrue(host.sends.isEmpty())
        field.performTextReplacement("Keep these changes, please")
        send.performClick()
        assertEquals("steer", text(acted("send"), "delivery"))
        assertEquals("Keep these changes, please", text(acted("send"), "prompt"))
    }

    @Test
    fun releasingAHoldFinishesIntoAnEditableDraftAndUsesTheCurrentDelivery() {
        running()
        mic.performTouchInput { down(center) }
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("waiting")) }
        host.publishStatus(host.runningThread, ThreadStatus.Waiting)
        settled {
            model.store.host(host.id)?.thread(host.runningThread)?.status == ThreadStatus.Waiting
        }
        done.performTouchInput {
            advanceEventTime(1000)
            up()
        }
        preview.assertTextEquals("Transcribing…")
        compose.runOnIdle { listening.triggerOnResults(result("Waiting for details")) }
        field.assertTextContains("Waiting for details")
        assertTrue(host.sends.isEmpty())
        compose.onNodeWithTag("send").performClick()
        assertEquals("queue", text(acted("send"), "delivery"))
    }

    @Test
    fun workingDoesNotMoveTheMicAndStopStillStopsTheTurnWhileDictating() {
        running()
        val stop = compose.onNodeWithTag("stop")
        host.publishStatus(host.runningThread, ThreadStatus.Idle)
        waitFor("stop", present = false)
        mic.performClick()
        val before = done.getUnclippedBoundsInRoot()
        host.publishStatus(host.runningThread, ThreadStatus.Running)
        waitFor("stop")
        assertEquals(before, done.getUnclippedBoundsInRoot())
        stop.performClick()
        assertEquals(host.runningThread, text(acted("stop"), "id"))
        preview.assertIsDisplayed()
        cancel.assertContentDescriptionEquals("Cancel dictation").performClick()
        field.assertIsEnabled()
    }

    @Test
    fun slideCancelsAndAnInterruptionOrFailureCannotReplaceTheDraft() {
        val owner =
            object : LifecycleOwner {
                override val lifecycle = LifecycleRegistry(this)
            }
        compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.RESUMED }
        running(owner = owner)
        field.performTextInput("Untouched")
        mic.performTouchInput { down(center) }
        val first = speech
        compose.runOnIdle { first.triggerOnPartialResults(result("skip")) }
        preview.assertTextEquals("skip")
        compose.runOnIdle { first.triggerOnResults(result("skip this")) }
        done.performTouchInput {
            moveBy(Offset(-100.dp.toPx(), 0f))
            up()
        }
        field.assertTextContains("Untouched")
        assertEquals(
            listOf(HapticFeedbackType.GestureThresholdActivate, HapticFeedbackType.Reject),
            haptics,
        )
        assertTrue(first.isDestroyed)
        waitFor("dictate")
        mic.performClick()
        val second = speech
        compose.runOnIdle {
            first.triggerOnResults(result("obsolete"))
            second.triggerOnError(SpeechRecognizer.ERROR_AUDIO)
        }
        compose.onNodeWithTag("dictation-problem").assertIsDisplayed()
        field.assertTextEquals("Untouched")
        waitFor("dictate")
        mic.performClick()
        val third = speech
        compose.runOnIdle { owner.lifecycle.currentState = Lifecycle.State.STARTED }
        assertTrue(third.isDestroyed)
        field.assertTextEquals("Untouched")
        assertTrue(host.sends.isEmpty())
    }

    @Test
    fun finishingNeverPutsSendUnderASecondTapAndStopKeepsItsPlace() {
        running()
        val stop = compose.onNodeWithTag("stop")
        val initial = stop.getUnclippedBoundsInRoot()
        mic.performTouchInput { click() }
        val listening = speech
        compose.runOnIdle { listening.triggerOnResults(result("Check this")) }
        assertEquals(1, usageEvents.count { it == UsageEvent.DictationStarted })
        val tap = done.fetchSemanticsNode().boundsInRoot.center
        compose.onRoot().performTouchInput { click(tap) }
        field.assertTextContains("Check this")
        compose.onNodeWithTag("send").assertIsEnabled()
        assertEquals(initial, stop.getUnclippedBoundsInRoot())
        compose.onRoot().performTouchInput { click(tap) }
        compose.waitForIdle()
        assertTrue(host.sends.isEmpty())
        assertEquals(initial, stop.getUnclippedBoundsInRoot())
        cancel.assertDoesNotExist()
        assertNull(speech.lastRecognizerIntent)
        field.assertTextContains("Check this")
    }

    @Test
    fun aHoldKeepsTheWordsOnBothSidesOfASpeechPause() {
        running()
        mic.performTouchInput { down(center) }
        val listening = speech
        compose.runOnIdle {
            listening.triggerOnReadyForSpeech(Bundle())
            listening.triggerOnEndOfSpeech()
            listening.triggerOnResults(result("Before"))
        }
        assertFalse(listening.isDestroyed)
        compose.runOnIdle {
            listening.triggerOnReadyForSpeech(Bundle())
            listening.triggerOnError(SpeechRecognizer.ERROR_SPEECH_TIMEOUT)
            listening.triggerOnReadyForSpeech(Bundle())
            listening.triggerOnResults(result(""))
            listening.triggerOnPartialResults(result("after"))
        }
        preview.assertTextEquals("Before after")
        assertEquals(1, usageEvents.count { it == UsageEvent.DictationStarted })
        done.performTouchInput {
            advanceEventTime(1000)
            up()
        }
        compose.runOnIdle { listening.triggerOnResults(result("after the pause")) }
        field.assertTextContains("Before after the pause")
    }

    @Test
    fun aColdHoldAndAMissingOfflineLanguageLeaveTheDraftIntact() {
        running()
        field.performTextInput("Keep")
        mic.performTouchInput {
            down(center)
            advanceEventTime(1000)
            up()
        }
        compose.onNodeWithTag("dictation-problem").assertIsDisplayed()
        waitFor("dictate")
        val stop = compose.onNodeWithTag("stop")
        val send = compose.onNodeWithTag("send")
        val stopBounds = stop.getUnclippedBoundsInRoot()
        val sendBounds = send.getUnclippedBoundsInRoot()
        val tap = mic.fetchSemanticsNode().boundsInRoot.center
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnError(SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE) }
        mic.assertDoesNotExist()
        assertEquals(stopBounds, stop.getUnclippedBoundsInRoot())
        assertEquals(sendBounds, send.getUnclippedBoundsInRoot())
        compose.onRoot().performTouchInput { click(tap) }
        field.assertTextEquals("Keep").performTextInput(" typing")
        assertEquals(stopBounds, stop.getUnclippedBoundsInRoot())
        assertTrue(listening.isDestroyed)
    }

    @Test
    fun resolvingAnApprovalDoesNotDiscardADictatedMessage() {
        running()
        compose.runOnUiThread { model.back() }
        open(host.approvalThread)
        waitFor("approve")
        waitFor("dictate")
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("keep")) }
        host.resolveRequest("ap1")
        waitFor("approve", present = false)
        preview.assertTextEquals("keep")
        compose.runOnIdle { listening.triggerOnResults(result("keep going")) }
        done.performClick()
        field.assertTextContains("keep going")
    }

    @Test
    fun pagingToAQuestionCancelsMessageDictationBeforeItCanEnterTheAnswer() {
        running()
        compose.runOnUiThread { model.back() }
        val key = open(host.waitingThread)
        waitFor("dictate")
        field.performTextInput("Roots")
        host.publishApproval(key.thread)
        settled { model.store.transcript(key).items.any { it.id == "another" } }
        compose.onNodeWithContentDescription("Next request").performClick()
        field.performTextInput("Regular draft")
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("pending")) }
        compose.onNodeWithTag("request-toggle-another").performClick()
        compose.onNodeWithContentDescription("Previous request").performClick()
        waitFor("docked-question")
        compose.runOnIdle { listening.triggerOnResults(result("update")) }
        assertTrue(listening.isDestroyed)
        done.assertDoesNotExist()
        field.assertTextEquals("Roots")
        compose.onNodeWithTag("request-toggle-q1").performClick()
        field.assertTextEquals("Regular draft")
        assertTrue(host.answers.isEmpty() && host.approvals.isEmpty() && host.sends.isEmpty())
    }

    @Test
    fun resultAfterResolutionBeforeRecompositionCannotRecreateTheAnswer() {
        running()
        compose.runOnUiThread { model.back() }
        val key = open(host.waitingThread)
        waitFor("dictate")
        field.performTextInput("Roots")
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("pending")) }
        done.performClick()
        compose.waitForIdle()
        assertTrue(model.drafts.hasDraft(key))
        compose.mainClock.autoAdvance = false
        try {
            host.resolveRequest("q1")
            settled { model.drafts.drafts.value.isEmpty() }
            compose.runOnUiThread {
                assertFalse(listening.isDestroyed)
                listening.triggerOnResults(result("late answer"))
                assertTrue(listening.isDestroyed)
                assertTrue(model.drafts.drafts.value.isEmpty())
                assertTrue(model.messageDraft(key).text.isEmpty())
            }
        } finally {
            compose.mainClock.autoAdvance = true
        }
        waitFor("docked-question", present = false)
        assertTrue(host.answers.isEmpty() && host.sends.isEmpty())
    }

    @Test
    fun minimizingCancelsAnswerDictationAndIgnoresLateResults() {
        running()
        compose.runOnUiThread { model.back() }
        open(host.waitingThread)
        waitFor("dictate")
        field.performTextInput("Roots")
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("pending")) }
        val toggle = compose.onNodeWithTag("request-toggle-q1")
        compose.onNodeWithTag("answer").assertIsNotEnabled()
        compose.onNodeWithTag("send").assertIsNotEnabled()
        done.performClick() // Waiting for the final result when the destination changes.
        toggle.performClick()
        compose.waitForIdle()
        assertTrue(listening.isDestroyed)
        compose.runOnIdle { listening.triggerOnResults(result("Late answer")) }
        done.assertDoesNotExist()
        field.assertTextContains("")
        field.performTextInput("Regular draft")
        toggle.performClick()
        field.assertTextEquals("Roots")
        waitFor("dictate")
        mic.performClick()
        val next = speech
        compose.runOnIdle { next.triggerOnResults(result("only")) }
        done.performClick()
        field.assertTextEquals("Roots only")
        toggle.performClick()
        field.assertTextEquals("Regular draft")
        assertTrue(host.answers.isEmpty() && host.sends.isEmpty())
    }

    @Test
    fun aCompletedMessageDictationSurvivesPauseWithoutAnsweringTheDockedQuestion() {
        val owner =
            object : LifecycleOwner {
                override val lifecycle = LifecycleRegistry(this)
            }
        compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.RESUMED }
        running(owner = owner)
        compose.runOnUiThread { model.back() }
        open(host.waitingThread)
        waitFor("dictate")
        compose.onNodeWithTag("docked-question").assertIsDisplayed()
        field.performTextInput("Roots")
        compose.onNodeWithTag("request-toggle-q1").performClick()
        field.performTextInput("My")
        val send = compose.onNodeWithTag("send")
        send.assertIsEnabled()
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("so far")) }
        preview.assertTextEquals("so far")
        send.assertIsNotEnabled()
        compose.runOnIdle {
            listening.triggerOnResults(result("message"))
            owner.lifecycle.currentState = Lifecycle.State.CREATED
        }
        compose.runOnUiThread { owner.lifecycle.currentState = Lifecycle.State.RESUMED }
        preview.assertTextEquals("message")
        send.assertIsNotEnabled()
        assertTrue(host.answers.isEmpty())
        done.performClick()
        field.assertTextContains("My message")
        send.assertIsEnabled().performClick()
        settled { host.sends.isNotEmpty() }
        assertTrue(host.answers.isEmpty())
    }

    @Test
    fun openingASheetCannotLeaveTheMicrophoneRunningBehindIt() {
        running()
        field.performTextInput("My draft")
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnReadyForSpeech(Bundle()) }
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("thread-model").performClick()
        waitFor("model-sheet")
        assertTrue(listening.isDestroyed)
        field.assertTextEquals("My draft")
    }

    @Test
    fun coverWithPictureViewer() {
        val photo = Attachment("/att/photo.png", "photo.png", "image/png")
        val bytes = ByteArrayOutputStream()
        Bitmap.createBitmap(32, 32, Bitmap.Config.ARGB_8888)
            .compress(Bitmap.CompressFormat.PNG, 100, bytes)
        running()
        primePickedAttachment(host.id, photo, bytes.toByteArray())
        checkCover(
            photo,
            open = { compose.onNodeWithTag("picture").performClick() },
            dismiss = { compose.onNodeWithContentDescription("Close image preview").performClick() },
        )
    }

    @Test
    fun coverWithVideoViewer() {
        running()
        checkCover(
            Attachment("/att/clip.mp4", "clip.mp4", "video/mp4"),
            open = { compose.onNodeWithTag("composer-video").performClick() },
            dismiss = { compose.onNodeWithText("Close").performClick() },
        )
    }

    @Test
    fun coverWithFileViewer() {
        running()
        checkCover(
            Attachment("/att/notes.txt", "notes.txt", "text/plain"),
            open = { compose.onNodeWithTag("attachment-card").performClick() },
            dismiss = { compose.onNodeWithText("Close").performClick() },
        )
    }

    @Test
    fun coverWithPairingAlert() {
        running()
        checkCover(
            null,
            open = {
                compose.runOnIdle {
                    model.offeredLink =
                        PairingLink(
                            "wss://example.invalid/client",
                            ByteArray(32),
                            "fixture",
                            "another",
                            "Other computer",
                        )
                }
            },
            dismiss = { compose.onNodeWithText("Cancel").performClick() },
        )
    }

    private fun checkCover(attachment: Attachment?, open: () -> Unit, dismiss: () -> Unit) {
        val window = resumedActivity().window.decorView
        val root = Shadow.extract<ShadowViewRootImpl>(window.parent)
        compose.runOnIdle {
            model.messageDraft(model.route).replace("Typed", listOfNotNull(attachment))
        }
        mic.performClick()
        val listening = speech
        compose.runOnIdle { listening.triggerOnPartialResults(result("preview")) }
        preview.assertTextEquals("preview")
        open()
        compose.onNode(isDialog()).assertIsDisplayed()
        // Robolectric shows dialogs but doesn't transfer window focus. Check the real
        // window takes focus before delivering the event Android would send to the activity.
        compose.runOnIdle {
            val dialog = ShadowDialog.getLatestDialog()
            assertTrue(dialog.isShowing)
            assertEquals(0, dialog.window!!.attributes.flags and FLAG_NOT_FOCUSABLE)
            root.callWindowFocusChanged(false)
        }
        compose.runOnIdle {
            assertFalse(window.hasWindowFocus())
            assertTrue("The dialog left the recognizer running", listening.isDestroyed)
        }
        preview.assertDoesNotExist()
        compose.runOnIdle { listening.triggerOnResults(result("late")) }
        dismiss()
        compose.onNode(isDialog()).assertDoesNotExist()
        compose.runOnIdle { root.callWindowFocusChanged(true) }
        waitFor("dictate")
        compose.runOnIdle { assertTrue(window.hasWindowFocus()) }
        assertNull(speech.lastRecognizerIntent)
        preview.assertDoesNotExist()
        field.assertTextEquals("Typed")
        assertTrue(host.sends.isEmpty())
    }

    private fun resumedActivity() =
        compose.runOnIdle {
            ActivityLifecycleMonitorRegistry.getInstance()
                .getActivitiesInStage(Stage.RESUMED)
                .single() as ComponentActivity
        }

    @Test
    fun permissionIsRequestedOnlyOnDemandAndDenialLeavesTypingEnabled() {
        running(granted = false)
        val activity = resumedActivity()
        assertNull(shadowOf(activity).lastRequestedPermission)
        mic.performClick()
        compose.runOnIdle {
            val request = shadowOf(activity).lastRequestedPermission
            assertArrayEquals(arrayOf(RECORD_AUDIO), request.requestedPermissions)
            assertTrue(activity.activityResultRegistry.dispatchResult(request.requestCode, false))
        }
        compose.onNodeWithTag("dictation-problem").assertIsDisplayed()
        assertNull(speech.lastRecognizerIntent)
        assertFalse(UsageEvent.DictationStarted in usageEvents)
        field.performTextInput("Typed")
        compose.onNodeWithTag("dictation-problem").assertDoesNotExist()
        field.assertTextEquals("Typed")
    }

    @Test
    fun preflightHidesAnUninstalledLanguageWithoutPromptingOrDownloading() {
        prepare(granted = false)
        val service = speech
        compose.runOnIdle {
            service.triggerSupportResult(
                RecognitionSupport.Builder()
                    .addPendingOnDeviceLanguage(Locale.getDefault().toLanguageTag())
                    .build()
            )
        }
        settled { service.isDestroyed }
        mic.assertDoesNotExist()
        assertNull(service.lastRecognizerIntent)
        assertNull(service.latestModelDownloadIntent)
        val initial = compose.onNodeWithTag("stop").getUnclippedBoundsInRoot()
        compose.onNodeWithContentDescription("Thread options").performClick()
        compose.onNodeWithTag("thread-model").performClick()
        waitFor("model-sheet")
        compose.onNodeWithTag("effort-xhigh").performClick()
        compose.onNodeWithTag("model-apply").performClick()
        waitFor("model-sheet", present = false)
        mic.assertDoesNotExist()
        assertEquals(initial, compose.onNodeWithTag("stop").getUnclippedBoundsInRoot())
        field.assertIsEnabled()

        // Returning from language settings rechecks the previous negative answer in place.
        compose.runOnIdle {
            model.backgrounded()
            model.foregrounded()
        }
        settled { speech !== service }
        mic.assertDoesNotExist()
        assertEquals(initial, compose.onNodeWithTag("stop").getUnclippedBoundsInRoot())
        compose.runOnIdle {
            speech.triggerSupportResult(
                RecognitionSupport.Builder()
                    .addInstalledOnDeviceLanguage(Locale.getDefault().toLanguageTag())
                    .build()
            )
        }
        waitFor("dictate")
        mic.assertIsDisplayed()
        assertTrue(
            compose.onNodeWithTag("stop").getUnclippedBoundsInRoot().right <=
                mic.getUnclippedBoundsInRoot().left
        )
    }

    @Test
    fun finalizedDictationDisablesFindAndPreservesPreview() {
        prepare()
        val service = speech
        compose.runOnIdle {
            service.triggerSupportError(SpeechRecognizer.ERROR_CANNOT_CHECK_SUPPORT)
        }
        waitFor("dictate")
        mic.performClick()
        compose.runOnIdle { service.triggerOnResults(result("keep this dictation")) }
        preview.assertTextEquals("keep this dictation")

        // Opening Find must be disabled while an unaccepted dictation preview is open.
        compose.onNodeWithTag("find-in-thread").assertIsNotEnabled()
        preview.assertTextEquals("keep this dictation")

        // Once dictation is accepted, Find re-enables cleanly.
        done.performClick()
        compose.onNodeWithTag("find-in-thread").assertIsEnabled()
    }

    @Test
    fun noOnDeviceServiceLeavesOnlyTheKeyboard() {
        ShadowSpeechRecognizer.setIsOnDeviceRecognitionAvailable(false)
        connect()
        open(host.runningThread)
        field.assertIsEnabled().performTextInput("Typed")
        mic.assertDoesNotExist()
        assertNull(ShadowSpeechRecognizer.getLatestSpeechRecognizer())
    }
}
