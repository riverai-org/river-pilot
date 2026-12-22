package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import ai.river.pilot.kit.Admission
import ai.river.pilot.kit.DirectRoute
import ai.river.pilot.kit.Lookup
import ai.river.pilot.kit.PairingClaim
import ai.river.pilot.kit.PairingLink
import ai.river.pilot.kit.RelayRequest
import ai.river.pilot.kit.RiverPilotAddress
import ai.river.pilot.kit.base64Url
import android.app.Application
import android.graphics.Rect
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertTextEquals
import androidx.compose.ui.test.captureToImage
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onAllNodesWithText
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.performClick
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.core.graphics.ColorUtils
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.runBlocking
import org.junit.After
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
import org.robolectric.shadows.ShadowLooper

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class, qualifiers = "w411dp-h891dp")
class GuidedOnboardingTest {
    @get:Rule val compose = createComposeRule()
    private val models = mutableListOf<AppModel>()
    private val app
        get() = RuntimeEnvironment.getApplication() as Application

    private val endpoint =
        RiverPilotAddress.Iroh(
            "b".repeat(64),
            listOf("https://relay.example/"),
            Lookup.Public,
            listOf("192.0.2.7:7842"),
        )
    private val code = ByteArray(32) { 7 }.base64Url()
    private val linkText =
        "river-pilot://pair?v=2&node=${endpoint.endpointId}&code=$code&host=h1&name=Ada"
    private val parsedLink = PairingLink(endpoint, code, "h1", "Ada's Mac")

    @After
    fun tearDown() {
        runBlocking { models.forEach { it.close() } }
        models.clear()
    }

    private fun track(model: AppModel): AppModel = model.also { models.add(it) }

    private fun settled(check: () -> Boolean) =
        compose.waitUntil(10_000) {
            ShadowLooper.idleMainLooper()
            check()
        }

    private class HoldingDial : DirectRoute {
        val digits = Channel<String>(Channel.UNLIMITED)
        val answer = CompletableDeferred<Admission>()
        val claims = mutableListOf<PairingClaim?>()

        override val hasConnectDeadline: Boolean
            get() = false

        override suspend fun admit(
            request: RelayRequest,
            claim: PairingClaim?,
            confirm: (digits: String) -> Unit,
        ): Admission {
            synchronized(claims) { claims.add(claim) }
            confirm(digits.receive())
            return answer.await()
        }
    }

    @Test
    fun toyDesktopBeatWalksStepsInOrderAndLoops() {
        var beat = PairingDemoBeat.Start
        val steps = mutableListOf(beat.step)
        while (beat.next != PairingDemoBeat.Start) {
            beat = beat.next
            if (beat.step != steps.last()) steps += beat.step
        }
        assertEquals(listOf(1, 2), steps)
        assertEquals(PairingDemoBeat.Code, beat)
        assertTrue(beat.phonesOpen)
        assertFalse(PairingDemoBeat.ToPhones.phonesOpen)
    }

    @Test
    fun pairingScansReadsEachCodeOnceAndRejectsNonPairingUrls() {
        val scans = PairingScans()
        assertEquals(PairingScans.Reading.NotPairing, scans.read("https://example.com"))
        assertFalse(scans.holdsLink)
        assertEquals(PairingScans.Reading.Link(linkText), scans.read(linkText))
        assertTrue(scans.holdsLink)
        assertEquals(PairingScans.Reading.Seen, scans.read(linkText))
        assertEquals(
            PairingScans.Reading.Link("RIVER-PILOT://pair?v=2"),
            scans.read("RIVER-PILOT://pair?v=2"),
        )
        scans.reset()
        assertFalse(scans.holdsLink)
        assertEquals(PairingScans.Reading.Link(linkText), scans.read(linkText))
    }

    @Test
    fun guidedThreeStepOnboardingNavigatesForwardAndBack() {
        val model = track(AppModel(app))
        val cameraOverride = PairingCameraTestOverride(state = PairingCameraState.Ready)
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(LocalPairingCameraTestOverride provides cameraOverride) {
                    PairingScreen(model)
                }
            }
        }

        // Step 1: Welcome
        compose.onNodeWithTag("pairing-welcome").assertIsDisplayed()
        compose.onNodeWithText("Connect your computer").assertIsDisplayed()
        compose.onNodeWithTag("pairing-back").assertDoesNotExist()

        // Step 2: Toy desktop
        compose.onNodeWithTag("pairing-start").performClick()
        compose.onNodeWithTag("pairing-desktop-demo").assertIsDisplayed()
        compose.onNodeWithTag("pairing-next").assertIsDisplayed()
        compose.onNodeWithTag("pairing-back").assertIsDisplayed()

        // Back from Computer returns to Welcome
        compose.onNodeWithTag("pairing-back").performClick()
        compose.onNodeWithTag("pairing-welcome").assertIsDisplayed()

        // Forward to Computer, then Scan
        compose.onNodeWithTag("pairing-start").performClick()
        compose.onNodeWithTag("pairing-next").performClick()
        compose.onNodeWithTag("pairing-scanner").assertIsDisplayed()
        compose.onNodeWithTag("pairing-scan-title").assertTextEquals("Point at the code")

        // Back from Scan returns to Computer
        compose.onNodeWithTag("pairing-back").performClick()
        compose.onNodeWithTag("pairing-desktop-demo").assertIsDisplayed()
    }

    @Test
    fun switchingToPasteStopsCameraEqualizesPasteAndConnectAndReturnsToCamera() {
        val dial = HoldingDial()
        val model =
            track(
                AppModel(
                    app,
                    routes = { dial },
                    parseLink = { text ->
                        if (text == linkText) parsedLink
                        else throw ai.river.pilot.kit.PairingLinkProblem("Bad link")
                    },
                )
            )
        var cameraRunning = false
        var emitCode: ((String) -> Unit)? = null
        val override =
            PairingCameraTestOverride(
                state = PairingCameraState.Ready,
                onRunningChanged = { cameraRunning = it },
                scannerContent = { _, onCode -> emitCode = onCode },
            )

        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(LocalPairingCameraTestOverride provides override) {
                    PairingScreen(model, initialPage = PairingPage.Scan)
                }
            }
        }

        // Camera starts running on the scan step.
        compose.waitForIdle()
        assertTrue("Camera should run on scan step", cameraRunning)
        compose.onNodeWithTag("pairing-scanner").assertIsDisplayed()

        // Non-pairing QR code shows a hint without pairing.
        compose.runOnIdle { emitCode?.invoke("https://example.com") }
        compose
            .onNodeWithTag("pairing-scan-hint")
            .assertTextEquals("That isn’t a River Pilot pairing code.")
        assertEquals(AppModel.PairingState.Idle, model.pairingState)

        // Switching to Paste stops the camera and removes the preview.
        compose.onNodeWithTag("pairing-use-link").performClick()
        compose.waitForIdle()
        assertFalse("Camera must stop while pasting a link", cameraRunning)
        compose.onNodeWithTag("pairing-scanner").assertDoesNotExist()
        compose.onNodeWithTag("pairing-scan-title").assertTextEquals("Paste the link")

        // Paste and Connect have equal width and height (>= 54dp) side by side.
        val pasteNode = compose.onNodeWithTag("pairing-paste").fetchSemanticsNode()
        val connectNode = compose.onNodeWithTag("pairing-connect").fetchSemanticsNode()
        val minHeightPx = with(pasteNode.layoutInfo.density) { 54.dp.toPx() }
        assertEquals(pasteNode.boundsInRoot.width, connectNode.boundsInRoot.width, 2f)
        assertEquals(pasteNode.boundsInRoot.height, connectNode.boundsInRoot.height, 2f)
        assertTrue(pasteNode.boundsInRoot.height >= minHeightPx - 1f)
        assertEquals(pasteNode.boundsInRoot.top, connectNode.boundsInRoot.top, 2f)

        // Returning to camera resumes scanning.
        compose.onNodeWithTag("pairing-use-camera").performClick()
        compose.waitForIdle()
        assertTrue("Camera should resume when returning from Paste", cameraRunning)
        compose.onNodeWithTag("pairing-scanner").assertIsDisplayed()

        // Scanning a valid link pairs once; cancelling offers "Scan the same code again".
        compose.runOnIdle { emitCode?.invoke(linkText) }
        settled { model.pairingState == AppModel.PairingState.Pairing("Ada's Mac") }
        compose.waitForIdle()
        assertFalse("Camera must stop while pairing is in flight", cameraRunning)
        compose.onNodeWithTag("pairing-cancel").performClick()
        settled { model.pairingState == AppModel.PairingState.Idle }
        compose.waitForIdle()
        compose.onNodeWithTag("pairing-rescan").assertIsDisplayed().performClick()
        compose.onNodeWithTag("pairing-rescan").assertDoesNotExist()
    }

    @Test
    fun refusedCameraOffersOpenSettingsAndPasteWithoutCameraToggle() {
        val model = track(AppModel(app))
        val override = PairingCameraTestOverride(state = PairingCameraState.Refused)
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(LocalPairingCameraTestOverride provides override) {
                    PairingScreen(model, initialPage = PairingPage.Scan)
                }
            }
        }
        compose.onNodeWithTag("pairing-scanner").assertDoesNotExist()
        compose.onNodeWithTag("pairing-open-settings").assertIsDisplayed()
        compose.onNodeWithTag("pairing-link").assertIsDisplayed()
        compose.onNodeWithTag("pairing-use-camera").assertDoesNotExist()
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun addComputerSkipsWelcomeNamesTargetHostAndClosesOnBack() {
        val model = track(AppModel(app))
        model.pairHost("vm-1", "Build VM")
        var closed = false
        compose.setContent {
            RiverPilotTheme { AddComputerScreen(model, onBack = { closed = true }) }
        }
        compose.onNodeWithTag("pairing-welcome").assertDoesNotExist()
        val screen = compose.onNodeWithTag("pairing-screen")
        assertEquals(
            app.getString(R.string.settings_add_computer),
            screen.fetchSemanticsNode().config[SemanticsProperties.PaneTitle],
        )
        val pixels = screen.captureToImage().asAndroidBitmap()
        for (y in listOf(1, pixels.height - 2)) {
            val color = pixels.getPixel(pixels.width / 2, y)
            assertTrue(
                "Pairing background ends before the screen edge at $y",
                android.graphics.Color.blue(color) > android.graphics.Color.red(color),
            )
        }
        compose.onNodeWithTag("pairing-desktop-demo").assertIsDisplayed()
        compose
            .onNodeWithText(
                "At the top right of River Pilot on Build VM. No icon? Open Settings, then Phones."
            )
            .assertExists()
        compose.onNodeWithTag("add-computer-back").performClick()
        assertTrue(closed)
    }

    @Test
    @Config(qualifiers = "w320dp-h667dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun confirmationDigitsShrinkToFitWithoutOverflowOnNarrowLargeFontScreen() {
        val dial = HoldingDial()
        val model = track(AppModel(app, routes = { dial }))
        compose.setContent {
            val base = LocalDensity.current
            CompositionLocalProvider(
                LocalDensity provides Density(base.density, fontScale = 2.0f)
            ) {
                RiverPilotTheme { PairingScreen(model) }
            }
        }
        compose.runOnIdle { model.pair(parsedLink) }
        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
        compose.waitForIdle()

        val node = compose.onNodeWithTag("pairing-digits").fetchSemanticsNode()
        val layouts = mutableListOf<TextLayoutResult>()
        node.config[SemanticsActions.GetTextLayoutResult].action?.invoke(layouts)
        assertEquals(1, layouts.size)
        val layout = layouts.single()
        assertEquals(1, layout.lineCount)
        assertFalse("Confirmation digits overflowed visually: $layout", layout.hasVisualOverflow)
    }

    @Test
    @Config(qualifiers = "w960dp-h340dp-xxhdpi")
    fun shortWideLandscapeViewportDoesNotCrashPairingDesktopDemo() {
        val dial = HoldingDial()
        val model = track(AppModel(app, routes = { dial }))
        compose.setContent {
            RiverPilotTheme { PairingScreen(model, initialPage = PairingPage.Computer) }
        }
        compose.onNodeWithTag("pairing-next").assertExists()

        compose.runOnIdle { model.pair(parsedLink) }
        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
        compose.waitForIdle()
        compose.onNodeWithTag("pairing-digits").assertTextEquals("418 207")
        compose.onNodeWithTag("pairing-cancel").assertExists()
    }

    @Test
    fun awaitingApprovalDrawsAbstractToyQuestionWithoutDuplicateWordsOrDigits() {
        val dial = HoldingDial()
        val model = track(AppModel(app, routes = { dial }))
        compose.setContent { RiverPilotTheme { PairingScreen(model) } }

        compose.runOnIdle { model.pair(parsedLink) }
        dial.digits.trySend("418207")
        settled { (model.pairingState as? AppModel.PairingState.Pairing)?.digits == "418207" }
        compose.waitForIdle()

        // The real confirmation digits appear once in the footer; the toy desktop draws an abstract
        // toy question with no words, digits, or real buttons so nobody taps or reads from it.
        compose.onNodeWithTag("pairing-digits").assertTextEquals("418 207")
        compose.onNodeWithTag("pairing-toy-question", useUnmergedTree = true).assertIsDisplayed()
        compose.onAllNodesWithText("418 207", useUnmergedTree = true).assertCountEquals(1)
        compose.onAllNodesWithText("Allow this phone?", useUnmergedTree = true).assertCountEquals(0)
        compose.onAllNodesWithText("Deny", useUnmergedTree = true).assertCountEquals(0)
        compose.onAllNodesWithText("Allow", useUnmergedTree = true).assertCountEquals(0)
    }

    @Test
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun toyDesktopWindowRespectsTrailingMarginAndNeverShiftsPastRightPadding() {
        val model = track(AppModel(app))
        compose.setContent {
            RiverPilotTheme { PairingScreen(model, initialPage = PairingPage.Computer) }
        }
        compose.waitForIdle()

        val screen = compose.onNodeWithTag("pairing-screen")
        val demoNode = compose.onNodeWithTag("pairing-desktop-demo").fetchSemanticsNode()
        val bitmap = screen.captureToImage().asAndroidBitmap()
        // Sample inside the 24dp trailing margin (16dp from the right edge) at the demo's vertical
        // midpoint: it must show the dark navy LaunchGround, never the light toy desktop window.
        val sampleX = (bitmap.width - with(demoNode.layoutInfo.density) { 16.dp.toPx() }).toInt()
        val sampleY = demoNode.boundsInRoot.center.y.toInt().coerceIn(0, bitmap.height - 1)
        val marginLuminance = ColorUtils.calculateLuminance(bitmap.getPixel(sampleX, sampleY))
        assertTrue(
            "Toy desktop window overflowed into the 24dp trailing margin (luminance=$marginLuminance)",
            marginLuminance < 0.15,
        )
    }

    @Test
    @Config(qualifiers = "w411dp-h620dp")
    @GraphicsMode(GraphicsMode.Mode.NATIVE)
    fun toyDesktopWindowStaysVisibleAndWithinMarginUnderShortRtlLayout() {
        val model = track(AppModel(app))
        compose.setContent {
            CompositionLocalProvider(LocalLayoutDirection provides LayoutDirection.Rtl) {
                RiverPilotTheme { PairingScreen(model, initialPage = PairingPage.Computer) }
            }
        }
        compose.waitForIdle()

        val screen = compose.onNodeWithTag("pairing-screen")
        val demoNode = compose.onNodeWithTag("pairing-desktop-demo").fetchSemanticsNode()
        val bitmap = screen.captureToImage().asAndroidBitmap()
        val midY = demoNode.boundsInRoot.center.y.toInt().coerceIn(0, bitmap.height - 1)
        // Under RTL the toy desktop illustration stays LTR: running off the physical left edge
        // with its top-right corner visible and its physical 24dp right margin preserved.
        val windowSampleX = (bitmap.width / 2).coerceIn(0, bitmap.width - 1)
        val windowLuminance = ColorUtils.calculateLuminance(bitmap.getPixel(windowSampleX, midY))
        assertTrue(
            "Toy desktop window disappeared under short RTL layout (luminance=$windowLuminance)",
            windowLuminance > 0.5,
        )
        val marginSampleX =
            (bitmap.width - with(demoNode.layoutInfo.density) { 16.dp.toPx() }).toInt()
        val marginLuminance = ColorUtils.calculateLuminance(bitmap.getPixel(marginSampleX, midY))
        assertTrue(
            "Toy desktop window overflowed physical right margin under RTL (luminance=$marginLuminance)",
            marginLuminance < 0.15,
        )
    }

    @Test
    fun departingScannerIgnoresLateCodeAndAlignsFramingRectToFinder() {
        val dial = HoldingDial()
        val model =
            track(
                AppModel(
                    app,
                    routes = { dial },
                    parseLink = { text ->
                        if (text == linkText) parsedLink
                        else throw ai.river.pilot.kit.PairingLinkProblem("Bad link")
                    },
                )
            )
        var capturedEmit: ((String) -> Unit)? = null
        var capturedRect: Rect? = null
        val override =
            PairingCameraTestOverride(
                state = PairingCameraState.Ready,
                onFramingRectChanged = { capturedRect = it },
                scannerContent = { _, onCode -> capturedEmit = onCode },
            )
        compose.setContent {
            RiverPilotTheme {
                CompositionLocalProvider(LocalPairingCameraTestOverride provides override) {
                    PairingScreen(model, initialPage = PairingPage.Scan)
                }
            }
        }
        compose.waitForIdle()

        // The measured finder framing rect sits above the footer (not centered over the full
        // screen).
        val screenBounds = compose.onNodeWithTag("pairing-screen").fetchSemanticsNode().boundsInRoot
        val finderRect = checkNotNull(capturedRect)
        assertTrue("Finder rect must have positive area: $finderRect", !finderRect.isEmpty)
        assertTrue(
            "Finder rect center (${finderRect.centerY()}) should sit above full-screen center (${screenBounds.center.y})",
            finderRect.centerY() < screenBounds.center.y,
        )

        // AlignedBarcodeView clamps its decode crop to the provided finder rect and maps updated
        // finder positions (e.g. when the footer grows) into camera preview coordinates.
        val barcodeView = AlignedBarcodeView(app)
        barcodeView.targetFramingRect = finderRect
        val fullContainer = Rect(0, 0, screenBounds.width.toInt(), screenBounds.height.toInt())
        val calculated = barcodeView.calculateFramingRect(fullContainer, fullContainer)
        assertEquals(finderRect, calculated)

        val previewSize = com.journeyapps.barcodescanner.Size(1080, 1920)
        val previewSurface = Rect(0, 0, 1080, 1920)
        val normalFinder = Rect(240, 400, 840, 1000)
        val shiftedFinder = Rect(240, 220, 840, 820)
        val firstCrop =
            checkNotNull(
                AlignedBarcodeView.mapFinderToPreviewRect(
                    target = normalFinder,
                    viewWidth = 1080,
                    viewHeight = 1920,
                    preview = previewSize,
                    surface = previewSurface,
                )
            )
        val shiftedCrop =
            checkNotNull(
                AlignedBarcodeView.mapFinderToPreviewRect(
                    target = shiftedFinder,
                    viewWidth = 1080,
                    viewHeight = 1920,
                    preview = previewSize,
                    surface = previewSurface,
                )
            )
        assertEquals(normalFinder, firstCrop)
        assertEquals(shiftedFinder, shiftedCrop)
        assertTrue(shiftedCrop.top < firstCrop.top)

        // A decode callback captured before tapping Paste cannot start pairing once Paste is
        // active.
        val capturedBeforePaste = checkNotNull(capturedEmit)
        compose.onNodeWithTag("pairing-use-link").performClick()
        compose.waitForIdle()
        compose.runOnIdle { capturedBeforePaste(linkText) }
        compose.waitForIdle()
        assertEquals(AppModel.PairingState.Idle, model.pairingState)

        // Return to camera, then leave Scan: a late callback cannot start pairing either.
        compose.onNodeWithTag("pairing-use-camera").performClick()
        compose.waitForIdle()
        val capturedBeforeBack = checkNotNull(capturedEmit)
        compose.onNodeWithTag("pairing-back").performClick()
        compose.runOnIdle { capturedBeforeBack(linkText) }
        compose.waitForIdle()
        assertEquals(AppModel.PairingState.Idle, model.pairingState)
    }
}
