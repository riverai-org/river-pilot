//! The Android hook iroh's DNS needs: the application's `Context`, alive for
//! the whole process.
//!
//! Built for Android, and for a desktop JVM with the `jvm-host` feature, so
//! the Android kit's host tests run the real binding; only Android hands the
//! context to iroh.
//!
//! `ai.river.pilot.kit.MobileCore`'s static initializer loads this library
//! with `System.loadLibrary`, which runs `JNI_OnLoad`; that binds
//! `MobileCore.installAndroidContext(Object)` to [`install`], which the
//! app calls from `Application.onCreate` before any endpoint is built. The
//! method is bound with `RegisterNatives` rather than exported by name.

use std::{
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::OnceLock,
};

use jni::{
    JNIEnv, JavaVM, NativeMethod,
    objects::{GlobalRef, JClass, JObject},
    sys::{JNI_ERR, JNI_VERSION_1_6, jint},
};
use tracing::warn;

/// The class whose method is bound, by its JNI name.
const CLASS: &str = "ai/river/pilot/kit/MobileCore";

/// The application context, held for the process's life and never freed:
/// iroh's resolver reads it whenever it looks up the system's DNS servers.
static CONTEXT: OnceLock<GlobalRef> = OnceLock::new();

/// # Safety
///
/// Called by the JVM, once, as it loads this library.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn JNI_OnLoad(
    vm: *mut jni::sys::JavaVM,
    _reserved: *mut c_void,
) -> jint {
    let bound = catch_unwind(AssertUnwindSafe(|| -> jni::errors::Result<()> {
        // SAFETY: the JVM passes its own, valid pointer.
        let vm = unsafe { JavaVM::from_raw(vm) }?;
        let mut env = vm.get_env()?;
        let registered = match env.find_class(CLASS) {
            Ok(class) => env.register_native_methods(
                class,
                &[NativeMethod {
                    name: "installAndroidContext".into(),
                    sig: "(Ljava/lang/Object;)V".into(),
                    fn_ptr: install as *mut c_void,
                }],
            ),
            Err(error) => Err(error),
        };
        if registered.is_err() && env.exception_check().unwrap_or(false) {
            // The exception that failed it (the class not found, say) goes
            // to the log, and is cleared: a library that refuses to load
            // must leave none pending.
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
        registered
    }));
    match bound {
        Ok(Ok(())) => JNI_VERSION_1_6,
        Ok(Err(error)) => {
            report(&format!(
                "binding MobileCore.installAndroidContext failed: {error}"
            ));
            JNI_ERR
        }
        Err(_) => {
            report("binding MobileCore.installAndroidContext panicked");
            JNI_ERR
        }
    }
}

/// Writes `text` where it can be read: logcat on Android, where nothing
/// reads this library's tracing, and the tracing log everywhere.
fn report(text: &str) {
    warn!("{text}");
    #[cfg(target_os = "android")]
    {
        #[link(name = "log")]
        unsafe extern "C" {
            fn __android_log_write(
                priority: std::ffi::c_int,
                tag: *const std::ffi::c_char,
                text: *const std::ffi::c_char,
            ) -> std::ffi::c_int;
        }
        /// `ANDROID_LOG_WARN`.
        const WARN: std::ffi::c_int = 5;
        if let Ok(text) = std::ffi::CString::new(text) {
            // SAFETY: both are NUL-terminated strings that outlive the call.
            unsafe {
                __android_log_write(WARN, c"RiverPilotMobileCore".as_ptr(), text.as_ptr());
            }
        }
    }
}

/// `MobileCore.installAndroidContext(context)`: keeps the application context
/// and, on Android, hands iroh the JVM and that context. A second call does
/// nothing; nothing panics across the boundary.
extern "system" fn install(env: JNIEnv, _class: JClass, context: JObject) {
    let installed = catch_unwind(AssertUnwindSafe(|| -> jni::errors::Result<()> {
        if context.is_null() {
            warn!("ignoring null Android context");
            return Ok(());
        }
        if CONTEXT.get().is_some() {
            return Ok(());
        }
        let global = env.new_global_ref(context)?;
        let vm = env.get_java_vm()?;
        let raw_context = global.as_obj().as_raw();
        if CONTEXT.set(global).is_err() {
            return Ok(());
        }
        #[cfg(target_os = "android")]
        // SAFETY: both pointers stay valid for the process's life: the JVM's
        // own, and a global reference that is never freed.
        unsafe {
            river_pilot_net::iroh::dns::install_android_jni_context(
                vm.get_java_vm_pointer().cast(),
                raw_context.cast(),
            );
        }
        #[cfg(not(target_os = "android"))]
        let _ = (vm, raw_context);
        Ok(())
    }));
    match installed {
        Ok(Ok(())) => {}
        Ok(Err(error)) => report(&format!("installing the Android context failed: {error}")),
        Err(_) => report("installing the Android context panicked"),
    }
}
