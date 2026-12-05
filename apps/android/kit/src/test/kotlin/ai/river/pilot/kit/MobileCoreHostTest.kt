package ai.river.pilot.kit

import kotlin.test.Test
import kotlin.test.assertTrue

/**
 * The Android hook, through the native library built for this computer with its `jvm-host` feature:
 * loading it binds the hook (its JNI_OnLoad registers the method), which JNA's own load of the
 * library would not do. The kit's build makes that library for its tests (`:kit:hostLibrary`).
 */
class MobileCoreHostTest {
    @Test
    fun theAndroidHookIsBoundWhenTheLibraryLoads() {
        assertTrue(
            System.getProperty("riverPilot.hostLibraryDir").orEmpty().isNotEmpty(),
            "the kit's tests run with river-pilot-mobile-ffi built for this computer",
        )
        // As the app hands it its Application; a second call is ignored.
        MobileCore.installAndroidContext(Any())
        MobileCore.installAndroidContext(Any())
    }
}
