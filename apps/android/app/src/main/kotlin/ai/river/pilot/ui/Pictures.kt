package ai.river.pilot.ui

import ai.river.pilot.DraftUploads
import ai.river.pilot.R
import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.AttachmentFileCategory
import ai.river.pilot.kit.AttachmentFilePreview
import ai.river.pilot.kit.HostImage
import ai.river.pilot.kit.TabularPreview
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.kit.extractLocalAttachmentPreview
import ai.river.pilot.kit.fileKind
import ai.river.pilot.kit.formatAttachmentSize
import ai.river.pilot.kit.formatVideoDuration
import ai.river.pilot.kit.parseTabularPreview
import ai.river.pilot.kit.tabularDelimiter
import ai.river.pilot.kit.visualCategory
import android.content.ComponentCallbacks2
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import android.widget.MediaController
import android.widget.VideoView
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Where a thread's pictures and attachment previews are read from: its host, and the folder a
 * relative path starts in. `cwd` is null for a thread the host sent only a title for.
 */
data class PictureSource(
    val store: ThreadStore,
    val host: String,
    val cwd: String?,
) {
    /**
     * Whether `path` can be read. One that starts in the thread's folder needs the folder: read
     * without it, the host would start from its own folder and return some other file. A path
     * from the root or the host's home needs none.
     */
    fun reads(path: String): Boolean = cwd != null || path.startsWith("/") || path == "~" || path.startsWith("~/")
}

/** The longest side a picture is decoded to; a larger one is sampled down as it is read. */
internal const val MAX_SIDE = 2048

private data class CachedFilePreview(
    val preview: ShownFilePreview,
    val etag: String?,
    val weight: Int,
)

internal sealed interface ShownFilePreview {
    data class PageBitmap(
        val bitmap: Bitmap,
        val size: Long?,
    ) : ShownFilePreview

    data class Video(
        val poster: Bitmap?,
        val durationMs: Long?,
        val width: Int?,
        val height: Int?,
        val size: Long,
    ) : ShownFilePreview

    data class Text(
        val text: String,
        val size: Long?,
    ) : ShownFilePreview

    data class Binary(
        val size: Long,
    ) : ShownFilePreview
}

/** Decoded pictures by host and path, so a row scrolled back into view does not read its picture again. */
private val pictures =
    object : LruCache<String, Picture.Ready>(24 * 1024 * 1024) {
        override fun sizeOf(key: String, value: Picture.Ready): Int =
            value.bitmap.byteCount + (value.original?.bytes?.size ?: 0)
    }

/** Bounded file previews by host and path (rendered PDF page 1, opening text lines, or byte count). */
private val filePreviews =
    object : LruCache<String, CachedFilePreview>(8 * 1024 * 1024) {
        override fun sizeOf(
            key: String,
            value: CachedFilePreview,
        ): Int = value.weight
    }

@Suppress("DEPRECATION")
internal fun trimPictureCache(level: Int) {
    when {
        level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND -> {
            pictures.evictAll()
            filePreviews.evictAll()
        }
        level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW -> {
            pictures.trimToSize(pictures.maxSize() / 2)
            filePreviews.trimToSize(filePreviews.maxSize() / 2)
        }
    }
}

internal fun clearPictureCache() {
    pictures.evictAll()
    filePreviews.evictAll()
}

internal fun primePickedAttachment(
    host: String,
    attachment: Attachment,
    bytes: ByteArray,
) {
    if (attachment.isImage) {
        decodePicture(bytes)?.let { pictures.put("$host\n\n${attachment.path}", it) }
        return
    }
    if (attachment.isVideo) {
        val shown = extractAndroidVideoBytesPreview(bytes) ?: return
        val weight = (shown.poster?.byteCount ?: 0) + 128
        filePreviews.put("$host\n\n${attachment.path}", CachedFilePreview(shown, null, weight))
        return
    }
    val local = extractLocalAttachmentPreview(bytes) ?: return
    val shown =
        when (local) {
            is AttachmentFilePreview.Text -> ShownFilePreview.Text(local.text, local.size)
            is AttachmentFilePreview.Binary -> ShownFilePreview.Binary(local.size)
            else -> return
        }
    val weight =
        when (shown) {
            is ShownFilePreview.Text -> shown.text.length * 2 + 64
            is ShownFilePreview.Binary -> 64
            is ShownFilePreview.Video -> (shown.poster?.byteCount ?: 0) + 128
            is ShownFilePreview.PageBitmap -> shown.bitmap.byteCount
        }
    filePreviews.put("$host\n\n${attachment.path}", CachedFilePreview(shown, null, weight))
}

internal fun primeVideoPreview(
    host: String,
    attachment: Attachment,
    posterBitmap: Bitmap?,
    durationMs: Long?,
    width: Int?,
    height: Int?,
    size: Long = 0L,
) {
    val shown =
        ShownFilePreview.Video(
            poster = posterBitmap,
            durationMs = durationMs,
            width = width,
            height = height,
            size = size,
        )
    val weight = (posterBitmap?.byteCount ?: 0) + 128
    filePreviews.put("$host\n\n${attachment.path}", CachedFilePreview(shown, null, weight))
}

private fun extractAndroidVideoFilePreview(file: java.io.File): ShownFilePreview.Video? {
    val retriever = android.media.MediaMetadataRetriever()
    return try {
        retriever.setDataSource(file.absolutePath)
        val durationMs =
            retriever
                .extractMetadata(android.media.MediaMetadataRetriever.METADATA_KEY_DURATION)
                ?.toLongOrNull()
                ?.takeIf { it > 0L }
        val metaW =
            retriever
                .extractMetadata(android.media.MediaMetadataRetriever.METADATA_KEY_VIDEO_WIDTH)
                ?.toIntOrNull()
                ?.takeIf { it > 0 }
        val metaH =
            retriever
                .extractMetadata(android.media.MediaMetadataRetriever.METADATA_KEY_VIDEO_HEIGHT)
                ?.toIntOrNull()
                ?.takeIf { it > 0 }
        val rotation =
            retriever
                .extractMetadata(android.media.MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)
                ?.toIntOrNull()
                ?: 0
        val rotated = rotation == 90 || rotation == 270
        val dispW = if (rotated) metaH else metaW
        val dispH = if (rotated) metaW else metaH
        val maxPosterSide = 360
        val poster =
            if (android.os.Build.VERSION.SDK_INT >= android.os.Build.VERSION_CODES.O_MR1) {
                if (dispW != null && dispH != null) {
                    val scale = minOf(1.0, maxPosterSide.toDouble() / maxOf(dispW, dispH).toDouble())
                    val dstW = (dispW * scale).toInt().coerceAtLeast(1)
                    val dstH = (dispH * scale).toInt().coerceAtLeast(1)
                    retriever.getScaledFrameAtTime(
                        0L,
                        android.media.MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
                        dstW,
                        dstH,
                    )
                } else {
                    retriever.getScaledFrameAtTime(
                        0L,
                        android.media.MediaMetadataRetriever.OPTION_CLOSEST_SYNC,
                        maxPosterSide,
                        maxPosterSide,
                    )
                }
            } else {
                null
            }
        ShownFilePreview.Video(
            poster = poster,
            durationMs = durationMs,
            width = dispW ?: poster?.width,
            height = dispH ?: poster?.height,
            size = file.length(),
        )
    } catch (_: Throwable) {
        null
    } finally {
        runCatching { retriever.release() }
    }
}

private fun extractAndroidVideoBytesPreview(bytes: ByteArray): ShownFilePreview.Video? {
    val temp =
        runCatching { java.io.File.createTempFile("river-pilot-vid-", ".mp4") }.getOrNull()
            ?: return null
    return try {
        temp.writeBytes(bytes)
        extractAndroidVideoFilePreview(temp)
    } catch (_: Exception) {
        null
    } finally {
        temp.delete()
    }
}

private fun lookupPicture(
    host: String,
    cwd: String?,
    path: String,
): Picture.Ready? = pictures.get("$host\n${cwd.orEmpty()}\n$path") ?: pictures.get("$host\n\n$path")

private fun lookupFilePreview(
    host: String,
    cwd: String?,
    path: String,
): CachedFilePreview? = filePreviews.get("$host\n${cwd.orEmpty()}\n$path") ?: filePreviews.get("$host\n\n$path")

internal fun pickedThumbnail(file: PickedFile): Bitmap? =
    if (file.mediaType.startsWith("image/")) decode(file.bytes, maxSide = 256) else null

private fun decode(bytes: ByteArray, bounds: BitmapFactory.Options = BitmapFactory.Options(), maxSide: Int = MAX_SIDE): Bitmap? {
    bounds.inJustDecodeBounds = true
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    var sample = 1
    while (bounds.outWidth / sample > maxSide || bounds.outHeight / sample > maxSide) sample *= 2
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
}

private sealed interface Picture {
    data object Loading : Picture

    data object Failed : Picture

    class Ready(val bitmap: Bitmap, val original: HostImage? = null) : Picture
}

// Save the exact bytes that produced the displayed image, never a sampled bitmap or a later file.
private fun decodePicture(bytes: ByteArray): Picture.Ready? {
    val bounds = BitmapFactory.Options()
    val bitmap = decode(bytes, bounds) ?: return null
    val original = bounds.outMimeType?.takeIf { it.startsWith("image/") }?.let { HostImage(it, bytes) }
    return Picture.Ready(bitmap, original)
}

private suspend fun PictureSource.readPicture(path: String, cacheKey: String): Picture.Ready? {
    val image = store.readImage(host, path, cwd.orEmpty())
    return withContext(Dispatchers.Default) { decodePicture(image.bytes) }?.also { pictures.put(cacheKey, it) }
}

/**
 * A picture on the thread's host: an attachment, or one a reply names. It is read when it first
 * shows; a tap shows it whole. One that cannot be read says so and offers to try again.
 */
@Composable
fun HostPicture(
    source: PictureSource,
    path: String,
    description: String,
    modifier: Modifier = Modifier,
    maxHeight: Dp = 240.dp,
) {
    val cacheKey = "${source.host}\n${source.cwd.orEmpty()}\n$path"
    // Another path at the same place in a message is another picture, with a state of its own.
    key(cacheKey) { HostPictureAt(source, path, description, cacheKey, modifier, maxHeight) }
}

@Composable
private fun HostPictureAt(
    source: PictureSource,
    path: String,
    description: String,
    cacheKey: String,
    modifier: Modifier,
    maxHeight: Dp,
) {
    var attempt by remember { mutableIntStateOf(0) }
    val state by produceState<Picture>(lookupPicture(source.host, source.cwd, path) ?: Picture.Loading, attempt) {
        if (value is Picture.Ready) return@produceState
        value = Picture.Loading
        value =
            try {
                source.readPicture(path, cacheKey) ?: Picture.Failed
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                source.store.error.value = failure.message
                Picture.Failed
            }
    }
    val label = description.ifEmpty { path.substringAfterLast('/') }
    when (val shown = state) {
        Picture.Loading ->
            Text("Loading $label…", modifier.testTag("picture-loading"), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
        Picture.Failed ->
            Row(modifier.testTag("picture-failed"), verticalAlignment = Alignment.CenterVertically) {
                Text("Couldn’t load $label.", Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.error)
                TextButton(onClick = { attempt += 1 }) { Text("Try again") }
            }
        is Picture.Ready -> {
            var whole by remember { mutableStateOf(false) }
            PictureImage(
                shown.bitmap, shown.original.takeUnless { whole }, label,
                modifier.heightIn(max = maxHeight).clip(RoundedCornerShape(8.dp))
                    .clickable(onClickLabel = "Show the whole picture", role = Role.Image) { whole = true }
                    .testTag("picture"),
                contentScale = ContentScale.Fit,
            )
            if (whole) PictureViewer(shown.bitmap, label, path, shown.original) { whole = false }
        }
    }
}

/**
 * The files attached to a message or held in the composer:
 * - Messages: wrap below the text, leading for replies and trailing for sent files, with pure
 *   `120.dp`-tall image previews and `128.dp × 120.dp` file preview cards.
 * - Drafts (`onRemove != null`): removable tiles in a horizontal row. Thread composers
 *   have room for larger picture previews above the message field.
 */
@Composable
internal fun AttachmentsRow(
    attachments: List<Attachment>,
    modifier: Modifier = Modifier,
    insideComposer: Boolean = false,
    pending: List<DraftUploads.Pending> = emptyList(),
    received: Boolean = false,
    labels: Map<String, String> = emptyMap(),
    onRemove: ((Attachment) -> Unit)? = null,
) {
    if (attachments.isEmpty() && pending.isEmpty()) return
    val source = LocalMarkdownLinks.current.pictures
    if (onRemove != null) {
        Row(
            modifier.horizontalScroll(rememberScrollState()).testTag("attachments"),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            for (attachment in attachments) {
                key(attachment.path) {
                    ComposerAttachmentTile(attachment, source, insideComposer) { onRemove(attachment) }
                }
            }
            for (item in pending) key(item) { PendingAttachmentTile(item) }
        }
        return
    }
    FlowRow(
        modifier.fillMaxWidth().testTag("attachments"),
        horizontalArrangement = Arrangement.spacedBy(8.dp, if (received) Alignment.Start else Alignment.End),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        for (attachment in attachments) {
            key(attachment.path) {
                val label = labels[attachment.path] ?: attachment.name
                if (attachment.isImage && source != null && source.reads(attachment.path)) {
                    SentPicturePreview(source, attachment, label)
                } else if (attachment.isVideo && source != null && source.reads(attachment.path)) {
                    SentVideoPreview(source, attachment, label)
                } else {
                    AttachmentFileCard(attachment, source, compact = false, label = label)
                }
            }
        }
    }
}

@Composable
internal fun ComposerAttachmentTile(
    attachment: Attachment,
    source: PictureSource?,
    insideComposer: Boolean,
    onRemove: () -> Unit,
) {
    val largePicture = insideComposer && attachment.isImage
    Box {
        if (attachment.isImage && source != null && source.reads(attachment.path)) {
            ComposerPictureTile(source, attachment, largePicture)
        } else if (attachment.isVideo && source != null && source.reads(attachment.path)) {
            ComposerVideoTile(source, attachment)
        } else {
            AttachmentFileCard(attachment, source, compact = true)
        }
        RemoveAttachment(attachment.name, Modifier.align(Alignment.TopEnd), largePicture, onRemove)
    }
}

@Composable
private fun RemoveAttachment(name: String, modifier: Modifier, large: Boolean, onRemove: () -> Unit) {
    val removeLabel = stringResource(R.string.attach_cancel, name)
    Box(
        modifier.padding(if (large) 5.dp else 3.dp).size(if (large) 22.dp else 18.dp)
            .clip(CircleShape).background(if (large) Color.Black else Color.Black.copy(alpha = 0.68f))
            .clickable(role = Role.Button, onClick = onRemove)
            .semantics { contentDescription = removeLabel }.testTag("remove-attachment"),
        contentAlignment = Alignment.Center,
    ) {
        Canvas(Modifier.size(if (large) 10.dp else 8.dp)) {
            val stroke = 1.6.dp.toPx()
            drawLine(Color.White, Offset(0f, 0f), Offset(size.width, size.height), strokeWidth = stroke, cap = StrokeCap.Round)
            drawLine(Color.White, Offset(size.width, 0f), Offset(0f, size.height), strokeWidth = stroke, cap = StrokeCap.Round)
        }
    }
}

@Composable
private fun PendingAttachmentTile(item: DraftUploads.Pending) {
    val retry = stringResource(R.string.attach_retry, item.name)
    Box(
        Modifier.size(84.dp).clip(RoundedCornerShape(14.dp))
            .background(MaterialTheme.colorScheme.surfaceContainerHigh).testTag("pending-attachment"),
    ) {
        val bitmap = item.thumbnail
        if (bitmap != null) {
            Image(bitmap.asImageBitmap(), item.name, Modifier.fillMaxSize().testTag("pending-image"), contentScale = ContentScale.Crop)
        } else {
            Text(item.name, Modifier.align(Alignment.Center).padding(6.dp), maxLines = 2, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelSmall)
        }
        if (item.problem != null) {
            Text(
                stringResource(R.string.inbox_retry),
                Modifier.align(Alignment.BottomCenter).fillMaxWidth().background(Color.Black.copy(alpha = 0.85f))
                    .clickable(role = Role.Button, onClick = item::retry).semantics { contentDescription = retry }
                    .testTag("retry-attachment").padding(8.dp),
                color = Color.White, style = MaterialTheme.typography.labelMedium,
            )
        } else {
            val uploading = stringResource(R.string.conversation_attaching)
            CircularProgressIndicator(
                Modifier.align(Alignment.BottomStart).padding(4.dp).size(18.dp)
                    .background(Color.Black.copy(alpha = 0.6f), CircleShape).padding(3.dp)
                    .semantics { contentDescription = uploading },
                color = Color.White, strokeWidth = 1.5.dp,
            )
        }
        RemoveAttachment(item.name, Modifier.align(Alignment.TopEnd), true, item::remove)
    }
}

@Composable
private fun rememberHostPreviewReadiness(source: PictureSource?): Int {
    if (source == null) return 0
    val hosts by source.store.hosts.collectAsState()
    val host = hosts.firstOrNull { it.id == source.host }
    if (host?.online != true || host.snapshot == null) return 0
    return if (host.snapshot?.capabilities?.attachmentPreviews == true) 2 else 1
}

@Composable
private fun FullPictureDialog(
    source: PictureSource,
    attachment: Attachment,
    initial: Picture.Ready?,
    onLoaded: (Picture.Ready) -> Unit,
    onDismiss: () -> Unit,
) {
    val cacheKey = "${source.host}\n${source.cwd.orEmpty()}\n${attachment.path}"
    var attempt by remember(cacheKey) { mutableIntStateOf(0) }
    val full by produceState<Picture>(initial?.takeIf { it.original != null } ?: Picture.Loading, cacheKey, attempt) {
        if (value == Picture.Failed) value = Picture.Loading
        value = try {
            val ready = (value as? Picture.Ready) ?: lookupPicture(source.host, source.cwd, attachment.path)
                ?: source.readPicture(attachment.path, cacheKey)
            ready?.also(onLoaded) ?: Picture.Failed
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (err: Exception) {
            source.store.error.value = err.message
            Picture.Failed
        }
    }
    val active = (full as? Picture.Ready) ?: initial
    val name = attachment.name.ifBlank { attachment.path.substringAfterLast('/') }
    PictureViewer(
        active?.bitmap, name, name, active?.original,
        retry = if (full == Picture.Failed) ({ attempt++ }) else null,
        onDismiss = onDismiss,
    )
}

@Composable
private fun rememberInlinePictureThumbnail(
    source: PictureSource,
    attachment: Attachment,
    override: Picture.Ready?,
): Picture {
    val readiness = rememberHostPreviewReadiness(source)
    val cacheKey = "${source.host}\n${source.cwd.orEmpty()}\n${attachment.path}"
    val initial: Picture =
        override ?: lookupPicture(source.host, source.cwd, attachment.path)
            ?: (lookupFilePreview(source.host, source.cwd, attachment.path)?.preview as? ShownFilePreview.PageBitmap)?.bitmap?.let(Picture::Ready)
            ?: if (readiness < 2) Picture.Failed else Picture.Loading
    val state by produceState(initial, cacheKey, readiness, override) {
        if (override != null) {
            value = override
            return@produceState
        }
        // The host rasterizes attachment previews to PNG/JPEG. Only animation-capable
        // formats need the original on display; keep the normal preview path as fallback.
        if (readiness != 0 && source.reads(attachment.path) && supportsAnimation(attachment.mediaType) &&
            (value as? Picture.Ready)?.original == null) {
            val original = try {
                source.readPicture(attachment.path, cacheKey)
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                null
            }
            if (original != null) value = original
        }
        if (value is Picture.Ready) return@produceState
        if (readiness < 2 || !source.reads(attachment.path)) {
            value = Picture.Failed
            return@produceState
        }
        value = Picture.Loading
        value =
            try {
                // Fetch only the ~15 KiB downscaled preview on mount; full-res `readImage` runs
                // only when the user presses the thumbnail to open `FullPictureDialog`.
                val preview =
                    source.store.readAttachmentPreview(
                        source.host,
                        attachment.path,
                        source.cwd.orEmpty(),
                    )
                if (preview is AttachmentFilePreview.Image) {
                    val bmp = withContext(Dispatchers.Default) { decode(preview.bytes) }
                    if (bmp != null) {
                        filePreviews.put(
                            cacheKey,
                            CachedFilePreview(ShownFilePreview.PageBitmap(bmp, preview.size), preview.etag, bmp.byteCount),
                        )
                        Picture.Ready(bmp)
                    } else {
                        Picture.Failed
                    }
                } else {
                    Picture.Failed
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (_: Exception) {
                Picture.Failed
            }
    }
    return state
}

@Composable
private fun ComposerPictureTile(
    source: PictureSource,
    attachment: Attachment,
    large: Boolean,
) {
    var fullOverride by remember(source.host, source.cwd, attachment.path) { mutableStateOf<Picture.Ready?>(null) }
    val state = rememberInlinePictureThumbnail(source, attachment, fullOverride)
    var opened by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(if (large) 16.dp else 8.dp)
    val preview = Modifier.heightIn(max = if (large) 84.dp else 56.dp)
        .aspectRatio(1f, matchHeightConstraintsFirst = true)
        .clip(shape)
        .border(0.5.dp, MaterialTheme.colorScheme.outlineVariant, shape)
        .clickable(onClickLabel = "Open ${attachment.name}", role = Role.Image) { opened = true }
    when (val shown = state) {
        is Picture.Ready -> PictureImage(
            shown.bitmap, shown.original.takeUnless { opened },
            contentDescription = attachment.name,
            modifier = preview.testTag("picture"),
            contentScale = ContentScale.Crop,
        )
        Picture.Loading -> Box(preview.background(MaterialTheme.colorScheme.surfaceContainerHigh))
        Picture.Failed ->
            AttachmentFileCard(
                attachment = attachment,
                source = null,
                compact = true,
                modifier = Modifier.clickable(onClickLabel = "Open ${attachment.name}", role = Role.Image) { opened = true },
            )
    }
    if (opened) {
        FullPictureDialog(
            source = source,
            attachment = attachment,
            initial = state as? Picture.Ready,
            onLoaded = { fullOverride = it },
            onDismiss = { opened = false },
        )
    }
}

@Composable
private fun SentPicturePreview(
    source: PictureSource,
    attachment: Attachment,
    label: String,
) {
    var fullOverride by remember(source.host, source.cwd, attachment.path) { mutableStateOf<Picture.Ready?>(null) }
    val state = rememberInlinePictureThumbnail(source, attachment, fullOverride)
    var opened by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(8.dp)
    when (val shown = state) {
        Picture.Loading ->
            Box(
                Modifier
                    .size(width = 160.dp, height = 120.dp)
                    .clip(shape)
                    .background(MaterialTheme.colorScheme.surfaceContainer)
                    .border(0.5.dp, MaterialTheme.colorScheme.outlineVariant, shape)
                    .clickable(onClickLabel = "Open $label", role = Role.Image) { opened = true }
                    .testTag("picture-loading"),
            )
        Picture.Failed ->
            AttachmentFileCard(
                attachment = attachment,
                source = null,
                compact = false,
                label = label,
                modifier = Modifier.clickable(onClickLabel = "Open $label", role = Role.Image) { opened = true },
            )
        is Picture.Ready -> {
            val rawRatio =
                if (shown.bitmap.height > 0) {
                    (shown.bitmap.width.toFloat() / shown.bitmap.height.toFloat()).coerceIn(0.5f, 2.5f)
                } else {
                    1.33f
                }
            PictureImage(
                shown.bitmap, shown.original.takeUnless { opened },
                contentDescription = label.ifEmpty { attachment.path.substringAfterLast('/') },
                modifier =
                    Modifier
                        .height(120.dp)
                        .widthIn(min = 56.dp, max = 300.dp)
                        .aspectRatio(rawRatio, matchHeightConstraintsFirst = true)
                        .clip(shape)
                        .border(0.5.dp, MaterialTheme.colorScheme.outlineVariant, shape)
                        .clickable(onClickLabel = "Open $label", role = Role.Image) { opened = true }
                        .testTag("picture"),
                contentScale = ContentScale.Crop,
            )
        }
    }
    if (opened) {
        FullPictureDialog(
            source = source,
            attachment = attachment,
            initial = state as? Picture.Ready,
            onLoaded = { fullOverride = it },
            onDismiss = { opened = false },
        )
    }
}

@Composable
private fun VideoPlayOverlay(
    compact: Boolean,
    durationMs: Long?,
) {
    Box(Modifier.fillMaxSize()) {
        val badgeSize = if (compact) 22.dp else 34.dp
        val iconSize = if (compact) 10.dp else 14.dp
        Box(
            Modifier
                .align(Alignment.Center)
                .size(badgeSize)
                .clip(CircleShape)
                .background(Color.Black.copy(alpha = 0.68f))
                .border(0.75.dp, Color.White.copy(alpha = 0.28f), CircleShape),
            contentAlignment = Alignment.Center,
        ) {
            Canvas(Modifier.size(iconSize)) {
                val path =
                    Path().apply {
                        moveTo(size.width * 0.22f, size.height * 0.14f)
                        lineTo(size.width * 0.88f, size.height * 0.5f)
                        lineTo(size.width * 0.22f, size.height * 0.86f)
                        close()
                    }
                drawPath(path, Color.White)
            }
        }
        if (durationMs != null) {
            Box(
                Modifier
                    .align(Alignment.BottomEnd)
                    .padding(if (compact) 3.dp else 6.dp)
                    .clip(RoundedCornerShape(4.dp))
                    .background(Color.Black.copy(alpha = 0.76f))
                    .padding(horizontal = if (compact) 4.dp else 6.dp, vertical = if (compact) 1.dp else 2.dp),
            ) {
                Text(
                    formatVideoDuration(durationMs),
                    style =
                        MaterialTheme.typography.labelSmall.copy(
                            fontSize = if (compact) 8.5.sp else 10.5.sp,
                            fontFamily = FontFamily.Monospace,
                        ),
                    fontWeight = FontWeight.SemiBold,
                    color = Color.White,
                    maxLines = 1,
                )
            }
        }
    }
}

@Composable
private fun rememberLightweightVideoPoster(
    source: PictureSource,
    attachment: Attachment,
    override: ShownFilePreview.Video?,
): ShownFilePreview.Video? {
    val readiness = rememberHostPreviewReadiness(source)
    val cacheKey = "${source.host}\n${source.cwd.orEmpty()}\n${attachment.path}"
    val initial = override ?: (lookupFilePreview(source.host, source.cwd, attachment.path)?.preview as? ShownFilePreview.Video)
    val preview by produceState(initial, cacheKey, readiness, override) {
        if (override != null) {
            value = override
            return@produceState
        }
        if (value != null || readiness < 2 || !source.reads(attachment.path)) return@produceState
        try {
            // Fetch only the ~15 KiB JPEG poster via `read_attachment_preview`; full video bytes
            // (`read_media_slice`) are never downloaded until the user presses Play.
            val fetched =
                source.store.readAttachmentPreview(
                    source.host,
                    attachment.path,
                    source.cwd.orEmpty(),
                )
            if (fetched is AttachmentFilePreview.Image) {
                val poster = withContext(Dispatchers.Default) { decode(fetched.bytes) }
                if (poster != null) {
                    val next =
                        ShownFilePreview.Video(
                            poster = poster,
                            durationMs = null,
                            width = poster.width,
                            height = poster.height,
                            size = fetched.size ?: 0L,
                        )
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, poster.byteCount + 128))
                    value = next
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            // Keep gradient poster + play button available.
        }
    }
    return preview
}

@Composable
private fun ComposerVideoTile(
    source: PictureSource,
    attachment: Attachment,
) {
    var loaded by remember(source.host, source.cwd, attachment.path) {
        mutableStateOf<ShownFilePreview.Video?>(null)
    }
    val videoMeta = rememberLightweightVideoPoster(source, attachment, loaded)
    var playing by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(8.dp)
    Box(
        Modifier
            .size(56.dp)
            .clip(shape)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .border(0.5.dp, MaterialTheme.colorScheme.outlineVariant, shape)
            .clickable(onClickLabel = "Play video ${attachment.name}", role = Role.Button) {
                playing = true
            }
            .semantics { contentDescription = "Play video ${attachment.name}" }
            .testTag("composer-video"),
    ) {
        videoMeta?.poster?.let { bmp ->
            val img = remember(bmp) { bmp.asImageBitmap() }
            Image(
                img,
                contentDescription = null,
                modifier = Modifier.fillMaxSize(),
                contentScale = ContentScale.Crop,
            )
        }
        VideoPlayOverlay(compact = true, durationMs = videoMeta?.durationMs)
    }
    if (playing) {
        VideoPlayerDialog(
            source = source,
            attachment = attachment,
            onLoadedPreview = { loaded = it },
            onDismiss = { playing = false },
        )
    }
}

@Composable
private fun SentVideoPreview(
    source: PictureSource,
    attachment: Attachment,
    label: String,
) {
    var loaded by remember(source.host, source.cwd, attachment.path) {
        mutableStateOf<ShownFilePreview.Video?>(null)
    }
    val videoMeta = rememberLightweightVideoPoster(source, attachment, loaded)
    var playing by remember { mutableStateOf(false) }
    val shape = RoundedCornerShape(8.dp)
    val ratio =
        when {
            videoMeta?.width != null && videoMeta.height != null && videoMeta.height > 0 ->
                (videoMeta.width.toFloat() / videoMeta.height.toFloat()).coerceIn(0.5f, 2.5f)
            videoMeta?.poster != null && videoMeta.poster.height > 0 ->
                (videoMeta.poster.width.toFloat() / videoMeta.poster.height.toFloat()).coerceIn(0.5f, 2.5f)
            else -> 16f / 9f
        }
    Box(
        Modifier
            .height(120.dp)
            .width((120f * ratio).coerceIn(64f, 300f).dp)
            .clip(shape)
            .background(
                Brush.linearGradient(
                    listOf(
                        MaterialTheme.colorScheme.surfaceContainerHigh,
                        MaterialTheme.colorScheme.surfaceContainer,
                    ),
                ),
            )
            .border(0.5.dp, MaterialTheme.colorScheme.outlineVariant, shape)
            .clickable(onClickLabel = "Play video $label", role = Role.Button) {
                playing = true
            }
            .semantics { contentDescription = "Play video $label" }
            .testTag("sent-video"),
    ) {
        videoMeta?.poster?.let { bmp ->
            val img = remember(bmp) { bmp.asImageBitmap() }
            Image(
                img,
                contentDescription = null,
                modifier = Modifier.fillMaxSize(),
                contentScale = ContentScale.Crop,
            )
        }
        VideoPlayOverlay(compact = false, durationMs = videoMeta?.durationMs)
    }
    if (playing) {
        VideoPlayerDialog(
            source = source,
            attachment = attachment,
            onLoadedPreview = { loaded = it },
            onDismiss = { playing = false },
        )
    }
}

@Composable
private fun VideoPlayerDialog(
    source: PictureSource,
    attachment: Attachment,
    onLoadedPreview: (ShownFilePreview.Video) -> Unit = {},
    onDismiss: () -> Unit,
) {
    val appContext = LocalContext.current.applicationContext
    val cacheKey = "${source.host}\n${source.cwd.orEmpty()}\n${attachment.path}"
    var localFile by remember { mutableStateOf<java.io.File?>(null) }
    var failed by remember { mutableStateOf<String?>(null) }
    androidx.compose.runtime.LaunchedEffect(source.host, source.cwd, attachment.path) {
        localFile = null
        failed = null
        try {
            val downloaded =
                source.store.downloadVideoToCache(
                    host = source.host,
                    path = attachment.path,
                    cwd = source.cwd.orEmpty(),
                    cacheRoot = appContext.cacheDir,
                )
            localFile = downloaded
            val extracted = withContext(Dispatchers.IO) { extractAndroidVideoFilePreview(downloaded) }
            if (extracted != null) {
                val weight = (extracted.poster?.byteCount ?: 0) + 128
                filePreviews.put(cacheKey, CachedFilePreview(extracted, null, weight))
                onLoadedPreview(extracted)
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (err: Exception) {
            failed = err.message ?: "Could not load video."
        }
    }

    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false),
    ) {
        Box(
            Modifier
                .fillMaxSize()
                .background(Color.Black),
            contentAlignment = Alignment.Center,
        ) {
            when {
                localFile != null -> {
                    val file = localFile!!
                    AndroidView(
                        modifier = Modifier.fillMaxWidth().testTag("video-player"),
                        factory = { ctx ->
                            VideoView(ctx).apply {
                                val controller = MediaController(ctx)
                                controller.setAnchorView(this)
                                setMediaController(controller)
                                setVideoPath(file.absolutePath)
                                setOnPreparedListener { mp -> mp.start() }
                            }
                        },
                        onRelease = { view -> view.stopPlayback() },
                    )
                }
                failed != null -> {
                    Text(
                        failed!!,
                        Modifier.padding(24.dp),
                        color = Color.White,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
                else -> {
                    CircularProgressIndicator(color = Color.White)
                }
            }
            TextButton(
                onClick = onDismiss,
                modifier = Modifier.align(Alignment.TopEnd).padding(16.dp),
            ) {
                Text("Close", color = Color.White)
            }
        }
    }
}

@Composable
internal fun AttachmentFileCard(
    attachment: Attachment,
    source: PictureSource?,
    compact: Boolean,
    modifier: Modifier = Modifier,
    label: String = attachment.name,
) {
    val readiness = rememberHostPreviewReadiness(source)
    val cacheKey = if (source != null) "${source.host}\n${source.cwd.orEmpty()}\n${attachment.path}" else attachment.path
    val cached = if (source != null) lookupFilePreview(source.host, source.cwd, attachment.path) else null
    var loaded by remember(source?.host, source?.cwd, attachment.path) {
        mutableStateOf(cached?.preview)
    }
    val autoPreview by produceState<ShownFilePreview?>(cached?.preview, cacheKey, readiness) {
        if (source == null || readiness < 2 || !source.reads(attachment.path)) return@produceState
        try {
            val fetched =
                source.store.readAttachmentPreview(
                    source.host,
                    attachment.path,
                    source.cwd.orEmpty(),
                    known = cached?.etag,
                ) ?: return@produceState
            when (fetched) {
                is AttachmentFilePreview.Unchanged -> Unit
                is AttachmentFilePreview.Image -> {
                    val bitmap = withContext(Dispatchers.Default) { decode(fetched.bytes) } ?: return@produceState
                    val next = ShownFilePreview.PageBitmap(bitmap, fetched.size)
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, bitmap.byteCount))
                    value = next
                }
                is AttachmentFilePreview.Text -> {
                    val next = ShownFilePreview.Text(fetched.text, fetched.size)
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, fetched.text.length * 2 + 64))
                    value = next
                }
                is AttachmentFilePreview.Binary -> {
                    val next = ShownFilePreview.Binary(fetched.size)
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, 64))
                    value = next
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (_: Exception) {
            // Keep structured icon/type fallback when offline or unsupported.
        }
    }
    val preview = loaded ?: autoPreview ?: cached?.preview
    var opened by remember { mutableStateOf(false) }
    val canOpen = source != null && source.reads(attachment.path) && attachment.path.isNotEmpty()
    AttachmentFileTile(attachment, preview, compact, modifier, label, onOpen = if (canOpen) ({ opened = true }) else null)
    if (opened && source != null) {
        if (attachment.isImage) FullPictureDialog(source, attachment, null, onLoaded = {}, onDismiss = { opened = false })
        else AttachmentFilePreviewSheet(
            attachment = attachment,
            source = source,
            initial = preview,
            onLoaded = { loaded = it },
            onDismiss = { opened = false },
        )
    }
}

@Composable
internal fun AttachmentFileTile(
    attachment: Attachment,
    preview: ShownFilePreview?,
    compact: Boolean,
    modifier: Modifier = Modifier,
    label: String = attachment.name,
    onOpen: (() -> Unit)? = null,
) {
    val category = attachment.visualCategory
    val kind = attachment.fileKind
    val cardWidth = if (compact) 116.dp else 128.dp
    val cardHeight = if (compact) 56.dp else 120.dp
    val footerHeight = if (compact) 20.dp else 26.dp
    val shape = RoundedCornerShape(8.dp)

    Surface(
        modifier =
            modifier
                .size(width = cardWidth, height = cardHeight)
                .then(
                    if (onOpen != null) {
                        Modifier.clickable(onClickLabel = "Open $label", role = Role.Button, onClick = onOpen)
                    } else {
                        Modifier
                    },
                )
                .testTag("attachment-card"),
        shape = shape,
        color = ConversationColors.card,
        border = BorderStroke(0.5.dp, MaterialTheme.colorScheme.outlineVariant),
    ) {
        Column(Modifier.fillMaxSize()) {
            Box(
                Modifier
                    .fillMaxWidth()
                    .weight(1f)
                    .background(MaterialTheme.colorScheme.surfaceContainerLow),
            ) {
                AttachmentPreviewBody(
                    attachment = attachment,
                    category = category,
                    kind = kind,
                    preview = preview,
                    compact = compact,
                )
            }
            HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
            Row(
                Modifier
                    .fillMaxWidth()
                    .height(footerHeight)
                    .padding(horizontal = if (compact) 5.dp else 7.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(if (compact) 4.dp else 5.dp),
            ) {
                FileTypeIcon(category = category, size = if (compact) 12.dp else 14.dp)
                Text(
                    label,
                    Modifier.weight(1f),
                    style = MaterialTheme.typography.labelSmall.copy(fontSize = if (compact) 9.5.sp else 10.5.sp),
                    fontWeight = FontWeight.Medium,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                if (!compact) {
                    Text(
                        kind,
                        style = MaterialTheme.typography.labelSmall.copy(fontSize = 8.5.sp),
                        fontWeight = FontWeight.SemiBold,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                    )
                }
            }
        }
    }
}

@Composable
private fun AttachmentFilePreviewSheet(
    attachment: Attachment,
    source: PictureSource,
    initial: ShownFilePreview?,
    onLoaded: (ShownFilePreview) -> Unit,
    onDismiss: () -> Unit,
) {
    val cacheKey = "${source.host}\n${source.cwd.orEmpty()}\n${attachment.path}"
    var active by remember { mutableStateOf(initial) }
    var loading by remember { mutableStateOf(initial == null) }
    var failed by remember { mutableStateOf<String?>(null) }

    androidx.compose.runtime.LaunchedEffect(cacheKey) {
        val existing = lookupFilePreview(source.host, source.cwd, attachment.path)
        if (existing != null && active == null) {
            active = existing.preview
        }
        loading = active == null
        failed = null
        try {
            val fetched =
                source.store.readAttachmentPreview(
                    source.host,
                    attachment.path,
                    source.cwd.orEmpty(),
                    known = existing?.etag,
                ) ?: return@LaunchedEffect
            when (fetched) {
                is AttachmentFilePreview.Unchanged -> Unit
                is AttachmentFilePreview.Image -> {
                    val bitmap = withContext(Dispatchers.Default) { decode(fetched.bytes) } ?: return@LaunchedEffect
                    val next = ShownFilePreview.PageBitmap(bitmap, fetched.size)
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, bitmap.byteCount))
                    active = next
                    onLoaded(next)
                }
                is AttachmentFilePreview.Text -> {
                    val next = ShownFilePreview.Text(fetched.text, fetched.size)
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, fetched.text.length * 2 + 64))
                    active = next
                    onLoaded(next)
                }
                is AttachmentFilePreview.Binary -> {
                    val next = ShownFilePreview.Binary(fetched.size)
                    filePreviews.put(cacheKey, CachedFilePreview(next, fetched.etag, 64))
                    active = next
                    onLoaded(next)
                }
            }
        } catch (cancelled: CancellationException) {
            throw cancelled
        } catch (err: Exception) {
            failed = err.message ?: "Could not load file preview."
        } finally {
            loading = false
        }
    }

    AttachmentPreviewSheet(attachment, active, loading, failed, onDismiss)
}

@Composable
internal fun AttachmentPreviewSheet(
    attachment: Attachment,
    active: ShownFilePreview?,
    loading: Boolean,
    failed: String?,
    onDismiss: () -> Unit,
) {
    PilotSheet(onDismiss = onDismiss) {
        Column(Modifier.fillMaxWidth().fillMaxHeight(0.9f).testTag("attachment-preview-sheet")) {
            SheetHeader(attachment.name, onDismiss)
            HorizontalDivider(thickness = 0.5.dp, color = MaterialTheme.colorScheme.outlineVariant)
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                when (val shown = active) {
                    is ShownFilePreview.PageBitmap -> {
                        val image = remember(shown.bitmap) { shown.bitmap.asImageBitmap() }
                        Image(
                            image,
                            contentDescription = attachment.name,
                            modifier = Modifier.fillMaxSize().padding(12.dp).testTag("picture-whole"),
                            contentScale = ContentScale.Fit,
                        )
                    }
                    is ShownFilePreview.Text ->
                        Text(
                            shown.text,
                            Modifier
                                .fillMaxSize()
                                .padding(horizontal = 16.dp)
                                .verticalScroll(rememberScrollState())
                                .padding(vertical = 16.dp),
                            style = MaterialTheme.typography.bodySmall.copy(
                                fontFamily = FontFamily.Monospace,
                                textDirection = TextDirection.ContentOrLtr,
                            ),
                        )
                    is ShownFilePreview.Binary ->
                        BinaryBadgeBody(
                            category = attachment.visualCategory,
                            kind = attachment.fileKind,
                            size = shown.size,
                            compact = false,
                        )
                    else ->
                        if (loading) {
                            CircularProgressIndicator()
                        } else {
                            Text(
                                failed ?: attachment.fileKind,
                                Modifier.verticalScroll(rememberScrollState()).padding(24.dp),
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                                style = MaterialTheme.typography.bodyMedium,
                            )
                        }
                }
            }
        }
    }
}

@Composable
private fun AttachmentPreviewBody(
    attachment: Attachment,
    category: AttachmentFileCategory,
    kind: String,
    preview: ShownFilePreview?,
    compact: Boolean,
) {
    when (preview) {
        is ShownFilePreview.PageBitmap -> {
            val image = remember(preview.bitmap) { preview.bitmap.asImageBitmap() }
            Box(
                Modifier
                    .fillMaxSize()
                    .padding(horizontal = if (compact) 8.dp else 6.dp, vertical = if (compact) 3.dp else 4.dp)
                    .clip(RoundedCornerShape(3.dp))
                    .background(Color.White)
                    .border(0.5.dp, Color.Black.copy(alpha = 0.08f), RoundedCornerShape(3.dp)),
            ) {
                Image(
                    image,
                    contentDescription = attachment.name,
                    modifier = Modifier.fillMaxSize(),
                    contentScale = ContentScale.Crop,
                    alignment = Alignment.TopCenter,
                )
            }
        }
        is ShownFilePreview.Text -> {
            if (category == AttachmentFileCategory.Spreadsheet) {
                val table =
                    remember(preview.text, attachment.tabularDelimiter, compact) {
                        parseTabularPreview(
                            preview.text,
                            delimiter = attachment.tabularDelimiter,
                            maxRows = if (compact) 2 else 5,
                            maxCols = if (compact) 3 else 4,
                        )
                    }
                if (table != null) {
                    TabularSnippetView(table, compact = compact)
                    return
                }
            }
            if (category == AttachmentFileCategory.Markdown) {
                MarkdownSnippetView(preview.text, compact = compact)
            } else {
                CodeSnippetView(preview.text, compact = compact)
            }
        }
        is ShownFilePreview.Binary -> BinaryBadgeBody(category = category, kind = kind, size = preview.size, compact = compact)
        is ShownFilePreview.Video -> {
            if (preview.poster != null) {
                val image = remember(preview.poster) { preview.poster.asImageBitmap() }
                Box(Modifier.fillMaxSize()) {
                    Image(
                        image,
                        contentDescription = attachment.name,
                        modifier = Modifier.fillMaxSize(),
                        contentScale = ContentScale.Crop,
                    )
                    VideoPlayOverlay(compact = compact, durationMs = preview.durationMs)
                }
            } else {
                BinaryBadgeBody(category = category, kind = kind, size = preview.size, compact = compact)
            }
        }
        null ->
            when (category) {
                AttachmentFileCategory.Archive, AttachmentFileCategory.Media ->
                    BinaryBadgeBody(category = category, kind = kind, size = null, compact = compact)
                else -> DocumentPlaceholderBody(category = category, compact = compact)
            }
    }
}

@Composable
private fun MarkdownSnippetView(
    text: String,
    compact: Boolean,
) {
    val lines = remember(text, compact) { text.replace('\t', ' ').lines().take(if (compact) 3 else 8) }
    val fontSize = if (compact) 6.sp else 7.sp
    val lineHeight = if (compact) 8.sp else 9.5.sp
    Column(
        Modifier
            .fillMaxSize()
            .padding(horizontal = if (compact) 6.dp else 8.dp, vertical = if (compact) 4.dp else 6.dp),
        verticalArrangement = Arrangement.spacedBy(if (compact) 1.dp else 2.dp),
    ) {
        for (raw in lines) {
            val trimmed = raw.trim()
            if (trimmed.isEmpty()) continue
            val isHeading = trimmed.startsWith("#")
            val cleaned =
                if (isHeading) {
                    trimmed.trimStart('#').trimStart()
                } else if (trimmed.startsWith("- ") || trimmed.startsWith("* ")) {
                    "• ${trimmed.substring(2)}"
                } else {
                    trimmed
                }
            Text(
                cleaned,
                fontSize = if (isHeading && !compact) 7.5.sp else fontSize,
                lineHeight = lineHeight,
                fontWeight = if (isHeading) FontWeight.Bold else FontWeight.Normal,
                color = if (isHeading) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
    }
}

@Composable
private fun CodeSnippetView(
    text: String,
    compact: Boolean,
) {
    val expanded = remember(text, compact) { text.replace("\t", "  ").lines().take(if (compact) 3 else 9).joinToString("\n") }
    Text(
        expanded,
        Modifier
            .fillMaxSize()
            .padding(horizontal = if (compact) 6.dp else 7.dp, vertical = if (compact) 3.dp else 5.dp),
        fontFamily = FontFamily.Monospace,
        fontSize = if (compact) 5.8.sp else 6.5.sp,
        lineHeight = if (compact) 7.5.sp else 8.8.sp,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        maxLines = if (compact) 3 else 9,
        overflow = TextOverflow.Clip,
    )
}

@Composable
private fun TabularSnippetView(
    table: TabularPreview,
    compact: Boolean,
) {
    val cellFont = if (compact) 5.5.sp else 6.2.sp
    Column(
        Modifier
            .fillMaxSize()
            .padding(if (compact) 3.dp else 5.dp)
            .clip(RoundedCornerShape(3.dp))
            .border(0.5.dp, MaterialTheme.colorScheme.outlineVariant, RoundedCornerShape(3.dp)),
    ) {
        Row(
            Modifier
                .fillMaxWidth()
                .background(Color(0xFF16A34A).copy(alpha = 0.14f))
                .padding(horizontal = 3.dp, vertical = if (compact) 1.dp else 2.dp),
        ) {
            for (header in table.headers) {
                Text(
                    header,
                    Modifier.weight(1f).padding(end = 2.dp),
                    fontSize = cellFont,
                    lineHeight = cellFont,
                    fontWeight = FontWeight.Bold,
                    color = MaterialTheme.colorScheme.onSurface,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        table.rows.forEachIndexed { idx, row ->
            Row(
                Modifier
                    .fillMaxWidth()
                    .background(if (idx % 2 == 1) MaterialTheme.colorScheme.surfaceContainerHighest.copy(alpha = 0.45f) else Color.Transparent)
                    .padding(horizontal = 3.dp, vertical = if (compact) 1.dp else 1.8.dp),
            ) {
                for (cell in row) {
                    Text(
                        cell,
                        Modifier.weight(1f).padding(end = 2.dp),
                        fontSize = cellFont,
                        lineHeight = cellFont,
                        fontFamily = FontFamily.Monospace,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
            }
        }
    }
}

@Composable
private fun BinaryBadgeBody(
    category: AttachmentFileCategory,
    kind: String,
    size: Long?,
    compact: Boolean,
) {
    val tint = categoryColor(category)
    Column(
        Modifier.fillMaxSize(),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Box(
            Modifier
                .clip(RoundedCornerShape(if (compact) 4.dp else 6.dp))
                .background(tint.copy(alpha = 0.14f))
                .padding(horizontal = if (compact) 6.dp else 9.dp, vertical = if (compact) 2.dp else 4.dp),
            contentAlignment = Alignment.Center,
        ) {
            Text(
                kind,
                fontSize = if (compact) 8.sp else 10.sp,
                fontWeight = FontWeight.Bold,
                color = tint,
            )
        }
        if (!compact && size != null) {
            Spacer(Modifier.height(4.dp))
            Text(
                formatAttachmentSize(size),
                fontSize = 9.sp,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun DocumentPlaceholderBody(
    category: AttachmentFileCategory,
    compact: Boolean,
) {
    val tint = categoryColor(category)
    val widths = if (compact) listOf(0.55f, 0.85f, 0.7f) else listOf(0.5f, 0.88f, 0.78f, 0.84f, 0.62f)
    Column(
        Modifier
            .fillMaxSize()
            .padding(horizontal = if (compact) 8.dp else 10.dp, vertical = if (compact) 5.dp else 9.dp),
        verticalArrangement = Arrangement.spacedBy(if (compact) 3.dp else 5.dp),
    ) {
        widths.forEachIndexed { idx, fraction ->
            Box(
                Modifier
                    .fillMaxWidth(fraction)
                    .height(if (compact) 3.dp else 4.dp)
                    .clip(RoundedCornerShape(2.dp))
                    .background(if (idx == 0) tint.copy(alpha = 0.35f) else MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.18f)),
            )
        }
    }
}

private fun categoryColor(category: AttachmentFileCategory): Color =
    when (category) {
        AttachmentFileCategory.Pdf -> Color(0xFFDC2626)
        AttachmentFileCategory.Markdown -> Color(0xFF2563EB)
        AttachmentFileCategory.Spreadsheet -> Color(0xFF16A34A)
        AttachmentFileCategory.Code -> Color(0xFF7C3AED)
        AttachmentFileCategory.Data -> Color(0xFFD97706)
        AttachmentFileCategory.Archive -> Color(0xFF0D9488)
        AttachmentFileCategory.Media -> Color(0xFFDB2777)
        AttachmentFileCategory.Other -> Color(0xFF64748B)
    }

@Composable
internal fun FileTypeIcon(
    category: AttachmentFileCategory,
    size: Dp = 14.dp,
) {
    val color = categoryColor(category)
    val glyph =
        when (category) {
            AttachmentFileCategory.Pdf -> "P"
            AttachmentFileCategory.Markdown -> "M"
            AttachmentFileCategory.Code -> "<>"
            AttachmentFileCategory.Data -> "{}"
            AttachmentFileCategory.Archive -> "Z"
            AttachmentFileCategory.Media -> "▶"
            AttachmentFileCategory.Spreadsheet, AttachmentFileCategory.Other -> null
        }
    Box(
        Modifier
            .size(size)
            .clip(RoundedCornerShape(3.5.dp))
            .background(color),
        contentAlignment = Alignment.Center,
    ) {
        if (category == AttachmentFileCategory.Spreadsheet) {
            Canvas(Modifier.fillMaxSize().padding(2.5.dp)) {
                val stroke = 1.dp.toPx()
                drawRoundRect(Color.White, cornerRadius = CornerRadius(1.dp.toPx()), style = Stroke(stroke))
                drawLine(Color.White, Offset(this.size.width / 2f, 0f), Offset(this.size.width / 2f, this.size.height), stroke)
                drawLine(Color.White, Offset(0f, this.size.height / 2f), Offset(this.size.width, this.size.height / 2f), stroke)
            }
        } else if (glyph == null) {
            Canvas(Modifier.fillMaxSize().padding(3.dp)) {
                val stroke = 1.1.dp.toPx()
                drawLine(Color.White, Offset(0f, this.size.height * 0.25f), Offset(this.size.width, this.size.height * 0.25f), stroke, StrokeCap.Round)
                drawLine(Color.White, Offset(0f, this.size.height * 0.55f), Offset(this.size.width * 0.8f, this.size.height * 0.55f), stroke, StrokeCap.Round)
                drawLine(Color.White, Offset(0f, this.size.height * 0.85f), Offset(this.size.width * 0.6f, this.size.height * 0.85f), stroke, StrokeCap.Round)
            }
        } else {
            Text(
                glyph,
                color = Color.White,
                fontSize = if (glyph.length > 1) 6.5.sp else 7.5.sp,
                lineHeight = 8.sp,
                fontWeight = FontWeight.ExtraBold,
                maxLines = 1,
            )
        }
    }
}
