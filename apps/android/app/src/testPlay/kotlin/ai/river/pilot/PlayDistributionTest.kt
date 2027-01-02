package ai.river.pilot

import ai.river.pilot.kit.UpdateState
import ai.river.pilot.ui.RiverPilotTheme
import ai.river.pilot.ui.SettingsSection
import ai.river.pilot.ui.UpdateBanner
import ai.river.pilot.ui.UpdatesSettingsRows
import android.app.Application
import android.content.ComponentName
import android.content.pm.PackageManager
import androidx.activity.ComponentActivity
import androidx.compose.ui.test.junit4.v2.createComposeRule
import androidx.compose.ui.test.onNodeWithTag
import java.lang.reflect.Proxy
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.ExternalResource
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class PlayDistributionTest {
    // Register the Compose host only in Robolectric; Play's shipping manifest stays unchanged.
    @get:Rule(order = 0)
    val testActivity =
        object : ExternalResource() {
            override fun before() {
                val app = RuntimeEnvironment.getApplication()
                shadowOf(app.packageManager)
                    .addActivityIfNotPresent(ComponentName(app, ComponentActivity::class.java))
                    .theme = android.R.style.Theme_Material_Light_NoActionBar
            }
        }

    @get:Rule(order = 1) val compose = createComposeRule()

    @Test
    fun playBuildNeverChecksOrInstallsAnApk() = runBlocking {
        assertTrue(BuildConfig.PLAY_DISTRIBUTION)
        assertFalse(BuildConfig.DEBUG)
        assertFalse(
            "Run with -PriverPilot.android.version.code=<version-code>",
            BuildConfig.VERSION_NAME == "dev",
        )
        val installer =
            Proxy.newProxyInstance(
                ApkInstaller::class.java.classLoader,
                arrayOf(ApkInstaller::class.java),
            ) { _, method, _ ->
                error("Play must not call the APK installer: ${method.name}")
            } as ApkInstaller
        val model =
            AppModel(
                RuntimeEnvironment.getApplication(),
                updateClient = { error("Play must not create an APK download client") },
                apkInstaller = installer,
            )
        try {
            model.updates.start()
            model.updates.onForegrounded()
            model.updates.maybeAutoCheck()
            model.updates.checkNow()
            model.updates.downloadAndInstall()
            assertEquals(UpdateState.Unsupported, model.updates.state.value)
            assertFalse(model.updates.shouldShowBanner())
        } finally {
            model.close()
        }
    }

    @Test
    fun playManifestRetainsPairingPermissionsButCannotInstallPackages() {
        val app = RuntimeEnvironment.getApplication()
        val info =
            app.packageManager.getPackageInfo(
                app.packageName,
                PackageManager.GET_PERMISSIONS or PackageManager.GET_RECEIVERS,
            )
        val permissions = info.requestedPermissions.orEmpty().toSet()
        assertFalse("android.permission.REQUEST_INSTALL_PACKAGES" in permissions)
        assertTrue("android.permission.INTERNET" in permissions)
        assertTrue("android.permission.CAMERA" in permissions)
        assertTrue("android.permission.RECORD_AUDIO" in permissions)
        assertFalse(
            info.receivers.orEmpty().any { it.name == UpdateInstallReceiver::class.java.name }
        )
    }

    @Test
    fun playSettingsOfferTheStoreWithoutApkUpdateControls() = runBlocking {
        assertTrue(BuildConfig.PLAY_DISTRIBUTION)
        val model =
            AppModel(
                RuntimeEnvironment.getApplication(),
                updateClient = { error("Play must not create an APK download client") },
            )
        try {
            compose.setContent {
                RiverPilotTheme {
                    SettingsSection {
                        UpdatesSettingsRows(model.updates)
                        UpdateBanner(model.updates)
                    }
                }
            }
            compose.onNodeWithTag("open-play-updates").assertExists()
            compose.onNodeWithTag("updates-auto-check").assertDoesNotExist()
            compose.onNodeWithTag("settings-check-updates").assertDoesNotExist()
            compose.onNodeWithTag("settings-install-update").assertDoesNotExist()
            compose.onNodeWithTag("update-banner").assertDoesNotExist()
            assertEquals(UpdateState.Unsupported, model.updates.state.value)
        } finally {
            model.close()
        }
    }
}
