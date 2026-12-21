package ai.river.pilot.lab

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Rect
import android.view.Gravity
import android.view.WindowManager
import androidx.activity.compose.setContent
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.test.hasTestTag
import androidx.compose.ui.test.isDisplayed
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.junit4.v2.createAndroidComposeRule
import androidx.compose.ui.test.onFirst
import androidx.compose.ui.test.performScrollTo
import androidx.compose.ui.test.performScrollToNode
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowDialog

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], qualifiers = "en-rUS-w402dp-h874dp-notnight-xhdpi")
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class LabCaptureTest {
    @get:Rule val compose = createAndroidComposeRule<LabActivity>()

    @Test fun phone() = capture(402)

    @Test @Config(qualifiers = "en-rUS-w320dp-h640dp-notnight-xhdpi") fun compact() = capture(320)

    @Test @Config(qualifiers = "en-rUS-w1100dp-h874dp-notnight-xhdpi") fun wide() = capture(1100)

    private fun capture(width: Int) {
        val directory = System.getProperty("lab.output")?.let(::File) ?: return
        val frames =
            matrix(
                    System.getProperty("lab.select") ?: "smoke",
                    System.getProperty("lab.preset") ?: "reference",
                )
                .filter { it.width == width }
        if (frames.isEmpty()) return
        val manifest = directory.resolve("manifest.json")
        val report =
            if (manifest.exists()) JSONObject(manifest.readText())
            else
                JSONObject()
                    .put("revision", System.getProperty("lab.revision", "working-tree"))
                    .put("renders", JSONArray())
        var active by mutableStateOf<Frame?>(null)
        compose.runOnUiThread {
            compose.activity.setContent {
                active?.let { frame -> SceneHost(frame.scene, frame.display) }
            }
        }
        val automation = InstrumentationRegistry.getInstrumentation().uiAutomation
        for (frame in frames) {
            val scene = frame.scene
            val ready =
                if (scene.id == "sakura")
                    hasTestTag("palette-${frame.display.palette.name}") and isSelected()
                else hasTestTag(scene.readyTag)
            compose.runOnIdle { active = frame }
            compose.waitForIdle()
            if (scene.id == "inbox-dismissed" || scene.id == "inbox-dismissed-collapsed") {
                compose.onNode(hasTestTag("needs-list")).performScrollToNode(ready)
            }
            if (scene.id == "sakura" && frame.display.font > 100) {
                compose
                    .onNode(hasTestTag("palette-picker"), useUnmergedTree = true)
                    .performScrollTo()
            }
            compose.waitUntil("${frame.path} requires ${ready.description}", 5_000) {
                compose.onAllNodes(ready, useUnmergedTree = true).onFirst().isDisplayed()
            }
            // Idle settles finite transitions. Stop the frame clock before drawing all windows,
            // including popups, sheets and dialogs that are not children of the activity root.
            compose.mainClock.autoAdvance = false
            try {
                val image =
                    compose.runOnUiThread { dialogFrame() }
                        ?: checkNotNull(automation.takeScreenshot()) { "Missing ${frame.path}" }
                try {
                    check(image.width == width * 2 && image.height == frame.viewport.height * 2) {
                        "${frame.path}: ${image.width} × ${image.height}"
                    }
                    check(image.hasContent()) { "Blank ${frame.path}" }
                    val output = directory.resolve(frame.path)
                    output.parentFile!!.mkdirs()
                    output.outputStream().use {
                        check(image.compress(Bitmap.CompressFormat.PNG, 100, it))
                    }
                    report.getJSONArray("renders").put(frame.metadata())
                } finally {
                    image.recycle()
                }
            } finally {
                compose.mainClock.autoAdvance = true
                compose.runOnIdle { active = null }
                compose.waitForIdle()
            }
        }
        manifest.writeText(report.toString(2))
    }

    // Robolectric draws wrap-content windows at the origin, without WindowManager's dim layer.
    // Use the measured decor views and window attributes, including any full-screen parent dialog.
    private fun dialogFrame(): Bitmap? {
        val windows =
            ShadowDialog.getShownDialogs().filter { it.isShowing }.mapNotNull { it.window }
        val root = compose.activity.window.decorView
        val top = windows.lastOrNull()?.decorView ?: return null
        if (top.height >= root.height) return null
        val bitmap = Bitmap.createBitmap(root.width, root.height, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bitmap)
        root.draw(canvas)
        val bounds = Rect(0, 0, root.width, root.height)
        val frame = Rect()
        for (window in windows) {
            val view = window.decorView
            val params = window.attributes
            if (params.flags and WindowManager.LayoutParams.FLAG_DIM_BEHIND != 0) {
                canvas.drawARGB((params.dimAmount * 255).toInt(), 0, 0, 0)
            }
            Gravity.apply(params.gravity, view.width, view.height, bounds, frame)
            canvas.save()
            canvas.translate(frame.left.toFloat(), frame.top.toFloat())
            view.draw(canvas)
            canvas.restore()
        }
        return bitmap
    }
}

private fun Bitmap.hasContent(): Boolean {
    val colors = mutableSetOf<Int>()
    for (row in 80 until height - 80 step 6) {
        for (col in 12 until width - 12 step 6) {
            colors.add(getPixel(col, row))
            if (colors.size > 12) return true
        }
    }
    return false
}

private fun Frame.metadata() =
    JSONObject()
        .put("id", scene.id)
        .put("name", scene.name)
        .put("group", scene.group.title)
        .put("preset", preset)
        .put("mode", display.mode.name.lowercase())
        .put("palette", display.palette.name.lowercase())
        .put("width", width)
        .put("height", viewport.height)
        .put("density", 2)
        .put("fontScale", display.font / 100.0)
        .put("appTextSize", display.reading)
        .put("locale", "en-US")
        .put("rtl", display.rtl)
        .put("longText", display.longText)
        .put("args", display.copy(viewport = viewport).describe(scene))
        .put("renderer", "robolectric")
        .put("file", path)
