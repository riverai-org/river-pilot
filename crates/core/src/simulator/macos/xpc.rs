//! An XPC connection into the simulator's `dtuhidd` digitizer service.
//!
//! Ported from idb (MIT, Meta Platforms): FBSimulatorControl/XPC/SimulatorXPCConnection.swift
//! (mach port to connection via the libxpc `*_4sim` calls) and
//! FBSimulatorControl/HID/SimulatorDTUHIDConnection.swift (liveness probe and retry).

// SPDX-SnippetBegin
// SPDX-SnippetCopyrightText: Copyright (c) Meta Platforms, Inc. and affiliates.
// SPDX-License-Identifier: MIT
use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use block2::RcBlock;
use objc2::runtime::AnyObject;
use parking_lot::Mutex;

use super::objc::{self, Obj, send};
use crate::simulator::hid::{self, XpcValue};
use crate::simulator::{Cancel, Error, Result};

type XpcObject = *mut c_void;

unsafe extern "C" {
    fn xpc_dictionary_create(
        keys: *const *const c_char,
        values: *const XpcObject,
        count: usize,
    ) -> XpcObject;
    fn xpc_dictionary_set_bool(dictionary: XpcObject, key: *const c_char, value: bool);
    fn xpc_dictionary_set_uint64(dictionary: XpcObject, key: *const c_char, value: u64);
    fn xpc_dictionary_set_double(dictionary: XpcObject, key: *const c_char, value: f64);
    fn xpc_dictionary_set_string(dictionary: XpcObject, key: *const c_char, value: *const c_char);
    fn xpc_dictionary_set_value(dictionary: XpcObject, key: *const c_char, value: XpcObject);
    fn xpc_data_create(bytes: *const c_void, length: usize) -> XpcObject;
    fn xpc_dictionary_get_string(dictionary: XpcObject, key: *const c_char) -> *const c_char;
    fn xpc_get_type(object: XpcObject) -> *const c_void;
    fn xpc_release(object: XpcObject);
    fn xpc_connection_set_target_queue(connection: XpcObject, queue: *mut c_void);
    fn xpc_connection_set_event_handler(connection: XpcObject, handler: *mut c_void);
    fn xpc_connection_resume(connection: XpcObject);
    fn xpc_connection_cancel(connection: XpcObject);
    fn xpc_connection_send_message(connection: XpcObject, message: XpcObject);
    fn xpc_connection_send_message_with_reply(
        connection: XpcObject,
        message: XpcObject,
        queue: *mut c_void,
        handler: *mut c_void,
    );
    fn xpc_connection_send_barrier(connection: XpcObject, barrier: *mut c_void);
    fn dispatch_queue_create(label: *const c_char, attributes: *mut c_void) -> *mut c_void;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
    static _xpc_type_error: c_void;
    static _xpc_error_connection_invalid: c_void;
    static _xpc_error_connection_interrupted: c_void;
    static _xpc_error_key_description: *const c_char;
}

const LIVENESS_TIMEOUT: Duration = Duration::from_secs(4);
const LIVENESS_ATTEMPTS: usize = 5;
/// `dtuhidd` declares a 10 s minimum runtime, so launchd throttles a respawn; retrying sooner
/// only re-reads the throttled job.
const LIVENESS_BACKOFF: Duration = Duration::from_secs(4);
/// Device-open time after the first reply, paid once here so later sends are warm.
const ACTIVATION_TAIL: Duration = Duration::from_millis(200);
/// How often a wait for the liveness reply looks for a cancel.
const REPLY_POLL: Duration = Duration::from_millis(50);

/// Builds the `xpc_object_t` for a value tree. The caller owns the result.
fn to_xpc(value: &XpcValue) -> XpcObject {
    // SAFETY: plain libxpc calls on objects created here; every key is NUL-terminated.
    unsafe {
        match value {
            XpcValue::Dict(entries) => {
                let dictionary = xpc_dictionary_create(std::ptr::null(), std::ptr::null(), 0);
                for (key, entry) in entries {
                    let key = CString::new(*key).unwrap_or_default();
                    match entry {
                        XpcValue::Bool(flag) => {
                            xpc_dictionary_set_bool(dictionary, key.as_ptr(), *flag)
                        }
                        XpcValue::U64(number) => {
                            xpc_dictionary_set_uint64(dictionary, key.as_ptr(), *number)
                        }
                        XpcValue::F64(number) => {
                            xpc_dictionary_set_double(dictionary, key.as_ptr(), *number)
                        }
                        XpcValue::Str(text) => {
                            let text = CString::new(*text).unwrap_or_default();
                            xpc_dictionary_set_string(dictionary, key.as_ptr(), text.as_ptr());
                        }
                        XpcValue::Data(bytes) => {
                            let data = xpc_data_create(bytes.as_ptr().cast(), bytes.len());
                            xpc_dictionary_set_value(dictionary, key.as_ptr(), data);
                            xpc_release(data);
                        }
                        XpcValue::Dict(_) => {
                            let nested = to_xpc(entry);
                            xpc_dictionary_set_value(dictionary, key.as_ptr(), nested);
                            xpc_release(nested);
                        }
                    }
                }
                dictionary
            }
            // Only dictionaries cross the wire; a bare scalar is wrapped so nothing is lost.
            scalar => to_xpc(&XpcValue::Dict(vec![("value", scalar.clone())])),
        }
    }
}

/// How long a send may wait for XPC to take a message before it counts as failed.
const SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// What the connection's event handler has seen.
#[derive(Debug, Clone, PartialEq)]
enum Health {
    Connected,
    /// `dtuhidd` exited. It is demand-launched and exits when idle, so the next send relaunches
    /// it, unless the simulator itself went away; the next send re-probes to tell which.
    Interrupted,
    /// The service is gone for good, as when the simulator shut down or rebooted.
    Invalid,
}

pub(crate) struct Connection {
    connection: XpcObject,
    health: Arc<Mutex<Health>>,
}

// SAFETY: XPC connections may be used from any thread; libxpc serializes sends internally.
unsafe impl Send for Connection {}
// SAFETY: as above.
unsafe impl Sync for Connection {}

impl Connection {
    /// Connects to the digitizer service of a booted device and proves a live `dtuhidd` answers.
    pub(crate) fn digitizer(device: &Obj, cancel: &Cancel) -> Result<Self> {
        let mut last_failure = String::new();
        // Whether every attempt found no service: Xcode before 27 has none to find, while a
        // device still starting registers it within the attempts.
        let mut missing = true;
        for attempt in 1..=LIVENESS_ATTEMPTS {
            // A device that just booted may not have registered the service yet.
            cancel.check()?;
            match Self::open(device).and_then(|connection| {
                connection
                    .probe(cancel)
                    .map(|()| connection)
                    .map_err(Error::Framework)
            }) {
                Ok(connection) => {
                    std::thread::sleep(ACTIVATION_TAIL);
                    return Ok(connection);
                }
                Err(Error::InputUnavailable) => {
                    tracing::debug!(attempt, "the device has no HID digitizer service yet");
                    last_failure = Error::InputUnavailable.to_string();
                }
                Err(failure) => {
                    missing = false;
                    let failure = failure.to_string();
                    tracing::debug!(attempt, %failure, "dtuhidd did not answer the liveness probe");
                    last_failure = failure;
                }
            }
            if attempt < LIVENESS_ATTEMPTS {
                cancel.sleep(LIVENESS_BACKOFF)?;
            }
        }
        cancel.check()?;
        if missing {
            return Err(Error::InputUnavailable);
        }
        Err(Error::Framework(format!(
            "the simulator's HID service did not answer after {LIVENESS_ATTEMPTS} attempts: {last_failure}"
        )))
    }

    fn open(device: &Obj) -> Result<Self> {
        Self::open_service(device, hid::DIGITIZER_SERVICE)
    }

    /// Connects to the guest's HID service `service_name`; [`Error::InputUnavailable`] when the
    /// device has none.
    fn open_service(device: &Obj, service_name: &str) -> Result<Self> {
        type EndpointFromPort = unsafe extern "C" fn(u32, u64, u64) -> XpcObject;
        type ConnectionFromEndpoint = unsafe extern "C" fn(XpcObject) -> XpcObject;
        type EnableSim2Host = unsafe extern "C" fn(XpcObject);
        // SAFETY: the libxpc simulator SPI symbols have these signatures (idb).
        let (endpoint_from_port, connection_from_endpoint, enable_sim2host) = unsafe {
            (
                std::mem::transmute::<*mut c_void, EndpointFromPort>(objc::symbol(
                    c"xpc_endpoint_create_mach_port_4sim",
                )?),
                std::mem::transmute::<*mut c_void, ConnectionFromEndpoint>(objc::symbol(
                    c"xpc_connection_create_from_endpoint",
                )?),
                std::mem::transmute::<*mut c_void, EnableSim2Host>(objc::symbol(
                    c"xpc_connection_enable_sim2host_4sim",
                )?),
            )
        };
        let service = objc::nsstring(service_name)?;
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let error_out: *mut *mut AnyObject = &mut error;
        let port = send!(device.ptr(), "lookup:error:" => u32; service.ptr() => *mut AnyObject, error_out => *mut *mut AnyObject)?;
        if port == 0 {
            tracing::debug!(
                error = %objc::error_text(error),
                "looking up {service_name} failed"
            );
            return Err(Error::InputUnavailable);
        }
        // SAFETY: both create calls return +1 objects; the endpoint consumes the port's send right.
        unsafe {
            let endpoint = endpoint_from_port(port, 0, 0);
            if endpoint.is_null() {
                return Err(Error::Framework(
                    "could not make an XPC endpoint for the HID service".to_owned(),
                ));
            }
            let connection = connection_from_endpoint(endpoint);
            xpc_release(endpoint);
            if connection.is_null() {
                return Err(Error::Framework(
                    "could not connect to the HID service".to_owned(),
                ));
            }
            enable_sim2host(connection);
            let queue =
                dispatch_queue_create(c"river-pilot.simulator.hid".as_ptr(), std::ptr::null_mut());
            xpc_connection_set_target_queue(connection, queue);
            let health = Arc::new(Mutex::new(Health::Connected));
            let observed = Arc::clone(&health);
            let handler = RcBlock::new(move |event: *mut c_void| {
                let event = event.cast_const();
                if event == std::ptr::addr_of!(_xpc_error_connection_invalid) {
                    *observed.lock() = Health::Invalid;
                } else if event == std::ptr::addr_of!(_xpc_error_connection_interrupted) {
                    let mut health = observed.lock();
                    if *health == Health::Connected {
                        *health = Health::Interrupted;
                    }
                }
            });
            xpc_connection_set_event_handler(connection, RcBlock::as_ptr(&handler).cast());
            xpc_connection_resume(connection);
            Ok(Self { connection, health })
        }
    }

    fn probe(&self, cancel: &Cancel) -> std::result::Result<(), String> {
        let message = to_xpc(&hid::liveness_message());
        let (sender, receiver) = mpsc::sync_channel(1);
        let handler = RcBlock::new(move |reply: *mut c_void| {
            // SAFETY: the reply is a live XPC object for the duration of the handler.
            let outcome = unsafe {
                if xpc_get_type(reply) == std::ptr::addr_of!(_xpc_type_error) {
                    let detail = xpc_dictionary_get_string(reply, _xpc_error_key_description);
                    Err(if detail.is_null() {
                        "XPC error".to_owned()
                    } else {
                        CStr::from_ptr(detail).to_string_lossy().into_owned()
                    })
                } else {
                    Ok(())
                }
            };
            let _ = sender.try_send(outcome);
        });
        // SAFETY: the connection is live; the block is copied by libxpc.
        unsafe {
            xpc_connection_send_message_with_reply(
                self.connection,
                message,
                dispatch_get_global_queue(0, 0),
                RcBlock::as_ptr(&handler).cast(),
            );
            xpc_release(message);
        }
        let deadline = std::time::Instant::now() + LIVENESS_TIMEOUT;
        loop {
            match receiver.recv_timeout(REPLY_POLL) {
                // A reply after the caller canceled answers nobody; the caller sends nothing.
                Ok(_) if cancel.check().is_err() => return Err("canceled".to_owned()),
                Ok(outcome) => return outcome,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("the reply was dropped".to_owned());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if cancel.check().is_err() {
                return Err("canceled".to_owned());
            }
            if std::time::Instant::now() >= deadline {
                return Err("no reply before the deadline".to_owned());
            }
        }
    }

    /// Fails once the service is gone; after an interruption, re-probes so a `dtuhidd` that only
    /// idled out is relaunched and a simulator that went away is reported.
    pub(crate) fn check(&self, cancel: &Cancel) -> Result<()> {
        cancel.check()?;
        let health = self.health.lock().clone();
        match health {
            Health::Connected => Ok(()),
            Health::Invalid => Err(Error::Device(
                "the simulator's HID connection closed; the device shut down or restarted"
                    .to_owned(),
            )),
            Health::Interrupted => match self.probe(cancel) {
                Ok(()) => {
                    let mut health = self.health.lock();
                    if *health == Health::Interrupted {
                        *health = Health::Connected;
                    }
                    Ok(())
                }
                Err(failure) => {
                    // A canceled probe learned nothing about the service.
                    cancel.check()?;
                    *self.health.lock() = Health::Invalid;
                    Err(Error::Device(format!(
                        "the simulator's HID service stopped answering: {failure}"
                    )))
                }
            },
        }
    }

    /// Sends one message and waits until XPC has handed it on, so messages keep their order and
    /// a gesture's timing survives. Fails when the connection is gone, XPC does not take the
    /// message in time, or `cancel` is set: then nothing more is handed on.
    pub(crate) fn send(&self, value: &XpcValue, cancel: &Cancel) -> Result<()> {
        self.check(cancel)?;
        // The check may have re-probed for seconds: the caller can have canceled meanwhile.
        cancel.check()?;
        let message = to_xpc(value);
        let (sender, receiver) = mpsc::sync_channel(1);
        let barrier = RcBlock::new(move || {
            let _ = sender.try_send(());
        });
        // SAFETY: the connection is live; libxpc copies the block and retains the message.
        unsafe {
            xpc_connection_send_message(self.connection, message);
            xpc_release(message);
            xpc_connection_send_barrier(self.connection, RcBlock::as_ptr(&barrier).cast());
        }
        let deadline = std::time::Instant::now() + SEND_TIMEOUT;
        loop {
            match receiver.recv_timeout(REPLY_POLL) {
                Ok(()) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::Device("the HID send barrier was dropped".to_owned()));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            cancel.check()?;
            if std::time::Instant::now() >= deadline {
                return Err(Error::Device(format!(
                    "the simulator's HID service did not take an event within {} s",
                    SEND_TIMEOUT.as_secs()
                )));
            }
        }
        // An invalidation is delivered before the barrier that follows it.
        if *self.health.lock() == Health::Invalid {
            return self.check(cancel);
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the connection was created +1 by this type and is cancelled once.
        unsafe {
            xpc_connection_cancel(self.connection);
            xpc_release(self.connection);
        }
    }
}
// SPDX-SnippetEnd

impl Connection {
    /// Connects to the vendor-defined HID service (`hid::VENDOR_DEFINED_SERVICE`), which Xcode
    /// 27.1's CoreDevicePop plugin turns an iPhone Duo's hinge through.
    pub(crate) fn vendor_defined(device: &Obj, cancel: &Cancel) -> Result<Self> {
        cancel.check()?;
        Self::open_service(device, hid::VENDOR_DEFINED_SERVICE)
    }
}

/// The iPhone Duo's hinge-control dictionary, serialized as `IOCFSerialize(…, 1)` (IOKit's
/// binary CF serialization) does: bit for bit what `CoreDevicePopDeviceKitExtension` sends.
pub(crate) fn serialize_duo_hinge_payload(angle: f64) -> Result<Vec<u8>> {
    use std::sync::OnceLock;
    type IoCfSerialize = unsafe extern "C" fn(*const c_void, u32) -> *mut AnyObject;
    type CfRelease = unsafe extern "C" fn(*const c_void);
    /// `kIOCFSerializeToBinary`.
    const SERIALIZE_TO_BINARY: u32 = 1;

    static IOKIT: OnceLock<std::result::Result<(IoCfSerialize, CfRelease), String>> =
        OnceLock::new();
    let (io_cf_serialize, cf_release) = IOKIT
        .get_or_init(|| {
            // SAFETY: loads a system framework and looks up two C functions by name; their
            // signatures are IOKit's `IOCFSerialize` and CoreFoundation's `CFRelease`.
            unsafe {
                let handle = libc::dlopen(
                    c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(),
                    libc::RTLD_LAZY | libc::RTLD_LOCAL,
                );
                if handle.is_null() {
                    return Err("could not load IOKit.framework".to_owned());
                }
                let serialize = libc::dlsym(handle, c"IOCFSerialize".as_ptr());
                let release = libc::dlsym(libc::RTLD_DEFAULT, c"CFRelease".as_ptr());
                if serialize.is_null() || release.is_null() {
                    return Err("IOCFSerialize or CFRelease is missing".to_owned());
                }
                Ok((
                    std::mem::transmute::<*mut c_void, IoCfSerialize>(serialize),
                    std::mem::transmute::<*mut c_void, CfRelease>(release),
                ))
            }
        })
        .as_ref()
        .map_err(|message| Error::Framework(message.clone()))?;

    objc2::rc::autoreleasepool(|_| {
        let k_provider = objc::nsstring("provider")?;
        let v_provider = objc::nsstring("com.apple.Virtualization.VirtualMachines")?;
        let k_source = objc::nsstring("source")?;
        let v_source = objc::nsstring("hinge-slider-control")?;
        let k_type = objc::nsstring("type")?;
        let v_type = objc::nsstring("range")?;
        let k_value = objc::nsstring("value")?;
        let v_value = Obj::retain(
            send!(objc::class(c"NSNumber")?, "numberWithDouble:" => *mut AnyObject; angle => f64)?,
        )
        .ok_or_else(|| Error::Framework("NSNumber numberWithDouble: returned nil".to_owned()))?;

        let keys: [*mut AnyObject; 4] = [
            k_provider.ptr(),
            k_source.ptr(),
            k_type.ptr(),
            k_value.ptr(),
        ];
        let values: [*mut AnyObject; 4] = [
            v_provider.ptr(),
            v_source.ptr(),
            v_type.ptr(),
            v_value.ptr(),
        ];
        let dictionary = Obj::retain(send!(
            objc::class(c"NSDictionary")?,
            "dictionaryWithObjects:forKeys:count:" => *mut AnyObject;
            values.as_ptr().cast::<c_void>() => *const c_void,
            keys.as_ptr().cast::<c_void>() => *const c_void,
            4usize => usize
        )?)
        .ok_or_else(|| Error::Framework("NSDictionary returned nil".to_owned()))?;

        // SAFETY: `dictionary` is a live NSDictionary, toll-free bridged to CFDictionaryRef.
        let data = unsafe { io_cf_serialize(dictionary.ptr().cast(), SERIALIZE_TO_BINARY) };
        if data.is_null() {
            return Err(Error::Framework(
                "IOCFSerialize returned nothing for the iPhone Duo hinge".to_owned(),
            ));
        }
        let bytes = (|| -> Result<Vec<u8>> {
            let length = send!(data, "length" => usize)?;
            let pointer = send!(data, "bytes" => *const u8)?;
            if length == 0 || pointer.is_null() {
                return Ok(Vec::new());
            }
            // SAFETY: `data` holds `length` contiguous bytes until it is released below.
            Ok(unsafe { std::slice::from_raw_parts(pointer, length).to_vec() })
        })();
        // SAFETY: `IOCFSerialize` returns `data` at +1; it is released once, here.
        unsafe { cf_release(data.cast()) };
        bytes
    })
}
