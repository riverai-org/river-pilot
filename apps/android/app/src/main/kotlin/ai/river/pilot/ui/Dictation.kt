package ai.river.pilot.ui

import ai.river.pilot.R
import android.Manifest.permission.RECORD_AUDIO
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager.PERMISSION_GRANTED
import android.os.Build
import android.os.Bundle
import android.os.LocaleList
import android.os.SystemClock
import android.speech.RecognitionListener
import android.speech.RecognitionSupport
import android.speech.RecognitionSupportCallback
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.annotation.RequiresApi
import androidx.compose.runtime.*
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import java.util.Locale
import kotlin.coroutines.resume
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withContext

private fun recognitionRequest(tag: String) =
    Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH).apply {
        putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
        putExtra(RecognizerIntent.EXTRA_LANGUAGE, tag)
        putExtra(RecognizerIntent.EXTRA_PARTIAL_RESULTS, true)
    }

/** The composer only needs gesture handling and presentation, not a recognizer. */
internal interface DictationControls {
    val ready: Boolean
    val unavailable: Boolean
    var doneTapAt: Long?
    var problem: Int?
    val session: Recording?

    fun begin(pressed: Boolean = false)

    fun canPress(context: Context): Boolean

    fun openSettings(context: Context)
}

internal interface Recording {
    val pressed: Boolean
    val finalText: String?
    val startedAt: Long?
    val finishing: Boolean
    val partial: String
    val level: Float
    val canFinish: Boolean
        get() = finalText != null || (startedAt != null && !finishing)

    fun release(held: Boolean)

    fun finish()

    fun cancel(message: Int? = null)
}

/** One listener per gesture. Destroyed recognizers can still deliver queued callbacks. */
internal class Dictation(
    private val support: MutableMap<String, String?>,
    private val locale: Locale,
    private val onStarted: () -> Unit = {},
) : DictationControls {
    override val ready
        get() = prepared != null

    override fun canPress(context: Context) =
        ContextCompat.checkSelfPermission(context, RECORD_AUDIO) == PERMISSION_GRANTED

    override fun openSettings(context: Context) {
        context.startActivity(
            Intent(
                android.provider.Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                android.net.Uri.fromParts("package", context.packageName, null),
            )
        )
    }

    override var doneTapAt: Long? = null
    var prepared by mutableStateOf<SpeechRecognizer?>(null)
    private val tag = locale.toLanguageTag()
    val canPrepare
        get() = tag !in support || support[tag] != null

    // Keep the slot collapsed while silently rechecking a previously missing language.
    override var unavailable by mutableStateOf(!canPrepare)
        private set

    private fun rememberSupport(installed: String?) {
        support[tag] = installed
        unavailable = installed == null
    }

    @RequiresApi(31)
    suspend fun prepare(context: Context) {
        if (
            tag !in support &&
                !withContext(Dispatchers.IO) {
                    SpeechRecognizer.isOnDeviceRecognitionAvailable(context)
                }
        )
            return rememberSupport(null)
        val speech =
            runCatching { SpeechRecognizer.createOnDeviceSpeechRecognizer(context) }.getOrNull()
                ?: return rememberSupport(null)
        // Don't put a tappable mic above Stop's future position until the first answer.
        try {
            if (tag !in support) {
                rememberSupport(
                    if (Build.VERSION.SDK_INT < 33) tag else speech.installedTag(locale, context)
                )
            }
            if (!unavailable) prepared = speech
        } finally {
            if (prepared !== speech) speech.destroy()
        }
    }

    override var problem by mutableStateOf<Int?>(null)
    override var session by mutableStateOf<Session?>(null)
        private set

    override fun begin(pressed: Boolean) {
        val speech = prepared ?: return
        val installed = support[tag] ?: return
        prepared = null
        problem = null
        session = Session(speech, installed, pressed)
    }

    inner class Session(
        private val speech: SpeechRecognizer,
        private val installed: String,
        pressed: Boolean,
    ) : RecognitionListener, Recording {
        override var pressed by mutableStateOf(pressed)
            private set

        private var acceptOnFinal = false

        private var segmentReady = false
        private var completed = ""
        override var finalText by mutableStateOf<String?>(null)
            private set

        override var startedAt by mutableStateOf<Long?>(null)
            private set

        override var finishing by mutableStateOf(false)
            private set

        override var partial by mutableStateOf("")
            private set

        // The meter samples this on the main thread. A missing callback must neither
        // stop the animation nor leave a stale loud reading on screen.
        private var levelAt = 0L
        private var holdMillis = 150L
        override var level = 0f
            get() = if (SystemClock.uptimeMillis() - levelAt < holdMillis) field else 0f
            private set

        private var append: ((String) -> Unit)? = null
        val listening
            get() = append != null && finalText == null

        fun listen(onFinal: (String) -> Unit) {
            append = onFinal
            runCatching { speech.setRecognitionListener(this) }
                .onSuccess { startSegment() }
                .onFailure { cancel(R.string.dictation_failed) }
        }

        private fun startSegment() {
            segmentReady = false
            finishing = false
            runCatching { speech.startListening(recognitionRequest(installed)) }
                .onFailure { onError(SpeechRecognizer.ERROR_CLIENT) }
        }

        override fun release(held: Boolean) {
            pressed = false
            if (held) finish()
        }

        override fun finish() {
            if (session !== this) return
            finalText?.let {
                return accept(it)
            }
            acceptOnFinal = true
            if (finishing) return
            if (startedAt == null) return cancel(R.string.dictation_not_ready)
            finishing = true
            runCatching { speech.stopListening() }
                .onFailure { onError(SpeechRecognizer.ERROR_CLIENT) }
        }

        override fun cancel(message: Int?) {
            if (session !== this) return
            session = null
            problem = message
            if (finalText == null) speech.destroy()
        }

        override fun onReadyForSpeech(params: Bundle?) {
            segmentReady = true
            if (startedAt == null) {
                startedAt = SystemClock.elapsedRealtime()
                if (session === this && listening) onStarted()
            }
        }

        override fun onBeginningOfSpeech() = onReadyForSpeech(null)

        override fun onRmsChanged(rmsdB: Float) {
            if (!rmsdB.isFinite()) return
            // Hold through the next expected sample with some room for jitter.
            val now = SystemClock.uptimeMillis()
            if (levelAt != 0L) {
                val gap = now - levelAt
                holdMillis = (gap + gap / 2).coerceIn(150L, 1200L)
            }
            levelAt = now
            level = ((rmsdB + 2f) / 12f).coerceIn(0f, 1f)
        }

        override fun onEndOfSpeech() {
            if (!pressed) finishing = true
        }

        private fun transcript(data: Bundle?) =
            data
                ?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)
                ?.firstOrNull()
                ?.trim()
                .orEmpty()

        private fun joined(words: String) =
            if (completed.isEmpty()) words else "$completed $words".trimEnd()

        override fun onPartialResults(partialResults: Bundle?) {
            onReadyForSpeech(null)
            partial = joined(transcript(partialResults))
        }

        override fun onResults(results: Bundle?) {
            if (session !== this || finalText != null) return
            val words = transcript(results)
            if (words.isEmpty()) return onError(SpeechRecognizer.ERROR_NO_MATCH)
            // Some recognizers deliver only the final result, with no ready or partial callback.
            onReadyForSpeech(null)
            completed = joined(words)
            // An ordinary pause ends an utterance on Android. Continue only for a finger
            // still holding the mic, and only after the previous request has terminated.
            if (pressed && !acceptOnFinal) {
                partial = completed
                startSegment()
            } else complete()
        }

        private fun complete() {
            finalText = completed
            speech.destroy()
            if (acceptOnFinal) accept(completed)
        }

        private fun accept(text: String) {
            cancel()
            append?.invoke(text)
        }

        override fun onError(error: Int) {
            if (session !== this || finalText != null) return
            val message =
                when (error) {
                    SpeechRecognizer.ERROR_INSUFFICIENT_PERMISSIONS -> R.string.dictation_permission
                    SpeechRecognizer.ERROR_NO_MATCH,
                    SpeechRecognizer.ERROR_SPEECH_TIMEOUT -> R.string.dictation_silent
                    SpeechRecognizer.ERROR_LANGUAGE_NOT_SUPPORTED,
                    SpeechRecognizer.ERROR_LANGUAGE_UNAVAILABLE -> {
                        rememberSupport(null)
                        R.string.dictation_unavailable
                    }
                    else -> R.string.dictation_failed
                }
            // Silence in a held recording is a pause. Never spin on failures before ready.
            if (message == R.string.dictation_silent && pressed && segmentReady && !acceptOnFinal)
                return startSegment()
            if (completed.isEmpty()) return cancel(message)
            complete()
            if (message != R.string.dictation_silent) problem = message
        }

        override fun onBufferReceived(buffer: ByteArray?) = Unit

        override fun onEvent(eventType: Int, params: Bundle?) = Unit
    }
}

@Composable
internal fun rememberDictation(
    support: MutableMap<String, String?>,
    onStarted: () -> Unit,
    onFinal: (String) -> Unit,
): Dictation? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val locale = LocalConfiguration.current.locales[0]
    val started by rememberUpdatedState(onStarted)
    val voice = remember(lifecycle, context, locale) { Dictation(support, locale) { started() } }
    BindDictation(voice, onFinal)
    return voice
}

// Read session state here, not in the transcript's composition scope.
@RequiresApi(31)
@Composable
private fun BindDictation(voice: Dictation, onFinal: (String) -> Unit) {
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val append by rememberUpdatedState(onFinal)
    val session = voice.session
    // Android requires the recognizer on the main thread. Prepare it and connect the
    // on-device service before a press. Neither discovery nor support checks capture audio.
    if (session == null && voice.prepared == null && voice.canPrepare) {
        LaunchedEffect(voice) { voice.prepare(context) }
    }
    DisposableEffect(voice) {
        val observer = LifecycleEventObserver { _, event ->
            // Android's own permission dialog pauses the activity before returning a result.
            val active = voice.session ?: return@LifecycleEventObserver
            if (
                active.finalText == null &&
                    (event == Lifecycle.Event.ON_STOP ||
                        event == Lifecycle.Event.ON_PAUSE && active.listening)
            )
                active.cancel()
        }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            voice.session?.cancel()
            voice.prepared?.destroy()
            voice.prepared = null
        }
    }
    if (session != null)
        key(session) {
            var granted by remember {
                mutableStateOf(
                    ContextCompat.checkSelfPermission(context, RECORD_AUDIO) == PERMISSION_GRANTED
                )
            }
            val permission =
                rememberLauncherForActivityResult(RequestPermission()) {
                    if (it) granted = true else session.cancel(R.string.dictation_permission)
                }
            val state by lifecycle.currentStateAsState()
            val focused = LocalWindowInfo.current.isWindowFocused
            LaunchedEffect(session) { if (!granted) permission.launch(RECORD_AUDIO) }
            LaunchedEffect(granted, state, focused) {
                if (!focused && session.listening) session.cancel()
                if (
                    granted &&
                        focused &&
                        state == Lifecycle.State.RESUMED &&
                        voice.session === session &&
                        session.finalText == null &&
                        !session.listening
                )
                    session.listen { text -> append(text) }
            }
        }
}

@RequiresApi(33)
private suspend fun SpeechRecognizer.installedTag(locale: Locale, context: Context): String? =
    suspendCancellableCoroutine { result ->
        // Some on-device providers can dictate but don't implement the support query.
        val requested = locale.toLanguageTag()
        fun answer(value: String?) {
            if (result.isActive) result.resume(value)
        }
        runCatching {
                checkRecognitionSupport(
                    recognitionRequest(requested),
                    context.mainExecutor,
                    object : RecognitionSupportCallback {
                        override fun onSupportResult(recognitionSupport: RecognitionSupport) {
                            val installed = recognitionSupport.installedOnDeviceLanguages
                            answer(
                                installed.firstOrNull { it.equals(requested, ignoreCase = true) }
                                    ?: installed.firstOrNull {
                                        LocaleList.matchesLanguageAndScript(
                                            locale,
                                            Locale.forLanguageTag(it),
                                        )
                                    }
                            )
                        }

                        override fun onError(error: Int) = answer(requested)
                    },
                )
            }
            .onFailure { answer(requested) }
    }
