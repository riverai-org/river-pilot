package ai.river.pilot.ui

import ai.river.pilot.R
import ai.river.pilot.kit.HostImage
import android.content.ContentResolver
import android.content.ContentValues
import android.graphics.Bitmap
import android.graphics.ImageDecoder
import android.graphics.drawable.AnimatedImageDrawable
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.MediaStore
import android.webkit.MimeTypeMap
import android.widget.ImageView
import androidx.activity.compose.LocalActivityResultRegistryOwner
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.RequiresApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.selection.DisableSelection
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Check
import androidx.compose.material.icons.filled.Close
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.painter.Painter
import androidx.compose.ui.graphics.vector.rememberVectorPainter
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.SavedStateHandle
import androidx.lifecycle.ViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.currentStateAsState
import androidx.lifecycle.viewModelScope
import java.io.File
import java.nio.ByteBuffer
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

internal data class PictureTransform(val scale: Float = 1f, val offset: Offset = Offset.Zero) {
    fun change(
        view: IntSize,
        image: IntSize,
        focus: Offset,
        pan: Offset,
        zoom: Float,
    ): PictureTransform {
        val next = (scale * zoom).coerceIn(1f, 6f)
        if (next == 1f) return PictureTransform()
        val fit = minOf(view.width.toFloat() / image.width, view.height.toFloat() / image.height)
        val center = Offset(view.width / 2f, view.height / 2f)
        // Keep the point under the fingers stationary, then bound panning to the fitted image.
        val moved = offset + pan + (focus - center - offset) * (1f - next / scale)
        val dx = (image.width * fit * next / 2f - center.x).coerceAtLeast(0f)
        val dy = (image.height * fit * next / 2f - center.y).coerceAtLeast(0f)
        return PictureTransform(next, Offset(moved.x.coerceIn(-dx, dx), moved.y.coerceIn(-dy, dy)))
    }
}

@Composable
internal fun PictureViewer(
    bitmap: Bitmap?,
    label: String,
    filename: String,
    original: HostImage?,
    retry: (() -> Unit)? = null,
    onDismiss: () -> Unit,
) {
    Dialog(
        onDismissRequest = onDismiss,
        properties =
            DialogProperties(usePlatformDefaultWidth = false, decorFitsSystemWindows = false),
    ) {
        // This window inherits the selection of the message behind it, and Compose throws when a
        // long press or double tap starts a selection across two windows.
        DisableSelection {
            var controls by remember { mutableStateOf(true) }
            Box(
                Modifier.fillMaxSize().background(Color.Black).testTag("picture-whole").semantics(
                    mergeDescendants = true
                ) {
                    if (bitmap != null) contentDescription = label
                },
                contentAlignment = Alignment.Center,
            ) {
                if (bitmap != null) {
                    ZoomablePicture(bitmap, original) { controls = !controls }
                } else if (retry == null) CircularProgressIndicator(color = Color.White)
                val saveScope = rememberCoroutineScope()
                val saveStatus = remember(original) { mutableStateOf(SaveStatus.Idle) }
                if (controls || retry != null) {
                    Row(
                        Modifier.align(Alignment.TopEnd).safeDrawingPadding().padding(16.dp),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        if (original != null)
                            SavePictureButton(original, filename, saveScope, saveStatus)
                        PictureButton(
                            rememberVectorPainter(Icons.Filled.Close),
                            stringResource(R.string.picture_close),
                            onClick = onDismiss,
                        )
                    }
                    Column(
                        Modifier.align(Alignment.BottomCenter)
                            .safeDrawingPadding()
                            .padding(horizontal = 24.dp, vertical = 18.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        if (retry != null)
                            TextButton(onClick = retry) {
                                Text(stringResource(R.string.picture_retry), color = Color.White)
                            }
                        if (saveStatus.value == SaveStatus.Failed)
                            Text(
                                stringResource(R.string.picture_save_failed),
                                Modifier.background(Color.Black).padding(8.dp).semantics {
                                    liveRegion = LiveRegionMode.Polite
                                },
                                color = Color.White,
                            )
                        Text(
                            label,
                            Modifier.background(Color.Black.copy(alpha = .6f), CircleShape)
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                            color = Color.White,
                            fontSize = 12.sp,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

internal fun supportsAnimation(mime: String): Boolean =
    when (mime.substringBefore(';').lowercase()) {
        "image/gif" -> true
        "image/webp" -> Build.VERSION.SDK_INT >= 28
        else -> false
    }

@RequiresApi(28)
internal fun decodeAnimation(original: HostImage, width: Int, height: Int): AnimatedImageDrawable? {
    val source = ImageDecoder.createSource(ByteBuffer.wrap(original.bytes))
    return ImageDecoder.decodeDrawable(source) { decoder, _, _ ->
        decoder.setTargetSize(width, height)
    } as? AnimatedImageDrawable
}

/**
 * Keep the sampled bitmap for sizing, accessibility and fallback. Each visible surface owns its own
 * native player so that closing the lightbox cannot stop the inline animation.
 */
@Composable
internal fun PictureImage(
    bitmap: Bitmap,
    original: HostImage?,
    contentDescription: String?,
    modifier: Modifier = Modifier,
    contentScale: ContentScale = ContentScale.Fit,
) {
    val poster = remember(bitmap) { bitmap.asImageBitmap() }
    if (original == null || !supportsAnimation(original.mediaType)) {
        Image(poster, contentDescription, modifier, contentScale = contentScale)
        return
    }
    val lifecycle by LocalLifecycleOwner.current.lifecycle.currentStateAsState()
    if (!lifecycle.isAtLeast(Lifecycle.State.RESUMED)) {
        Image(poster, contentDescription, modifier, contentScale = contentScale)
        return
    }
    key(original, bitmap) {
        val player by
            produceState<android.graphics.drawable.Drawable?>(null) {
                value =
                    withContext(Dispatchers.IO) {
                        try {
                            if (Build.VERSION.SDK_INT >= 28)
                                decodeAnimation(original, bitmap.width, bitmap.height)
                            else legacyGif(original.bytes)
                        } catch (failure: java.io.IOException) {
                            null
                        } catch (failure: IllegalArgumentException) {
                            null
                        }
                    }
            }
        Box(modifier, propagateMinConstraints = true) {
            Image(
                poster,
                contentDescription,
                Modifier.drawWithContent { if (player == null) drawContent() },
                contentScale = contentScale,
            )
            player?.let { drawable ->
                AndroidView(
                    modifier = Modifier.matchParentSize(),
                    factory = { context ->
                        ImageView(context).apply {
                            scaleType =
                                if (contentScale == ContentScale.Crop)
                                    ImageView.ScaleType.CENTER_CROP
                                else ImageView.ScaleType.FIT_CENTER
                            setImageDrawable(drawable)
                            (drawable as android.graphics.drawable.Animatable).start()
                        }
                    },
                    onRelease = { view ->
                        (view.drawable as? android.graphics.drawable.Animatable)?.stop()
                        view.setImageDrawable(null)
                    },
                )
            }
        }
    }
}

// Android 8 has no ImageDecoder. Movie cannot downsample, so never feed it an oversized GIF.
@Suppress("DEPRECATION")
private fun legacyGif(bytes: ByteArray): android.graphics.drawable.Drawable? {
    val bounds = android.graphics.BitmapFactory.Options().apply { inJustDecodeBounds = true }
    android.graphics.BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    if (bounds.outWidth !in 1..MAX_SIDE || bounds.outHeight !in 1..MAX_SIDE) return null
    val movie = android.graphics.Movie.decodeByteArray(bytes, 0, bytes.size) ?: return null
    val duration = movie.duration().takeIf { it > 0 } ?: return null
    return object : android.graphics.drawable.Drawable(), android.graphics.drawable.Animatable {
        private var started: Long? = null
        private val paint = android.graphics.Paint(android.graphics.Paint.FILTER_BITMAP_FLAG)

        override fun getIntrinsicWidth() = movie.width()

        override fun getIntrinsicHeight() = movie.height()

        override fun isRunning() = started != null

        override fun start() {
            started = android.os.SystemClock.uptimeMillis()
            invalidateSelf()
        }

        override fun stop() {
            started = null
        }

        override fun setAlpha(alpha: Int) {
            paint.alpha = alpha
        }

        override fun setColorFilter(filter: android.graphics.ColorFilter?) {
            paint.colorFilter = filter
        }

        override fun getOpacity() = android.graphics.PixelFormat.TRANSLUCENT

        override fun draw(canvas: android.graphics.Canvas) {
            val start = started ?: return
            movie.setTime(((android.os.SystemClock.uptimeMillis() - start) % duration).toInt())
            movie.draw(canvas, 0f, 0f, paint)
            invalidateSelf()
        }
    }
}

@Composable
private fun ZoomablePicture(bitmap: Bitmap, original: HostImage?, toggleControls: () -> Unit) {
    val dimensions = IntSize(bitmap.width, bitmap.height)
    val viewport = androidx.compose.ui.platform.LocalWindowInfo.current.containerSize
    var value by remember(bitmap, viewport) { mutableStateOf(PictureTransform()) }
    val toggle by rememberUpdatedState(toggleControls)
    val zoom =
        stringResource(if (value.scale > 1f) R.string.picture_reset else R.string.picture_zoom)
    PictureImage(
        bitmap,
        original,
        null,
        contentScale = ContentScale.Fit,
        modifier =
            Modifier.fillMaxSize()
                .semantics {
                    stateDescription = "${(value.scale * 100).toInt()}%"
                    customActions =
                        listOf(
                            CustomAccessibilityAction(zoom) {
                                value = PictureTransform(if (value.scale > 1f) 1f else 2.5f)
                                true
                            }
                        )
                }
                .pointerInput(bitmap, viewport) {
                    detectTapGestures(
                        onTap = { toggle() },
                        onDoubleTap = { tap ->
                            value =
                                if (value.scale > 1f) PictureTransform()
                                else value.change(size, dimensions, tap, Offset.Zero, 2.5f)
                        },
                    )
                }
                .pointerInput(bitmap, viewport) {
                    detectTransformGestures { focus, pan, zoomChange, _ ->
                        value = value.change(size, dimensions, focus, pan, zoomChange)
                    }
                }
                .graphicsLayer {
                    scaleX = value.scale
                    scaleY = value.scale
                    translationX = value.offset.x
                    translationY = value.offset.y
                },
    )
}

@Composable
private fun PictureButton(
    icon: Painter,
    label: String,
    enabled: Boolean = true,
    onClick: () -> Unit,
) {
    IconButton(
        onClick = onClick,
        enabled = enabled,
        modifier =
            Modifier.size(48.dp)
                .background(Color.Black.copy(alpha = .6f), CircleShape)
                .border(1.dp, Color.White.copy(alpha = .25f), CircleShape),
    ) {
        Icon(icon, label, Modifier.size(22.dp), tint = Color.White)
    }
}

internal fun pictureName(path: String, mime: String): String {
    val name =
        path
            .substringAfterLast('/')
            .substringAfterLast('\\')
            .filterNot { it.isISOControl() }
            .trim()
            .trim('.')
    val base = name.substringBeforeLast('.').take(96).ifBlank { "River Pilot" }
    val extension = MimeTypeMap.getSingleton().getExtensionFromMimeType(mime)
    return if (extension == null) base else "$base.$extension"
}

private fun writePicture(resolver: ContentResolver, uri: Uri, bytes: ByteArray) {
    checkNotNull(resolver.openOutputStream(uri, "wt")).use { it.write(bytes) }
}

@RequiresApi(29)
private fun savePicture(resolver: ContentResolver, filename: String, image: HostImage) {
    val values =
        ContentValues().apply {
            put(MediaStore.Images.Media.DISPLAY_NAME, filename)
            put(MediaStore.Images.Media.MIME_TYPE, image.mediaType)
            put(
                MediaStore.Images.Media.RELATIVE_PATH,
                "${Environment.DIRECTORY_PICTURES}/River Pilot",
            )
            put(MediaStore.Images.Media.IS_PENDING, 1)
        }
    val uri = checkNotNull(resolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values))
    try {
        writePicture(resolver, uri, image.bytes)
        values.clear()
        values.put(MediaStore.Images.Media.IS_PENDING, 0)
        check(resolver.update(uri, values, null, null) == 1)
    } catch (failure: Exception) {
        resolver.delete(uri, null, null)
        throw failure
    }
}

internal enum class SaveStatus {
    Idle,
    Saving,
    Saved,
    Failed,
}

// On Android 8–9 the process may die while the system picker is open. Stage the
// original privately before launching; only the file ID goes into the saved state.
internal class PictureExport(private val state: SavedStateHandle) : ViewModel() {
    private var feedback: MutableState<SaveStatus>? = null
    val pending: String?
        get() = state["pictureExport"]

    suspend fun prepare(
        directory: File,
        image: HostImage,
        status: MutableState<SaveStatus>,
        launch: () -> Unit,
    ) {
        if (pending != null || feedback != null) {
            status.value = SaveStatus.Failed
            return
        }
        val id = UUID.randomUUID().toString()
        val file = File(directory, id)
        feedback = status
        try {
            withContext(Dispatchers.IO) {
                check(directory.mkdirs() || directory.isDirectory)
                file.writeBytes(image.bytes)
            }
            state["pictureExport"] = id
            launch()
        } catch (failure: Exception) {
            state.remove<String>("pictureExport")
            feedback = null
            withContext(NonCancellable + Dispatchers.IO) { file.delete() }
            if (failure is CancellationException) throw failure
            status.value = SaveStatus.Failed
        }
    }

    fun complete(directory: File, resolver: ContentResolver, uri: Uri?) {
        val id = state.remove<String>("pictureExport") ?: return
        val status = feedback
        feedback = null
        viewModelScope.launch {
            val result =
                withContext(NonCancellable + Dispatchers.IO) {
                    val file = File(directory, id)
                    try {
                        if (uri == null) SaveStatus.Idle
                        else {
                            file.inputStream().use { input ->
                                checkNotNull(resolver.openOutputStream(uri, "wt")).use {
                                    input.copyTo(it)
                                }
                            }
                            SaveStatus.Saved
                        }
                    } catch (failure: Exception) {
                        SaveStatus.Failed
                    } finally {
                        file.delete()
                    }
                }
            status?.value = result
        }
    }
}

internal typealias PicturePicker = (HostImage, String, MutableState<SaveStatus>) -> Unit

internal val LocalPicturePicker = staticCompositionLocalOf<PicturePicker?> { null }

@Composable
internal fun rememberPicturePicker(): PicturePicker? {
    if (Build.VERSION.SDK_INT >= 29) return null
    val owner = LocalActivityResultRegistryOwner.current as? ViewModelStoreOwner ?: return null
    val export = remember(owner) { ViewModelProvider(owner)[PictureExport::class.java] }
    val context = LocalContext.current.applicationContext
    val directory = remember(context) { File(context.noBackupFilesDir, "pending-picture-exports") }
    val scope = rememberCoroutineScope()
    val launcher =
        rememberLauncherForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            export.complete(
                directory,
                context.contentResolver,
                if (it.resultCode == android.app.Activity.RESULT_OK) it.data?.data else null,
            )
        }
    return remember(export, launcher, context, scope, directory) {
        { image, name, status ->
            scope.launch {
                export.prepare(directory, image, status) {
                    launcher.launch(
                        ActivityResultContracts.CreateDocument(image.mediaType)
                            .createIntent(context, name)
                    )
                }
            }
            Unit
        }
    }
}

@Composable
private fun SavePictureButton(
    image: HostImage,
    path: String,
    scope: kotlinx.coroutines.CoroutineScope,
    status: MutableState<SaveStatus>,
) {
    val resolver = LocalContext.current.contentResolver
    val name = remember(path, image) { pictureName(path, image.mediaType) }
    var state by status
    val saving = state == SaveStatus.Saving
    val saved = state == SaveStatus.Saved
    val picker = LocalPicturePicker.current
    fun save() {
        if (state == SaveStatus.Saving || state == SaveStatus.Saved) return
        state = SaveStatus.Saving
        if (Build.VERSION.SDK_INT < 29) {
            if (picker != null) picker(image, name, status) else state = SaveStatus.Failed
            return
        }
        scope.launch {
            try {
                withContext(Dispatchers.IO) { savePicture(resolver, name, image) }
                state = SaveStatus.Saved
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                state = SaveStatus.Failed
            }
        }
    }
    val label =
        stringResource(
            when {
                saved -> R.string.picture_saved
                saving -> R.string.picture_saving
                else -> R.string.picture_save
            }
        )
    val icon =
        if (saved) rememberVectorPainter(Icons.Filled.Check)
        else painterResource(R.drawable.ic_save_picture)
    PictureButton(icon, label, enabled = !saving && !saved, onClick = ::save)
}
