package ai.river.pilot

import ai.river.pilot.kit.ThreadKey
import android.app.Application
import android.os.Parcel
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], application = Application::class)
class NavigationRestoreTest {
    @Test
    fun newModelRestoresTabHistoryAndSettings() {
        val application = RuntimeEnvironment.getApplication() as Application
        val first = ThreadKey("mac", "first")
        val second = ThreadKey("mac", "second")
        val search = ThreadKey("other", "from-search")
        val original = AppModel(application)
        val saved =
            try {
                original.open(first)
                original.open(second)
                original.select(AppTab.Search)
                original.open(search)
                original.showSettings = true
                val parcel = Parcel.obtain()
                try {
                    parcel.writeBundle(original.saveNavigation())
                    assertTrue(
                        "Only identifiers belong in the activity state",
                        parcel.dataSize() < 2048,
                    )
                    parcel.setDataPosition(0)
                    checkNotNull(parcel.readBundle(javaClass.classLoader))
                } finally {
                    parcel.recycle()
                }
            } finally {
                runBlocking { original.close() }
            }
        val restored = AppModel(application)
        try {
            restored.restoreNavigation(saved)
            assertEquals(AppTab.Search, restored.selectedTab)
            assertTrue(restored.showSettings)
            assertEquals(search, restored.route)
            restored.showSettings = false
            restored.back()
            assertFalse(restored.retains(search))
            restored.select(AppTab.Threads)
            assertEquals(second, restored.route)
            restored.back()
            assertEquals(first, restored.route)
        } finally {
            runBlocking { restored.close() }
        }
    }
}
