package ai.river.pilot.kit

import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.decodeFromStream
import kotlinx.serialization.json.encodeToStream
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.IOException
import java.io.OutputStream
import java.io.FileOutputStream
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.StandardCopyOption
import java.util.UUID

/** Private to one relay. All reads, encodes and atomic replacements run off the UI thread. */
@OptIn(ExperimentalSerializationApi::class)
internal class PhoneStorage(root: File, relay: String) {
    private val directory = File(root, fileId(relay))
    private val outbox = File(directory, "outbox.json")

    /**
     * The sends a build from before attachments must not replay: it would send each as a plain
     * message, under a command ID the host may already hold for the real one, and the host
     * refuses an ID with another action. That build reads and
     * rewrites `outbox.json` alone, so after a downgrade these stay here, unsent, for the next
     * upgrade.
     */
    private val newerOutbox = File(directory, "outbox-2.json")

    @Serializable
    data class Envelope(val host: String, val send: PendingSend)

    @Serializable
    private data class Request(val host: String, val thread: String, val id: String)

    private fun Envelope.request() = Request(host, send.item.threadId, send.id)

    /** The first entry also remembers request order across a downgrade that rewrites only the plain file. */
    @Serializable
    private data class Placed(val index: Int, val host: String, val send: PendingSend, val order: List<Request>? = null)

    @Serializable
    data class Sidebar(val id: String, val name: String, val lastSeen: Long, val snapshot: Snapshot) {
        fun offline() = HostState(
            id, name, online = false, lastSeen = lastSeen, snapshot = snapshot,
            warps = snapshot.warps.orEmpty(), repoUrls = snapshot.repoUrls.orEmpty(),
        )
    }

    @Serializable
    data class Conversation(val host: String, val thread: String, val before: Long?, val items: List<Item>)

    data class Cache(val hosts: List<HostState>, val transcripts: Map<ThreadKey, TranscriptState>)

    /** Last verified command IDs in each file, including the first write of a partially completed save. */
    private var plainCommands = emptySet<String>()
    var savedCommands = emptySet<String>()
        private set

    /** A malformed file is kept intact; the independent, readable half of the queue is still restored. */
    fun readOutbox(onQuarantined: (String) -> Unit = {}): List<Envelope> {
        val plain = readQueue<List<Envelope>>(outbox, onQuarantined).orEmpty()
        val newer = readQueue<List<Placed>>(newerOutbox, onQuarantined).orEmpty()
        plainCommands = plain.mapNotNullTo(HashSet()) { it.send.commandId }
        savedCommands = newer.mapNotNullTo(plainCommands.toMutableSet()) { it.send.commandId }
        val order = newer.firstOrNull()?.order
        if (order != null) {
            val remaining = (plain + newer.map { Envelope(it.host, it.send) }).associateByTo(LinkedHashMap()) { it.request() }
            return buildList {
                for (request in order) remaining.remove(request)?.let(::add)
                addAll(remaining.values) // New sends from the older build follow the surviving original requests.
            }
        }
        val entries = ArrayList(plain)
        // The original sidecar format recorded only numeric positions.
        for (placed in newer.sortedBy { it.index }) {
            entries.add(placed.index.coerceIn(0, entries.size), Envelope(placed.host, placed.send))
        }
        return entries
    }

    private inline fun <reified T> readQueue(file: File, onQuarantined: (String) -> Unit): T? = try {
        Files.newInputStream(file.toPath()).buffered().use { RiverPilotJson.decodeFromStream<T>(it) }
    } catch (missing: NoSuchFileException) {
        null
    } catch (malformed: SerializationException) {
        val backup = file.resolveSibling("${file.nameWithoutExtension}.unreadable-${UUID.randomUUID()}.json")
        Files.move(file.toPath(), backup.toPath(), StandardCopyOption.ATOMIC_MOVE)
        onQuarantined(backup.name)
        null
    }

    fun writeOutbox(entries: List<Envelope>) {
        val newer = ArrayList<Placed>()
        entries.forEachIndexed { index, entry ->
            if (!entry.send.isLegacyShape) {
                val order = if (newer.isEmpty()) entries.map { it.request() } else null
                newer.add(Placed(index, entry.host, entry.send, order))
            }
        }
        // The newer file first: a crash between the two can leave a request in both files.
        // Restore coalesces by request ID. Older builds still only read the plain messages.
        if (newer.isEmpty()) Files.deleteIfExists(newerOutbox.toPath())
        else replace(newerOutbox, durable = true) { RiverPilotJson.encodeToStream(newer, it) }
        val newerCommands = newer.mapNotNullTo(HashSet()) { it.send.commandId }
        try {
            val plain = entries.filter { it.send.isLegacyShape }
            replace(outbox, durable = true) { RiverPilotJson.encodeToStream(plain, it) }
            plainCommands = plain.mapNotNullTo(HashSet()) { it.send.commandId }
        } finally {
            savedCommands = plainCommands + newerCommands
        }
    }

    fun readCache(): Cache {
        val hosts = records<Sidebar>("sidebar", SIDEBAR_BYTES).map(Sidebar::offline)
        val transcripts = records<Conversation>("threads", THREAD_BYTES).associate { row ->
            ThreadKey(row.host, row.thread) to TranscriptState(loaded = true, before = row.before).withItems(row.items)
        }
        return Cache(hosts, transcripts)
    }

    fun saveSidebar(host: HostState) {
        val snapshot = host.snapshot?.copy(warps = host.warps, repoUrls = host.repoUrls) ?: return
        val row = Sidebar(host.id, host.name, host.lastSeen, snapshot)
        val file = File(File(directory, "sidebar"), fileId(host.id))
        val bytes = encodeSidebar(row, host)
        if (bytes != null) {
            replace(file) { it.write(bytes) }
            trim(file.parentFile!!)
        }
        // If even the smallest tier (host metadata + capabilities + warps with zero rows) still
        // exceeds SIDEBAR_BYTES, keep any previous cached sidebar intact rather than deleting it.
    }

    private fun encodeSidebar(row: Sidebar, host: HostState): ByteArray? {
        fun fit(snapshot: Snapshot): ByteArray? =
            boundedRecord(row.copy(snapshot = snapshot), SIDEBAR_BYTES)

        val full = boundedRecord(row, SIDEBAR_BYTES)
        if (full != null) return full

        // Keep the full sidebar when stripping non-pending items and repo URLs is enough.
        val snapshot = row.snapshot
        val pendingItems = snapshot.items.filter { it.isPendingRequest }
        val compact = fit(snapshot.copy(items = pendingItems, repoUrls = null))
        if (compact != null) return compact

        // Fallback for large hosts whose full Snapshot exceeds SIDEBAR_BYTES: keep sidebarThreads
        // (synthesized from non-retired threads for older daemons), warps, capabilities,
        // retiredTitles, alerts, and pending requests if they fit, stripping heavy payloads so a
        // cached thread list is never silently deleted.
        val sidebarRows =
            snapshot.sidebarThreads
                ?: snapshot.threads
                    .filter { it.placement != Placement.Retired }
                    .map { thread ->
                        SidebarThread(
                            id = thread.id,
                            host = host.id,
                            title = thread.title,
                            placement = thread.placement,
                            position = thread.position,
                            warp = thread.warp,
                            parent = thread.parent,
                            status = thread.status,
                            unread = thread.unread,
                            compacting = thread.compacting,
                        )
                    }

        val lightweight =
            Snapshot(
                threads = emptyList(),
                items = pendingItems,
                queued = emptyList(),
                alerts = snapshot.alerts,
                warps = host.warps,
                capabilities = snapshot.capabilities,
                sidebarThreads = sidebarRows,
                retiredTitles = snapshot.retiredTitles,
            )
        val lightBytes = fit(lightweight)
        if (lightBytes != null) return lightBytes

        val withoutPending = lightweight.copy(items = emptyList())
        val withoutPendingBytes = fit(withoutPending)
        if (withoutPendingBytes != null) return withoutPendingBytes

        val sidebarIds = sidebarRows.mapTo(HashSet()) { it.id }
        val scopedAlerts = snapshot.alerts.filterKeys { it in sidebarIds }
        val withoutRetired = withoutPending.copy(retiredTitles = null, alerts = scopedAlerts)
        val withoutRetiredBytes = fit(withoutRetired)
        if (withoutRetiredBytes != null) return withoutRetiredBytes

        val minimal = withoutRetired.copy(alerts = emptyMap())
        val minimalBytes = fit(minimal)
        if (minimalBytes != null) return minimalBytes

        val cappedRows =
            sidebarRows
                .sortedWith(
                    compareBy<SidebarThread>(
                        { if (it.placement == Placement.Active) 0 else 1 },
                        { it.position },
                        { it.id },
                    )
                )
                .map { entry ->
                    val cappedTitle = truncateTitle(entry.title)
                    if (cappedTitle.length < entry.title.length) {
                        entry.copy(title = cappedTitle)
                    } else {
                        entry
                    }
                }
        val cappedBytes = fit(minimal.copy(sidebarThreads = cappedRows))
        if (cappedBytes != null) return cappedBytes

        var low = 0
        var high = cappedRows.size - 1
        var best: ByteArray? = null
        while (low <= high) {
            val mid = (low + high) ushr 1
            val attempt = fit(minimal.copy(sidebarThreads = cappedRows.take(mid)))
            if (attempt != null) {
                best = attempt
                low = mid + 1
            } else {
                high = mid - 1
            }
        }
        return best
    }

    private fun truncateTitle(title: String): String {
        if (title.length <= MAX_FALLBACK_TITLE_CHARS) return title
        var end = MAX_FALLBACK_TITLE_CHARS
        if (end > 0 && Character.isHighSurrogate(title[end - 1])) end--
        return title.substring(0, end)
    }

    fun saveConversation(key: ThreadKey, state: TranscriptState?) {
        val folder = File(directory, "threads")
        val name = fileId(key.host + "\u0000" + key.thread)
        val file = File(folder, name)
        if (state == null) {
            Files.deleteIfExists(file.toPath())
            return
        }
        var items = state.items.takeLast(160).map { item ->
            // Tool output is already fetched on demand. Avoid persisting whole large replies as a preview.
            val text = item.text.take(4096)
            item.copy(
                text = text,
                textBytes = if (text.length < item.text.length) item.textBytes ?: item.text.toByteArray().size.toLong() else item.textBytes,
                tool = item.tool?.let { tool -> tool.copy(output = null, outputBytes = tool.outputBytes ?: tool.output?.toByteArray()?.size?.toLong()) },
            )
        }
        while (true) {
            if (items.isEmpty() && state.items.isNotEmpty()) {
                Files.deleteIfExists(file.toPath())
                return
            }
            val before = if (items.size < state.items.size) items.firstOrNull()?.seq ?: state.before else state.before
            val bytes = boundedRecord(Conversation(key.host, key.thread, before, items), THREAD_BYTES)
            if (bytes != null) {
                replace(file) { it.write(bytes) }
                trim(folder)
                return
            }
            if (items.isEmpty()) {
                Files.deleteIfExists(file.toPath())
                return
            }
            items = items.takeLast(items.size / 2)
        }
    }

    private inline fun <reified T> records(folder: String, maxBytes: Int): List<T> =
        File(directory, folder).listFiles().orEmpty()
            .filter { it.isFile && !it.name.endsWith(".tmp") && it.length() <= maxBytes }
            .sortedByDescending(File::lastModified).take(COUNT).mapNotNull {
                // Cache entries can be fetched again independently. An unreadable outbox must be preserved.
                runCatching { it.inputStream().buffered().use { input -> RiverPilotJson.decodeFromStream<T>(input) } }.getOrNull()
            }

    private fun cacheFiles() = listOf("sidebar", "threads").flatMap { File(directory, it).listFiles().orEmpty().toList() }

    fun cacheBytes(): Long = cacheFiles().sumOf(File::length)

    fun clearCache() {
        cacheFiles().forEach { Files.deleteIfExists(it.toPath()) }
    }

    /** Removes cached sidebar and conversation previews for `hostId`; never touches the outbox. */
    fun deleteHostCache(hostId: String) {
        Files.deleteIfExists(File(File(directory, "sidebar"), fileId(hostId)).toPath())
        val threads = File(directory, "threads").listFiles().orEmpty()
        for (file in threads) {
            if (!file.isFile || file.name.endsWith(".tmp")) continue
            val host =
                runCatching {
                    file.inputStream().buffered().use { input ->
                        RiverPilotJson.decodeFromStream<Conversation>(input).host
                    }
                }.getOrNull()
            if (host == hostId) Files.deleteIfExists(file.toPath())
        }
    }

    private class TooLarge : IOException()

    /** Stop encoding at the file budget even if the host sent megabytes of tool arguments. */
    private inline fun <reified T> boundedRecord(value: T, limit: Int): ByteArray? {
        val bytes = ByteArrayOutputStream()
        val sink = object : OutputStream() {
            override fun write(byte: Int) {
                if (bytes.size() >= limit) throw TooLarge()
                bytes.write(byte)
            }

            override fun write(chunk: ByteArray, offset: Int, length: Int) {
                if (length > limit - bytes.size()) throw TooLarge()
                bytes.write(chunk, offset, length)
            }
        }
        return try {
            RiverPilotJson.encodeToStream(value, sink)
            bytes.toByteArray()
        } catch (oversized: TooLarge) {
            null
        }
    }

    private fun trim(folder: File) {
        folder.listFiles().orEmpty().filter { !it.name.endsWith(".tmp") }
            .sortedByDescending(File::lastModified).drop(COUNT).forEach { Files.deleteIfExists(it.toPath()) }
    }

    private fun replace(file: File, durable: Boolean = false, write: (OutputStream) -> Unit) {
        Files.createDirectories(file.parentFile!!.toPath())
        val temp = File(file.parentFile, file.name + ".tmp")
        FileOutputStream(temp).use { output ->
            write(output)
            if (durable) output.fd.sync()
        }
        Files.move(temp.toPath(), file.toPath(), StandardCopyOption.ATOMIC_MOVE, StandardCopyOption.REPLACE_EXISTING)
    }

    companion object {
        private const val COUNT = 8
        private const val THREAD_BYTES = 512 * 1024
        private const val SIDEBAR_BYTES = 8 * 1024 * 1024
        private const val MAX_FALLBACK_TITLE_CHARS = 512
        const val CACHE_BUDGET_BYTES: Long = COUNT.toLong() * (SIDEBAR_BYTES + THREAD_BYTES)
        private fun fileId(value: String) = UUID.nameUUIDFromBytes(value.toByteArray()).toString()
    }
}
