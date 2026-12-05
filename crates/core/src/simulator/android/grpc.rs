//! An authenticated local gRPC client for the Android Emulator's `EmulatorController`.
//!
//! The wire types match `emulator/lib/emulator_controller.proto` from Android Emulator 36.5.10
//! (AOSP `external/qemu/android/android-grpc/services/emulator-controller/proto/emulator_controller.proto`),
//! so nothing compiles a `.proto` at build time. It takes each of the three local authentication
//! modes an emulator advertises in its `pid_<pid>.ini`: a static `grpc.token`, an ephemeral
//! ES256 JWK whose JWTs it checks (`grpc.jwks`, see [`super::jwk`]), and none, on an emulator
//! started with `-grpc <port>` alone.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use prost::Message;
use tonic::client::Grpc;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::transport::{Channel, Endpoint};
use tonic::{Request, Status, Streaming};
use tonic_prost::ProstCodec;

use super::jwk::{self, JwkAuth};
use crate::simulator::{Cancel, Error, Result};

const PATH_GET_STATUS: &str = "/android.emulation.control.EmulatorController/getStatus";
const PATH_GET_SCREENSHOT: &str = "/android.emulation.control.EmulatorController/getScreenshot";
const PATH_STREAM_SCREENSHOT: &str =
    "/android.emulation.control.EmulatorController/streamScreenshot";
const PATH_SEND_TOUCH: &str = "/android.emulation.control.EmulatorController/sendTouch";
const PATH_SEND_KEY: &str = "/android.emulation.control.EmulatorController/sendKey";
const PATH_SET_VM_STATE: &str = "/android.emulation.control.EmulatorController/setVmState";
const PATH_GET_PHYSICAL_MODEL: &str =
    "/android.emulation.control.EmulatorController/getPhysicalModel";
const PATH_SET_PHYSICAL_MODEL: &str =
    "/android.emulation.control.EmulatorController/setPhysicalModel";

/// `ImageFormat.ImgFormat` values from `emulator_controller.proto`.
pub(crate) const IMG_FORMAT_PNG: i32 = 0;
pub(crate) const IMG_FORMAT_RGBA8888: i32 = 1;
pub(crate) const IMG_FORMAT_RGB888: i32 = 2;

/// `KeyboardEvent.KeyEventType.keypress`.
pub(crate) const KEY_EVENT_KEYPRESS: i32 = 2;

/// `VmRunState.RunState.SHUTDOWN`.
pub(crate) const VM_STATE_SHUTDOWN: i32 = 5;

/// `PhysicalModelValue.PhysicalType.ROTATION`: the device's turn about x, y and z, in degrees.
pub(crate) const PHYSICAL_MODEL_ROTATION: i32 = 1;
/// `PhysicalModelValue.PhysicalType.HINGE_ANGLE0`: a foldable's first hinge, in degrees.
pub(crate) const PHYSICAL_MODEL_HINGE_ANGLE0: i32 = 10;

/// How long one unary call to the emulator may take before it fails.
/// Confirmed by the maintainer, Nov 30, 2026.
const RPC_TIMEOUT: Duration = Duration::from_secs(10);

/// How long connecting to the emulator's gRPC port may take.
/// Confirmed by the maintainer, Nov 30, 2026.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest reply or streamed frame the client decodes; a larger one fails its call.
/// Confirmed by the maintainer, Nov 30, 2026.
const MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// How often a call that waits on the emulator looks at its [`Cancel`].
/// Confirmed by the maintainer, Nov 30, 2026.
const CANCEL_POLL: Duration = Duration::from_millis(25);

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Empty {}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct VmRunState {
    #[prost(int32, tag = "1")]
    pub state: i32,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct ParameterValue {
    #[prost(float, repeated, tag = "1")]
    pub data: Vec<f32>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct PhysicalModelValue {
    #[prost(int32, tag = "1")]
    pub target: i32,
    #[prost(int32, tag = "2")]
    pub status: i32,
    #[prost(message, optional, tag = "3")]
    pub value: Option<ParameterValue>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Touch {
    #[prost(int32, tag = "1")]
    pub x: i32,
    #[prost(int32, tag = "2")]
    pub y: i32,
    #[prost(int32, tag = "3")]
    pub identifier: i32,
    #[prost(int32, tag = "4")]
    pub pressure: i32,
    #[prost(int32, tag = "5")]
    pub touch_major: i32,
    #[prost(int32, tag = "6")]
    pub touch_minor: i32,
    #[prost(int32, tag = "7")]
    pub expiration: i32,
    #[prost(int32, tag = "8")]
    pub orientation: i32,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct TouchEvent {
    #[prost(message, repeated, tag = "1")]
    pub touches: Vec<Touch>,
    #[prost(int32, tag = "2")]
    pub display: i32,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KeyboardEvent {
    #[prost(int32, tag = "1")]
    pub code_type: i32,
    #[prost(int32, tag = "2")]
    pub event_type: i32,
    #[prost(int32, tag = "3")]
    pub key_code: i32,
    #[prost(string, tag = "4")]
    pub key: String,
    #[prost(string, tag = "5")]
    pub text: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Rotation {
    #[prost(int32, tag = "1")]
    pub rotation: i32,
    #[prost(double, tag = "2")]
    pub x_axis: f64,
    #[prost(double, tag = "3")]
    pub y_axis: f64,
    #[prost(double, tag = "4")]
    pub z_axis: f64,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct ImageFormat {
    #[prost(int32, tag = "1")]
    pub format: i32,
    #[prost(message, optional, tag = "2")]
    pub rotation: Option<Rotation>,
    #[prost(uint32, tag = "3")]
    pub width: u32,
    #[prost(uint32, tag = "4")]
    pub height: u32,
    #[prost(uint32, tag = "5")]
    pub display: u32,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Image {
    #[prost(message, optional, tag = "1")]
    pub format: Option<ImageFormat>,
    #[prost(uint32, tag = "2")]
    pub width: u32,
    #[prost(uint32, tag = "3")]
    pub height: u32,
    #[prost(bytes = "vec", tag = "4")]
    pub image: Vec<u8>,
    #[prost(uint32, tag = "5")]
    pub seq: u32,
    #[prost(uint64, tag = "6")]
    pub timestamp_us: u64,
}

impl Image {
    pub(crate) fn dimensions(&self) -> (u32, u32) {
        if let Some(format) = &self.format
            && format.width > 0
            && format.height > 0
        {
            return (format.width, format.height);
        }
        (self.width, self.height)
    }

    pub(crate) fn pixel_format(&self) -> i32 {
        self.format
            .as_ref()
            .map_or(IMG_FORMAT_RGB888, |format| format.format)
    }
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct Entry {
    #[prost(string, tag = "1")]
    pub key: String,
    #[prost(string, tag = "2")]
    pub value: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct EntryList {
    #[prost(message, repeated, tag = "1")]
    pub entry: Vec<Entry>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct EmulatorStatus {
    #[prost(string, tag = "1")]
    pub version: String,
    #[prost(uint64, tag = "2")]
    pub uptime: u64,
    #[prost(bool, tag = "3")]
    pub booted: bool,
    #[prost(message, optional, tag = "5")]
    pub hardware_config: Option<EntryList>,
    #[prost(uint64, tag = "6")]
    pub heartbeat: u64,
    #[prost(map = "string, string", tag = "7")]
    pub guest_config: HashMap<String, String>,
}

/// What it takes to reach an emulator's local gRPC endpoint, from its discovery file.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct EndpointInfo {
    pub port: u16,
    /// The emulator's static `grpc.token`: a secret, never logged or written anywhere, so
    /// `Debug` leaves it out.
    pub token: Option<String>,
    pub jwks_dir: Option<PathBuf>,
    pub jwk_active: Option<PathBuf>,
}

impl fmt::Debug for EndpointInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EndpointInfo")
            .field("port", &self.port)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("jwks_dir", &self.jwks_dir)
            .field("jwk_active", &self.jwk_active)
            .finish()
    }
}

/// How each call proves itself to the emulator. Holds a secret, so it has no `Debug`.
#[derive(Clone)]
pub(crate) enum Auth {
    None,
    Token(String),
    Jwt(Arc<JwkAuth>),
}

impl Auth {
    pub(crate) fn from_endpoint(info: &EndpointInfo, cancel: &Cancel) -> Result<Self> {
        if let Some(token) = info.token.as_deref().filter(|token| !token.is_empty()) {
            return Ok(Self::Token(token.to_owned()));
        }
        if let Some(jwks_dir) = &info.jwks_dir {
            return Ok(Self::Jwt(Arc::new(jwk::register(
                jwks_dir,
                info.jwk_active.as_deref(),
                cancel,
            )?)));
        }
        Ok(Self::None)
    }

    /// The `authorization` header for a call to `method_path`, marked sensitive so the HTTP/2
    /// stack never indexes or prints it.
    pub(crate) fn header_value(&self, method_path: &str) -> Result<Option<MetadataValue<Ascii>>> {
        let token = match self {
            Self::None => return Ok(None),
            Self::Token(token) => token.clone(),
            Self::Jwt(auth) => auth.sign(method_path)?,
        };
        // The error names no part of the value.
        let mut value = MetadataValue::try_from(format!("Bearer {token}")).map_err(|error| {
            Error::Framework(format!("invalid emulator gRPC auth header: {error}"))
        })?;
        value.set_sensitive(true);
        Ok(Some(value))
    }
}

async fn wait_canceled(cancel: &Cancel) {
    loop {
        if cancel.check().is_err() {
            return;
        }
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

async fn race_cancel<T>(
    cancel: &Cancel,
    fut: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    cancel.check()?;
    tokio::select! {
        biased;
        () = wait_canceled(cancel) => Err(Error::Canceled),
        result = fut => result,
    }
}

#[derive(Clone)]
pub(crate) struct Client {
    channel: Channel,
    auth: Auth,
}

impl Client {
    pub(crate) async fn connect(info: &EndpointInfo, cancel: &Cancel) -> Result<Self> {
        let auth = Auth::from_endpoint(info, cancel)?;
        let uri = format!("http://127.0.0.1:{}", info.port);
        let endpoint = Endpoint::from_shared(uri)
            .map_err(|error| Error::Device(format!("invalid emulator gRPC address: {error}")))?
            .connect_timeout(CONNECT_TIMEOUT);
        let channel = race_cancel(cancel, async {
            endpoint.connect().await.map_err(|error| {
                Error::Device(format!("connecting to Android emulator gRPC: {error}"))
            })
        })
        .await?;
        Ok(Self { channel, auth })
    }

    fn request<T>(
        &self,
        method_path: &str,
        message: T,
        timeout: Option<Duration>,
    ) -> Result<Request<T>> {
        let mut request = Request::new(message);
        if let Some(value) = self.auth.header_value(method_path)? {
            request.metadata_mut().insert("authorization", value);
        }
        if let Some(timeout) = timeout {
            request.set_timeout(timeout);
        }
        Ok(request)
    }

    async fn unary<Req, Resp>(
        &self,
        method_path: &'static str,
        message: Req,
        cancel: &Cancel,
    ) -> Result<Resp>
    where
        Req: Message + 'static,
        Resp: Message + Default + 'static,
    {
        self.unary_status(method_path, message, cancel)
            .await?
            .map_err(|status| map_status(method_path, &status))
    }

    /// [`Client::unary`], handing back the call's own status when the emulator answers with
    /// one, for a caller that tells one failure from another.
    async fn unary_status<Req, Resp>(
        &self,
        method_path: &'static str,
        message: Req,
        cancel: &Cancel,
    ) -> Result<std::result::Result<Resp, Status>>
    where
        Req: Message + 'static,
        Resp: Message + Default + 'static,
    {
        race_cancel(cancel, async {
            let mut grpc = Grpc::new(self.channel.clone()).max_decoding_message_size(MAX_MESSAGE);
            grpc.ready().await.map_err(|error| {
                Error::Device(format!("Android emulator gRPC not ready: {error}"))
            })?;
            let codec = ProstCodec::<Req, Resp>::default();
            let path = tonic::codegen::http::uri::PathAndQuery::from_static(method_path);
            let request = self.request(method_path, message, Some(RPC_TIMEOUT))?;
            Ok(grpc
                .unary(request, path, codec)
                .await
                .map(tonic::Response::into_inner))
        })
        .await
    }

    pub(crate) async fn get_status(&self, cancel: &Cancel) -> Result<EmulatorStatus> {
        self.unary(PATH_GET_STATUS, Empty {}, cancel).await
    }

    pub(crate) async fn get_screenshot(
        &self,
        format: ImageFormat,
        cancel: &Cancel,
    ) -> Result<Image> {
        self.unary(PATH_GET_SCREENSHOT, format, cancel).await
    }

    pub(crate) async fn stream_screenshot(&self, format: ImageFormat) -> Result<Streaming<Image>> {
        let mut grpc = Grpc::new(self.channel.clone()).max_decoding_message_size(MAX_MESSAGE);
        grpc.ready()
            .await
            .map_err(|error| Error::Device(format!("Android emulator gRPC not ready: {error}")))?;
        let codec = ProstCodec::<ImageFormat, Image>::default();
        let path = tonic::codegen::http::uri::PathAndQuery::from_static(PATH_STREAM_SCREENSHOT);
        let request = self.request(PATH_STREAM_SCREENSHOT, format, None)?;
        grpc.server_streaming(request, path, codec)
            .await
            .map(tonic::Response::into_inner)
            .map_err(|status| map_status(PATH_STREAM_SCREENSHOT, &status))
    }

    pub(crate) async fn send_touch(&self, event: TouchEvent, cancel: &Cancel) -> Result<()> {
        let _: Empty = self.unary(PATH_SEND_TOUCH, event, cancel).await?;
        Ok(())
    }

    pub(crate) async fn send_key(&self, event: KeyboardEvent, cancel: &Cancel) -> Result<()> {
        let _: Empty = self.unary(PATH_SEND_KEY, event, cancel).await?;
        Ok(())
    }

    pub(crate) async fn set_vm_state(&self, state: i32, cancel: &Cancel) -> Result<()> {
        let _: Empty = self
            .unary(PATH_SET_VM_STATE, VmRunState { state }, cancel)
            .await?;
        Ok(())
    }

    /// The physical model `target`'s value; `None` from an emulator that does not implement
    /// reading it.
    pub(crate) async fn get_physical_model(
        &self,
        target: i32,
        cancel: &Cancel,
    ) -> Result<Option<PhysicalModelValue>> {
        let asked = PhysicalModelValue {
            target,
            status: 0,
            value: None,
        };
        match self
            .unary_status(PATH_GET_PHYSICAL_MODEL, asked, cancel)
            .await?
        {
            Ok(value) => Ok(Some(value)),
            Err(status) if status.code() == tonic::Code::Unimplemented => Ok(None),
            Err(status) => Err(map_status(PATH_GET_PHYSICAL_MODEL, &status)),
        }
    }

    pub(crate) async fn set_physical_model(
        &self,
        target: i32,
        data: Vec<f32>,
        cancel: &Cancel,
    ) -> Result<()> {
        let _: Empty = self
            .unary(
                PATH_SET_PHYSICAL_MODEL,
                PhysicalModelValue {
                    target,
                    status: 0,
                    value: Some(ParameterValue { data }),
                },
                cancel,
            )
            .await?;
        Ok(())
    }
}

fn map_status(method_path: &str, status: &Status) -> Error {
    let method = method_path.rsplit('/').next().unwrap_or(method_path);
    match status.code() {
        tonic::Code::Cancelled => Error::Canceled,
        tonic::Code::Unavailable | tonic::Code::DeadlineExceeded => Error::Device(format!(
            "Android emulator {method} failed ({}): {}",
            status.code(),
            status.message()
        )),
        _ => Error::Framework(format!(
            "Android emulator {method} failed ({}): {}",
            status.code(),
            status.message()
        )),
    }
}
