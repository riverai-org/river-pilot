package ai.river.pilot

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.ThreadKey
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.io.DataOutputStream
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.StandardCopyOption
import java.util.UUID
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

// Drafts waiting to save while their editors are off screen. At either cap the next draft is
// not opened: it says other drafts are waiting to save and offers Retry, its composer takes no
// input, and the draft stays on disk.
private const val INACTIVE_DRAFT_LIMIT = 8
private const val INACTIVE_TEXT_BYTES = 8L * 1024 * 1024
// Saved drafts on disk, on this phone. At either cap a save fails as "Draft storage is full" with
// Retry; the editor keeps the text in memory and nothing is evicted.
private const val MAX_DRAFT_FILES = 128
private const val MAX_DRAFT_BYTES = 32L * 1024 * 1024
private const val DRAFT_SAVE_DELAY_MILLIS = 350L

private class DraftStorageFull : IOException()

internal data class DraftContent(
    val text: String? = null,
    val attachments: List<Attachment> = emptyList(),
    val queuedOpen: Boolean = false,
) {
    val hasChanges: Boolean
        get() = !text.isNullOrEmpty() || attachments.isNotEmpty()

    val characterCount: Long
        get() =
            text.orEmpty().length.toLong() +
                attachments.sumOf { it.path.length.toLong() + it.name.length + it.mediaType.length }
}

/**
 * Each draft has its own file. Only visible editors and outstanding writes or sends stay in memory.
 */
internal class MessageDrafts(
    directory: File,
    relay: String,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher = Dispatchers.IO,
    private val maxFiles: Int = MAX_DRAFT_FILES,
    private val maxBytes: Long = MAX_DRAFT_BYTES,
) {
    private val directory = File(directory, id(relay))
    private val editors = mutableMapOf<String, MessageDraft>()
    private val records = mutableMapOf<String, DraftRecord>()
    private val recovering = MutableStateFlow<List<DraftRecord>>(emptyList())
    val recoveredDrafts = recovering.asStateFlow()
    private val scanError = MutableStateFlow(false)
    val recoveryScanFailed = scanError.asStateFlow()
    private val changedDuringScan = mutableSetOf<String>()
    private val cleaning = mutableSetOf<String>()
    private var scanning = false
    private var threadPresent: (ThreadKey) -> Boolean? = { null }
    private var queuePresent: (ThreadKey, String) -> Boolean? = { _, _ -> null }

    init {
        scan()
    }

    fun scan() {
        if (scanning) return
        scanning = true
        changedDuringScan.clear()
        editors.values.toList().filter { !it.visible && it.problem != null }.forEach { it.retry() }
        scope.launch {
            try {
                val saved =
                    withContext(io) {
                        if (Files.notExists(directory.toPath())) return@withContext emptyList()
                        val files =
                            directory.listFiles { file ->
                                file.isFile &&
                                    !file.name.startsWith(".") &&
                                    file.name != "new-message"
                            } ?: throw IOException("Could not list drafts")
                        files.mapNotNull { file ->
                            try {
                                readDraftRecord(file)
                            } catch (missing: NoSuchFileException) {
                                null
                            } catch (failure: IOException) {
                                // Keep an unreadable entry reachable; the editor offers a read
                                // retry.
                                DraftRecord(file.name, null, null, true, unreadable = true)
                            }
                        }
                    }
                for (record in saved) {
                    if (record.filename !in changedDuringScan)
                        records.putIfAbsent(record.filename, record)
                }
                scanError.value = false
            } catch (failure: IOException) {
                scanError.value = true
            } finally {
                scanning = false
                changedDuringScan.clear()
                reconcile()
            }
        }
    }

    fun updatePresence(
        threadExists: (ThreadKey) -> Boolean?,
        queuedExists: (ThreadKey, String) -> Boolean?,
    ) {
        threadPresent = threadExists
        queuePresent = queuedExists
        reconcile()
    }

    fun editor(thread: ThreadKey?, queuedMessage: String? = null): MessageDraft {
        val filename =
            when {
                thread == null -> "new-message"
                queuedMessage == null -> id(thread.host + "\u0000" + thread.thread)
                else ->
                    "queued-" +
                        id(thread.host + "\u0000" + thread.thread + "\u0000" + queuedMessage)
            }
        val owner =
            if (thread == null) null else DraftRecord(filename, thread, queuedMessage, false)
        // A legacy filename identifies its owner when that thread or queued row opens.
        val known = records[filename]
        if (owner != null && known != null && known.thread == null) {
            index(
                filename,
                owner.copy(hasChanges = known.hasChanges, unreadable = known.unreadable),
            )
        }
        return editor(filename, owner)
    }

    fun editor(record: DraftRecord) = editor(record.filename, record)

    private fun editor(filename: String, owner: DraftRecord?): MessageDraft =
        editors
            .getOrPut(filename) {
                val file = File(directory, filename)
                MessageDraft(
                    file,
                    scope,
                    io,
                    owner = owner,
                    write = { request, content, bound -> write(file, request, content, bound) },
                    changed = { bound, content, cleanupRevision ->
                        if (bound != null)
                            index(
                                filename,
                                bound
                                    .copy(
                                        hasChanges = content.hasChanges,
                                        cleanupRevision = cleanupRevision,
                                        unreadable = false,
                                    )
                                    .takeIf { content.queuedOpen || content.hasChanges },
                            )
                    },
                    deleteUnreadable = { fingerprint ->
                        synchronized(this@MessageDrafts) {
                            removeUnreadableDraft(file, fingerprint)
                        }
                    },
                    readFailed = { bound ->
                        if (bound != null)
                            index(filename, bound.copy(hasChanges = true, unreadable = true))
                    },
                    writeFailed = { if (owner != null) scanError.value = true },
                    canLoad = {
                        val inactive = editors.values.filter { it.retainingText && !it.visible }
                        inactive.size < INACTIVE_DRAFT_LIMIT &&
                            inactive.sumOf { it.retainedBytes } < INACTIVE_TEXT_BYTES
                    },
                    release = { editor ->
                        if (editors.remove(filename, editor) && owner != null) reconcile()
                    },
                )
            }
            .also { editor -> if (owner?.thread != null) editor.bindOwner(owner) }

    private fun index(name: String, record: DraftRecord?) {
        if (scanning) changedDuringScan += name
        val previous = if (record == null) records.remove(name) else records.put(name, record)
        if (previous != record) reconcile()
    }

    private fun reconcile() {
        val visible = mutableListOf<DraftRecord>()
        for (record in records.values.toList()) {
            val confirmed =
                when {
                    record.thread == null -> null
                    record.message != null -> queuePresent(record.thread, record.message)
                    else -> threadPresent(record.thread)
                }
            if (confirmed == true && !record.unreadable) continue
            if (record.hasChanges || confirmed == null) visible += record
            else if (
                confirmed == false &&
                    editors[record.filename] == null &&
                    cleaning.add(record.filename)
            ) {
                scope.launch {
                    try {
                        val removed = withContext(io) { deleteUnmodified(record) }
                        if (removed && records[record.filename] == record)
                            index(record.filename, null)
                    } catch (failure: IOException) {
                        scanError.value = true
                    } finally {
                        cleaning -= record.filename
                    }
                }
            }
        }
        recovering.value = visible.sortedBy { it.filename }
    }

    // Check the on-disk revision under the writer's lock. An edit that raced a cleanup always wins.
    @Synchronized
    private fun deleteUnmodified(record: DraftRecord): Boolean {
        val file = File(directory, record.filename)
        try {
            if (readDraftRecord(file) != record) return false
            Files.delete(file.toPath())
        } catch (missing: NoSuchFileException) {
            // A completed Save or Cancel already removed it.
        }
        return true
    }

    // Capacity and replacement belong to one transaction even when two editors save at once.
    @Synchronized
    private fun write(file: File, request: String, content: DraftContent, queued: DraftRecord?) {
        if (content.text == null && content.attachments.isEmpty() && !content.queuedOpen) {
            Files.deleteIfExists(file.toPath())
            return
        }
        Files.createDirectories(directory.toPath())
        val temp = File(directory, ".writing")
        val files = directory.listFiles() ?: throw IOException("Could not list saved drafts")
        val others = files.filter { it != temp && it != file }
        if (!file.exists() && others.size >= maxFiles) throw DraftStorageFull()
        val remaining = maxOf(file.length(), maxBytes - others.sumOf { it.length() })
        if (content.characterCount > remaining) throw DraftStorageFull()
        try {
            FileOutputStream(temp).use { output ->
                val data = DataOutputStream(output.buffered())
                writeDraft(data, request, content, queued)
                if (output.channel.size() > remaining) throw DraftStorageFull()
                output.fd.sync()
            }
            Files.move(
                temp.toPath(),
                file.toPath(),
                StandardCopyOption.ATOMIC_MOVE,
                StandardCopyOption.REPLACE_EXISTING,
            )
        } finally {
            Files.deleteIfExists(temp.toPath())
        }
    }

    private fun id(value: String) = UUID.nameUUIDFromBytes(value.toByteArray()).toString()
}

internal enum class DraftProblem {
    Read,
    Write,
    Outstanding,
    Full,
}

/** Access from the UI dispatcher. A write takes an immutable snapshot before switching to I/O. */
internal class MessageDraft(
    private val file: File,
    private val scope: CoroutineScope,
    private val io: CoroutineDispatcher,
    private var owner: DraftRecord?,
    private val write: (String, DraftContent, DraftRecord?) -> Unit,
    private val changed: (DraftRecord?, DraftContent, String?) -> Unit,
    private val deleteUnreadable: (ByteArray) -> Boolean,
    private val readFailed: (DraftRecord?) -> Unit,
    private val writeFailed: () -> Unit,
    private val canLoad: () -> Boolean,
    private val release: (MessageDraft) -> Unit,
) {
    private var unassigned = false
    private val keepEmptyText
        get() = owner?.isQueued == true

    private var content by mutableStateOf(DraftContent())
    private var id: String? = null
    val requestId: String
        get() = id ?: UUID.randomUUID().toString().also { id = it }

    var restoredRequestId by mutableStateOf<String?>(null)
        private set

    var ready by mutableStateOf(false)
        private set

    var problem by mutableStateOf<DraftProblem?>(null)
        private set

    private var readers = 0
    private var submissions by mutableStateOf(emptySet<Long>())
    private var openingQueuedEdit by mutableStateOf(false)
    private var discardOnLoad = false
    private var firstRead = true
    private var failedFingerprint: ByteArray? = null
    val canDiscardUnreadable
        get() = problem == DraftProblem.Read && failedFingerprint != null

    private var reading = false
    private var writing = false
    private var scheduledSave: Job? = null
    private var revision = 0L
    private var saved = 0L
    val visible
        get() = readers > 0

    val retainingText
        get() = writing || revision != saved || submissions.isNotEmpty() || openingQueuedEdit

    val canSubmit
        get() = ready && revision !in submissions

    val retainedBytes
        get() = content.characterCount * Char.SIZE_BYTES

    val hasText
        get() = content.text != null

    val queuedEditOpen
        get() = content.queuedOpen || openingQueuedEdit

    // Opening an unmodified message also survives leaving the thread. Loading an existing
    // edit takes precedence over the host's prompt, including an intentionally empty edit.
    fun openQueuedEdit() {
        if (ready) {
            if (!content.queuedOpen) update(content.copy(queuedOpen = true))
        } else {
            discardOnLoad = false
            openingQueuedEdit = true
        }
    }

    fun editQueuedText(next: String, original: String) {
        update(DraftContent(next.takeUnless { it == original }, queuedOpen = true))
    }

    var text: String
        get() = content.text.orEmpty()
        set(next) = replace(next, attachments)

    var attachments: List<Attachment>
        get() = content.attachments
        set(next) = replace(text, next)

    fun replace(text: String, attachments: List<Attachment>) {
        update(
            DraftContent(
                text.takeIf { it.isNotEmpty() || keepEmptyText },
                attachments,
                queuedOpen = keepEmptyText,
            )
        )
    }

    fun bindOwner(known: DraftRecord) {
        owner = known
        if (ready && unassigned) {
            unassigned = false
            revision++
            publishRecord()
            save()
        }
    }

    private fun publishRecord() {
        if (owner != null) {
            val cleanup =
                if (content.queuedOpen && content.text.isNullOrEmpty()) requestId else null
            changed(owner, content, cleanup)
        }
    }

    private fun update(next: DraftContent) {
        if (!ready || content == next) return
        content = next
        id = null
        restoredRequestId = null
        revision++
        publishRecord()
        scheduledSave?.cancel()
        scheduledSave =
            scope.launch {
                delay(DRAFT_SAVE_DELAY_MILLIS)
                save()
            }
    }

    fun enter() {
        readers++
        if (!ready) load()
    }

    fun leave() {
        readers--
        save()
        releaseIfIdle()
    }

    fun retry() {
        if (ready) save() else load()
    }

    private fun load() {
        if (reading) return
        if (!canLoad()) {
            problem = DraftProblem.Outstanding
            return
        }
        reading = true
        problem = null
        scope.launch {
            try {
                val record = withContext(io) { loadDraft(file) }
                failedFingerprint = null
                content = record?.content ?: DraftContent()
                unassigned = record?.unassigned == true
                id = record?.request
                restoredRequestId = record?.request
                ready = true
                publishRecord()
                owner?.takeIf { it.thread != null && unassigned }?.let(::bindOwner)
                if (discardOnLoad) discard()
                else if (openingQueuedEdit) {
                    openingQueuedEdit = false
                    openQueuedEdit()
                    if (!visible) save()
                }
            } catch (failure: UnreadableDraft) {
                failedFingerprint = failure.fingerprint
                problem = DraftProblem.Read
                readFailed(owner)
            } finally {
                firstRead = false
                discardOnLoad = false
                reading = false
                releaseIfIdle()
            }
        }
    }

    fun discard() {
        openingQueuedEdit = false
        if (!ready) {
            // Cancel can dismiss the draft first being opened. A retry may read a repaired
            // replacement.
            discardOnLoad = firstRead && reading
            return
        }
        update(DraftContent())
        save()
    }

    /** Explicitly discard only the unreadable bytes the user just inspected. */
    fun discardUnreadable(): Boolean {
        val expected = failedFingerprint ?: return false
        if (reading || !canDiscardUnreadable) return false
        reading = true
        problem = null
        scope.launch {
            try {
                if (withContext(io) { deleteUnreadable(expected) }) {
                    failedFingerprint = null
                    openingQueuedEdit = false
                    discardOnLoad = false
                    content = DraftContent()
                    ready = true
                    publishRecord()
                }
            } catch (failure: IOException) {
                problem = DraftProblem.Read
            } finally {
                reading = false
                if (!ready && problem == null) load()
                releaseIfIdle()
            }
        }
        return true
    }

    fun discardIfCurrent(request: String): Boolean {
        if (!ready || requestId != request) return false
        discard()
        return true
    }

    fun confirmed(request: String) {
        if (restoredRequestId == request) discard()
    }

    /** Keep the saved text until the store confirms the send. A newer edit always wins. */
    fun submit(): (Boolean) -> Boolean {
        val submitted = revision
        submissions += submitted
        restoredRequestId = null
        save()
        return { accepted ->
            val unchanged = revision == submitted
            if (accepted && unchanged) {
                discard()
            }
            submissions -= submitted
            releaseIfIdle()
            unchanged
        }
    }

    fun save() {
        scheduledSave?.cancel()
        scheduledSave = null
        if (!ready || writing || saved == revision) return
        writing = true
        problem = null
        scope.launch {
            try {
                while (saved != revision) {
                    val version = revision
                    val snapshot = content
                    val request = requestId
                    val bound = owner
                    withContext(io) { write(request, snapshot, bound) }
                    saved = version
                }
            } catch (full: DraftStorageFull) {
                problem = DraftProblem.Full
                writeFailed()
            } catch (failure: IOException) {
                problem = DraftProblem.Write
                writeFailed()
            } finally {
                writing = false
                releaseIfIdle()
            }
        }
    }

    private fun releaseIfIdle() {
        if (!visible && !reading && !retainingText) release(this)
    }
}
