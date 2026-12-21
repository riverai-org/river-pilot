package ai.river.pilot.ui

import ai.river.pilot.AppModel
import ai.river.pilot.R
import android.content.ClipboardManager
import android.content.Intent
import android.graphics.Rect
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.absolutePadding
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Warning
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.translate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import kotlin.math.roundToInt
import kotlinx.coroutines.delay

/** River Pilot's launch colours, behind the welcome and pairing pages in light and dark alike. */
internal object LaunchTheme {
    val ground = listOf(Color(0xFF0A1433), Color(0xFF183584), Color(0xFF1F4196))
    val mark = Color(0xFFF0F4FF)
    val ink = Color.White
    val muted = Color(0xFFDFE7FF).copy(alpha = 0.82f)
    val pasteBackground = Color(0xFF4A63B2)
    val glassFill = Color.White.copy(alpha = 0.14f)
    val glassBorder = Color.White.copy(alpha = 0.24f)
    val headlineBrush = Brush.verticalGradient(listOf(Color.White, mark, Color(0xFFCFDCFF)))
}

enum class PairingPage {
    Welcome,
    Computer,
    Scan,
}

/** What the user gave the scan step: codes read, or a link being typed (kept in memory only). */
internal class PairingEntryState {
    val scans = PairingScans()
    var typing by mutableStateOf(false)
    var link by mutableStateOf("")
    var holdsLink by mutableStateOf(false)

    fun resetScans() {
        scans.reset()
        holdsLink = false
    }

    fun readScan(text: String): PairingScans.Reading {
        val result = scans.read(text)
        holdsLink = scans.holdsLink
        return result
    }

    fun clear() {
        resetScans()
        typing = false
        link = ""
    }
}

/** Formats six confirmation digits into two groups of three (`418 207`). */
internal fun formatPairingDigits(digits: String): String =
    if (digits.length == 6) "${digits.substring(0, 3)} ${digits.substring(3)}" else digits

/** Speaks digits one at a time for TalkBack (`4 1 8 2 0 7`). */
internal fun spokenPairingDigits(digits: String): String = digits.toList().joinToString(" ")

@Composable
private fun rememberReducedMotion(): Boolean {
    val context = LocalContext.current
    return remember(context) {
        runCatching {
                Settings.Global.getFloat(
                    context.contentResolver,
                    Settings.Global.ANIMATOR_DURATION_SCALE,
                    1f,
                ) == 0f
            }
            .getOrDefault(false)
    }
}

/**
 * Pairs this phone with a River Pilot, a page at a time on River Pilot's navy: a welcome on the
 * first run, where to click on the computer, then a full-screen camera for the code it shows (or
 * pasting the link).
 */
@Composable
fun PairingScreen(
    model: AppModel,
    adding: Boolean = false,
    targetHostName: String? = null,
    initialPage: PairingPage? = null,
    onClose: (() -> Unit)? = null,
) {
    val context = LocalContext.current
    PairingContent(
        adding = adding,
        targetHostName = targetHostName,
        initialPage = initialPage,
        onClose = onClose,
        reducedMotion = rememberReducedMotion(),
        notice = model.notice,
        completions = model.pairingCompletions,
        state = model.pairingState,
        isBusy = {
            model.pairingState is AppModel.PairingState.Pairing ||
                (model.directPairingHost != null && !model.directPairIsAutomatic)
        },
        onPair = model::pair,
        onCancel = model::cancelPairing,
        offline = { PairingOffline(model, ink = LaunchTheme.ink) },
        openSettings = {
            runCatching {
                context.startActivity(
                    Intent(
                            Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                            Uri.fromParts("package", context.packageName, null),
                        )
                        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                )
            }
        },
        readClipboard = {
            runCatching {
                    context
                        .getSystemService(ClipboardManager::class.java)
                        ?.primaryClip
                        ?.takeIf { it.itemCount > 0 }
                        ?.getItemAt(0)
                        ?.text
                        ?.toString()
                }
                .getOrNull()
        },
    )
}

@Composable
internal fun PairingContent(
    adding: Boolean,
    targetHostName: String?,
    initialPage: PairingPage?,
    onClose: (() -> Unit)?,
    reducedMotion: Boolean,
    notice: String?,
    completions: Int,
    state: AppModel.PairingState,
    isBusy: () -> Boolean,
    onPair: (String) -> Unit,
    onCancel: () -> Unit,
    offline: @Composable () -> Unit,
    openSettings: () -> Unit,
    readClipboard: () -> String?,
    // Never rememberSaveable: links carry a bearer code. Keep them only while switching steps.
    entry: PairingEntryState = remember { PairingEntryState() },
) {
    // Someone whose computer was removed has seen the welcome: say why, and how to pair again.
    var page by remember {
        mutableStateOf(
            initialPage
                ?: if (adding || notice != null) PairingPage.Computer else PairingPage.Welcome
        )
    }
    var lastCompletions by remember { mutableIntStateOf(completions) }
    val isPairing = state is AppModel.PairingState.Pairing

    LaunchedEffect(state) {
        // Where a failed attempt says why, and where the next one starts.
        if (state is AppModel.PairingState.Failed) page = PairingPage.Scan
    }
    LaunchedEffect(notice) {
        if (!adding && notice != null && page == PairingPage.Welcome) {
            page = PairingPage.Computer
        }
    }
    LaunchedEffect(completions) {
        if (completions != lastCompletions) {
            lastCompletions = completions
            entry.clear()
            if (adding) onClose?.invoke()
        }
    }

    val previous: PairingPage? =
        when {
            isPairing -> null
            page == PairingPage.Welcome -> null
            page == PairingPage.Computer ->
                if (adding || notice != null) null else PairingPage.Welcome
            else -> PairingPage.Computer
        }

    BackHandler(enabled = previous != null) { previous?.let { page = it } }

    Column(Modifier.fillMaxSize().testTag("pairing-screen")) {
        if (adding && onClose != null) {
            SheetHeader(
                "Add a computer",
                { if (previous != null) page = previous else onClose() },
                label = if (previous == null && targetHostName != null) "Close" else "Back",
                navigationModifier =
                    Modifier.testTag(if (previous == null) "add-computer-back" else "pairing-back"),
            )
        }
        Box(Modifier.fillMaxSize()) {
            LaunchGround(Modifier.fillMaxSize())
            if (isPairing) {
                PairingProgress(state, onCancel, offline)
            } else {
                AnimatedContent(
                    targetState = page,
                    transitionSpec = {
                        if (reducedMotion) fadeIn(tween(0)) togetherWith fadeOut(tween(0))
                        else fadeIn(tween(260)) togetherWith fadeOut(tween(200))
                    },
                    label = "Pairing wizard page",
                ) { current ->
                    when (current) {
                        PairingPage.Welcome ->
                            PairingWelcome(
                                reducedMotion = reducedMotion,
                                onNext = { page = PairingPage.Computer },
                            )
                        PairingPage.Computer ->
                            PairingComputerStep(
                                notice = if (adding) null else notice,
                                hostName = targetHostName,
                                reducedMotion = reducedMotion,
                                onNext = {
                                    // Back from making a code: take whatever the camera sees, even
                                    // the
                                    // last one.
                                    entry.resetScans()
                                    page = PairingPage.Scan
                                },
                            )
                        PairingPage.Scan ->
                            PairingScanStep(
                                entry = entry,
                                failed = state as? AppModel.PairingState.Failed,
                                isActive = { page == PairingPage.Scan },
                                isBusy = isBusy,
                                onPair = onPair,
                                openSettings = openSettings,
                                readClipboard = readClipboard,
                            )
                    }
                }
            }

            // Top navigation chrome over the navy/camera background.
            if (!adding && previous != null) {
                Box(
                    Modifier.fillMaxWidth()
                        .statusBarsPadding()
                        .heightIn(min = RiverPilotMetrics.topBarHeight)
                        .padding(horizontal = 12.dp)
                ) {
                    LaunchBackButton(
                        onClick = { page = previous },
                        modifier = Modifier.align(Alignment.CenterStart).testTag("pairing-back"),
                    )
                }
            }
        }
    }
}

/** Dedicated "Add a computer" flow pushed from Settings or an unpaired thread. */
@Composable
internal fun AddComputerScreen(model: AppModel, onBack: () -> Unit) {
    PairingScreen(
        model = model,
        adding = true,
        targetHostName = model.pairingTarget?.hostName,
        onClose = onBack,
    )
}

/** The first thing a new user sees: whose app this is, what it is for, and one way on. */
@Composable
private fun PairingWelcome(reducedMotion: Boolean, onNext: () -> Unit) {
    var arrived by remember { mutableStateOf(reducedMotion) }
    LaunchedEffect(Unit) { arrived = true }
    val scale by
        animateFloatAsState(
            targetValue = if (arrived || reducedMotion) 1f else 0.86f,
            animationSpec = spring(dampingRatio = 0.72f, stiffness = Spring.StiffnessLow),
            label = "Welcome icon scale",
        )
    val iconAlpha by
        animateFloatAsState(
            targetValue = if (arrived || reducedMotion) 1f else 0f,
            animationSpec = tween(420),
            label = "Welcome icon alpha",
        )
    // Cap visual headline size at 60dp without applying fontScale twice.
    val fontScale = LocalDensity.current.fontScale.coerceAtLeast(0.5f)
    val headlineSize = 46f.coerceAtMost(60f / fontScale).sp

    LaunchPage(
        stage = {
            Box(
                Modifier.fillMaxSize().clearAndSetSemantics {},
                contentAlignment = Alignment.Center,
            ) {
                WelcomeMark(
                    Modifier.size(96.dp).graphicsLayer {
                        scaleX = scale
                        scaleY = scale
                        alpha = iconAlpha
                    }
                )
            }
        },
        foot = {
            Text(
                "Welcome to\nRiver Pilot",
                modifier =
                    Modifier.testTag("pairing-welcome").semantics {
                        heading()
                        contentDescription = "Welcome to River Pilot"
                    },
                style =
                    TextStyle(
                        brush = LaunchTheme.headlineBrush,
                        fontSize = headlineSize,
                        lineHeight = (headlineSize.value * 1.12f).sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = (-1.6).sp,
                    ),
            )
            Spacer(Modifier.height(10.dp))
            LaunchBody(
                "Your agents keep working on your computer. Answer them, steer them and start new work from here."
            )
            Spacer(Modifier.height(26.dp))
            LaunchPrimaryButton(
                label = "Connect your computer",
                onClick = onNext,
                modifier = Modifier.fillMaxWidth().testTag("pairing-start"),
            )
        },
    )
}

/** River Pilot's mark on a clear-glass tile, matching iOS's 96dp `WelcomeMark`. */
@Composable
private fun WelcomeMark(modifier: Modifier = Modifier) {
    val shape = RoundedCornerShape(26.dp)
    Box(
        modifier
            .shadow(
                elevation = 18.dp,
                shape = shape,
                clip = false,
                ambientColor = Color.Black.copy(alpha = 0.25f),
                spotColor = Color.Black.copy(alpha = 0.25f),
            )
            .clip(shape)
            .background(
                Brush.verticalGradient(
                    colors =
                        listOf(Color.White.copy(alpha = 0.19f), Color.White.copy(alpha = 0.11f))
                )
            )
            .border(
                1.dp,
                Brush.verticalGradient(
                    colors =
                        listOf(Color.White.copy(alpha = 0.42f), Color.White.copy(alpha = 0.18f))
                ),
                shape,
            ),
        contentAlignment = Alignment.Center,
    ) {
        Icon(
            painter = painterResource(R.drawable.ic_river_pilot_mark),
            contentDescription = null,
            tint = Color.White,
            modifier = Modifier.size(61.dp),
        )
    }
}

/**
 * Step 1: where to click on the computer, acted out on a toy of its River Pilot, with the click of
 * the moment in large words beneath.
 */
@Composable
private fun PairingComputerStep(
    notice: String?,
    hostName: String?,
    reducedMotion: Boolean,
    onNext: () -> Unit,
) {
    var beat by remember { mutableStateOf(PairingDemoBeat.Start) }
    val computer = hostName ?: "your computer"
    val accessibilityLarge = LocalDensity.current.fontScale >= 1.5f

    LaunchedEffect(reducedMotion) {
        while (true) {
            delay(if (reducedMotion) 3_000L else beat.pauseMillis)
            beat =
                if (reducedMotion) {
                    if (beat == PairingDemoBeat.Phones) PairingDemoBeat.Code
                    else PairingDemoBeat.Phones
                } else {
                    beat.next
                }
        }
    }

    LaunchPage(
        stage = {
            if (accessibilityLarge) {
                Column(
                    Modifier.fillMaxSize()
                        .verticalScroll(rememberScrollState())
                        .padding(horizontal = 26.dp, vertical = 16.dp),
                    verticalArrangement = Arrangement.spacedBy(24.dp),
                ) {
                    ComputerStepWords(step = 1, computer = computer)
                    ComputerStepWords(step = 2, computer = computer)
                }
            } else {
                PairingDesktopDemo(
                    beat = beat,
                    modifier = Modifier.absolutePadding(right = 24.dp, top = 14.dp, bottom = 26.dp),
                )
            }
        },
        foot = {
            if (notice != null) {
                Row(
                    Modifier.padding(bottom = 16.dp),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.Top,
                ) {
                    Icon(
                        Icons.Filled.Warning,
                        contentDescription = null,
                        tint = LaunchTheme.ink,
                        modifier = Modifier.padding(top = 2.dp).size(18.dp),
                    )
                    Text(
                        notice,
                        modifier = Modifier.testTag("pairing-notice"),
                        style = MaterialTheme.typography.bodyMedium,
                        color = LaunchTheme.ink,
                    )
                }
            }
            if (!accessibilityLarge) {
                Row(
                    Modifier.padding(bottom = 16.dp).clearAndSetSemantics {},
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    for (step in 1..2) {
                        Spacer(
                            Modifier.size(width = 26.dp, height = 4.dp)
                                .background(
                                    LaunchTheme.ink.copy(
                                        alpha = if (step <= beat.step) 1f else 0.28f
                                    ),
                                    CircleShape,
                                )
                        )
                    }
                }
                // Both keep their room, so nothing moves as they take turns.
                val spoken = "On $computer: ${computerStepTitle(1)}. Then: ${computerStepTitle(2)}."
                Box(
                    Modifier.fillMaxWidth().semantics(mergeDescendants = true) {
                        contentDescription = spoken
                    }
                ) {
                    for (step in 1..2) {
                        Box(Modifier.alpha(if (step == beat.step) 1f else 0f)) {
                            ComputerStepWords(step = step, computer = computer)
                        }
                    }
                }
            }
            Spacer(Modifier.height(24.dp))
            LaunchPrimaryButton(
                label = "I see the code",
                onClick = onNext,
                modifier = Modifier.fillMaxWidth().testTag("pairing-next"),
            )
        },
    )
}

private fun computerStepTitle(step: Int): String =
    if (step == 1) "Click the phone icon" else "Click Pair a phone"

@Composable
private fun ComputerStepWords(step: Int, computer: String) {
    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        LaunchHeading(computerStepTitle(step))
        LaunchBody(
            if (step == 1)
                "At the top right of River Pilot on $computer. No icon? Open Settings, then Phones."
            else "A QR code appears on the screen."
        )
    }
}

/**
 * Step 2: the camera over the whole screen, reading the code as soon as it is in view, or the link
 * pasted where there is no camera to use or when the user chooses to paste.
 */
@Composable
private fun PairingScanStep(
    entry: PairingEntryState,
    failed: AppModel.PairingState.Failed?,
    isActive: () -> Boolean,
    isBusy: () -> Boolean,
    onPair: (String) -> Unit,
    openSettings: () -> Unit,
    readClipboard: () -> String?,
) {
    val haptics = LocalHapticFeedback.current
    val camera = rememberPairingCameraState()
    var wrongCode by remember { mutableStateOf(false) }
    var containerBounds by remember { mutableStateOf<androidx.compose.ui.geometry.Rect?>(null) }
    var finderBounds by remember { mutableStateOf<androidx.compose.ui.geometry.Rect?>(null) }

    val hasCamera = camera == PairingCameraState.Ready || camera == PairingCameraState.Asking
    // The camera is off while a link is pasted or while this page is exiting, so a code in view
    // never overrides pasting or fires after Back.
    val scanning = hasCamera && !entry.typing
    val busy = isBusy()
    val scannerRunning = isActive() && scanning && !busy

    val framingRect =
        remember(containerBounds, finderBounds) {
            val host = containerBounds ?: return@remember null
            val finder = finderBounds ?: return@remember null
            val left = (finder.left - host.left).roundToInt()
            val top = (finder.top - host.top).roundToInt()
            val right = (finder.right - host.left).roundToInt()
            val bottom = (finder.bottom - host.top).roundToInt()
            if (right > left && bottom > top) Rect(left, top, right, bottom) else null
        }

    fun take(text: String) {
        // Re-check live wizard page, entry.typing, and model state so a queued decode callback
        // arriving right after switching to Paste or leaving Scan can never initiate pairing.
        if (!isActive() || entry.typing || !hasCamera || isBusy()) return
        when (val reading = entry.readScan(text)) {
            is PairingScans.Reading.Link -> {
                wrongCode = false
                haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                onPair(reading.value)
            }
            PairingScans.Reading.NotPairing -> wrongCode = true
            PairingScans.Reading.Seen -> Unit
        }
    }

    Box(Modifier.fillMaxSize().onGloballyPositioned { containerBounds = it.boundsInRoot() }) {
        if (scanning) {
            Box(Modifier.fillMaxSize().background(Color.Black))
            if (camera == PairingCameraState.Ready) {
                PairingCameraPreview(
                    running = scannerRunning,
                    onCode = ::take,
                    modifier =
                        Modifier.fillMaxSize().testTag("pairing-scanner").semantics {
                            contentDescription = "Camera. Point it at the QR code on your computer."
                        },
                    framingRect = framingRect,
                )
            }
            // Top & bottom dark scrim so chrome and footer text stay readable over live camera.
            Box(
                Modifier.fillMaxSize()
                    .background(
                        Brush.verticalGradient(
                            0f to Color.Black.copy(alpha = 0.55f),
                            0.2f to Color.Transparent,
                            0.58f to Color.Transparent,
                            0.86f to Color.Black.copy(alpha = 0.85f),
                        )
                    )
                    .clearAndSetSemantics {}
            )
        }
        LaunchPage(
            stage = {
                if (scanning) {
                    Box(
                        Modifier.fillMaxSize().clearAndSetSemantics {},
                        contentAlignment = Alignment.Center,
                    ) {
                        FinderCorners(
                            Modifier.padding(24.dp)
                                .widthIn(max = 268.dp)
                                .fillMaxWidth()
                                .aspectRatio(1f)
                                .onGloballyPositioned { finderBounds = it.boundsInRoot() }
                        )
                    }
                } else {
                    Spacer(Modifier.fillMaxSize().clearAndSetSemantics {})
                }
            },
            foot = {
                val title =
                    when {
                        failed != null -> "That didn’t work"
                        !scanning -> "Paste the link"
                        else -> "Point at the code"
                    }
                LaunchHeading(title, modifier = Modifier.testTag("pairing-scan-title"))
                when {
                    failed != null -> {
                        Row(
                            Modifier.padding(top = 10.dp),
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                            verticalAlignment = Alignment.Top,
                        ) {
                            Icon(
                                Icons.Filled.Warning,
                                contentDescription = null,
                                tint = LaunchTheme.ink,
                                modifier = Modifier.padding(top = 2.dp).size(18.dp),
                            )
                            Text(
                                failed.reason,
                                modifier = Modifier.testTag("pairing-error"),
                                style = MaterialTheme.typography.bodyLarge,
                                color = LaunchTheme.ink,
                            )
                        }
                    }
                    camera == PairingCameraState.Refused -> {
                        Spacer(Modifier.height(8.dp))
                        LaunchBody(
                            "River Pilot can’t use the camera. Allow it in this phone’s Settings, or paste the link shown with the code."
                        )
                    }
                    camera == PairingCameraState.Missing -> {
                        Spacer(Modifier.height(8.dp))
                        LaunchBody("There is no camera here. Copy the link shown with the code.")
                    }
                    !entry.typing -> {
                        Spacer(Modifier.height(8.dp))
                        LaunchBody(
                            if (wrongCode) "That isn’t a River Pilot pairing code."
                            else "It’s on your computer’s screen, under Pair a phone.",
                            modifier = Modifier.testTag("pairing-scan-hint"),
                        )
                    }
                }

                if (camera == PairingCameraState.Ready && scanning && entry.holdsLink) {
                    Spacer(Modifier.height(20.dp))
                    // A failed or cancelled code still in view must not start over by itself.
                    LaunchGlassButton(
                        label = "Scan the same code again",
                        onClick = { entry.resetScans() },
                        modifier = Modifier.fillMaxWidth().testTag("pairing-rescan"),
                    )
                }

                if (camera == PairingCameraState.Refused) {
                    Spacer(Modifier.height(20.dp))
                    LaunchGlassButton(
                        label = "Open Settings",
                        onClick = openSettings,
                        modifier = Modifier.fillMaxWidth().testTag("pairing-open-settings"),
                    )
                }

                if (!scanning) {
                    Spacer(Modifier.height(20.dp))
                    PairingLinkForm(
                        link = entry.link,
                        onLinkChange = { entry.link = it },
                        busy = busy,
                        onConnect = { onPair(entry.link) },
                        readClipboard = readClipboard,
                    )
                    if (hasCamera) {
                        Spacer(Modifier.height(12.dp))
                        LaunchGlassButton(
                            label = "Scan the code instead",
                            onClick = {
                                entry.resetScans()
                                entry.typing = false
                            },
                            modifier = Modifier.fillMaxWidth().testTag("pairing-use-camera"),
                        )
                    }
                } else {
                    Spacer(Modifier.height(20.dp))
                    LaunchGlassButton(
                        label = "Paste a link instead",
                        onClick = { entry.typing = true },
                        modifier = Modifier.fillMaxWidth().testTag("pairing-use-link"),
                    )
                }
            },
        )
    }
}

@Composable
private fun PairingLinkForm(
    link: String,
    onLinkChange: (String) -> Unit,
    busy: Boolean,
    onConnect: () -> Unit,
    readClipboard: () -> String?,
) {
    val stacked = LocalDensity.current.fontScale >= 1.5f
    val fieldShape = RoundedCornerShape(12.dp)

    fun pasteFromClipboard() {
        val pasted = readClipboard()
        if (!pasted.isNullOrEmpty()) onLinkChange(pasted)
    }

    Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(14.dp)) {
        BasicTextField(
            value = link,
            onValueChange = onLinkChange,
            enabled = !busy,
            maxLines = 4,
            textStyle =
                MaterialTheme.typography.bodySmall.copy(
                    fontFamily = FontFamily.Monospace,
                    color = LaunchTheme.ink,
                ),
            cursorBrush = SolidColor(LaunchTheme.ink),
            modifier =
                Modifier.fillMaxWidth()
                    .heightIn(min = 52.dp)
                    .background(Color.Black.copy(alpha = 0.35f), fieldShape)
                    .border(1.dp, Color.White.copy(alpha = 0.3f), fieldShape)
                    .padding(16.dp)
                    .testTag("pairing-link")
                    .semantics { contentDescription = "Pairing link" },
            decorationBox = { inner ->
                Box(contentAlignment = Alignment.CenterStart) {
                    if (link.isEmpty()) {
                        Text(
                            "river-pilot://pair…",
                            style =
                                MaterialTheme.typography.bodySmall.copy(
                                    fontFamily = FontFamily.Monospace,
                                    color = LaunchTheme.muted.copy(alpha = 0.65f),
                                ),
                            modifier = Modifier.clearAndSetSemantics {},
                        )
                    }
                    inner()
                }
            },
        )
        // Equal size side by side; stacked where font scaling is large.
        if (stacked) {
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                LaunchPasteButton(
                    enabled = !busy,
                    onClick = ::pasteFromClipboard,
                    modifier = Modifier.fillMaxWidth().testTag("pairing-paste"),
                )
                LaunchPrimaryButton(
                    label = "Connect",
                    enabled = link.isNotBlank() && !busy,
                    onClick = onConnect,
                    modifier = Modifier.fillMaxWidth().testTag("pairing-connect"),
                )
            }
        } else {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                LaunchPasteButton(
                    enabled = !busy,
                    onClick = ::pasteFromClipboard,
                    modifier = Modifier.weight(1f).testTag("pairing-paste"),
                )
                LaunchPrimaryButton(
                    label = "Connect",
                    enabled = link.isNotBlank() && !busy,
                    onClick = onConnect,
                    modifier = Modifier.weight(1f).testTag("pairing-connect"),
                )
            }
        }
    }
}

/**
 * An attempt under way, in the steps' place: connecting, then the six digits, under the question
 * the computer asks with the same ones.
 */
@Composable
private fun PairingProgress(
    state: AppModel.PairingState.Pairing,
    onCancel: () -> Unit,
    offline: @Composable () -> Unit,
) {
    val density = LocalDensity.current
    val accessibilityLarge = density.fontScale >= 1.5f
    val digits = state.digits
    val shownDigits = digits?.let(::formatPairingDigits)
    // Scale with fontScale up to an 80dp visual cap without applying fontScale twice.
    val maxFigureSp = 64f.coerceAtMost(80f / density.fontScale.coerceAtLeast(0.5f))

    LaunchPage(
        stage = {
            if (accessibilityLarge) {
                Spacer(Modifier.fillMaxSize().clearAndSetSemantics {})
            } else {
                PairingDesktopDemo(
                    beat = PairingDemoBeat.Code,
                    asking = digits != null,
                    modifier = Modifier.absolutePadding(right = 24.dp, top = 14.dp, bottom = 26.dp),
                )
            }
        },
        foot = {
            if (digits == null) {
                Row(
                    Modifier.fillMaxWidth().testTag("pairing-progress").semantics(
                        mergeDescendants = true
                    ) {},
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(14.dp),
                ) {
                    CircularProgressIndicator(
                        modifier = Modifier.size(26.dp),
                        strokeWidth = 2.5.dp,
                        color = LaunchTheme.ink,
                    )
                    LaunchHeading("Connecting to ${state.name}…")
                }
                Spacer(Modifier.height(12.dp))
                offline()
            } else {
                Column(Modifier.fillMaxWidth().testTag("pairing-confirm")) {
                    LaunchBody(
                        "${state.name} should show these digits. Choose Allow there only if they match.",
                        modifier = Modifier.testTag("pairing-approval"),
                    )
                    Spacer(Modifier.height(8.dp))
                    FittingDigitsText(
                        shown = shownDigits ?: digits,
                        spoken = spokenPairingDigits(digits),
                        maxFontSizeSp = maxFigureSp,
                        modifier = Modifier.fillMaxWidth(),
                    )
                }
            }
            Spacer(Modifier.height(22.dp))
            LaunchGlassButton(
                label = "Cancel",
                onClick = onCancel,
                modifier = Modifier.fillMaxWidth().testTag("pairing-cancel"),
            )
        },
    )
}

/**
 * Draws the 6 confirmation digits on one line, shrinking font size to fit the available width so
 * narrow screens and large accessibility text scales never clip a digit.
 */
@Composable
private fun FittingDigitsText(
    shown: String,
    spoken: String,
    maxFontSizeSp: Float,
    modifier: Modifier = Modifier,
) {
    val maxSp = maxFontSizeSp.coerceAtLeast(16f).sp
    BasicText(
        text = shown,
        modifier =
            modifier.testTag("pairing-digits").semantics {
                // Read digit by digit, not as two numbers.
                contentDescription = spoken
            },
        style =
            TextStyle(
                fontSize = maxSp,
                fontWeight = FontWeight.SemiBold,
                fontFamily = FontFamily.Monospace,
                letterSpacing = (-2).sp,
                color = LaunchTheme.ink,
            ),
        maxLines = 1,
        softWrap = false,
        autoSize = TextAutoSize.StepBased(minFontSize = 14.sp, maxFontSize = maxSp, stepSize = 1.sp),
    )
}

/**
 * The hosted sign-in card's ground: navy opening into blue on a 135-degree line, its monogram tiled
 * and fading in toward the bottom-right corner.
 */
@Composable
private fun LaunchGround(modifier: Modifier = Modifier) {
    val monogram = painterResource(R.drawable.ic_monogram)
    Canvas(modifier.clearAndSetSemantics {}) {
        val half = (size.width + size.height) / 4f
        val midX = size.width / 2f
        val midY = size.height / 2f
        val start = Offset(midX - half, midY - half)
        val end = Offset(midX + half, midY + half)
        drawRect(
            brush = Brush.linearGradient(colors = LaunchTheme.ground, start = start, end = end),
            size = size,
        )
        val stepX = 20.dp.toPx()
        val stepY = 16.105.dp.toPx()
        val markW = 15.dp.toPx()
        val markH = 10.125.dp.toPx()
        val markSize = Size(markW, markH)
        val tint = ColorFilter.tint(LaunchTheme.mark)
        val span = (4f * half).coerceAtLeast(1f)

        var row = 0
        var y = 3.dp.toPx()
        while (y < size.height) {
            var x = if (row % 2 == 0) 2.5.dp.toPx() else (-7.5).dp.toPx()
            while (x < size.width) {
                val along = ((x - start.x) + (y - start.y)) / span
                val shown = ((along - 0.42f) / 0.53f).coerceIn(0f, 1f)
                if (shown > 0f) {
                    translate(left = x, top = y) {
                        with(monogram) {
                            draw(size = markSize, alpha = 0.14f * shown, colorFilter = tint)
                        }
                    }
                }
                x += stepX
            }
            y += stepY
            row += 1
        }
    }
}

/** A page of the wizard: a picture in whatever room the words and controls leave it. */
@Composable
private fun LaunchPage(stage: @Composable () -> Unit, foot: @Composable ColumnScope.() -> Unit) {
    Column(
        Modifier.fillMaxSize()
            .statusBarsPadding()
            .padding(top = RiverPilotMetrics.topBarHeight)
            .navigationBarsPadding()
            .imePadding()
    ) {
        Box(Modifier.weight(1f).fillMaxWidth()) { stage() }
        Column(
            Modifier.fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 26.dp)
                .padding(bottom = 12.dp),
            horizontalAlignment = Alignment.Start,
            content = foot,
        )
    }
}

@Composable
private fun LaunchHeading(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier = modifier.semantics { heading() },
        style =
            MaterialTheme.typography.headlineLarge.copy(
                fontWeight = FontWeight.Bold,
                letterSpacing = (-0.6).sp,
            ),
        color = LaunchTheme.ink,
    )
}

@Composable
private fun LaunchBody(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier = modifier,
        style = MaterialTheme.typography.bodyLarge,
        color = LaunchTheme.muted,
    )
}

/** The primary way on: white capsule on the navy, matching iOS's 54dp height. */
@Composable
private fun LaunchPrimaryButton(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.heightIn(min = 54.dp),
        shape = CircleShape,
        contentPadding = PaddingValues(horizontal = 20.dp, vertical = 14.dp),
        colors =
            ButtonDefaults.buttonColors(
                containerColor = Color.White,
                contentColor = LaunchTheme.ground[0],
                disabledContainerColor = Color.White.copy(alpha = 0.4f),
                disabledContentColor = LaunchTheme.ground[0].copy(alpha = 0.6f),
            ),
    ) {
        Text(label, style = MaterialTheme.typography.titleMedium, maxLines = 1)
    }
}

/** Equal-sized Paste button beside Connect, matching iOS's `LaunchPasteButton`. */
@Composable
private fun LaunchPasteButton(
    enabled: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    Button(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier.heightIn(min = 54.dp),
        shape = CircleShape,
        contentPadding = PaddingValues(horizontal = 20.dp, vertical = 14.dp),
        colors =
            ButtonDefaults.buttonColors(
                containerColor = LaunchTheme.pasteBackground,
                contentColor = Color.White,
                disabledContainerColor = LaunchTheme.pasteBackground.copy(alpha = 0.45f),
                disabledContentColor = Color.White.copy(alpha = 0.6f),
            ),
    ) {
        Row(
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.Center,
        ) {
            PasteClipboardIcon(
                color = if (enabled) Color.White else Color.White.copy(alpha = 0.6f),
                modifier = Modifier.size(16.dp),
            )
            Spacer(Modifier.width(7.dp))
            Text("Paste", style = MaterialTheme.typography.titleMedium, maxLines = 1)
        }
    }
}

/** Floating circular translucent glass back button over the launch ground or live camera. */
@Composable
private fun LaunchBackButton(onClick: () -> Unit, modifier: Modifier = Modifier) {
    IconButton(onClick = onClick, modifier = modifier) {
        Box(
            Modifier.size(40.dp)
                .clip(CircleShape)
                .background(LaunchTheme.glassFill)
                .border(1.dp, LaunchTheme.glassBorder, CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                Icons.AutoMirrored.Filled.ArrowBack,
                contentDescription = stringResource(R.string.inbox_back),
                tint = LaunchTheme.ink,
                modifier = Modifier.size(20.dp),
            )
        }
    }
}

/** Crisp clipboard outline icon for [LaunchPasteButton], matching iOS's `UIPasteControl`. */
@Composable
private fun PasteClipboardIcon(color: Color, modifier: Modifier = Modifier) {
    Canvas(modifier) {
        val stroke = 1.4.dp.toPx()
        val inset = stroke / 2f
        val boardTop = size.height * 0.16f
        val boardLeft = size.width * 0.14f
        val boardRight = size.width * 0.86f
        val boardBottom = size.height - inset
        drawRoundRect(
            color = color,
            topLeft = Offset(boardLeft, boardTop),
            size = Size(boardRight - boardLeft, boardBottom - boardTop),
            cornerRadius = CornerRadius(2.dp.toPx()),
            style = Stroke(stroke),
        )
        val clipW = size.width * 0.34f
        val clipH = size.height * 0.18f
        drawRoundRect(
            color = color,
            topLeft = Offset((size.width - clipW) / 2f, inset),
            size = Size(clipW, clipH),
            cornerRadius = CornerRadius(1.2.dp.toPx()),
            style = Stroke(stroke),
        )
    }
}

/** Secondary action in translucent glass on the navy or camera feed. */
@Composable
private fun LaunchGlassButton(
    label: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
) {
    Surface(
        modifier =
            modifier
                .heightIn(min = 52.dp)
                .clip(CircleShape)
                .border(1.dp, LaunchTheme.glassBorder, CircleShape)
                .clickable(enabled = enabled, role = Role.Button, onClick = onClick),
        shape = CircleShape,
        color = LaunchTheme.glassFill,
        contentColor = LaunchTheme.ink.copy(alpha = if (enabled) 1f else 0.5f),
    ) {
        Box(
            Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 14.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(label, style = MaterialTheme.typography.titleMedium, maxLines = 1)
        }
    }
}

/** The four rounded corners that frame the QR code in the scanner stage. */
@Composable
private fun FinderCorners(modifier: Modifier = Modifier) {
    Canvas(modifier) {
        val arm = size.minDimension * 0.19f
        val round = 20.dp.toPx()
        val stroke = 5.dp.toPx()
        val corners =
            listOf(
                Triple(0f, 0f, 1f to 1f),
                Triple(size.width, 0f, -1f to 1f),
                Triple(size.width, size.height, -1f to -1f),
                Triple(0f, size.height, 1f to -1f),
            )
        val path = Path()
        for ((x, y, dir) in corners) {
            val (dx, dy) = dir
            path.moveTo(x, y + dy * arm)
            path.lineTo(x, y + dy * round)
            path.quadraticTo(x, y, x + dx * round, y)
            path.lineTo(x + dx * arm, y)
        }
        drawPath(
            path,
            color = Color.White,
            style = Stroke(width = stroke, cap = StrokeCap.Round, join = StrokeJoin.Round),
        )
    }
}
