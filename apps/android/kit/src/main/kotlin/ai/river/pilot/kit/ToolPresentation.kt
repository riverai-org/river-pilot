package ai.river.pilot.kit

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.intOrNull

/** The registered tool names drive both the sidebar activity and the transcript. */
enum class ToolKind(val activity: String) {
    Command("Running a command"),
    Read("Reading files"),
    Edit("Editing a file"),
    Search("Searching the code"),
    Web("Searching the web"),
    Delegate("Working with other threads"),
    Plan("Planning"),
    PullRequest("Working on its pull request"),
    Other("Using a tool");

    companion object {
        fun from(name: String): ToolKind =
            when (name) {
                "bash",
                "shell",
                "code_execution" -> Command
                "read_file",
                "view_image",
                "read_thread",
                "read_activity" -> Read
                "edit_file",
                "write_file" -> Edit
                "search" -> Search
                "web_search",
                "open_page" -> Web
                "delegate",
                "warp",
                "warp_threads" -> Delegate
                "create_plan",
                "update_plan" -> Plan
                "attach_pr",
                "detach_pr",
                "pr_status",
                "watch_pr",
                "pr_check_log",
                "merge_pr",
                "commit" -> PullRequest
                else -> Other
            }
    }
}

private val indented = Json(RiverPilotJson) { prettyPrint = true }

/**
 * Older hosts sometimes send the arguments as an encoded JSON string. Preserve other raw values.
 */
internal fun ToolCall.namedArguments(): Map<String, JsonElement> {
    val value = arguments
    val decoded =
        if (value is JsonPrimitive && value.isString) {
            runCatching { RiverPilotJson.parseToJsonElement(value.content) }.getOrNull()
        } else value
    return decoded as? JsonObject ?: mapOf("raw" to value)
}

private fun Map<String, JsonElement>.string(key: String) =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.content.orEmpty()

internal fun Map<String, JsonElement>.paths(): Set<String> = buildSet {
    string("path").takeIf { it.isNotBlank() }?.let(::add)
    for (edit in this@paths["edits"] as? JsonArray ?: emptyList()) {
        (edit as? JsonObject)?.string("path")?.takeIf { it.isNotBlank() }?.let(::add)
    }
}

/**
 * Both the provider and the computer can run web_search. Only host function calls appear in the
 * thread's runningTools list, keyed by call ID rather than name.
 */
fun Item.canCancelTool(runningTools: List<String>?): Boolean =
    isToolInFlight &&
        when (tool?.name) {
            null,
            "code_execution",
            "open_page" -> false
            "web_search" -> id in runningTools.orEmpty()
            else -> true
        }

/** Path identity for grouped read calls. Do not deduplicate by the shortened display title. */
fun ToolCall.readPath(): String? = namedArguments().string("path").takeIf { it.isNotBlank() }

/** A readable row title. Rendering it never formats nested arguments or tool output. */
fun ToolCall.title(active: Boolean, preferCommand: Boolean = false): String {
    val args = namedArguments()
    fun arg(key: String) = args.string(key)
    fun file(path: String) = path.trimEnd('/').substringAfterLast('/')
    fun tense(present: String, past: String) = if (active) present else past
    val pr =
        arg("url").substringAfter("/pull/", "").takeWhile(Char::isDigit).let {
            if (it.isEmpty()) "PR" else "PR #$it"
        }
    val (verb, subject) =
        when (name) {
            "bash",
            "shell" -> {
                val command =
                    when (val value = args["command"]) {
                        is JsonArray ->
                            value.mapNotNull { (it as? JsonPrimitive)?.content }.joinToString(" ")
                        else -> arg("command")
                    }
                val label =
                    if (preferCommand) command.ifBlank { arg("description") }
                    else arg("description").ifBlank { command }
                label.ifBlank { tense("Running command", "Ran command") } to ""
            }
            "code_execution" -> tense("Running code", "Ran code") to ""
            "read_file" -> {
                val offset = (args["offset"] as? JsonPrimitive)?.intOrNull
                val limit = (args["limit"] as? JsonPrimitive)?.intOrNull
                val start = offset ?: 1
                val range =
                    when {
                        limit != null && limit > 0 -> " L${start}–${start.toLong() + limit - 1}"
                        offset != null -> " L$start"
                        else -> ""
                    }
                tense("Reading", "Read") to file(arg("path")) + range
            }
            "edit_file" -> {
                val files = args.paths()
                tense("Editing", "Edited") to
                    if (files.size > 1) "${files.size} files"
                    else file(files.firstOrNull().orEmpty())
            }
            "write_file" -> tense("Writing", "Wrote") to file(arg("path"))
            "view_image" -> tense("Viewing", "Viewed") to file(arg("path"))
            "search" -> tense("Searching", "Searched") to arg("query")
            "web_search" -> tense("Searching the web for", "Searched the web for") to arg("query")
            "open_page" -> tense("Reading", "Read") to arg("url")
            "read_activity" -> tense("Reading activity", "Read activity") to ""
            "read_thread" -> tense("Reading", "Read") to "thread record"
            "warp_threads" -> tense("Listing", "Listed") to "warp threads"
            "delegate" -> tense("Delegating", "Delegated") to arg("title").ifBlank { "plan" }
            "create_plan" ->
                tense("Planning", "Planned") to arg("name").ifBlank { "implementation" }
            "update_plan" -> tense("Updating", "Updated") to arg("name").ifBlank { "plan" }
            "record_milestone" ->
                tense("Recording", "Recorded") to arg("title").ifBlank { "result" }
            "attach_pr" -> tense("Attaching", "Attached") to pr
            "detach_pr" -> tense("Detaching", "Detached") to pr
            "pr_status" -> tense("Checking", "Checked") to pr
            "watch_pr" -> tense("Watching", "Watched") to pr
            "merge_pr" -> tense("Merging", "Merged") to pr
            "pr_check_log" -> tense("Reading log", "Read log") to arg("check").ifBlank { pr }
            "commit" -> tense("Committing", "Committed") to arg("message")
            "skill_use" -> tense("Loading skill", "Loaded skill") to arg("name")
            "warp" ->
                when (arg("op")) {
                    "list" -> "List warps" to ""
                    "create" -> "Create warp" to arg("name")
                    "dissolve" -> "Dissolve warp" to ""
                    "assign" -> "Move thread" to ""
                    "spawn" -> "Start thread" to arg("title")
                    "send" -> "Send to thread" to ""
                    "wait" -> "Wait for threads" to ""
                    "finish" -> "Accept thread result" to ""
                    "report" -> "Report to thread" to ""
                    else -> "Manage warp" to ""
                }
            "ask_question" -> {
                val questions = args["questions"] as? JsonArray
                val question =
                    (questions?.firstOrNull() as? JsonObject)?.string("question") ?: arg("question")
                "Ask" to
                    if (questions != null && questions.size > 1) "${questions.size} questions"
                    else question
            }
            "scratchpad" -> tense("Updating scratchpad", "Updated scratchpad") to ""
            "sleep_thread" -> "Set reminder" to arg("reminder")
            "wake_thread" -> "Cancel reminder" to ""
            "create_worktree" ->
                "Create worktree" to arg("branch").ifBlank { file(arg("destination")) }
            "switch_workspace" -> "Switch workspace" to file(arg("cwd"))
            "worktrees" -> "List worktrees" to ""
            "ui" ->
                when (arg("action")) {
                    "open_document" -> "Open document" to file(arg("document"))
                    "set_placement" -> "Move thread" to arg("placement")
                    "set_hold" -> "Change hold" to arg("hold")
                    "set_waiting" -> "Set what it waits for" to arg("waiting_for")
                    "set_title" -> "Rename thread" to arg("title")
                    else -> "Adjust UI" to ""
                }
            else ->
                name.ifBlank { "Tool call" } to
                    sequenceOf("description", "title", "query", "path", "name")
                        .map(::arg)
                        .firstOrNull { it.isNotBlank() }
                        .orEmpty()
        }
    return listOf(verb, subject)
        .joinToString(" ") { it.take(160).lineSequence().first().trim() }
        .trim()
}

/** Only format structured arguments when the reader opens a disclosure. */
fun ToolCall.fields(): Map<String, String> =
    namedArguments()
        .toSortedMap()
        .mapNotNull { (key, value) ->
            val text =
                when (value) {
                    JsonNull -> return@mapNotNull null
                    is JsonPrimitive -> value.content
                    else -> indented.encodeToString(JsonElement.serializer(), value)
                }
            if (text.isEmpty()) null else key to text
        }
        .toMap()
