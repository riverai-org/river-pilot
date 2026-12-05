//! Objective-C runtime access to frameworks that are loaded, not linked.
//!
//! Messages go through `objc_msgSend` cast to the exact C signature rather than `msg_send!`:
//! CoreSimulator vends many of its objects as `ROCKRemoteProxy`s that forward selectors they do
//! not declare, which objc2's debug-build signature check would reject. Every send runs inside
//! `objc2::exception::catch`, so an Objective-C exception becomes an [`Error::Framework`].

use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};

use super::super::{Error, Result};

/// Sends a message: `send!(receiver, "selector:" => ReturnType; arg => ArgType, arg => ArgType)`.
/// The receiver is a `*mut AnyObject`. Evaluates to `Result<ReturnType>`.
macro_rules! send {
    ($receiver:expr, $selector:literal => $ret:ty $(; $($arg:expr => $arg_ty:ty),+)? $(,)?) => {{
        let receiver: *mut objc2::runtime::AnyObject = $receiver;
        $crate::simulator::macos::objc::guarded($selector, || {
            let selector = objc2::runtime::Sel::register(
                // SAFETY: the literal has no interior NUL.
                unsafe { std::ffi::CStr::from_bytes_with_nul_unchecked(concat!($selector, "\0").as_bytes()) },
            );
            // SAFETY: objc_msgSend is called with the C signature of the selector, as
            // documented by the class-dumped headers this module follows.
            unsafe {
                let send: unsafe extern "C-unwind" fn(*mut objc2::runtime::AnyObject, objc2::runtime::Sel $($(, $arg_ty)+)?) -> $ret =
                    std::mem::transmute(objc2::ffi::objc_msgSend as unsafe extern "C-unwind" fn());
                send(receiver, selector $($(, $arg)+)?)
            }
        })
    }};
}
pub(crate) use send;

/// Runs one message send, turning a raised Objective-C exception into an error.
pub(crate) fn guarded<R>(selector: &str, call: impl FnOnce() -> R) -> Result<R> {
    objc2::exception::catch(AssertUnwindSafe(call)).map_err(|exception| {
        let detail = exception.map_or_else(
            || "a non-object exception".to_owned(),
            |exception| exception.to_string(),
        );
        Error::Framework(format!("-[{selector}] raised {detail}"))
    })
}

/// A retained Objective-C object shared across threads.
///
/// The objects held this way are CoreSimulator devices and their XPC proxies, IOSurfaces,
/// CoreImage contexts and Foundation value objects, all of which Apple documents or uses as
/// thread-safe; nothing here mutates one without the framework's own locking.
#[derive(Clone)]
pub(crate) struct Obj(Retained<AnyObject>);

// SAFETY: see the type's documentation.
unsafe impl Send for Obj {}
// SAFETY: see the type's documentation.
unsafe impl Sync for Obj {}

impl Obj {
    /// Retains an object returned at +0; `None` for nil.
    pub(crate) fn retain(pointer: *mut AnyObject) -> Option<Self> {
        // SAFETY: the pointer is nil or a live Objective-C object returned by a message send.
        unsafe { Retained::retain(pointer) }.map(Self)
    }

    /// Takes ownership of an object returned at +1 (`alloc`/`new`/`copy`/`create`).
    pub(crate) fn owned(pointer: *mut AnyObject) -> Option<Self> {
        // SAFETY: the pointer is nil or a +1 object whose reference we now own.
        unsafe { Retained::from_raw(pointer) }.map(Self)
    }

    pub(crate) fn ptr(&self) -> *mut AnyObject {
        Retained::as_ptr(&self.0).cast_mut()
    }

    pub(crate) fn responds_to(&self, selector: &CStr) -> bool {
        let selector = objc2::runtime::Sel::register(selector);
        send!(self.ptr(), "respondsToSelector:" => bool; selector => objc2::runtime::Sel)
            .unwrap_or(false)
    }
}

pub(crate) fn class(name: &CStr) -> Result<*mut AnyObject> {
    AnyClass::get(name)
        .map(|class| std::ptr::from_ref(class).cast::<AnyObject>().cast_mut())
        .ok_or_else(|| {
            Error::XcodeMissing(format!(
                "the {} class is not available",
                name.to_string_lossy()
            ))
        })
}

pub(crate) fn nsstring(value: &str) -> Result<Obj> {
    let allocated = send!(class(c"NSString")?, "alloc" => *mut AnyObject)?;
    let string = send!(allocated, "initWithBytes:length:encoding:" => *mut AnyObject;
        value.as_ptr().cast::<c_void>() => *const c_void, value.len() => usize, 4usize => usize)?;
    Obj::owned(string)
        .ok_or_else(|| Error::Framework("NSString initWithBytes returned nil".to_owned()))
}

/// The UTF-8 contents of an NSString, or of `description` for any other object.
pub(crate) fn string(object: *mut AnyObject) -> Result<String> {
    if object.is_null() {
        return Ok(String::new());
    }
    let text = send!(object, "description" => *mut AnyObject)?;
    let utf8 = send!(text, "UTF8String" => *const c_char)?;
    if utf8.is_null() {
        return Ok(String::new());
    }
    // SAFETY: UTF8String returns a NUL-terminated buffer that lives as long as the string.
    Ok(unsafe { CStr::from_ptr(utf8) }
        .to_string_lossy()
        .into_owned())
}

pub(crate) fn array(object: *mut AnyObject) -> Result<Vec<*mut AnyObject>> {
    if object.is_null() {
        return Ok(Vec::new());
    }
    let count = send!(object, "count" => usize)?;
    (0..count)
        .map(|index| send!(object, "objectAtIndex:" => *mut AnyObject; index => usize))
        .collect()
}

/// The `localizedDescription` of an `NSError` out-parameter, if one was set.
pub(crate) fn error_text(error: *mut AnyObject) -> String {
    if error.is_null() {
        return "no error detail".to_owned();
    }
    send!(error, "localizedDescription" => *mut AnyObject)
        .and_then(string)
        .unwrap_or_else(|failure| failure.to_string())
}

/// `dlsym` in the process's loaded images.
pub(crate) fn symbol(name: &CStr) -> Result<*mut c_void> {
    // SAFETY: dlsym with RTLD_DEFAULT and a NUL-terminated name.
    let pointer = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    if pointer.is_null() {
        return Err(Error::Framework(format!(
            "symbol {} is not available",
            name.to_string_lossy()
        )));
    }
    Ok(pointer)
}

const CORE_SIMULATOR: &str =
    "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator";
const PUBLIC_FRAMEWORKS: [&str; 3] = [
    "/System/Library/Frameworks/CoreImage.framework/CoreImage",
    "/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
    "/System/Library/Frameworks/ImageIO.framework/ImageIO",
];

/// The active Xcode's developer directory: `DEVELOPER_DIR`, else `xcode-select -p`, else the
/// default install.
pub(crate) fn developer_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("DEVELOPER_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    #[expect(
        clippy::disallowed_methods,
        clippy::disallowed_types,
        reason = "run to completion: xcode-select -p, which starts nothing"
    )]
    let selected = std::process::Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .output();
    selected
        .ok()
        .filter(|output| output.status.success())
        .map(|output| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
        .filter(|dir| dir.ends_with("Contents/Developer"))
        .unwrap_or_else(|| PathBuf::from("/Applications/Xcode.app/Contents/Developer"))
}

/// SimulatorKit moved to `Contents/SharedFrameworks` in Xcode 27 (idb WeakFramework.swift).
fn simulator_kit(developer_dir: &std::path::Path) -> PathBuf {
    let shared = developer_dir.join("../SharedFrameworks/SimulatorKit.framework/SimulatorKit");
    if shared.exists() {
        return shared;
    }
    developer_dir.join("Library/PrivateFrameworks/SimulatorKit.framework/SimulatorKit")
}

fn dlopen(path: &str) -> std::result::Result<(), String> {
    let path_c = CString::new(path).map_err(|error| error.to_string())?;
    // SAFETY: dlopen with a NUL-terminated path.
    if unsafe { libc::dlopen(path_c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) }.is_null() {
        // SAFETY: dlerror returns the last error as a NUL-terminated string, or null.
        let detail = unsafe { libc::dlerror() };
        let detail = if detail.is_null() {
            "unknown error".to_owned()
        } else {
            // SAFETY: non-null dlerror result is a C string.
            unsafe { CStr::from_ptr(detail) }
                .to_string_lossy()
                .into_owned()
        };
        return Err(format!("cannot load {path}: {detail}"));
    }
    Ok(())
}

/// Loads the simulator frameworks once per process.
pub(crate) fn load() -> Result<()> {
    static LOADED: OnceLock<std::result::Result<(), String>> = OnceLock::new();
    LOADED
        .get_or_init(|| {
            let developer_dir = developer_dir();
            if !developer_dir.exists() {
                return Err(format!(
                    "the developer directory {} does not exist",
                    developer_dir.display()
                ));
            }
            dlopen(CORE_SIMULATOR)?;
            dlopen(&simulator_kit(&developer_dir).to_string_lossy())?;
            for framework in PUBLIC_FRAMEWORKS {
                dlopen(framework)?;
            }
            if AnyClass::get(c"SimServiceContext").is_none()
                || AnyClass::get(c"SimDevice").is_none()
            {
                return Err("CoreSimulator has no SimServiceContext or SimDevice class".to_owned());
            }
            Ok(())
        })
        .clone()
        .map_err(Error::XcodeMissing)
}
