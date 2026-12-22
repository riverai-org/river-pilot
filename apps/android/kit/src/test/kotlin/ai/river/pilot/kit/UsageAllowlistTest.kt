package ai.river.pilot.kit

import java.io.File
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive

class UsageAllowlistTest {
    @Test
    fun everyEventAndValueMatchesTheIPhoneInventory() {
        val events = buildList {
            add(UsageEvent.AppOpened)
            add(UsageEvent.AppForegrounded)
            add(UsageEvent.QuestionAnswered)
            add(UsageEvent.DictationStarted)
            for (flag in listOf(true, false)) {
                add(UsageEvent.ApprovalAnswered(flag))
                add(UsageEvent.ComputerPaired(flag))
                add(UsageEvent.ThreadStarted(flag))
                for (count in -1..11) add(UsageEvent.MessageSent(count, flag))
            }
            UsageEvent.Screen.entries.mapTo(this) { UsageEvent.ViewOpened(it) }
            UsageEvent.ThreadAction.entries.mapTo(this) { UsageEvent.ThreadMenuAction(it) }
            UsageEvent.LinkKind.entries.mapTo(this) { UsageEvent.LinkOpened(it) }
            UsageEvent.ThemeSetting.entries.mapTo(this) { UsageEvent.ThemeChanged(it) }
        }
        val variants =
            events
                .map { assertNotNull(UsageAllowlist.encode(it)) }
                .groupBy({ it.first }, { it.second })
        val fixture =
            Json.parseToJsonElement(File(System.getProperty("riverPilot.usageFixture")).readText())
                .jsonObject
        assertEquals(fixture.keys, variants.keys)
        for ((name, rows) in variants) {
            val fields = fixture.getValue(name).jsonObject
            for (row in rows) assertEquals(fields.keys, row.keys)
            for ((key, domain) in fields) {
                val values = rows.map { it.getValue(key).jsonPrimitive }.distinct()
                val observed =
                    when {
                        values.all { it.isString } -> JsonArray(values.sortedBy { it.content })
                        values.all { it.booleanOrNull != null } -> {
                            assertEquals(
                                setOf(JsonPrimitive(true), JsonPrimitive(false)),
                                values.toSet(),
                            )
                            JsonPrimitive("flag")
                        }
                        else -> {
                            val counts = values.map { it.int }.sorted()
                            assertEquals((0..10).toList(), counts)
                            JsonPrimitive("count up to ${counts.last()}")
                        }
                    }
                assertEquals(domain, observed, "$name.$key")
            }
        }
        val settings = setOf("home", "appearance", "notifications", "storage", "licenses")
        for (view in variants.getValue("view_opened")) {
            val pane =
                if (view.getValue("view").jsonPrimitive.content in settings) "settings" else "main"
            assertEquals(JsonPrimitive(pane), view["pane"])
        }
    }

    @Test
    fun stoppingToolsWithAThreadDoesNotAddAnotherActionOrSendItsId() {
        val kill = UsageEvent.ThreadMenuAction(UsageEvent.ThreadAction.Kill)
        assertEquals(kill, Action.KillThread("first").usageEvent())
        assertEquals(kill, Action.KillThreadAndTools("second").usageEvent())
    }

    @Test
    fun rejectUnknownNamesWrongTypesExtraContentAndInvalidPairs() {
        fun reject(name: String, json: String) =
            assertFalse(UsageAllowlist.allows(name, Json.parseToJsonElement(json).jsonObject))
        reject("unreviewed", "{}")
        reject("approval_answered", "{}")
        reject("approval_answered", """{"allow":"false"}""")
        reject("approval_answered", """{"allow":true,"title":"private"}""")
        reject("view_opened", """{"pane":"settings","view":"thread"}""")
        reject("view_opened", """{"pane":"main","view":"home"}""")
        reject("link_opened", """{"kind":"https://example.invalid/private"}""")
        for (value in listOf("-1", "11", "0.5", "null", "[]", "\"3\"", "false")) {
            reject("message_sent", """{"attachments":$value,"after_turn":true}""")
        }
    }
}
