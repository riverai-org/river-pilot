package ai.river.pilot.ui

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.ThreadStore
import android.content.ComponentCallbacks2
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.LruCache
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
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
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * Where a thread's pictures are read from: its host, and the folder a relative path starts in.
 * `cwd` is null for a thread the host sent only a title for: its folder is not known here.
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
private const val MAX_SIDE = 2048

/** Decoded pictures by host and path, so a row scrolled back into view does not read its picture again. */
private val pictures =
    object : LruCache<String, Bitmap>(24 * 1024 * 1024) {
        override fun sizeOf(
            key: String,
            value: Bitmap,
        ): Int = value.byteCount
    }

@Suppress("DEPRECATION")
internal fun trimPictureCache(level: Int) {
    when {
        level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND -> pictures.evictAll()
        level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW -> pictures.trimToSize(pictures.maxSize() / 2)
    }
}

internal fun clearPictureCache() {
    pictures.evictAll()
}

private fun decode(bytes: ByteArray): Bitmap? {
    val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
    var sample = 1
    while (bounds.outWidth / sample > MAX_SIDE || bounds.outHeight / sample > MAX_SIDE) sample *= 2
    return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
}

private sealed interface Picture {
    data object Loading : Picture

    data object Failed : Picture

    data class Ready(val bitmap: Bitmap) : Picture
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
    val state by produceState<Picture>(pictures.get(cacheKey)?.let(Picture::Ready) ?: Picture.Loading, attempt) {
        if (value is Picture.Ready) return@produceState
        value = Picture.Loading
        value =
            try {
                val image = source.store.readImage(source.host, path, source.cwd.orEmpty())
                val bitmap = withContext(Dispatchers.Default) { decode(image.bytes) }
                if (bitmap == null) Picture.Failed else Picture.Ready(bitmap).also { pictures.put(cacheKey, bitmap) }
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
            val image = remember(shown.bitmap) { shown.bitmap.asImageBitmap() }
            Image(
                image,
                contentDescription = label,
                modifier =
                    modifier
                        .heightIn(max = maxHeight)
                        .clip(RoundedCornerShape(8.dp))
                        .clickable(onClickLabel = "Show the whole picture", role = Role.Image) { whole = true }
                        .testTag("picture"),
                contentScale = ContentScale.Fit,
            )
            if (whole) {
                Dialog(onDismissRequest = { whole = false }, properties = DialogProperties(usePlatformDefaultWidth = false)) {
                    Box(
                        Modifier.fillMaxSize().background(Color.Black).clickable(onClickLabel = "Close") { whole = false },
                        contentAlignment = Alignment.Center,
                    ) {
                        Image(image, contentDescription = label, modifier = Modifier.fillMaxSize().testTag("picture-whole"), contentScale = ContentScale.Fit)
                    }
                }
            }
        }
    }
}

/** The files sent with a message: pictures as thumbnails, any other file by its name. */
@Composable
fun AttachmentsRow(
    attachments: List<Attachment>,
    modifier: Modifier = Modifier,
    onRemove: ((Attachment) -> Unit)? = null,
) {
    if (attachments.isEmpty()) return
    val source = LocalMarkdownLinks.current.pictures
    Row(
        modifier.horizontalScroll(rememberScrollState()).testTag("attachments"),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        for (attachment in attachments) {
            if (attachment.isImage && source != null && source.reads(attachment.path) && onRemove == null) {
                HostPicture(source, attachment.path, attachment.name, maxHeight = 120.dp)
            } else {
                Surface(shape = RoundedCornerShape(8.dp), color = MaterialTheme.colorScheme.surfaceContainerHigh) {
                    Row(Modifier.padding(start = 10.dp, end = if (onRemove == null) 10.dp else 0.dp), verticalAlignment = Alignment.CenterVertically) {
                        Text(
                            attachment.name,
                            Modifier.widthIn(max = 180.dp).padding(vertical = 8.dp),
                            style = MaterialTheme.typography.labelMedium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        if (onRemove != null) TextButton(onClick = { onRemove(attachment) }) { Text("Remove") }
                    }
                }
            }
        }
    }
}
