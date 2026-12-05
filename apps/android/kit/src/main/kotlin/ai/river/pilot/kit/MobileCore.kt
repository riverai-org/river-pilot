package ai.river.pilot.kit

/**
 * river-pilot-mobile-ffi's Android hook. Its DNS resolver reads the phone's DNS servers through JNI,
 * which needs the app's `Context`: call [installAndroidContext] from `Application.onCreate`, before
 * any Iroh endpoint is built. The library keeps a global reference to the context for the life of
 * the process, and ignores a second call.
 */
object MobileCore {
    /** The native library's name, as `System.loadLibrary` takes it. */
    const val LIBRARY = "river_pilot_mobile_ffi"

    init {
        System.loadLibrary(LIBRARY)
    }

    /**
     * `context` is the app's `Application`, an `android.content.Context`: typed `Any` because the
     * kit does not link Android. The library binds this static native method of
     * `ai/river/pilot/kit/MobileCore`, taking an `Object` and returning nothing.
     */
    @JvmStatic external fun installAndroidContext(context: Any)
}
