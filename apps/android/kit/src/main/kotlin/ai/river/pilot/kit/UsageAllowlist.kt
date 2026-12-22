package ai.river.pilot.kit

import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.put

/** Check the encoded fields, before adding the fixed Mixpanel envelope. */
internal object UsageAllowlist {
    private const val MAX_ATTACHMENTS = 10

    fun allows(name: String, fields: JsonObject): Boolean {
        fun flag(key: String) =
            (fields[key] as? JsonPrimitive)?.let { !it.isString && it.booleanOrNull != null } ==
                true
        fun count(key: String) =
            (fields[key] as? JsonPrimitive)?.let {
                !it.isString && it.intOrNull in 0..MAX_ATTACHMENTS
            } == true
        fun matches(key: String, value: String) = fields[key] == JsonPrimitive(value)
        return when (name) {
            "app_opened",
            "app_foregrounded",
            "question_answered",
            "dictation_started" -> fields.isEmpty()
            "view_opened" ->
                fields.size == 2 &&
                    UsageEvent.Screen.entries.any {
                        matches("pane", it.pane) && matches("view", it.view)
                    }
            "message_sent" -> fields.size == 2 && count("attachments") && flag("after_turn")
            "thread_started" -> fields.size == 1 && flag("queued")
            "approval_answered" -> fields.size == 1 && flag("allow")
            "computer_paired" -> fields.size == 1 && flag("automatic")
            "thread_menu_action" ->
                fields.size == 1 &&
                    UsageEvent.ThreadAction.entries.any { matches("action", it.wire) }
            "link_opened" ->
                fields.size == 1 && UsageEvent.LinkKind.entries.any { matches("kind", it.wire) }
            "theme_changed" ->
                fields.size == 1 &&
                    UsageEvent.ThemeSetting.entries.any { matches("setting", it.wire) }
            else -> false
        }
    }

    fun encode(event: UsageEvent): Pair<String, JsonObject>? {
        val (name, fields) =
            when (event) {
                UsageEvent.AppOpened -> "app_opened" to buildJsonObject {}
                UsageEvent.AppForegrounded -> "app_foregrounded" to buildJsonObject {}
                UsageEvent.QuestionAnswered -> "question_answered" to buildJsonObject {}
                UsageEvent.DictationStarted -> "dictation_started" to buildJsonObject {}
                is UsageEvent.ViewOpened ->
                    "view_opened" to
                        buildJsonObject {
                            put("view", event.screen.view)
                            put("pane", event.screen.pane)
                        }
                is UsageEvent.MessageSent ->
                    "message_sent" to
                        buildJsonObject {
                            put("attachments", event.attachments.coerceIn(0, MAX_ATTACHMENTS))
                            put("after_turn", event.afterTurn)
                        }
                is UsageEvent.ThreadStarted ->
                    "thread_started" to buildJsonObject { put("queued", event.queued) }
                is UsageEvent.ApprovalAnswered ->
                    "approval_answered" to buildJsonObject { put("allow", event.allow) }
                is UsageEvent.ComputerPaired ->
                    "computer_paired" to buildJsonObject { put("automatic", event.automatic) }
                is UsageEvent.ThreadMenuAction ->
                    "thread_menu_action" to buildJsonObject { put("action", event.action.wire) }
                is UsageEvent.LinkOpened ->
                    "link_opened" to buildJsonObject { put("kind", event.kind.wire) }
                is UsageEvent.ThemeChanged ->
                    "theme_changed" to buildJsonObject { put("setting", event.setting.wire) }
            }
        return if (allows(name, fields)) name to fields else null
    }
}
