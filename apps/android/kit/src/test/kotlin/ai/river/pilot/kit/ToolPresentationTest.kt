package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertTrue
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import kotlinx.serialization.json.putJsonObject

class ToolPresentationTest {
    @Test
    fun toolKindMapsRegisteredToolsAndDefaultsUnknownToOther() {
        assertEquals(ToolKind.Command, ToolKind.from("bash"))
        assertEquals(ToolKind.Command, ToolKind.from("shell"))
        assertEquals(ToolKind.Command, ToolKind.from("code_execution"))
        assertEquals(ToolKind.Read, ToolKind.from("read_file"))
        assertEquals(ToolKind.Read, ToolKind.from("view_image"))
        assertEquals(ToolKind.Read, ToolKind.from("read_thread"))
        assertEquals(ToolKind.Read, ToolKind.from("read_activity"))
        assertEquals(ToolKind.Edit, ToolKind.from("edit_file"))
        assertEquals(ToolKind.Edit, ToolKind.from("write_file"))
        assertEquals(ToolKind.Search, ToolKind.from("search"))
        assertEquals(ToolKind.Web, ToolKind.from("web_search"))
        assertEquals(ToolKind.Web, ToolKind.from("open_page"))
        assertEquals(ToolKind.Delegate, ToolKind.from("delegate"))
        assertEquals(ToolKind.Delegate, ToolKind.from("warp"))
        assertEquals(ToolKind.Delegate, ToolKind.from("warp_threads"))
        assertEquals(ToolKind.Plan, ToolKind.from("create_plan"))
        assertEquals(ToolKind.Plan, ToolKind.from("update_plan"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("attach_pr"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("detach_pr"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("pr_status"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("watch_pr"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("pr_check_log"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("merge_pr"))
        assertEquals(ToolKind.PullRequest, ToolKind.from("commit"))
        assertEquals(ToolKind.Other, ToolKind.from("custom_unknown"))
    }

    @Test
    fun titleFormatsActiveAndPastTensesAcrossToolFamilies() {
        val bashWithDescription =
            ToolCall(
                "bash",
                buildJsonObject {
                    put("description", "Run unit tests")
                    put("command", "./gradlew test")
                },
            )
        assertEquals("Run unit tests", bashWithDescription.title(active = true))

        val shellArray =
            ToolCall(
                "shell",
                buildJsonObject {
                    putJsonArray("command") {
                        add(JsonPrimitive("git"))
                        add(JsonPrimitive("status"))
                    }
                },
            )
        assertEquals("git status", shellArray.title(active = false))

        val emptyBash = ToolCall("bash", buildJsonObject {})
        assertEquals("Running command", emptyBash.title(active = true))
        assertEquals("Ran command", emptyBash.title(active = false))

        val readRange =
            ToolCall(
                "read_file",
                buildJsonObject {
                    put("path", "apps/android/AppModel.kt")
                    put("offset", 10)
                    put("limit", 25)
                },
            )
        assertEquals("Reading AppModel.kt L10–34", readRange.title(active = true))
        assertEquals("Read AppModel.kt L10–34", readRange.title(active = false))

        val readOffsetOnly =
            ToolCall(
                "read_file",
                buildJsonObject {
                    put("path", "src/main.rs")
                    put("offset", 42)
                },
            )
        assertEquals("Read main.rs L42", readOffsetOnly.title(active = false))

        val multiEdit =
            ToolCall(
                "edit_file",
                buildJsonObject {
                    putJsonArray("edits") {
                        add(buildJsonObject { put("path", "a/One.kt") })
                        add(buildJsonObject { put("path", "b/Two.kt") })
                    }
                },
            )
        assertEquals("Editing 2 files", multiEdit.title(active = true))
        assertEquals("Edited 2 files", multiEdit.title(active = false))

        val singleEdit = ToolCall("edit_file", buildJsonObject { put("path", "a/Single.kt") })
        assertEquals("Edited Single.kt", singleEdit.title(active = false))

        val prCheck =
            ToolCall(
                "pr_status",
                buildJsonObject { put("url", "https://github.com/acme/repo/pull/428") },
            )
        assertEquals("Checking PR #428", prCheck.title(active = true))
        assertEquals("Checked PR #428", prCheck.title(active = false))

        val prFallback = ToolCall("merge_pr", buildJsonObject {})
        assertEquals("Merging PR", prFallback.title(active = true))

        val warpSpawn =
            ToolCall(
                "warp",
                buildJsonObject {
                    put("op", "spawn")
                    put("title", "Build fix")
                },
            )
        assertEquals("Start thread Build fix", warpSpawn.title(active = true))

        val warpUnknown = ToolCall("warp", buildJsonObject { put("op", "mystery") })
        assertEquals("Manage warp", warpUnknown.title(active = false))

        val askMany =
            ToolCall(
                "ask_question",
                buildJsonObject {
                    putJsonArray("questions") {
                        add(buildJsonObject { put("question", "First?") })
                        add(buildJsonObject { put("question", "Second?") })
                    }
                },
            )
        assertEquals("Ask 2 questions", askMany.title(active = true))

        val uiRename =
            ToolCall(
                "ui",
                buildJsonObject {
                    put("action", "set_title")
                    put("title", "New name")
                },
            )
        assertEquals("Rename thread New name", uiRename.title(active = false))

        val unknownTool =
            ToolCall("custom_tool", buildJsonObject { put("query", "line one\nline two") })
        assertEquals("custom_tool line one", unknownTool.title(active = false))

        val blankTool = ToolCall("", buildJsonObject {})
        assertEquals("Tool call", blankTool.title(active = false))
    }

    @Test
    fun namedArgumentsDecodesLegacyJsonStringsAndPreservesNonObjects() {
        val encoded = ToolCall("search", JsonPrimitive("""{"query":"needle","limit":5}"""))
        val decoded = encoded.namedArguments()
        assertEquals("needle", (decoded["query"] as JsonPrimitive).content)
        assertEquals("Searching needle", encoded.title(active = true))

        val rawString = ToolCall("bash", JsonPrimitive("not json"))
        assertEquals(mapOf("raw" to JsonPrimitive("not json")), rawString.namedArguments())

        val arrayArgs = ToolCall("bash", JsonArray(listOf(JsonPrimitive("a"))))
        assertEquals(mapOf("raw" to arrayArgs.arguments), arrayArgs.namedArguments())
    }

    @Test
    fun fieldsSortsKeysOmitsNullAndEmptyAndIndentsStructuredValues() {
        val call =
            ToolCall(
                "edit_file",
                buildJsonObject {
                    put("z", "last")
                    put("empty", "")
                    put("gone", JsonNull)
                    put("a", "first")
                    putJsonObject("nested") { put("key", "value") }
                    put("list", buildJsonArray { add(JsonPrimitive(1)) })
                },
            )
        val fields = call.fields()
        assertEquals(listOf("a", "list", "nested", "z"), fields.keys.toList())
        assertFalse("empty" in fields)
        assertFalse("gone" in fields)
        assertEquals("first", fields["a"])
        assertEquals("last", fields["z"])
        assertTrue(fields.getValue("nested").contains("\n"))
    }
}
