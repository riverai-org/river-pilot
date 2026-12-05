package ai.river.pilot

import ai.river.pilot.kit.Attachment
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.ThreadKey
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.security.DigestInputStream
import java.security.MessageDigest
import kotlinx.serialization.SerializationException
import kotlinx.serialization.encodeToString

internal data class DraftRecord(
    val filename: String,
    val thread: ThreadKey?,
    val message: String?,
    val hasChanges: Boolean,
    val cleanupRevision: String? = null,
    val unreadable: Boolean = false,
) {
    val isQueued: Boolean
        get() = filename.startsWith("queued-")
}

private const val THREAD_HEADER = "thread-draft-1"
private const val QUEUED_HEADER = "queued-edit-1"

private data class DraftHeader(
    val request: String,
    val record: DraftRecord? = null,
    val hasText: Boolean = true,
    val hasAttachments: Boolean = false,
)

private fun DataInputStream.header(file: File): DraftHeader {
    val first = readUTF()
    if (first == THREAD_HEADER) {
        val thread = ThreadKey(readUTF(), readUTF())
        val request = readUTF()
        return DraftHeader(
            request,
            DraftRecord(file.name, thread, null, true),
            hasText = readBoolean(),
            hasAttachments = readBoolean(),
        )
    }
    if (first == QUEUED_HEADER) {
        val thread = ThreadKey(readUTF(), readUTF())
        val message = readUTF()
        val request = readUTF()
        val hasText = readBoolean()
        val changed = readBoolean()
        return DraftHeader(
            request,
            DraftRecord(file.name, thread, message, changed, request.takeUnless { changed }),
            hasText,
        )
    }
    val request = first.ifEmpty { readUTF() }
    // Older files use opaque names. Keep them available before the original thread is opened.
    val legacy = if (file.name == "new-message") null else DraftRecord(file.name, null, null, true)
    return DraftHeader(request, legacy, hasAttachments = first.isEmpty())
}

internal fun readDraftRecord(file: File): DraftRecord =
    DataInputStream(Files.newInputStream(file.toPath()).buffered()).use {
        checkNotNull(it.header(file).record)
    }

internal data class LoadedDraft(
    val request: String,
    val content: DraftContent,
    val unassigned: Boolean,
)

internal fun readDraft(file: File): LoadedDraft =
    DataInputStream(Files.newInputStream(file.toPath()).buffered()).use { input ->
        val header = input.header(file)
        val reader = input.bufferedReader(Charsets.UTF_8)
        val attachments =
            if (header.hasAttachments) {
                val json = reader.readLine() ?: throw IOException("Missing draft attachments")
                try {
                    RiverPilotJson.decodeFromString<List<Attachment>>(json)
                } catch (failure: SerializationException) {
                    throw IOException("Unreadable draft attachments", failure)
                }
            } else emptyList()
        LoadedDraft(
            header.request,
            DraftContent(
                if (header.hasText) reader.readText() else null,
                attachments,
                header.record?.isQueued == true,
            ),
            header.record != null && header.record.thread == null,
        )
    }

/** Capture the bytes of a failed read so a later Discard cannot remove a replacement file. */
internal class UnreadableDraft(val fingerprint: ByteArray?, cause: IOException) : IOException(cause)

private fun fingerprint(file: File): ByteArray {
    val digest = MessageDigest.getInstance("SHA-256")
    DigestInputStream(Files.newInputStream(file.toPath()), digest).use { input ->
        val buffer = ByteArray(DEFAULT_BUFFER_SIZE)
        while (input.read(buffer) >= 0) {
            /* The digest receives each byte read. */
        }
    }
    return digest.digest()
}

internal fun loadDraft(file: File): LoadedDraft? =
    try {
        readDraft(file)
    } catch (missing: NoSuchFileException) {
        null
    } catch (failure: IOException) {
        val bytes =
            try {
                fingerprint(file)
            } catch (unavailable: IOException) {
                null
            }
        throw UnreadableDraft(bytes, failure)
    }

/** The caller holds the same lock as atomic record replacement. */
internal fun removeUnreadableDraft(file: File, expected: ByteArray): Boolean =
    try {
        if (!fingerprint(file).contentEquals(expected)) false
        else {
            try {
                readDraft(file)
                false
            } catch (stillUnreadable: IOException) {
                Files.delete(file.toPath())
                true
            }
        }
    } catch (missing: NoSuchFileException) {
        true
    }

internal fun writeDraft(
    data: DataOutputStream,
    request: String,
    content: DraftContent,
    owner: DraftRecord?,
) {
    if (owner?.thread != null && owner.message != null) {
        data.writeUTF(QUEUED_HEADER)
        data.writeUTF(owner.thread.host)
        data.writeUTF(owner.thread.thread)
        data.writeUTF(owner.message)
        data.writeUTF(request)
        data.writeBoolean(content.text != null)
        data.writeBoolean(!content.text.isNullOrEmpty())
    } else if (owner?.thread != null) {
        data.writeUTF(THREAD_HEADER)
        data.writeUTF(owner.thread.host)
        data.writeUTF(owner.thread.thread)
        data.writeUTF(request)
        data.writeBoolean(content.text != null)
        data.writeBoolean(content.attachments.isNotEmpty())
    } else {
        if (content.attachments.isNotEmpty()) data.writeUTF("")
        data.writeUTF(request)
    }
    val writer = data.writer(Charsets.UTF_8)
    if (content.attachments.isNotEmpty()) {
        writer.write(RiverPilotJson.encodeToString(content.attachments))
        writer.write("\n")
    }
    writer.write(content.text.orEmpty())
    writer.flush()
}
