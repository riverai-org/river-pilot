package ai.river.pilot

import ai.river.pilot.kit.DirectPairing
import ai.river.pilot.kit.ItemKind
import ai.river.pilot.kit.ItemState
import ai.river.pilot.kit.Placement
import ai.river.pilot.kit.RiverPilotJson
import ai.river.pilot.kit.Snapshot
import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.kit.ThreadStatus
import ai.river.pilot.kit.TranscriptPage
import ai.river.pilot.kit.decode
import ai.river.pilot.kit.toJson
import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit
import java.util.UUID
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

internal const val THREAD_ALERT_CHANNEL = "thread-alerts"
private const val OPEN = "ai.river.pilot.OPEN_THREAD."
private const val ENABLED = "enabled"
private const val MAX_BASELINE_PAGES = 4
private const val NEEDS_YOU = "needsYou"
private const val FINISHED_REPLIES = "finishedReplies"

internal enum class ThreadAlertChoice {
    Default,
    Always,
    Mute,
}

private enum class AlertKind(val text: Int) {
    Attention(R.string.thread_alert_attention),
    Reply(R.string.thread_alert_finished),
    Finished(R.string.thread_alert_turn),
    Stopped(R.string.thread_alert_stopped),
}

private data class AlertPolicy(
    val needsYou: Boolean,
    val replies: Boolean,
    val always: Set<String>,
    val muted: Set<String>,
) {
    val wanted: Boolean
        get() = needsYou || replies || always.isNotEmpty()

    fun choice(id: String) =
        when (id) {
            in muted -> ThreadAlertChoice.Mute
            in always -> ThreadAlertChoice.Always
            else -> ThreadAlertChoice.Default
        }

    fun allows(id: String, kind: AlertKind): Boolean =
        when (choice(id)) {
            ThreadAlertChoice.Mute -> false
            ThreadAlertChoice.Always -> true
            ThreadAlertChoice.Default ->
                when (kind) {
                    AlertKind.Attention -> needsYou
                    AlertKind.Reply -> replies
                    AlertKind.Finished,
                    AlertKind.Stopped -> false
                }
        }
}

/** Only the owner's live rows, never another computer's sidebar or a restored cache. */
private data class AlertMarks(
    val attention: Set<String>,
    val finished: Set<String>,
    val read: Set<String>,
    val working: Set<String>,
    val stopped: Set<String>,
) {
    // One ticket per thread. Attention takes precedence over a concurrent unread edge.
    fun kind(id: String, policy: AlertPolicy) =
        when {
            id in attention && policy.allows(id, AlertKind.Attention) -> AlertKind.Attention
            id in finished -> AlertKind.Reply
            id in read -> AlertKind.Finished
            id in stopped -> AlertKind.Stopped
            else -> null
        }
}

private fun Snapshot.marks(always: Set<String>): AlertMarks {
    val attention = mutableSetOf<String>()
    val finished = mutableSetOf<String>()
    val read = mutableSetOf<String>()
    val working = mutableSetOf<String>()
    val stopped = mutableSetOf<String>()
    val pending = items.filter { it.isPendingRequest }.mapTo(hashSetOf()) { it.threadId }
    for (thread in threads) {
        if (thread.placement == Placement.Retired) continue
        val id = thread.id
        if (
            thread.status == ThreadStatus.Waiting ||
                thread.status == ThreadStatus.Failed ||
                thread.status == ThreadStatus.Disconnected ||
                id in pending ||
                (alerts[id] ?: 0) > 0
        )
            attention.add(id)
        if (thread.status == ThreadStatus.Idle) {
            if (thread.unread) finished.add(id) else read.add(id)
        } else if (id in always && id !in attention) {
            if (thread.status.isBusy) working.add(id)
            if (thread.status == ThreadStatus.Killed) stopped.add(id)
        }
    }
    return AlertMarks(attention, finished, read, working, stopped)
}

/** All decisions and preference changes are serialized on main. No message text is saved. */
internal class ThreadAlerts(
    private val context: Context,
    private val model: AppModel,
    private val scope: CoroutineScope,
) {
    private val prefs = context.getSharedPreferences("thread-alerts", Context.MODE_PRIVATE)
    private val manager
        get() = context.getSystemService(NotificationManager::class.java)

    var enabled by mutableStateOf(prefs.getBoolean(ENABLED, false))
        private set

    // The original opt-in covered both categories. Keep it as the gate for all overrides.
    var needsYou by mutableStateOf(prefs.getBoolean(NEEDS_YOU, true))
        private set

    var finishedReplies by mutableStateOf(prefs.getBoolean(FINISHED_REPLIES, true))
        private set

    private fun policy(pair: DirectPairing) =
        AlertPolicy(
            needsYou,
            finishedReplies,
            prefs.getStringSet("always:${pair.identity}", null).orEmpty(),
            prefs.getStringSet("muted:${pair.identity}", null).orEmpty(),
        )

    val active: Boolean
        get() = enabled && model.pairings.any { policy(it).wanted }

    fun choice(key: ThreadKey): ThreadAlertChoice? =
        model.pairingFor(key.host)?.let { policy(it).choice(key.thread) }

    fun choose(key: ThreadKey, choice: ThreadAlertChoice) {
        val pair = model.pairingFor(key.host) ?: return
        val previous = policy(pair)
        if (previous.choice(key.thread) == choice) return
        prefs.edit {
            putStringSet(
                "always:${pair.identity}",
                if (choice == ThreadAlertChoice.Always) previous.always + key.thread
                else previous.always - key.thread,
            )
            putStringSet(
                "muted:${pair.identity}",
                if (choice == ThreadAlertChoice.Mute) previous.muted + key.thread
                else previous.muted - key.thread,
            )
        }
        preferencesChanged(mapOf(pair to previous))
    }

    fun categories(needsYou: Boolean, finishedReplies: Boolean) {
        val previous = model.pairings.associateWith(::policy)
        this.needsYou = needsYou
        this.finishedReplies = finishedReplies
        prefs.edit {
            putBoolean(NEEDS_YOU, needsYou)
            putBoolean(FINISHED_REPLIES, finishedReplies)
        }
        preferencesChanged(previous)
    }

    private fun preferencesChanged(pairs: Map<DirectPairing, AlertPolicy>) {
        if (!enabled) return
        cancelOpening()
        checking?.cancel()
        watching?.cancel()
        watching = null
        for ((pair, previous) in pairs) {
            val policy = policy(pair)
            if (!policy.wanted) {
                clear(pair)
                continue
            }
            val marks = previousMarks(pair)
            val tokens =
                tickets(pair).filter { (id, token) ->
                    val keep =
                        marks.kind(id, previous)?.let {
                            it == marks.kind(id, policy) && policy.allows(id, it)
                        } == true
                    if (!keep) manager?.cancel(token, 0)
                    keep
                }
            // Keep the read edge for manual unread detection. Refresh its transcript baseline
            // silently on the next observation, even if the sidebar did not otherwise change.
            val reseed = "reseed:${pair.identity}"
            val pending = prefs.getStringSet(reseed, null).orEmpty()
            val newlyAllowed =
                marks.read.filterTo(mutableSetOf()) {
                    (it in pending || !previous.allows(it, AlertKind.Reply)) &&
                        policy.allows(it, AlertKind.Reply)
                }
            prefs.edit {
                putString("tickets:${pair.identity}", tokens.toJson().toString())
                putStringSet(reseed, newlyAllowed)
            }
        }
        reconcile()
    }

    private var watching: Job? = null
    private var opening: Job? = null
    private var visible = false
    private var paused = true
    private var checking: Job? = null

    fun allowed(): Boolean {
        val service = manager ?: return false
        return (Build.VERSION.SDK_INT < 33 ||
            context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) ==
                PackageManager.PERMISSION_GRANTED) &&
            service.areNotificationsEnabled() &&
            service.getNotificationChannel(THREAD_ALERT_CHANNEL)?.importance !=
                NotificationManager.IMPORTANCE_NONE
    }

    fun choose(on: Boolean) {
        if (on && (!model.connects || !allowed())) return
        enabled = on
        if (on) {
            prefs.edit { putBoolean(ENABLED, true) }
            reconcile()
        } else {
            cancelOpening()
            checking?.cancel()
            watching?.cancel()
            watching = null
            for (pair in model.pairings) clear(pair)
            prefs.edit { remove(ENABLED) }
            scheduleThreadRefresh(context, false)
        }
    }

    fun reconcile() {
        if (!enabled) return
        if (!model.connects || !allowed()) return choose(false)
        if (!active) {
            scheduleThreadRefresh(context, false)
            return
        }
        manager?.createNotificationChannel(
            NotificationChannel(
                THREAD_ALERT_CHANNEL,
                context.getString(R.string.thread_alerts),
                NotificationManager.IMPORTANCE_DEFAULT,
            )
        )
        scheduleThreadRefresh(context, true)
        if (paused || watching != null) return
        watching =
            scope.launch {
                model.store.hosts.collectLatest { hosts ->
                    val notify = !visible
                    for (host in hosts) {
                        val pair = model.pairingFor(host.id) ?: continue
                        val snapshot = host.snapshot ?: continue
                        if (!host.hasCurrentSnapshot) continue
                        observe(pair, snapshot, notify, { model.store.host(host.id) === host }) { id
                            ->
                            model.store.call(host.id, "transcript_page", pageArguments(id))
                        }
                    }
                }
            }
    }

    fun foreground() {
        visible = true
        paused = false
        checking?.cancel()
        reconcile()
    }

    fun background() {
        visible = false
        cancelOpening()
    }

    fun paused() {
        paused = true
        watching?.cancel()
        watching = null
    }

    fun forget(pair: DirectPairing) {
        cancelOpening()
        checking?.cancel()
        clear(pair)
        prefs.edit {
            remove("always:${pair.identity}")
            remove("muted:${pair.identity}")
        }
        reconcile()
    }

    private fun clear(pair: DirectPairing) {
        for (token in tickets(pair).values) manager?.cancel(token, 0)
        prefs.edit {
            remove("attention:${pair.identity}")
            remove("finished:${pair.identity}")
            remove("read:${pair.identity}")
            remove("working:${pair.identity}")
            remove("stopped:${pair.identity}")
            remove("replies:${pair.identity}")
            remove("reseed:${pair.identity}")
            remove("tickets:${pair.identity}")
        }
    }

    /**
     * A short, read-only check. Do not run the outbox, updater or auto-pairing on a cold job wake.
     */
    suspend fun refresh(fetch: suspend (DirectPairing) -> Unit, release: () -> Unit) {
        if (!paused || checking != null || !active || !allowed()) return
        checking = currentCoroutineContext()[Job]
        try {
            withTimeoutOrNull(20_000) {
                for (pair in model.pairings) if (policy(pair).wanted) launch { fetch(pair) }
            }
        } finally {
            checking = null
            if (paused) release()
        }
    }

    private fun previousMarks(pair: DirectPairing) =
        AlertMarks(
            prefs.getStringSet("attention:${pair.identity}", null).orEmpty(),
            prefs.getStringSet("finished:${pair.identity}", null).orEmpty(),
            prefs.getStringSet("read:${pair.identity}", null).orEmpty(),
            prefs.getStringSet("working:${pair.identity}", null).orEmpty(),
            prefs.getStringSet("stopped:${pair.identity}", null).orEmpty(),
        )

    /** First live reading is a baseline. Also advance it silently while the app is visible. */
    suspend fun observe(
        pair: DirectPairing,
        snapshot: Snapshot,
        notify: Boolean,
        current: () -> Boolean,
        page: suspend (String) -> JsonElement,
    ) {
        val policy = policy(pair)
        if (!enabled || !policy.wanted) return
        val marks = withContext(Dispatchers.Default) { snapshot.marks(policy.always) }
        fun valid() =
            enabled && model.pairingFor(pair.hostId) == pair && current() && policy(pair) == policy
        if (!valid()) return
        val replies = "replies:${pair.identity}"
        val old = previousMarks(pair)
        val known = prefs.contains("attention:${pair.identity}")
        val reseed = prefs.getStringSet("reseed:${pair.identity}", null).orEmpty()
        if (known && old == marks && reseed.isEmpty()) return
        val due = mutableMapOf<String, AlertKind>()
        val canPost = known && notify && !visible && allowed()
        if (canPost) {
            for (id in marks.attention - old.attention) {
                if (policy.allows(id, AlertKind.Attention)) due[id] = AlertKind.Attention
            }
            // Always also reports turns that end without leaving an unread reply.
            for (id in old.working) {
                val kind = marks.kind(id, policy)
                if (
                    (kind == AlertKind.Finished || kind == AlertKind.Stopped) &&
                        policy.allows(id, kind)
                )
                    due[id] = kind
            }
        }
        val saved = prefs.getString(replies, null)
        val seen =
            withContext(Dispatchers.Default) {
                val previous =
                    saved?.let { RiverPilotJson.decodeFromString<Map<String, ReplyMark>>(it) }
                previous.orEmpty().filterTo(mutableMapOf()) {
                    it.key in snapshot.owned && policy.allows(it.key, AlertKind.Reply)
                }
            }
        // Idle rows can be marked unread by hand. Sample the read side of that edge too,
        // but never walk the whole sidebar for a baseline when first enabled or restarted.
        val candidates =
            if (canPost)
                (marks.finished - old.finished).filterTo(mutableSetOf()) {
                    marks.kind(it, policy) == AlertKind.Reply && policy.allows(it, AlertKind.Reply)
                }
            else emptySet()
        // Bound each observation, not the number of threads that can eventually be sampled.
        val remaining =
            reseed.filterTo(mutableSetOf()) {
                it in marks.read && policy.allows(it, AlertKind.Reply)
            }
        val baseline =
            marks.read
                .asSequence()
                .filter { (it !in old.read || it in reseed) && policy.allows(it, AlertKind.Reply) }
                .take(MAX_BASELINE_PAGES)
        withTimeoutOrNull(5_000) {
            for (id in candidates.asSequence() + baseline) {
                if (!valid()) break
                val reply = latestReply(id, page, read = id in marks.read) ?: continue
                remaining.remove(id)
                val previous = seen[id]
                if (previous != null && !reply.newerThan(previous)) continue
                seen[id] = reply
                // If a read baseline was skipped or timed out, the first page can only establish
                // it.
                if (
                    id in candidates && reply.first != null && (previous != null || id !in old.read)
                ) {
                    due[id] = AlertKind.Reply
                }
            }
        }
        val updated = withContext(Dispatchers.Default) { seen.toJson().toString() }
        currentCoroutineContext().ensureActive()
        if (!valid()) return
        val tokens = tickets(pair).toMutableMap()
        for ((id, token) in tokens.toMap()) {
            if (id in due || old.kind(id, policy) != marks.kind(id, policy)) {
                manager?.cancel(token, 0)
                tokens.remove(id)
            }
        }
        if (!visible && due.isNotEmpty() && allowed()) {
            for ((id, kind) in due) post(kind.text)?.let { tokens[id] = it }
        }
        prefs.edit {
            putStringSet("attention:${pair.identity}", marks.attention)
            putStringSet("finished:${pair.identity}", marks.finished)
            putStringSet("read:${pair.identity}", marks.read)
            putStringSet("working:${pair.identity}", marks.working)
            putStringSet("stopped:${pair.identity}", marks.stopped)
            putStringSet("reseed:${pair.identity}", remaining)
            putString(replies, updated)
            putString("tickets:${pair.identity}", tokens.toJson().toString())
        }
    }

    private val DirectPairing.identity: String
        get() = listOf(hostId, device).toJson().toString()

    private fun tickets(pair: DirectPairing): Map<String, String> =
        prefs
            .getString("tickets:${pair.identity}", null)
            ?.let { RiverPilotJson.decodeFromString<Map<String, String>>(it) }
            .orEmpty()

    private fun post(text: Int): String? {
        val service = manager ?: return null
        if (
            Build.VERSION.SDK_INT >= 33 &&
                context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) !=
                    PackageManager.PERMISSION_GRANTED
        )
            return null
        val token = UUID.randomUUID().toString()
        val intent =
            Intent(context, MainActivity::class.java)
                .setAction(OPEN + token)
                .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        val tap =
            PendingIntent.getActivity(
                context,
                0,
                intent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT,
            )
        val note =
            Notification.Builder(context, THREAD_ALERT_CHANNEL)
                .setVisibility(Notification.VISIBILITY_SECRET)
                .setLocalOnly(true)
                .setSmallIcon(R.drawable.ic_monogram)
                .setContentTitle(context.getString(R.string.app_name))
                .setContentText(context.getString(text))
                .setAutoCancel(true)
                .setContentIntent(tap)
                .build()
        return try {
            service.postThreadAlert(token, note)
            token
        } catch (_: SecurityException) {
            null // Permission revoked between the check and the post.
        }
    }

    fun cancelOpening() {
        opening?.cancel()
        opening = null
    }

    /** MainActivity is exported. Never accept a host or thread supplied by the caller. */
    fun open(intent: Intent?) {
        cancelOpening()
        val action = intent?.action?.takeIf { it.startsWith(OPEN) } ?: return
        if (
            !enabled ||
                !allowed() ||
                intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
        )
            return
        val token = action.removePrefix(OPEN)
        for (pair in model.pairings) {
            val tokens = tickets(pair)
            val id = tokens.entries.firstOrNull { it.value == token }?.key ?: continue
            prefs.edit { putString("tickets:${pair.identity}", (tokens - id).toJson().toString()) }
            val tab = model.selectedTab
            val route = model.currentRoute
            val settings = model.showSettings
            val adding = model.showAddComputer
            val pr = model.selectedPR
            opening =
                scope.launch {
                    val store = model.store
                    store.resync(pair.hostId)
                    val hosts =
                        withTimeoutOrNull(15_000) {
                            store.hosts.first { rows ->
                                rows.any { it.id == pair.hostId && it.hasCurrentSnapshot }
                            }
                        } ?: return@launch
                    if (
                        model.selectedTab != tab ||
                            model.currentRoute != route ||
                            model.showSettings != settings ||
                            model.showAddComputer != adding ||
                            model.selectedPR != pr
                    )
                        return@launch
                    val owner = hosts.first { it.id == pair.hostId }
                    if (
                        enabled &&
                            allowed() &&
                            model.pairingFor(pair.hostId)?.device == pair.device &&
                            !store.isDeleted(id) &&
                            owner.snapshot?.threads?.any {
                                it.id == id && it.placement != Placement.Retired
                            } == true
                    ) {
                        model.open(ThreadKey(pair.hostId, id))
                    }
                }
            return
        }
    }
}

internal fun pageArguments(id: String) = buildJsonObject { put("threadId", id) }

// Item id and optional host sequence. A valid page with no reply is an empty baseline.
private typealias ReplyMark = Pair<String?, Long?>

private fun ReplyMark.newerThan(previous: ReplyMark): Boolean {
    val seq = second
    val prior = previous.second
    return first != null && first != previous.first && (seq == null || prior == null || seq > prior)
}

private suspend fun latestReply(
    id: String,
    page: suspend (String) -> JsonElement,
    read: Boolean,
): ReplyMark? =
    try {
        withTimeoutOrNull(3_000) {
            val raw = page(id)
            withContext(Dispatchers.Default) {
                val result = raw.decode<TranscriptPage>()
                if (result.stale != null || result.threadId != id) return@withContext null
                // A trailing FYI or background update must not confirm an unread edge.
                // On a read row, still remember the last foreground reply preceding it.
                for (item in result.items.asReversed()) {
                    if (item.kind != ItemKind.Assistant || item.state != ItemState.Complete)
                        continue
                    if (item.threadId != id) return@withContext null
                    if (item.notification != true && item.isUpdate)
                        return@withContext item.id to item.seq
                    if (!read) return@withContext null
                }
                null to null
            }
        }
    } catch (cancelled: CancellationException) {
        throw cancelled
    } catch (_: Exception) {
        null
    }
