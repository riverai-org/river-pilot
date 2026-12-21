package ai.river.pilot

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.StoreError
import ai.river.pilot.kit.ThreadStore
import ai.river.pilot.ui.PickedFile
import ai.river.pilot.ui.pickedThumbnail
import ai.river.pilot.ui.primePickedAttachment
import ai.river.pilot.ui.readPastedImage
import android.content.ContentResolver
import android.graphics.Bitmap
import android.net.Uri
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * The draft, not the screen, owns work in flight. Only a host-confirmed attachment enters the saved
 * draft. A dismissed picker, retry or removal never sends a message.
 */
internal class DraftUploads(
    private val scope: CoroutineScope,
    private val saved: suspend (Attachment) -> Unit,
    private val idle: () -> Unit,
) {
    val items = mutableStateListOf<Pending>()
    private val preparation = Mutex()
    private val transfer = Mutex()

    fun add(store: ThreadStore, host: String, resolver: ContentResolver, uri: Uri, paste: Boolean) {
        val existing = items.firstOrNull { it.uri == uri }
        if (existing != null) {
            if (existing.problem != null) existing.retry()
            return
        }
        val item = Pending(store, host, resolver, uri, paste)
        items += item
        item.retry()
    }

    fun clear() {
        items.forEach { it.cancel() }
        items.clear()
    }

    inner class Pending(
        private val store: ThreadStore,
        private val host: String,
        private val resolver: ContentResolver,
        val uri: Uri,
        private val paste: Boolean,
    ) {
        var name by mutableStateOf(uri.lastPathSegment?.substringAfterLast('/').orEmpty())
            private set

        var thumbnail by mutableStateOf<Bitmap?>(null)
            private set

        var problem by mutableStateOf<Int?>(null)
            private set

        private var job: Job? = null

        fun cancel() {
            job?.cancel()
        }

        fun remove() {
            cancel()
            items.remove(this)
            if (items.isEmpty()) idle()
        }

        fun retry() {
            if (job?.isActive == true || this !in items) return
            problem = null
            job =
                scope.launch {
                    try {
                        // Preview the rest of a selection without waiting for network I/O.
                        // Queued items keep only a small bitmap and reopen the URI when admitted.
                        if (!transfer.tryLock()) {
                            preparation.withLock { preview(read()) }
                            transfer.lock()
                        }
                        try {
                            val file = read()
                            preview(file)
                            val attachment =
                                store.saveAttachment(host, file.name, file.mediaType, file.bytes)
                            withContext(Dispatchers.Default) {
                                primePickedAttachment(host, attachment, file.bytes)
                            }
                            ensureActive()
                            saved(attachment)
                            items.remove(this@Pending)
                            if (items.isEmpty()) idle()
                        } finally {
                            transfer.unlock()
                        }
                    } catch (cancelled: CancellationException) {
                        throw cancelled
                    } catch (failure: Exception) {
                        problem =
                            when {
                                failure is StoreError.AttachmentTooLarge ->
                                    R.string.attach_too_large
                                failure is StoreError.TimedOut ||
                                    failure is StoreError.HostNotReady -> R.string.attach_timeout
                                paste && thumbnail == null -> R.string.attach_paste_unavailable
                                else -> R.string.attach_failed
                            }
                    }
                }
        }

        private suspend fun preview(file: PickedFile) {
            name = file.name
            thumbnail = withContext(Dispatchers.Default) { pickedThumbnail(file) }
        }

        // Document providers may perform a network read or ignore interruption. Do
        // not keep the composer waiting for a provider after cancellation or timeout.
        private suspend fun read(): PickedFile {
            val request =
                scope.async(Dispatchers.IO) {
                    runInterruptible {
                        if (paste) readPastedImage(resolver, uri) ?: throw java.io.IOException()
                        else PickedFile.read(resolver, uri)
                    }
                }
            return try {
                withTimeoutOrNull(30_000) { request.await() } ?: throw StoreError.TimedOut()
            } finally {
                request.cancel()
            }
        }
    }
}
