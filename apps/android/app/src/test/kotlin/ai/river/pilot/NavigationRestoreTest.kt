package ai.river.pilot

import ai.river.pilot.kit.ThreadKey
import ai.river.pilot.ui.SettingsPage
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
    fun movingFromADocumentReturnsToTheListWithoutLosingTheDocument() {
        val model = AppModel(RuntimeEnvironment.getApplication())
        try {
            model.open(ThreadKey("one", "previous"))
            model.select(AppTab.Docs)
            model.openPlan("two", "plan")
            model.open(ThreadKey("two", "moved"))
            model.showThreadListAfterMove()
            assertEquals(AppTab.Threads, model.selectedTab)
            assertEquals(null, model.currentRoute)
            model.select(AppTab.Docs)
            assertEquals(AppRoute.Plan("two", "plan"), model.currentRoute)
        } finally {
            runBlocking { model.close() }
        }
    }

    @Test
    fun settingsRestoresTheDraftsShortcutAndAcceptsOlderOverviewState() {
        val model = AppModel(RuntimeEnvironment.getApplication())
        try {
            model.settingsEntry = SettingsPage.Drafts
            val state = model.saveNavigation()
            model.showSettings = false
            model.restoreNavigation(state)
            assertEquals(SettingsPage.Drafts, model.settingsEntry)
            for ((name, destination) in
                mapOf("Computers" to SettingsPage.Overview, "Threads" to SettingsPage.Appearance)) {
                state.putString("settingsEntry", name)
                model.restoreNavigation(state)
                assertEquals(destination, model.settingsEntry)
                assertEquals(destination.name, model.saveNavigation().getString("settingsEntry"))
            }
            state.remove("settingsEntry")
            model.restoreNavigation(state)
            assertEquals(SettingsPage.Overview, model.settingsEntry)
        } finally {
            runBlocking { model.close() }
        }
    }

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
                original.select(AppTab.Docs)
                original.openPlan("mac", "plan-1")
                original.openBrief("mac", "brief-1")
                original.select(AppTab.Search)
                original.open(search)
                original.showSettings = true
                original.openAddComputer()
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
            assertTrue(restored.showAddComputer)
            assertEquals(null, restored.pairingTarget)
            assertEquals(search, restored.route)
            restored.closeAddComputer()
            assertFalse(restored.showAddComputer)
            restored.showSettings = false
            restored.back()
            assertFalse(restored.retains(search))
            restored.select(AppTab.Docs)
            assertEquals(AppRoute.Brief("mac", "brief-1"), restored.currentRoute)
            assertEquals(null, restored.route)
            restored.back()
            assertEquals(AppRoute.Plan("mac", "plan-1"), restored.currentRoute)
            restored.back()
            assertEquals(null, restored.currentRoute)
            restored.select(AppTab.Threads)
            assertEquals(second, restored.route)
            restored.back()
            assertEquals(first, restored.route)

            // pairHost clears Settings and preserves its target across process recreation.
            restored.showSettings = true
            restored.pairHost("vm-host", "Build VM")
            assertFalse(restored.showSettings)
            val pairingBundle = restored.saveNavigation()
            val afterPairing = AppModel(application)
            try {
                afterPairing.restoreNavigation(pairingBundle)
                assertFalse(afterPairing.showSettings)
                assertTrue(afterPairing.showAddComputer)
                assertEquals(PairingTarget("vm-host", "Build VM"), afterPairing.pairingTarget)
            } finally {
                runBlocking { afterPairing.close() }
            }
        } finally {
            runBlocking { restored.close() }
        }
    }

    @Test
    fun foldIdleThreadsSettingDefaultsOnAndPersistsAcrossModelRecreation() {
        val application = RuntimeEnvironment.getApplication() as Application
        val first = AppModel(application)
        try {
            assertTrue(first.foldIdleThreads)
            first.chooseFoldIdleThreads(false)
            assertFalse(first.foldIdleThreads)
        } finally {
            runBlocking { first.close() }
        }

        val second = AppModel(application)
        try {
            assertFalse(second.foldIdleThreads)
            second.chooseFoldIdleThreads(true)
            assertTrue(second.foldIdleThreads)
        } finally {
            runBlocking { second.close() }
        }

        val third = AppModel(application)
        try {
            assertTrue(third.foldIdleThreads)
        } finally {
            runBlocking { third.close() }
        }
    }
}
