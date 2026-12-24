package ai.river.pilot.kit

import kotlinx.serialization.KSerializer
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.builtins.nullable
import kotlinx.serialization.builtins.serializer
import kotlinx.serialization.descriptors.SerialDescriptor
import kotlinx.serialization.encoding.Decoder
import kotlinx.serialization.encoding.Encoder
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

// Mirrors `crates/core/src/model.rs` as the desktop serializes it, and
// `ios/RiverPilotKit/Sources/RiverPilotKit/Protocol/Model.swift` field for field. Only
// the fields the phone shows are declared.

@Serializable
enum class ThreadStatus {
    @SerialName("idle")
    Idle,

    @SerialName("running")
    Running,

    @SerialName("waiting")
    Waiting,

    @SerialName("delegating")
    Delegating,

    @SerialName("failed")
    Failed,

    @SerialName("disconnected")
    Disconnected,

    @SerialName("killed")
    Killed,
    ;

    val isBusy: Boolean get() = this == Running || this == Delegating

    /** The turn has not ended: the thread runs, or waits on an answer or on other threads. */
    val turnUnfinished: Boolean get() = this == Running || this == Waiting || this == Delegating

    /** A terminal status: pending approvals resolve and running text completes. */
    val endsTurn: Boolean get() = this == Idle || this == Failed || this == Disconnected || this == Killed
}

@Serializable
enum class Placement {
    @SerialName("active")
    Active,

    @SerialName("backlog")
    Backlog,

    @SerialName("retired")
    Retired,
}

@Serializable
data class RetryState(
    val attempt: Int,
    val maxAttempts: Int,
    val retryAt: String,
    val reason: String,
    /** Set while the model service is unavailable or cannot be reached. */
    val unreachableSince: String? = null,
)

/** Workspace setup, or a fork's history copy, still in progress. */
@Serializable
data class ThreadSetup(
    val state: String,
    val detail: String,
)

/** Persistence configuration on a standing thread (`tickSecs` heartbeat interval). */
@Serializable
data class ThreadPersistence(
    val tickSecs: Long? = null,
)

@Serializable
data class ThreadRole(val kind: String, val author: String? = null)

/** What an idle thread still waits for: another thread, its own words, or open pull requests. */
@Serializable
data class WaitingFor(
    val thread: String? = null,
    val text: String? = null,
    val prs: List<Long> = emptyList(),
)

/** Optional display metadata, shared by owner snapshots, live events and compact sidebar rows. */
@Serializable
data class ThreadIndicator(
    val sleepUntil: String? = null,
    val pending: Boolean = false,
    val tick: Boolean = false,
    val persistent: Boolean = false,
    val cooldown: Boolean = false,
    val queuePaused: Boolean = false,
    val hasDraft: Boolean = false,
    /** Also set beside [waitingFor], for apps from before it. */
    val openTask: Boolean = false,
    val waitingFor: WaitingFor? = null,
    val acknowledged: Boolean = false,
    val conversation: Boolean = false,
    val published: Boolean = false,
    val privateThread: Boolean = false,
    val hold: String? = null,
    val reminderAt: String? = null,
)

@Serializable
data class RiverPilotThread(
    val id: String,
    val title: String,
    val cwd: String,
    val model: String,
    val placement: Placement,
    val position: Int? = null,
    val lastUsedAt: String? = null,
    val status: ThreadStatus,
    val unread: Boolean,
    val warp: String? = null,
    val parent: String? = null,
    val compacting: Boolean? = null,
    val runningTools: List<String>? = null,
    val waitingOnTools: Boolean? = null,
    val retry: RetryState? = null,
    val delegate: Boolean? = null,
    val setup: ThreadSetup? = null,
    /** The reasoning effort; empty for the host's default. A host without `modelSettings` sends none. */
    val effort: String? = null,
    /** A context window from before `contextWindow`, in tokens; 0 for none. */
    val window: Long? = null,
    /** The context window the user chose, in tokens; absent for the model's default. */
    val contextWindow: Long? = null,
    /** Present on a persistent thread; retiring clears it on the host. */
    val persistent: ThreadPersistence? = null,
    val role: ThreadRole? = null,
    val delegation: String? = null,
    val sidebarPending: Boolean? = null,
    val indicator: ThreadIndicator? = null,
) {
    val isRunning: Boolean get() = status.isBusy

    val isPersistent: Boolean get() = persistent != null

    /**
     * How Send delivers a message the computer takes now: into the running turn, as Enter does on the
     * desktop, which on an idle thread starts a turn. A thread waiting on a question keeps the
     * message until the question is answered.
     *
     * The store sends a steer once, to a host that takes one safely (`Capabilities.steers`), and
     * uses the legacy delivery for deferred sends. Holding Send can explicitly wait for the turn.
     */
    val sendDelivery: Delivery get() = if (status == ThreadStatus.Waiting) Delivery.Queue else Delivery.Steer

    /** The chosen context window in tokens, or null for the model's default. */
    val chosenWindow: Long? get() = contextWindow ?: window?.takeIf { it > 0 }

    /**
     * Its turn was cut off and the saved conversation can pick it up: the desktop's Resume shows
     * for the same thread (`canRestore` in `src/SessionRestore.tsx`), less the states a phone's
     * row does not carry, which the host refuses.
     */
    val canResume: Boolean get() = status == ThreadStatus.Disconnected && placement != Placement.Retired && setup == null
}

@Serializable
data class Warp(
    val id: String,
    val name: String,
    val color: Int,
)

@Serializable
enum class ItemKind {
    @SerialName("user")
    User,

    @SerialName("peer")
    Peer,

    @SerialName("assistant")
    Assistant,

    @SerialName("system")
    System,

    @SerialName("reasoning")
    Reasoning,

    @SerialName("tool")
    Tool,

    @SerialName("error")
    Error,

    @SerialName("approval")
    Approval,

    @SerialName("question")
    Question,

    @SerialName("compaction")
    Compaction,
}

@Serializable
enum class ItemState {
    @SerialName("running")
    Running,

    @SerialName("complete")
    Complete,

    @SerialName("pending")
    Pending,

    @SerialName("resolved")
    Resolved,
}

@Serializable
data class Answer(
    val selected: List<String> = emptyList(),
    val text: String = "",
    val skipped: Boolean? = null,
) {
    val isComplete: Boolean get() = selected.isNotEmpty() || text.isNotBlank()
    val label: String get() = if (skipped == true) "Skipped" else (selected + text).filter { it.isNotBlank() }.joinToString(" · ")
}

@Serializable
data class Question(
    val id: String,
    val question: String,
    val options: List<String>? = null,
    val multiple: Boolean? = null,
    val answer: Answer? = null,
)

/** Provenance and body of a reply sent from an interactive HTML preview. */
@Serializable
data class PageReply(
    val path: String,
    val text: String,
    val sha256: String = "",
    val reviewed: Boolean = false,
) {
    val fileName: String
        get() = path.split('/', '\\').lastOrNull { it.isNotEmpty() } ?: path
}

/** The fields a phone reads from a user-side message. Unknown message types keep their normal text. */
@Serializable
data class ItemMessage(
    val type: String,
    val question: String? = null,
    val questions: List<Question>? = null,
    val page: PageReply? = null,
)

private fun ItemMessage?.isAnswer(legacyId: String?): Boolean = if (this == null) legacyId != null else type == "answer"

@Serializable
data class ItemRequest(
    val id: String,
    val question: Boolean,
    val questions: List<Question>? = null,
    /** Resolved without an answer: nothing reached the agent. */
    val dismissed: Boolean? = null,
)

/** A file sent with a message. `path` is on the host, which holds the only copy. */
@Serializable
data class Attachment(
    val path: String,
    val name: String,
    val mediaType: String,
) {
    /** A picture the phone can draw; an SVG is not one. */
    val isImage: Boolean get() = mediaType.startsWith("image/") && mediaType != "image/svg+xml"

    /** A supported MP4, QuickTime MOV, or WebM video attachment. */
    val isVideo: Boolean
        get() {
            val clean = mediaType.substringBefore(';').trim().lowercase()
            return clean in setOf("video/mp4", "video/x-m4v", "video/quicktime", "video/webm")
        }
}

/** How a message reaches a thread that is working (`Delivery` in `core/src/queue.rs`). */
@Serializable
enum class Delivery {
    /** Legacy phone send. Current hosts treat this as a steer, not an explicit queue request. */
    @SerialName("queue")
    Queue,

    /** Only this delivery asks a capable host to wait for the running turn to end. */
    @SerialName("queue_after_turn")
    QueueAfterTurn,

    /** Joins the running turn at its next model call; on an idle thread it starts a turn. */
    @SerialName("steer")
    Steer,
    ;

    val wire: String get() = when (this) {
        Queue -> "queue"
        QueueAfterTurn -> "queue_after_turn"
        Steer -> "steer"
    }

    /** Never replay a live steer as such. Keep the explicit queue choice intact. */
    internal val deferred: Delivery get() = if (this == Steer) Queue else this
}

@Serializable
data class ToolCall(
    val name: String,
    val arguments: JsonElement,
    val output: String? = null,
    /** The length of the output an `items` header leaves out; `body` reads it. */
    val outputBytes: Long? = null,
    /** Shell exit status, absent on older hosts or when the process did not exit normally. */
    val exitCode: Int? = null,
    /** The items endpoint clips arguments even before a call produces output. */
    @kotlinx.serialization.Transient val fromHeader: Boolean = false,
)

/**
 * A run of tool calls, reasoning and other background items that a `turns` row sums up as one
 * entry: the items from the entry's `seq` through `through`. `items` reads them.
 */
@Serializable
data class WorkSummary(
    val through: Long,
    val events: Int,
    val unfinished: Int = 0,
    val lastTool: String? = null,
)

@Serializable
data class Item(
    val id: String,
    val seq: Long? = null,
    val threadId: String,
    val kind: ItemKind,
    val text: String,
    val state: ItemState,
    /** `background` on assistant prose that belongs to the work, not to the conversation. */
    val display: String? = null,
    val from: String? = null,
    val answerTo: String? = null,
    val request: ItemRequest? = null,
    val tool: ToolCall? = null,
    val at: String? = null,
    val doneAt: String? = null,
    val notification: Boolean? = null,
    /** The final reply to a human-addressed request. */
    val reply: Boolean? = null,
    /** On a `notify_user` message: the message the user typed while the thread worked that it first answers. */
    val answers: String? = null,
    val scheduled: Boolean? = null,
    /** The length of the whole text, when a `turns` row or an `items` header cut `text` short. */
    val textBytes: Long? = null,
    /** Counts the host's writes of an item it revises, such as a reply; absent on one it writes once. */
    val rev: Long? = null,
    /** Set on the item that stands for a `turns` row's `work` entry; such an item has no call of its own. */
    val work: WorkSummary? = null,
    /** Set on a user item an `items` reply marks as a notice, which a `turns` row counts as work. */
    val notice: Boolean? = null,
    val message: ItemMessage? = null,
    /** A turns header may end in the middle of a question or an answer. */
    val recordedPreview: Boolean = false,
    val attachments: List<Attachment>? = null,
    /** Outgoing peer and action payloads can make a reply meaningful without text. */
    val to: String? = null,
    val needs: JsonArray? = null,
) {
    /** A typed answer takes precedence over the markers and request carried by older hosts. */
    val isQuestionReply: Boolean
        get() = (kind == ItemKind.User || kind == ItemKind.Peer) && message.isAnswer(answerTo)

    val recordedQuestions: List<Question>
        get() = message?.questions?.takeIf { it.isNotEmpty() } ?: request?.questions.orEmpty()

    val showsRecordedAnswers: Boolean
        get() = kind == ItemKind.Question && state == ItemState.Resolved && request?.questions.orEmpty().any { it.answer != null }

    /** An answer's raw text is the prompt sent to the agent, including on older hosts. */
    val shownText: String
        get() = when {
            isQuestionReply -> recordedQuestions.mapNotNull { it.answer?.label }.joinToString(" · ")
            textBytes != null -> "$text…"
            else -> text
        }

    val isOwnPrompt: Boolean get() = kind == ItemKind.User && from == null && scheduled != true && notice != true

    /**
     * Assistant prose the host does not mark as background: a progress note, a `notify_user`
     * message or a final answer. The rule of the desktop's `isUpdate` (`src/transcriptView.ts`).
     */
    val isUpdate: Boolean get() = kind == ItemKind.Assistant && display != "background" && !isSilentReply

    /** A complete text-only reply with no visible content. Never discard a stream or cut preview. */
    internal val isSilentReply: Boolean
        get() = kind == ItemKind.Assistant && (state == ItemState.Complete || state == ItemState.Resolved) &&
            textBytes == null && attachments.isNullOrEmpty() && needs.isNullOrEmpty() &&
            answers == null && to == null && request == null && message == null && text.isInvisibleText()

    /** A `notify_user` message or the final answer of a turn: what the user was told to look at. */
    val isDelivery: Boolean get() = kind == ItemKind.Assistant && (notification == true || reply == true)

    /** Items the snapshot carries: alerts, pending questions and approvals. */
    val isControl: Boolean get() = kind == ItemKind.System || kind == ItemKind.Question || kind == ItemKind.Approval

    /** A tool call the agent has made that has not ended. */
    val isToolInFlight: Boolean get() = kind == ItemKind.Tool && (state == ItemState.Pending || state == ItemState.Running)

    /** Control items plus the tool calls in flight, which the snapshot also carries. */
    val isMetadata: Boolean get() = isControl || isToolInFlight

    val isPendingRequest: Boolean
        get() = (kind == ItemKind.Question || kind == ItemKind.Approval) && state == ItemState.Pending

    /** An alert the host raised on its thread that nobody has dismissed. */
    val isOpenAlert: Boolean get() = kind == ItemKind.System && state != ItemState.Resolved

    /** These occupy neither a message row nor a step. Open alerts have their own cards. */
    internal val skippedInTranscript: Boolean get() = isOpenAlert || isSilentReply

    /** The conversation shows this item as a row of its own rather than as work. */
    val showsInConversation: Boolean get() = isOwnPrompt || isUpdate || isPendingRequest || showsRecordedAnswers || isQuestionReply || kind == ItemKind.Error
}

// Match desktop transcriptView.isBlankReply: White_Space plus Default_Ignorable_Code_Point.
// The shared JVM kit cannot use android.icu. Stop at the first visible code point; do not
// strip joiners or variation selectors from otherwise visible text.
private fun String.isInvisibleText(): Boolean {
    var offset = 0
    while (offset < length) {
        val cp = codePointAt(offset)
        when (cp) {
            in 0x09..0x0D, 0x20, 0x85, 0xA0, 0xAD, 0x034F, 0x061C,
            in 0x115F..0x1160, 0x1680, 0x17B4, 0x17B5, in 0x180B..0x180F,
            in 0x2000..0x200F, in 0x2028..0x202F, in 0x205F..0x206F, 0x3000, 0x3164,
            in 0xFE00..0xFE0F, 0xFEFF, 0xFFA0, in 0xFFF0..0xFFF8,
            in 0x1BCA0..0x1BCA3, in 0x1D173..0x1D17A, in 0xE0000..0xE0FFF -> offset += Character.charCount(cp)
            else -> return false
        }
    }
    return true
}

@Serializable
data class QueuedMessage(
    val id: String,
    val threadId: String,
    val prompt: String,
    val state: String,
    val from: String? = null,
    val scheduled: Boolean? = null,
    val answerTo: String? = null,
    val message: ItemMessage? = null,
    val attachments: List<Attachment>? = null,
    /** The user steered this message: the running turn takes it at its next model call. */
    val steer: Boolean? = null,
) {
    val isQuestionReply: Boolean get() = message.isAnswer(answerTo)

    val isOwnPrompt: Boolean get() = from == null && scheduled != true

    /** The host is already handing it to the thread, so it can no longer be sent early or deleted. */
    val isSending: Boolean get() = state == "sending"

    /** Open in an editor, here or on another client: the host holds it back until the edit ends. */
    val isEditing: Boolean get() = state == "editing"

    /** Joins the running turn instead of waiting for the next one. */
    val isSteering: Boolean get() = (steer == true && !isEditing) || isSending
}

@Serializable
data class OutstandingRequest(
    val id: String,
    val callerId: String,
    val threadId: String,
    val state: String,
    val summary: String,
)

@Serializable
data class Capabilities(
    val dashboard: Boolean? = null,
    val questionBatches: Boolean? = null,
    /** The host serves `dismiss_question`. */
    val questionDismiss: Boolean? = null,
    val sidebarOrder: Boolean? = null,
    /** The host serves `turns`: the conversation in rows, with tool calls summed up. */
    val turns: Boolean? = null,
    /** The host serves `items` and `body`: what a `turns` row leaves out. */
    val items: Boolean? = null,
    val commands: Boolean? = null,
    val newThreads: Boolean? = null,
    val warpEdits: Boolean? = null,
    /** The host accepts `anchor: "root"` on `move_warp`. */
    val rootWarpMoves: Boolean? = null,
    /** The host permits `Action.SetPlacement` from a phone. */
    val placementEdits: Boolean? = null,
    /** The owner accepts reversible Backlog and Retire commands and restores them by token. */
    val placementUndo: Boolean? = null,
    /** The host serves `models`. */
    val models: Boolean? = null,
    /** A thread's row carries its effort and context window, and `models` each model's choices of both. */
    val modelSettings: Boolean? = null,
    /** The host serves `needs` and sends `river-pilot-needs-changed`. */
    val needs: Boolean? = null,
    /** The host serves `save_attachment`. */
    val attachments: Boolean? = null,
    /** The host serves `read_attachment_preview`. */
    val attachmentPreviews: Boolean? = null,
    /** The host serves `read_media_slice` for streaming video playback. */
    val mediaSlices: Boolean? = null,
    /**
     * The host takes a steer from a phone safely. One that reaches a thread a Stop is still
     * ending waits for the turn there and leaves that Stop's pause alone, and one that reaches a
     * thread with an open question leaves the question open. A host without this may lift the
     * pause or skip the question, whatever the phone last saw of the thread, so the phone sends
     * that host no steer.
     */
    val steers: Boolean? = null,
    /** The host serves `plans`, `plan`, and `read_brief`. */
    val documents: Boolean? = null,
    /** The paired hub proxying this computer can issue a device-key-bound `direct_pair` link for it. */
    val directPair: Boolean? = null,
    /** The proxied computer re-issues `direct_pair` offers idempotently for an already-paired phone key. */
    val directPairRecoverable: Boolean? = null,
    val awayHosts: Boolean? = null,
    val queueAfterTurn: Boolean? = null,
    val mergePr: Boolean? = null,
    val buildPlan: Boolean? = null,
    /** Only hosts that advertise this accept `set_title` from a phone. */
    val titleEdits: Boolean? = null,
    /** The directly paired host serves `account_limits`. */
    val accountLimits: Boolean? = null,
    val githubCliStatus: Boolean? = null,
)

@Serializable
data class GitHubCliStatus(
    val state: String,
    val checkedAt: String,
    val login: String? = null,
    val version: String? = null,
    val path: String? = null,
    val lastSyncAt: String? = null,
)

@Serializable
data class AccountLimitWindow(
    val label: String,
    val remainingPercent: Int,
    val pool: String? = null,
    val resetsAt: String? = null,
) {
    @kotlinx.serialization.Transient
    val reset: java.time.Instant? = resetsAt?.let { java.time.Instant.parse(it) }

    init {
        require(remainingPercent in 0..100)
        require(listOfNotNull(label, pool).all { it.isNotBlank() && '$' !in it && it.none(Char::isISOControl) })
    }
}

@Serializable
data class PlanCredits(val hasCredits: Boolean, val unlimited: Boolean, val balance: String? = null) {
    init {
        require(balance == null || (balance.length <= 40 && balance.matches(Regex("[0-9]+(?:\\.[0-9]+)?"))))
    }
}

@Serializable
data class ProviderLimits(
    val provider: String,
    val windows: List<AccountLimitWindow>?,
    val credits: PlanCredits? = null,
) {
    init {
        require(provider.isNotBlank() && provider.none(Char::isISOControl) && '@' !in provider)
    }
}

@Serializable
internal data class AccountLimits(val providers: List<ProviderLimits>)

/** One model of the `models` result, with the choices the desktop's picker offers for it. */
@Serializable
data class ModelOption(
    val id: String,
    val owner: String? = null,
    val efforts: List<String>? = null,
    /** The context windows it runs with, in tokens; the first is its default. */
    val contextWindows: List<Long>? = null,
)

/** The `models` result: the host's catalog and the defaults a thread with nothing chosen uses. */
@Serializable
data class ModelList(
    val models: List<ModelOption>,
    val defaultModel: String = "",
    val defaultEffort: String = "",
) {
    /** The model, effort and context window `thread` runs with. */
    fun settings(thread: RiverPilotThread): ModelSettings {
        val model = thread.model.ifEmpty { defaultModel }
        return ModelSettings(model, effort(model, thread.effort.orEmpty().ifEmpty { defaultEffort }), thread.chosenWindow)
    }

    fun option(model: String): ModelOption? = models.firstOrNull { it.id == model }

    /** `effort` when `model` takes it, else `high`, which every model takes: the desktop's `modelEffort`. */
    fun effort(
        model: String,
        effort: String,
    ): String = if (option(model)?.efforts?.contains(effort) != false) effort else "high"

    /** `window` when `model` runs with it, else null for the model's default. */
    fun window(
        model: String,
        window: Long?,
    ): Long? = window?.takeIf { option(model)?.contextWindows?.contains(it) == true }

    /**
     * The models a picker lists: `current` first, though the catalog may not hold it, then the
     * rest by provider in the desktop's order, each provider's as the host sorted them. `query`
     * keeps the models whose ID contains it, whatever the case.
     */
    fun listed(
        current: String,
        query: String = "",
    ): List<ModelOption> {
        val rank = { option: ModelOption -> OWNER_ORDER.indexOf(option.owner).let { if (it < 0) OWNER_ORDER.size else it } }
        val rest = models.filter { it.id != current }.sortedWith(compareBy(rank).thenBy { it.owner.orEmpty() })
        return (listOf(option(current) ?: ModelOption(current)) + rest).filter { it.id.contains(query.trim(), ignoreCase = true) }
    }

    companion object {
        /** The owners listed first, in the desktop's order; any other follows, by its name. */
        private val OWNER_ORDER = listOf("openai", "anthropic", "google")

        /** A context window as the desktop writes it: `200K`, `1M`. */
        fun windowLabel(tokens: Long): String =
            if (tokens >= 1_000_000) "${(tokens / 100_000) / 10.0}".removeSuffix(".0") + "M" else "${(tokens + 500) / 1000}K"
    }
}

data class ModelSettings(
    val model: String,
    val effort: String,
    /** In tokens; null for the model's default. */
    val contextWindow: Long?,
)

/** The pull request a Needs you item is about, as far as a card shows it. */
@Serializable
data class NeedPR(
    val url: String? = null,
    val number: Int? = null,
    val title: String? = null,
    val state: String? = null,
    val isDraft: Boolean? = null,
    val checks: String? = null,
    val reviewDecision: String? = null,
    val readyToMerge: Boolean? = null,
)

/**
 * One item of a host's Needs you list (`NeedsHuman` in `core/src/needs_human.rs`, cut for a phone
 * by `core/src/mobile_needs.rs`). `kind` and `declaredKind` are open: a kind this build does not
 * know still shows as a card with its title.
 */
@Serializable
data class Need(
    val id: String,
    val kind: String,
    val declaredKind: String? = null,
    val title: String,
    val url: String = "",
    val threadId: String,
    val threadTitle: String = "",
    val since: String = "",
    val dismissed: Boolean = false,
    val version: String = "",
    /** A decision from before decisions carried a question: it is answered in its thread. */
    val legacy: Boolean = false,
    val retired: Boolean = false,
    /** A memory proposal: it settles in the desktop's Memory tab, not with Done. */
    val memory: Boolean = false,
    val itemId: String? = null,
    /** On a pull request: what its GitHub state asks for, such as `merge`. */
    val action: String? = null,
    /** The question a decision is answered with; the snapshot holds the item while it is pending. */
    val questionId: String? = null,
    val blockedOn: String? = null,
    val context: String? = null,
    val recommendation: String? = null,
    val priority: String? = null,
    /** An action's steps, as Markdown. */
    val body: String? = null,
    val due: String? = null,
    val pr: NeedPR? = null,
) {
    /** A question or approval the thread is stopped on: the snapshot's item is its card. */
    val isRequest: Boolean get() = kind == "question" || kind == "approval"

    val isAction: Boolean get() = declaredKind == "action"

    /** The user marks an action done; a memory proposal is settled on the desktop. */
    val canComplete: Boolean get() = isAction && !memory && !dismissed

    val isPullRequest: Boolean get() = kind.startsWith("pr_")

    /** What a card calls it, as the desktop's does. */
    val label: String
        get() =
            when {
                isPullRequest -> "PR"
                isAction -> "Action"
                kind == "question" -> "Question"
                kind == "approval" -> "Approval"
                else -> "Decision"
            }

    /** Takes it off the list, or with `dismissed` false puts it back: the host keeps either through restarts. */
    fun dismissal(dismissed: Boolean): Action =
        if (dismissed) Action.DismissNeed(threadId, id, version) else Action.RestoreNeed(threadId, id, version)

    /** The web page it links to: its pull request, or an action's link. */
    val link: String? get() = (pr?.url ?: url).takeIf { it.startsWith("https://") }
}

/** The `needs` result. `total` counts the items before the host cut the list. */
@Serializable
data class NeedsList(
    val needs: List<Need>,
    val total: Int = needs.size,
)

/** What `stop_all` did: turns interrupted, persistent threads paused, and hosts it could not reach. */
@Serializable
data class StoppedAll(
    val stopped: Int = 0,
    val paused: Int = 0,
    val failures: List<String> = emptyList(),
)

/** What `resume_all` did. */
@Serializable
data class ResumedAll(
    val resumed: Int = 0,
    val failures: List<String> = emptyList(),
)

/** A picture the host read from its disk for `read_image`. */
class HostImage(
    val mediaType: String,
    val bytes: ByteArray,
)

/** The `read_image` result; `url` is a `data:` URL holding the picture in base64. */
@Serializable
data class ImageDocument(
    val path: String,
    val url: String,
) {
    fun image(): HostImage {
        val header = url.substringBefore(',', "")
        require(header.startsWith("data:") && header.endsWith(";base64")) { "The host sent a picture this app cannot read" }
        return HostImage(header.removePrefix("data:").removeSuffix(";base64"), java.util.Base64.getDecoder().decode(url.substring(header.length + 1)))
    }
}

@Serializable
data class SidebarThread(
    val id: String,
    val host: String,
    val title: String,
    val placement: Placement,
    val position: Int? = null,
    val warp: String? = null,
    val parent: String? = null,
    val status: ThreadStatus,
    val unread: Boolean,
    val compacting: Boolean? = null,
    /** Optional display name of the owning host; omitted by current daemons until a future daemon release populates it. */
    val hostName: String? = null,
    val role: ThreadRole? = null,
    val delegation: String? = null,
    val lastUsedAt: String? = null,
    val sidebarPending: Boolean? = null,
    val indicator: ThreadIndicator? = null,
    val delegate: Boolean? = null,
) {
    val thread: RiverPilotThread
        get() =
            RiverPilotThread(
                id = id,
                title = title,
                cwd = "",
                model = "",
                placement = placement,
                position = position,
                status = status,
                unread = unread,
                warp = warp,
                parent = parent,
                compacting = compacting,
                role = role,
                delegation = delegation,
                lastUsedAt = lastUsedAt,
                sidebarPending = sidebarPending,
                indicator = indicator,
                delegate = delegate,
            )
}

@Serializable
data class SidebarUpdate(
    val id: String,
    val thread: SidebarThread? = null,
    val removed: Boolean? = null,
    val deleted: Boolean? = null,
    val status: ThreadStatus? = null,
    val compacting: Boolean? = null,
)

data class ThreadWait(val firstTitle: String, val more: Int)

/**
 * The `snapshot` result: everything the thread list needs, plus the control
 * items and in-flight tools of every thread.
 */
@Serializable
data class Snapshot(
    val threads: List<RiverPilotThread>,
    val items: List<Item>,
    val queued: List<QueuedMessage>,
    val alerts: Map<String, Int>,
    val outstandingRequests: List<OutstandingRequest>? = null,
    val warps: List<Warp>? = null,
    val capabilities: Capabilities? = null,
    val sidebarThreads: List<SidebarThread>? = null,
    /** The GitHub URL of each thread's workspace, by thread ID, once the host has resolved it. */
    val repoUrls: Map<String, String>? = null,
    /**
     * The retired threads the host sent as a title alone, by thread ID: every retired thread
     * that is read and has no open item, no queued message and no setup in progress. Set when
     * the snapshot was asked for with `retired: false`.
     */
    val retiredTitles: Map<String, String>? = null,
) {
    private val threadsById: Map<String, RiverPilotThread> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        threads.associateByFirst { it.id }
    }

    private val sidebarById: Map<String, SidebarThread> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        sidebarThreads.orEmpty().associateByFirst { it.id }
    }

    /** Match the desktop's request target order; several calls to one thread count once. */
    val waitingOn: Map<String, ThreadWait> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        outstandingRequests.orEmpty().groupBy { it.callerId }.mapNotNull { (caller, requests) ->
            val targets = requests.map { it.threadId }.distinct()
            val first = targets.first()
            val title = (threadById(first)?.title ?: sidebarById(first)?.title)?.takeIf { it.isNotBlank() }
                ?: return@mapNotNull null
            caller to ThreadWait(title, targets.size - 1)
        }.toMap()
    }

    /** The thread [thread] waits on: the one it named while idle, else those it sent requests. */
    fun waitOf(thread: RiverPilotThread): ThreadWait? {
        if (thread.status != ThreadStatus.Idle) return waitingOn[thread.id]
        val named = thread.indicator?.waitingFor?.thread ?: return null
        val title = threadById(named)?.title ?: sidebarById(named)?.title
        return title?.takeIf { it.isNotBlank() }?.let { ThreadWait(it, 0) }
    }

    /** The numeric badge counts open questions and approvals. Alerts affect the shape instead. */
    val waitingByThread: Map<String, Int> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        items.asSequence().filter { it.isPendingRequest }.distinctBy { it.threadId to it.id }.groupingBy { it.threadId }.eachCount()
    }

    val threadsWithApproval: Set<String> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        items.asSequence().filter { it.kind == ItemKind.Approval && it.isPendingRequest }.map { it.threadId }.toSet()
    }

    internal fun threadById(id: String): RiverPilotThread? = threadsById[id]

    internal fun sidebarById(id: String): SidebarThread? = sidebarById[id]

    internal fun hasRow(id: String): Boolean = id in threadsById || id in sidebarById

    /** Every thread's title, a retired one's that `threads` leaves out too. */
    val titles: Map<String, String> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        retiredTitles.orEmpty() + threadsById.mapValues { it.value.title }
    }

    /** This host's own threads, the ones sent as a title too. */
    val owned: Set<String> by lazy(LazyThreadSafetyMode.PUBLICATION) {
        threadsById.keys + retiredTitles.orEmpty().keys
    }
}

/** The `transcript_page` result. */
@Serializable
data class TranscriptPage(
    val threadId: String,
    val items: List<Item>,
    val related: List<Item>? = null,
    val before: Long? = null,
    /** A hub served its replica, possibly before the new host list reached the phone. */
    val stale: JsonObject? = null,
)

/**
 * A `river-pilot-event` payload: `RuntimeEvent` with the `threadId` the host adds.
 * `kind` is open so an event the phone does not know still carries its
 * `threadId` and status.
 */
@Serializable
data class RuntimeEvent(
    val kind: String,
    val threadId: String,
    val status: ThreadStatus? = null,
    val turn: Boolean? = null,
    val item: Item? = null,
    val items: List<Item>? = null,
    val thread: RiverPilotThread? = null,
    val compacting: Boolean? = null,
    val running: List<String>? = null,
    val waiting: Boolean? = null,
    val retry: RetryState? = null,
    val discarded: List<String>? = null,
    val queued: List<QueuedMessage>? = null,
    val outstandingRequests: List<OutstandingRequest>? = null,
    /** On `threadDeleted`: the thread was deleted, not just dropped, so its id never returns. */
    val deleted: Boolean? = null,
    val sidebar: List<SidebarUpdate>? = null,
    /** On `reply`: the turn answered the user, and `itemId` is its final answer. */
    val human: Boolean? = null,
    val itemId: String? = null,
)

/** The `act` actions `Actor::RemoteControl` may run, as the host parses them. */
sealed interface Action {
    data class Send(
        val threadId: String,
        val request: String,
        val prompt: String,
        val delivery: Delivery = Delivery.Queue,
        val attachments: List<Attachment> = emptyList(),
    ) : Action

    /** Picks up a turn that was cut off, from the saved conversation. `request` is new for each ask. */
    data class Resume(val threadId: String, val request: String) : Action

    /** `contextWindow` in tokens; null for the model's default. */
    data class SetModel(val threadId: String, val model: String, val effort: String, val contextWindow: Long?) : Action

    /**
     * Opens a queued message for editing (`editing`, which holds it back), saves `prompt` as its
     * text, or with no `prompt` leaves it as it was.
     */
    data class EditQueued(val threadId: String, val request: String, val prompt: String?, val editing: Boolean) : Action

    /** Stops every running turn and pauses every persistent thread, on the host and the hosts linked to it. */
    data object StopAll : Action

    /** Releases what `StopAll` paused. */
    data object ResumeAll : Action

    /** `KillThread`, and every process the thread's tools started ends too. */
    data class KillThreadAndTools(val threadId: String) : Action

    data class DismissNeed(val threadId: String, val need: String, val version: String) : Action

    data class RestoreNeed(val threadId: String, val need: String, val version: String) : Action

    /** The user did what an action card asked. */
    data class CompleteNeed(val threadId: String, val need: String, val version: String) : Action

    /** Resolves a system alert. */
    data class DismissAlert(val threadId: String, val item: String) : Action

    /** Clears a failed thread's latest error: the thread is idle again. */
    data class DismissError(val threadId: String, val item: String) : Action

    data class Stop(val threadId: String) : Action

    data class Approve(val threadId: String, val request: String, val allow: Boolean) : Action

    data class SetUnread(val threadId: String, val unread: Boolean) : Action

    data class SetTitle(val threadId: String, val title: String) : Action

    data class SetPlacement(val threadId: String, val placement: Placement) : Action

    data class CancelTool(val threadId: String, val call: String) : Action

    data class KillThread(val threadId: String) : Action

    /** Hands a queued message to the thread at once, without waiting for the turn to end. */
    data class SendQueued(val threadId: String, val request: String) : Action

    data class DeleteQueued(val threadId: String, val request: String) : Action

    data class MoveWarp(val warp: String, val placement: Placement, val before: String?) : Action

    data class UpdateWarp(val warp: String, val name: String) : Action

    val json: JsonObject
        get() =
            buildJsonObject {
                when (val action = this@Action) {
                    is Send -> {
                        put("action", "send")
                        put("id", action.threadId)
                        put("request", action.request)
                        put("prompt", action.prompt)
                        putJsonArray("skills") {}
                        put("attachments", action.attachments.toJson())
                        put("delivery", action.delivery.wire)
                    }
                    is Resume -> {
                        put("action", "resume")
                        put("id", action.threadId)
                        put("request", action.request)
                    }
                    is SetModel -> {
                        put("action", "set_model")
                        put("id", action.threadId)
                        put("model", action.model)
                        put("effort", action.effort)
                        put("contextWindow", action.contextWindow)
                    }
                    is EditQueued -> {
                        put("action", "edit_queued")
                        put("id", action.threadId)
                        put("request", action.request)
                        if (action.prompt != null) put("prompt", action.prompt)
                        put("editing", action.editing)
                    }
                    StopAll -> {
                        put("action", "stop_all")
                        put("include_acting", true)
                    }
                    ResumeAll -> put("action", "resume_all")
                    is KillThreadAndTools -> {
                        put("action", "kill_thread_and_tools")
                        put("id", action.threadId)
                    }
                    is DismissNeed -> need("dismiss_need", action.threadId, action.need, action.version)
                    is RestoreNeed -> need("restore_need", action.threadId, action.need, action.version)
                    is CompleteNeed -> need("complete_need", action.threadId, action.need, action.version)
                    is DismissAlert -> {
                        put("action", "dismiss_alert")
                        put("id", action.threadId)
                        put("item", action.item)
                    }
                    is DismissError -> {
                        put("action", "dismiss_error")
                        put("id", action.threadId)
                        put("item", action.item)
                    }
                    is MoveWarp -> {
                        put("action", "move_warp")
                        put("anchor", "root")
                        put("warp", action.warp)
                        put("placement", action.placement.toJson())
                        put("before", action.before)
                    }
                    is UpdateWarp -> {
                        put("action", "update_warp")
                        put("warp", action.warp)
                        put("name", action.name)
                    }
                    is Stop -> {
                        put("action", "stop")
                        put("id", action.threadId)
                    }
                    is Approve -> {
                        put("action", "approve")
                        put("id", action.threadId)
                        put("request", action.request)
                        put("allow", action.allow)
                        putJsonObject("answers") {}
                    }
                    is SetUnread -> {
                        put("action", "set_unread")
                        put("id", action.threadId)
                        put("unread", action.unread)
                    }
                    is SetTitle -> {
                        put("action", "set_title")
                        put("id", action.threadId)
                        put("title", action.title)
                    }
                    is SetPlacement -> {
                        put("action", "set_placement")
                        put("id", action.threadId)
                        put("placement", action.placement.toJson())
                    }
                    is CancelTool -> {
                        put("action", "cancel_tool")
                        put("id", action.threadId)
                        put("call", action.call)
                    }
                    is KillThread -> {
                        put("action", "kill_thread")
                        put("id", action.threadId)
                    }
                    is SendQueued -> {
                        put("action", "send_queued")
                        put("id", action.threadId)
                        put("request", action.request)
                        put("delivery", "steer")
                    }
                    is DeleteQueued -> {
                        put("action", "delete_queued")
                        put("id", action.threadId)
                        put("request", action.request)
                    }
                }
            }
}

private fun kotlinx.serialization.json.JsonObjectBuilder.need(
    action: String,
    thread: String,
    need: String,
    version: String,
) {
    put("action", action)
    put("id", thread)
    put("need", need)
    put("version", version)
}

@Serializable
data class DashboardPR(
    val id: String,
    val url: String,
    val number: Int? = null,
    val threadId: String,
    val threadHost: String? = null,
    val threadTitle: String,
    val title: String,
    val state: String,
    val isDraft: Boolean? = null,
    val checks: String? = null,
    val reviewDecision: String? = null,
    val mergeQueue: String? = null,
    val autoMerge: Boolean,
    val lastCheckedAt: String? = null,
    val checkDetails: List<@Serializable(with = CheckDetailsSerializer::class) PullRequestCheck>? = null,
    val checkUnavailable: Boolean = false,
    val mergeable: String? = null,
) {
    val statusLabel: String
        get() =
            statusProblem?.label ?: when {
                mergeQueue == "queued" -> "Queued to merge"
                autoMerge -> "Auto-merge on"
                isDraft == true -> "Draft"
                else -> checks ?: "Open"
            }
}

/**
 * A PR one host saw merged or closed when it last checked: any copy of `url`
 * checked before `lastCheckedAt`, on any host, is stale. On the wire it is
 * the row `[url, lastCheckedAt]`.
 */
@Serializable(with = SettledPRSerializer::class)
data class SettledPR(
    val url: String,
    val lastCheckedAt: String?,
) {
    fun settles(pr: DashboardPR): Boolean = url == pr.url && (lastCheckedAt ?: "") > (pr.lastCheckedAt ?: "")
}

object SettledPRSerializer : KSerializer<SettledPR> {
    private val row = ListSerializer(String.serializer().nullable)
    override val descriptor: SerialDescriptor = row.descriptor

    override fun deserialize(decoder: Decoder): SettledPR {
        val values = decoder.decodeSerializableValue(row)
        val url = values.firstOrNull() ?: throw kotlinx.serialization.SerializationException("settled PR row has no URL")
        return SettledPR(url, values.getOrNull(1))
    }

    override fun serialize(
        encoder: Encoder,
        value: SettledPR,
    ) {
        // `explicitNulls = false` does not apply to list elements: the null stays in the row.
        encoder.encodeSerializableValue(row, listOf(value.url, value.lastCheckedAt))
    }
}

@Serializable
data class HistoryEntry(
    val id: String,
    val threadId: String,
    val threadHost: String? = null,
    val threadTitle: String,
    val at: String,
    val kind: String,
    val text: String,
)

@Serializable
data class MobileDashboard(
    val prs: List<DashboardPR>,
    val history: List<HistoryEntry>,
    /** The asked-about PRs this host saw leave the open state. */
    val settled: List<SettledPR>? = null,
    val totalPRs: Int,
    val moreHistory: Boolean,
    val truncated: Boolean,
)

data class HostedPR(
    val hostId: String,
    val pr: DashboardPR,
) {
    val id: String get() = pr.url
    val threadKey: ThreadKey get() = ThreadKey(pr.threadHost ?: hostId, pr.threadId)
}

@Serializable
data class SidebarPosition(
    val key: ThreadKey,
    val placement: Placement,
    val warp: String? = null,
    val dormant: Boolean = false,
)

@Serializable
data class ThreadKey(
    val host: String,
    val thread: String,
)

internal val emptyArray = JsonArray(emptyList())
