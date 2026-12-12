use std::collections::{HashMap, VecDeque};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use parking_lot::Mutex;
use prost::Message as _;
use river_pilot_harness::environment::{Grouped, Leftovers};
use tokio::net::TcpListener;
use tonic::codegen::http;
use tonic::server::NamedService;
use tonic::transport::server::TcpIncoming;
use tonic::{Request, Response, Status};
use tonic_prost::ProstCodec;

use super::grpc::{
    Auth, Empty, EmulatorStatus, EndpointInfo, Entry, EntryList, IMG_FORMAT_PNG, IMG_FORMAT_RGB888,
    IMG_FORMAT_RGBA8888, Image, ImageFormat, KEY_EVENT_KEYPRESS, KeyboardEvent,
    PHYSICAL_MODEL_HINGE_ANGLE0, PHYSICAL_MODEL_ROTATION, ParameterValue, PhysicalModelValue,
    Rotation, Touch, TouchEvent, VM_STATE_SHUTDOWN, VmRunState,
};
use super::jwk::{self, holds_public_jwk, leftover_name, sweep_leftovers};
use super::session::{
    KeyTarget, Session, SessionIdentity, TextChunk, android_keycode, apply_frame_orientation,
    encode_image, frame_interval, jpeg_quality, next_android_rotation_z, points_to_pixels,
    stream_target_size, text_chunks, w3c_button, w3c_key,
};
use super::{
    Host, OutputTail, Sdk, avd_name, boot_on, command_unknown, devices_on, drain,
    emulator_boot_args, foldable_from_config, format_runtime, is_android, is_local_emulator_serial,
    keyboard_from_config, metadata_from_maps, parse_avd_list, parse_discovery_ini,
    parse_discovery_pid, parse_ini, parse_resolved_component, pid_gone, run_command,
    scan_discovery_dir, screen_from_config, sdk_at, shell_quote, shutdown_on,
};
use crate::simulator::{
    Button, Cancel, Error, FoldableInfo, Key, Phase, RotationDirection, Screen, StreamOptions, hid,
};

#[test]
fn android_id_and_serial_guards() {
    assert!(is_android("android:Pixel_10"));
    assert!(!is_android("2B5E42E4-0000-0000-0000-000000000000"));
    assert_eq!(avd_name("android:Pixel_10").unwrap(), "Pixel_10");
    assert!(avd_name("android:").is_err());
    assert!(avd_name("Pixel_10").is_err());

    assert!(is_local_emulator_serial("emulator-5554"));
    assert!(!is_local_emulator_serial("emulator-"));
    assert!(!is_local_emulator_serial("192.168.1.10:5555"));
    assert!(!is_local_emulator_serial("R58M12345AB"));
}

#[test]
fn emulator_boot_args_enable_host_gpu_on_macos() {
    let args = emulator_boot_args("Pixel_10");
    assert_eq!(
        &args[..5],
        &[
            "-avd",
            "Pixel_10",
            "-no-window",
            "-no-boot-anim",
            "-grpc-use-token"
        ]
    );
    if cfg!(target_os = "macos") {
        assert_eq!(&args[5..], &["-gpu", "host"]);
    } else {
        assert_eq!(args.len(), 5);
    }
}

#[test]
fn parses_avd_list_and_config_metadata() {
    let avds = parse_avd_list("INFO    | Storing crashdata\nPixel_10\n\nWork_Android_16\n");
    assert_eq!(avds, vec!["Pixel_10", "Work_Android_16"]);

    let ini = parse_ini("path=/tmp/Pixel_10.avd\ntarget=android-37.0\n");
    let config = parse_ini(
        "AvdId=Pixel_10\navd.ini.displayname=Pixel 10\nhw.lcd.width=1080\nhw.lcd.height=2424\nhw.lcd.density=420\n",
    );
    let meta = metadata_from_maps(&ini, &config);
    assert_eq!(meta.display_name.as_deref(), Some("Pixel 10"));
    assert_eq!(meta.runtime.as_deref(), Some("Android API 37"));
    let screen = meta.screen.expect("parsed screen");
    assert_eq!(screen.width_px, 1080);
    assert_eq!(screen.height_px, 2424);
    assert!((screen.scale - 2.625).abs() < 1e-6);

    assert_eq!(
        format_runtime("system-images/android-36/google_apis/arm64-v8a/").as_deref(),
        Some("Android API 36")
    );
    let mut partial = HashMap::new();
    partial.insert("hw.lcd.width", "0");
    partial.insert("hw.lcd.height", "2400");
    assert_eq!(screen_from_config(&partial), None);
    // No density: Android's baseline, one pixel a point.
    let mut baseline = HashMap::new();
    baseline.insert("hw.lcd.width", "320");
    baseline.insert("hw.lcd.height", "480");
    assert_eq!(
        screen_from_config(&baseline),
        Some(Screen::from_pixels(320, 480, 1.0))
    );
}

#[test]
fn shell_quote_protects_urls_and_rejects_nul() {
    assert_eq!(
        shell_quote("https://example.com/a?x=1&y=2").unwrap(),
        "'https://example.com/a?x=1&y=2'"
    );
    assert_eq!(
        shell_quote("a'b;rm -rf /$HOME").unwrap(),
        "'a'\\''b;rm -rf /$HOME'"
    );
    assert!(shell_quote("bad\0arg").is_err());
}

#[test]
fn orientation_uses_frame_aspect_not_rotation_enum() {
    let mut tablet = Screen::from_pixels(2560, 1600, 2.0);
    let frame = |rotation, width, height| Image {
        format: Some(ImageFormat {
            format: IMG_FORMAT_RGB888,
            rotation: Some(Rotation {
                rotation,
                x_axis: 0.0,
                y_axis: 0.0,
                z_axis: 0.0,
            }),
            width,
            height,
            display: 0,
        }),
        width,
        height,
        image: Vec::new(),
        seq: 1,
        timestamp_us: 0,
    };
    apply_frame_orientation(&mut tablet, &frame(0, 640, 400));
    assert_eq!((tablet.width_px, tablet.height_px), (2560, 1600));
    apply_frame_orientation(&mut tablet, &frame(1, 400, 640));
    assert_eq!((tablet.width_px, tablet.height_px), (1600, 2560));
}

#[test]
fn parses_resolved_launcher_component() {
    let out = "priority=0 preferredOrder=0 match=0x108000\ncom.example.app/.MainActivity\n";
    assert_eq!(
        parse_resolved_component(out).as_deref(),
        Some("com.example.app/.MainActivity")
    );
    assert_eq!(parse_resolved_component("No activity found\n"), None);
}

#[test]
fn discovery_dir_filters_dead_pids_and_parses_both_auth_modes() {
    assert_eq!(parse_discovery_pid("pid_12345.ini"), Some(12345));
    assert_eq!(parse_discovery_pid("pid_12345_info.ini"), Some(12345));
    assert_eq!(parse_discovery_pid("other.ini"), None);

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("pid_100.ini"),
        "port.serial=5554\ngrpc.port=8554\ngrpc.token=secret-tok\navd.id=Pixel_10\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("pid_200.ini"),
        "port.serial=5556\ngrpc.port=8556\ngrpc.jwks=/tmp/jwks\ngrpc.jwk_active=/tmp/active.jwk\navd.id=Dead_AVD\n",
    )
    .unwrap();
    let live = scan_discovery_dir(dir.path(), |pid| pid == 100);
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].avd_name, "Pixel_10");
    assert_eq!(live[0].serial, "emulator-5554");
    assert_eq!(live[0].endpoint.port, 8554);
    assert_eq!(live[0].endpoint.token.as_deref(), Some("secret-tok"));
    // Its age is its discovery file's.
    assert!(live[0].started.is_some());

    let jwt_entry = parse_discovery_ini(
        200,
        "port.serial=5556\ngrpc.port=8556\ngrpc.jwks=/tmp/jwks\ngrpc.jwk_active=/tmp/active.jwk\navd.name=Studio_AVD\n",
    )
    .unwrap();
    assert_eq!(jwt_entry.avd_name, "Studio_AVD");
    assert!(jwt_entry.endpoint.token.is_none());
    assert_eq!(
        jwt_entry.endpoint.jwks_dir.as_deref(),
        Some(Path::new("/tmp/jwks"))
    );
}

/// An AVD's keyboard setting is read from its config, as the emulator reads it; a config that
/// names none says nothing.
#[test]
fn keyboard_setting_is_read_from_the_avd_config() {
    let setting = |value: &str| keyboard_from_config(&HashMap::from([("hw.keyboard", value)]));
    for off in ["no", "NO", " no ", "false", "0"] {
        assert_eq!(setting(off), Some(false), "{off:?}");
    }
    for on in ["yes", "Yes", "true", "1"] {
        assert_eq!(setting(on), Some(true), "{on:?}");
    }
    assert_eq!(setting("maybe"), None);
    assert_eq!(keyboard_from_config(&HashMap::new()), None);

    // From the config beside a discovery file's `avd.dir`, as avdmanager writes it.
    let avd = tempfile::tempdir().unwrap();
    std::fs::write(
        avd.path().join("config.ini"),
        "hw.keyboard = no\nhw.lcd.width=1080\nhw.lcd.height=2400\nhw.lcd.density=420\n",
    )
    .unwrap();
    let entry = parse_discovery_ini(
        300,
        &format!(
            "port.serial=5554\ngrpc.port=8554\navd.id=Quiet\navd.dir={}\n",
            avd.path().display()
        ),
    )
    .unwrap();
    assert_eq!(entry.keyboard, Some(false));
    assert_eq!(
        entry.screen,
        Some(Screen::from_pixels(1080, 2400, 420.0 / 160.0))
    );
    let unnamed = parse_discovery_ini(301, "port.serial=5554\ngrpc.port=8554\navd.id=Plain\n");
    assert_eq!(unnamed.unwrap().keyboard, None);
}

#[test]
fn coordinate_scaling_and_key_mapping() {
    let pixel = Screen::from_pixels(1080, 2400, 3.0);
    assert_eq!(points_to_pixels(&pixel, 180.0, 400.0), (540, 1200));
    assert_eq!(points_to_pixels(&pixel, -50.0, 9999.0), (0, 2399));
    assert_eq!(stream_target_size(&pixel, Some(540)), (540, 1200));
    assert_eq!(stream_target_size(&pixel, Some(2000)), (1080, 2400));
    assert_eq!(stream_target_size(&pixel, None), (0, 0));

    assert_eq!(w3c_key(Key::Return), "Enter");
    assert_eq!(w3c_key(Key::Delete), "Backspace");
    assert_eq!(w3c_key(Key::Left), "ArrowLeft");
    assert_eq!(w3c_button(Button::Home), "GoHome");
    assert_eq!(w3c_button(Button::Back), "GoBack");
    assert_eq!(w3c_button(Button::Lock), "Power");
    assert_eq!(android_keycode(Button::Home), "KEYCODE_HOME");
    assert_eq!(android_keycode(Button::Back), "KEYCODE_BACK");
    assert_eq!(android_keycode(Button::Lock), "KEYCODE_POWER");
    assert_eq!(w3c_button(Button::VolumeUp), "AudioVolumeUp");
    assert_eq!(w3c_button(Button::VolumeDown), "AudioVolumeDown");
    assert_eq!(android_keycode(Button::VolumeUp), "KEYCODE_VOLUME_UP");
    assert_eq!(android_keycode(Button::VolumeDown), "KEYCODE_VOLUME_DOWN");

    assert_eq!(
        text_chunks("hi\nthere\t!"),
        vec![
            TextChunk::Text("hi"),
            TextChunk::Key("Enter"),
            TextChunk::Text("there"),
            TextChunk::Key("Tab"),
            TextChunk::Text("!"),
        ]
    );
}

/// Text longer than one chunk is split into chunks of at most 128 characters, and nothing of it
/// is dropped.
#[test]
fn long_text_is_split_into_chunks_never_cut() {
    let text: String = (0..300)
        .map(|index| char::from(b'a' + (index % 26) as u8))
        .collect();
    let chunks = text_chunks(&text);
    let lengths: Vec<usize> = chunks
        .iter()
        .map(|chunk| match chunk {
            TextChunk::Text(text) => text.chars().count(),
            TextChunk::Key(_) => 0,
        })
        .collect();
    assert_eq!(lengths, vec![128, 128, 44]);
    let joined: String = chunks
        .iter()
        .map(|chunk| match chunk {
            TextChunk::Text(text) => *text,
            TextChunk::Key(_) => "",
        })
        .collect();
    assert_eq!(joined, text);
    // A run exactly one chunk long stays one.
    assert_eq!(text_chunks(&text[..128]).len(), 1);
}

/// The stream's frame rate is clamped to 1 to 60 a second, and its JPEG quality to 1 to 100.
#[test]
fn stream_rate_and_quality_are_clamped() {
    assert_eq!(frame_interval(0), Duration::from_secs(1));
    assert_eq!(frame_interval(1), Duration::from_secs(1));
    assert_eq!(frame_interval(30), Duration::from_secs_f64(1.0 / 30.0));
    assert_eq!(frame_interval(60), Duration::from_secs_f64(1.0 / 60.0));
    assert_eq!(frame_interval(240), Duration::from_secs_f64(1.0 / 60.0));
    assert_eq!(StreamOptions::default().fps, 30);

    assert_eq!(jpeg_quality(-1.0), 1);
    assert_eq!(jpeg_quality(0.0), 1);
    assert_eq!(jpeg_quality(0.7), 70);
    assert_eq!(jpeg_quality(1.0), 100);
    assert_eq!(jpeg_quality(3.0), 100);
}

#[test]
fn encodes_rgb_rgba_and_png_frames_to_jpeg() {
    let image = |format, width, height, image| Image {
        format: Some(ImageFormat {
            format,
            rotation: None,
            width,
            height,
            display: 0,
        }),
        width,
        height,
        image,
        seq: 1,
        timestamp_us: 0,
    };
    let frame = encode_image(&image(IMG_FORMAT_RGB888, 4, 2, vec![120; 4 * 2 * 3]), 80).unwrap();
    assert_eq!(hid::jpeg_size(&frame.jpeg), Some((4, 2)));

    let frame = encode_image(&image(IMG_FORMAT_RGBA8888, 4, 2, vec![200; 4 * 2 * 4]), 80).unwrap();
    assert_eq!(hid::jpeg_size(&frame.jpeg), Some((4, 2)));

    let mut png_bytes = Vec::new();
    image::RgbImage::from_pixel(6, 4, image::Rgb([10, 120, 200]))
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let frame = encode_image(&image(IMG_FORMAT_PNG, 6, 4, png_bytes), 80).unwrap();
    assert_eq!(hid::jpeg_size(&frame.jpeg), Some((6, 4)));

    // A frame whose bytes do not fill its size is refused, not encoded short.
    assert!(encode_image(&image(IMG_FORMAT_RGB888, 4, 2, vec![0; 5]), 80).is_err());
}

// --- A loopback EmulatorController ---

#[derive(Default)]
pub(super) struct MockState {
    pub(super) expected_auth: Option<String>,
    pub(super) seen_auth: Vec<String>,
    pub(super) touches: Vec<TouchEvent>,
    pub(super) keys: Vec<KeyboardEvent>,
    pub(super) vm_states: Vec<i32>,
    pub(super) avd_id: Option<String>,
    pub(super) stream_calls: usize,
    pub(super) stream_landscape: bool,
    pub(super) stream_end_immediately: bool,
    pub(super) landscape_snapshot: bool,
    pub(super) rotates_landscape: bool,
    pub(super) booted: bool,
    /// A file a shutdown (`setVmState`) creates, which a fake emulator exits on.
    on_shutdown: Option<PathBuf>,
    /// Told each touch's pressure as it arrives.
    touch_sent: Option<std::sync::mpsc::Sender<i32>>,
    /// The `hw.keyboard` its status lists, if any.
    keyboard: Option<&'static str>,
    /// What `getPhysicalModel` says of the rotation; none answers it as unimplemented.
    pub(super) rotation: Option<Vec<f32>>,
    /// Holds the next `getPhysicalModel` once it says so on the first channel, until the second
    /// says go or is dropped, for at most `EVENT_WAIT`.
    physical_model_gate: Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    /// Each `setPhysicalModel`: its target and values.
    physical_models: Vec<(i32, Vec<f32>)>,
    /// The size a full-resolution `getScreenshot` has, when not the default's.
    snapshot_size: Option<(u32, u32)>,
    /// What a hinge opened past 15° switches to, as a foldable's inner display: the full
    /// resolution, and the size of the frame then streamed.
    unfolds_to: Option<((u32, u32), (u32, u32))>,
    /// Frames the next `streamScreenshot` sends after its first; the sender stays here.
    more_frames: Option<tokio::sync::mpsc::UnboundedReceiver<Image>>,
    send_frames: Option<tokio::sync::mpsc::UnboundedSender<Image>>,
}

/// An RGB frame of `width` by `height`.
fn rgb_frame(width: u32, height: u32) -> Image {
    Image {
        format: Some(ImageFormat {
            format: IMG_FORMAT_RGB888,
            rotation: None,
            width,
            height,
            display: 0,
        }),
        width,
        height,
        image: vec![48; (width * height * 3) as usize],
        seq: 2,
        timestamp_us: 2,
    }
}

#[derive(Clone)]
struct MockController {
    state: Arc<Mutex<MockState>>,
}

impl NamedService for MockController {
    const NAME: &'static str = "android.emulation.control.EmulatorController";
}

impl MockController {
    fn check_auth<T>(&self, req: &Request<T>) -> Result<(), Status> {
        let header = req
            .metadata()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);
        let mut state = self.state.lock();
        if let Some(ref value) = header {
            state.seen_auth.push(value.clone());
        }
        if let Some(expected) = &state.expected_auth
            && header.as_deref() != Some(expected.as_str())
        {
            return Err(Status::unauthenticated("missing or invalid bearer token"));
        }
        Ok(())
    }

    fn get_status(&self, request: &Request<Empty>) -> Result<EmulatorStatus, Status> {
        self.check_auth(request)?;
        let (booted, avd_id, keyboard) = {
            let guard = self.state.lock();
            (guard.booted, guard.avd_id.clone(), guard.keyboard)
        };
        let mut entries = vec![
            Entry {
                key: "hw.lcd.width".into(),
                value: "1080".into(),
            },
            Entry {
                key: "hw.lcd.height".into(),
                value: "2400".into(),
            },
            Entry {
                key: "hw.lcd.density".into(),
                value: "480".into(),
            },
        ];
        if let Some(avd) = avd_id {
            entries.push(Entry {
                key: "AvdId".into(),
                value: avd,
            });
        }
        if let Some(keyboard) = keyboard {
            entries.push(Entry {
                key: "hw.keyboard".into(),
                value: keyboard.into(),
            });
        }
        Ok(EmulatorStatus {
            version: "36.5.10".into(),
            uptime: 42_000,
            booted,
            hardware_config: Some(EntryList { entry: entries }),
            heartbeat: 5,
            guest_config: HashMap::new(),
        })
    }

    fn get_screenshot(&self, request: &Request<ImageFormat>) -> Result<Image, Status> {
        self.check_auth(request)?;
        let (landscape, size) = {
            let state = self.state.lock();
            (state.landscape_snapshot, state.snapshot_size)
        };
        let (w, h, rot) = match size {
            Some((w, h)) => (w, h, 0),
            None if landscape => (16, 8, 1),
            None => (8, 16, 0),
        };
        Ok(Image {
            format: Some(ImageFormat {
                format: IMG_FORMAT_RGB888,
                rotation: Some(Rotation {
                    rotation: rot,
                    x_axis: 0.0,
                    y_axis: 0.0,
                    z_axis: 0.0,
                }),
                width: w,
                height: h,
                display: 0,
            }),
            width: w,
            height: h,
            image: vec![64; (w * h * 3) as usize],
            seq: 0,
            timestamp_us: 1,
        })
    }

    fn send_touch(&self, request: Request<TouchEvent>) -> Result<Empty, Status> {
        self.check_auth(&request)?;
        let event = request.into_inner();
        let mut state = self.state.lock();
        if let Some(sent) = &state.touch_sent {
            for touch in &event.touches {
                let _ = sent.send(touch.pressure);
            }
        }
        state.touches.push(event);
        Ok(Empty {})
    }

    fn send_key(&self, request: Request<KeyboardEvent>) -> Result<Empty, Status> {
        self.check_auth(&request)?;
        self.state.lock().keys.push(request.into_inner());
        Ok(Empty {})
    }

    fn get_physical_model(
        &self,
        request: Request<PhysicalModelValue>,
    ) -> Result<PhysicalModelValue, Status> {
        self.check_auth(&request)?;
        let target = request.into_inner().target;
        let gate = self.state.lock().physical_model_gate.take();
        if let Some((asked, go)) = gate {
            let _ = asked.send(());
            let _ = go.recv_timeout(EVENT_WAIT);
        }
        match self.state.lock().rotation.clone() {
            Some(data) if target == PHYSICAL_MODEL_ROTATION => Ok(PhysicalModelValue {
                target,
                status: 0,
                value: Some(ParameterValue { data }),
            }),
            _ => Err(Status::unimplemented("getPhysicalModel")),
        }
    }

    fn set_physical_model(&self, request: Request<PhysicalModelValue>) -> Result<Empty, Status> {
        self.check_auth(&request)?;
        let model = request.into_inner();
        let data = model.value.map(|value| value.data).unwrap_or_default();
        let mut state = self.state.lock();
        if state.rotates_landscape && model.target == PHYSICAL_MODEL_ROTATION {
            state.landscape_snapshot = data.get(2).is_some_and(|z| z.abs() % 180.0 > 45.0);
        }
        if model.target == PHYSICAL_MODEL_HINGE_ANGLE0
            && data.first().is_some_and(|angle| *angle > 15.0)
            && let Some((full, streamed)) = state.unfolds_to
        {
            state.snapshot_size = Some(full);
            if let Some(frames) = &state.send_frames {
                let _ = frames.send(rgb_frame(streamed.0, streamed.1));
            }
        }
        state.physical_models.push((model.target, data));
        Ok(Empty {})
    }

    fn set_vm_state(&self, request: Request<VmRunState>) -> Result<Empty, Status> {
        self.check_auth(&request)?;
        let mut state = self.state.lock();
        state.vm_states.push(request.into_inner().state);
        if let Some(stop) = &state.on_shutdown {
            std::fs::write(stop, b"").map_err(|error| Status::internal(error.to_string()))?;
        }
        Ok(Empty {})
    }
}

/// One unary method of the mock, answered by `F`.
struct Unary<Resp, F>(F, PhantomData<fn() -> Resp>);

impl<Req, Resp, F> tonic::server::UnaryService<Req> for Unary<Resp, F>
where
    F: FnMut(Request<Req>) -> Result<Resp, Status>,
{
    type Response = Resp;
    type Future = std::future::Ready<Result<Response<Resp>, Status>>;

    fn call(&mut self, request: Request<Req>) -> Self::Future {
        std::future::ready((self.0)(request).map(Response::new))
    }
}

fn unary<Req, Resp>(
    answer: impl FnMut(Request<Req>) -> Result<Resp, Status>,
) -> Unary<Resp, impl FnMut(Request<Req>) -> Result<Resp, Status>> {
    Unary(answer, PhantomData)
}

/// `streamScreenshot`: one frame, then nothing more, or the end of the stream.
struct StreamScreenshot(MockController);

impl tonic::server::ServerStreamingService<ImageFormat> for StreamScreenshot {
    type Response = Image;
    type ResponseStream = Pin<Box<dyn futures_util::Stream<Item = Result<Image, Status>> + Send>>;
    type Future = std::future::Ready<Result<Response<Self::ResponseStream>, Status>>;

    fn call(&mut self, request: Request<ImageFormat>) -> Self::Future {
        std::future::ready(self.0.check_auth(&request).map(|()| {
            let (landscape, end_immediately, more) = {
                let mut guard = self.0.state.lock();
                guard.stream_calls += 1;
                (
                    guard.stream_landscape,
                    guard.stream_end_immediately,
                    guard.more_frames.take(),
                )
            };
            let (w, h) = if landscape { (16, 8) } else { (8, 16) };
            let frame = Image {
                format: Some(ImageFormat {
                    format: IMG_FORMAT_RGB888,
                    rotation: None,
                    width: w,
                    height: h,
                    display: 0,
                }),
                width: w,
                height: h,
                image: vec![32; (w * h * 3) as usize],
                seq: 1,
                timestamp_us: 1,
            };
            let first = futures_util::stream::once(async move { Ok(frame) });
            let stream: Self::ResponseStream = if end_immediately {
                Box::pin(first)
            } else if let Some(more) = more {
                let more = futures_util::stream::unfold(more, |mut more| async move {
                    let frame = more.recv().await?;
                    Some((Ok(frame), more))
                });
                Box::pin(first.chain(more))
            } else {
                Box::pin(first.chain(futures_util::stream::pending()))
            };
            Response::new(stream)
        }))
    }
}

impl tonic::codegen::Service<http::Request<tonic::body::Body>> for MockController {
    type Response = http::Response<tonic::body::Body>;
    type Error = std::convert::Infallible;
    type Future =
        Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(
        &mut self,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<tonic::body::Body>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let path = req.uri().path().to_owned();
            let method = path.rsplit('/').next().unwrap_or_default().to_owned();
            Ok(match method.as_str() {
                "getStatus" => {
                    let mut grpc =
                        tonic::server::Grpc::new(ProstCodec::<EmulatorStatus, Empty>::default());
                    grpc.unary(unary(move |request| this.get_status(&request)), req)
                        .await
                }
                "getScreenshot" => {
                    let mut grpc =
                        tonic::server::Grpc::new(ProstCodec::<Image, ImageFormat>::default());
                    grpc.unary(unary(move |request| this.get_screenshot(&request)), req)
                        .await
                }
                "streamScreenshot" => {
                    let mut grpc =
                        tonic::server::Grpc::new(ProstCodec::<Image, ImageFormat>::default());
                    grpc.server_streaming(StreamScreenshot(this), req).await
                }
                "sendTouch" => {
                    let mut grpc =
                        tonic::server::Grpc::new(ProstCodec::<Empty, TouchEvent>::default());
                    grpc.unary(unary(move |request| this.send_touch(request)), req)
                        .await
                }
                "sendKey" => {
                    let mut grpc =
                        tonic::server::Grpc::new(ProstCodec::<Empty, KeyboardEvent>::default());
                    grpc.unary(unary(move |request| this.send_key(request)), req)
                        .await
                }
                "getPhysicalModel" => {
                    let mut grpc = tonic::server::Grpc::new(ProstCodec::<
                        PhysicalModelValue,
                        PhysicalModelValue,
                    >::default());
                    grpc.unary(unary(move |request| this.get_physical_model(request)), req)
                        .await
                }
                "setPhysicalModel" => {
                    let mut grpc = tonic::server::Grpc::new(
                        ProstCodec::<Empty, PhysicalModelValue>::default(),
                    );
                    grpc.unary(unary(move |request| this.set_physical_model(request)), req)
                        .await
                }
                "setVmState" => {
                    let mut grpc =
                        tonic::server::Grpc::new(ProstCodec::<Empty, VmRunState>::default());
                    grpc.unary(unary(move |request| this.set_vm_state(request)), req)
                        .await
                }
                _ => Status::unimplemented(path).into_http(),
            })
        })
    }
}

/// A running mock: its port, and what stops it when dropped.
pub(super) struct MockServer {
    pub(super) port: u16,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn start_mock_server(state: Arc<Mutex<MockState>>) -> MockServer {
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let _ = port_tx.send(port);
            tonic::transport::Server::builder()
                .add_service(MockController { state })
                .serve_with_incoming_shutdown(TcpIncoming::from(listener), async move {
                    let _ = stop_rx.await;
                })
                .await
                .unwrap();
        });
    });
    let port = port_rx.recv().unwrap();
    MockServer {
        port,
        stop: Some(stop_tx),
        thread: Some(thread),
    }
}

pub(super) fn plain_endpoint(port: u16) -> EndpointInfo {
    EndpointInfo {
        port,
        token: None,
        jwks_dir: None,
        jwk_active: None,
    }
}

/// The longest a test waits for any one thing to happen.
pub(crate) const EVENT_WAIT: Duration = Duration::from_secs(5);

pub(crate) fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + EVENT_WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "never {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Waits for the first message on `events` that `wanted` takes.
fn await_event<T>(what: &str, events: &std::sync::mpsc::Receiver<T>, wanted: impl Fn(&T) -> bool) {
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events.recv_timeout(left) {
            Ok(event) if wanted(&event) => return,
            Ok(_) => {}
            Err(error) => panic!("never {what}: {error}"),
        }
    }
}

type Subscriber = Box<dyn Fn(crate::simulator::Frame) + Send + Sync>;

/// A subscriber that says on a channel each frame's JPEG size.
fn frame_sizes() -> (Subscriber, std::sync::mpsc::Receiver<Option<(u32, u32)>>) {
    let (sent, sizes) = std::sync::mpsc::channel();
    (
        Box::new(move |frame: crate::simulator::Frame| {
            let _ = sent.send(hid::jpeg_size(&frame.jpeg));
        }),
        sizes,
    )
}

/// A channel the mock tells each touch's pressure on.
fn touch_pressures(state: &Mutex<MockState>) -> std::sync::mpsc::Receiver<i32> {
    let (sent, pressures) = std::sync::mpsc::channel();
    state.lock().touch_sent = Some(sent);
    pressures
}

#[test]
fn mock_grpc_session_streams_frames_and_sends_touches_keys_and_buttons() {
    let state = Arc::new(Mutex::new(MockState {
        expected_auth: Some("Bearer test-token".into()),
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let endpoint = EndpointInfo {
        token: Some("test-token".into()),
        ..plain_endpoint(server.port)
    };
    let cancel = Cancel::default();
    // Its status names no keyboard setting: keyboard input is on, and the buttons go over gRPC,
    // never through adb.
    let sdk = FakeSdk::new("exit 0");
    let session = Session::open_endpoint_with_identity(
        &endpoint,
        None,
        None,
        None,
        Some(sdk.keys()),
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    assert_eq!(session.screen(), Screen::from_pixels(1080, 2400, 3.0));
    session.connect_input(&cancel).unwrap();
    let pressures = touch_pressures(&state);

    let (subscriber, sizes) = frame_sizes();
    session.subscribe(subscriber);
    await_event("a streamed JPEG frame", &sizes, |size| {
        *size == Some((8, 16))
    });

    // A touch down without its up: closing the session still lifts it.
    session.touch(Phase::Down, 100.0, 200.0, &cancel).unwrap();
    session.text("ok\n", &cancel).unwrap();
    session.key(Key::Delete, &cancel).unwrap();
    session.button(Button::Back, &cancel).unwrap();
    session.button(Button::Home, &cancel).unwrap();
    session.button(Button::Lock, &cancel).unwrap();
    session.button(Button::VolumeUp, &cancel).unwrap();
    session.button(Button::VolumeDown, &cancel).unwrap();

    let snap = session.snapshot(&cancel).unwrap();
    assert_eq!(hid::jpeg_size(&snap.jpeg), Some((8, 16)));

    session.close();
    drop(session);

    await_event("the lift", &pressures, |pressure| *pressure == 0);
    let recorded = state.lock();
    assert_eq!(recorded.touches.len(), 2);
    assert_eq!(recorded.touches[0].touches[0].x, 300);
    assert_eq!(recorded.touches[0].touches[0].y, 600);
    assert!(recorded.touches[0].touches[0].pressure > 0);
    assert_eq!(recorded.touches[1].touches[0].pressure, 0);

    let keys: Vec<(&str, &str)> = recorded
        .keys
        .iter()
        .map(|k| (k.key.as_str(), k.text.as_str()))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("", "ok"),
            ("Enter", ""),
            ("Backspace", ""),
            ("GoBack", ""),
            ("GoHome", ""),
            ("Power", ""),
            ("AudioVolumeUp", ""),
            ("AudioVolumeDown", ""),
        ]
    );
    assert_eq!(
        sdk.adb_keys(),
        Vec::<String>::new(),
        "a button went through adb"
    );
    assert!(
        recorded
            .seen_auth
            .iter()
            .all(|header| header == "Bearer test-token")
    );
}

/// A JWT-authenticated session registers its own key file in the emulator's `grpc.jwks` folder,
/// signs each call with it, and takes the file away when it is dropped.
#[test]
fn mock_grpc_jwk_auth_registers_and_cleans_up_jwk_file() {
    let jwks = tempfile::tempdir().unwrap();
    let active = jwks.path().join("active.jwk");
    // The emulator's part: whatever key file appears is listed as active.
    let watcher_dir = jwks.path().to_path_buf();
    let watcher_active = active.clone();
    let stop_watch = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop_watch);
    let watcher = std::thread::spawn(move || {
        while !stop_flag.load(Ordering::Relaxed) {
            if let Ok(entries) = std::fs::read_dir(&watcher_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().and_then(|e| e.to_str()) == Some("jwk")
                        && path != watcher_active
                        && let Ok(text) = std::fs::read_to_string(&path)
                    {
                        let _ = std::fs::write(&watcher_active, text);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });

    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let endpoint = EndpointInfo {
        jwks_dir: Some(jwks.path().to_path_buf()),
        jwk_active: Some(active.clone()),
        ..plain_endpoint(server.port)
    };
    let cancel = Cancel::default();
    let session =
        Session::open_endpoint(&endpoint, None, StreamOptions::default(), &cancel).unwrap();
    assert!(
        state
            .lock()
            .seen_auth
            .iter()
            .any(|header| header.starts_with("Bearer ") && header.matches('.').count() == 2),
        "expected an ES256 JWT authorization header"
    );
    assert_eq!(river_pilot_files(jwks.path()).len(), 1);
    drop(session);

    stop_watch.store(true, Ordering::Relaxed);
    let _ = watcher.join();
    assert!(
        river_pilot_files(jwks.path()).is_empty(),
        "the JWK file outlived its session"
    );
}

fn river_pilot_files(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("river-pilot-"))
        .collect()
}

/// The private scalar of a PKCS#8 P-256 key: the 32 bytes of its ECPrivateKey's OCTET STRING.
fn private_scalar(pkcs8: &[u8]) -> Vec<u8> {
    let marker = [0x02, 0x01, 0x01, 0x04, 0x20];
    let at = pkcs8
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("an ECPrivateKey in the PKCS#8 document")
        + marker.len();
    pkcs8[at..at + 32].to_vec()
}

/// The private key is never written: the only file is the public JWK, with no private member,
/// written through a rename (no staging file left), and no file holds the private scalar in any
/// encoding. The JWTs it signs check out against the public key in that file, and the file goes
/// when the key is dropped.
#[test]
fn the_private_key_stays_in_memory_and_the_public_key_file_goes_with_it() {
    let jwks = tempfile::tempdir().unwrap();
    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
    let pkcs8 = pair.to_pkcs8v1().unwrap();
    let scalar = private_scalar(pkcs8.as_ref());
    let auth = jwk::register_key(jwks.path(), None, &pair, &Cancel::default()).unwrap();

    let names = river_pilot_files(jwks.path());
    assert_eq!(
        std::fs::read_dir(jwks.path()).unwrap().count(),
        1,
        "{names:?}"
    );
    let file = auth.file().to_path_buf();
    let name = file.file_name().unwrap().to_str().unwrap();
    let (pid, kid) = leftover_name(name).expect("a name River Pilot gives its key files");
    assert_eq!(pid, std::process::id());
    let bytes = std::fs::read(&file).unwrap();
    assert!(holds_public_jwk(&bytes, kid));
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(json["keys"][0].get("d").is_none());
    for encoded in [
        scalar.clone(),
        URL_SAFE_NO_PAD.encode(&scalar).into_bytes(),
        base64::engine::general_purpose::STANDARD
            .encode(&scalar)
            .into_bytes(),
        hex::encode(&scalar).into_bytes(),
    ] {
        assert!(
            !bytes.windows(encoded.len()).any(|window| window == encoded),
            "the private key reached the disk"
        );
    }
    assert!(
        !bytes
            .windows(pkcs8.as_ref().len())
            .any(|window| window == pkcs8.as_ref())
    );

    let token = auth
        .sign("/android.emulation.control.EmulatorController/getStatus")
        .unwrap();
    let key = &json["keys"][0];
    let decoding = jsonwebtoken::DecodingKey::from_ec_components(
        key["x"].as_str().unwrap(),
        key["y"].as_str().unwrap(),
    )
    .unwrap();
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::ES256);
    validation.set_audience(&["/android.emulation.control.EmulatorController/getStatus"]);
    validation.set_issuer(&["android-studio"]);
    let checked =
        jsonwebtoken::decode::<serde_json::Value>(&token, &decoding, &validation).unwrap();
    assert_eq!(checked.header.kid.as_deref(), Some(kid));
    let claims = checked.claims;
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        300 + 10,
        "a 300 s lifetime, its `iat` 10 s back"
    );

    drop(auth);
    assert!(!file.exists(), "the JWK file outlived its key");
    assert_eq!(std::fs::read_dir(jwks.path()).unwrap().count(), 0);
}

/// A JWT's header names its algorithm and key and nothing else: the emulator's validator refuses
/// a token with a type header (`typ`).
#[test]
fn a_jwt_header_carries_its_algorithm_and_key_and_no_type() {
    let jwks = tempfile::tempdir().unwrap();
    let auth = jwk::register(jwks.path(), None, &Cancel::default()).unwrap();
    let token = auth
        .sign("/android.emulation.control.EmulatorController/getStatus")
        .unwrap();
    let header = token.split('.').next().unwrap();
    let header: serde_json::Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).unwrap()).unwrap();
    let kid = auth.file().file_stem().unwrap().to_str().unwrap();
    assert_eq!(header, serde_json::json!({"alg": "ES256", "kid": kid}));
}

/// A registration canceled while it waits for the emulator to take the key up takes its file
/// away; one the emulator never lists goes on after its wait.
#[test]
fn a_registration_waits_for_the_key_to_be_active_and_cleans_up_when_canceled() {
    let jwks = tempfile::tempdir().unwrap();
    let active = jwks.path().join("active.jwk");
    std::fs::write(&active, "{}").unwrap();

    let cancel = Cancel::default();
    let trigger = cancel.clone();
    let watched = jwks.path().to_path_buf();
    // Canceled once its key file is in place, while it waits for the emulator to list it.
    let canceler = std::thread::spawn(move || {
        wait_for("the key file", || !river_pilot_files(&watched).is_empty());
        trigger.cancel();
    });
    let started = Instant::now();
    assert!(matches!(
        jwk::register(jwks.path(), Some(&active), &cancel),
        Err(Error::Canceled)
    ));
    assert!(started.elapsed() < Duration::from_secs(4));
    canceler.join().unwrap();
    assert!(river_pilot_files(jwks.path()).is_empty());

    // Never listed: it goes on once its five seconds are up.
    let started = Instant::now();
    let auth = jwk::register(jwks.path(), Some(&active), &Cancel::default()).unwrap();
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(4900) && waited < Duration::from_secs(15),
        "{waited:?}"
    );
    assert!(auth.file().exists());
}

/// What a River Pilot that ended without dropping its key leaves is removed by the next registration
/// in that folder; nothing it did not write is touched.
#[test]
fn a_registration_sweeps_only_river_pilot_own_leftovers() {
    let jwks = tempfile::tempdir().unwrap();
    let dir = jwks.path();
    let jwk_set = |kid: &str| {
        let point = URL_SAFE_NO_PAD.encode([7u8; 32]);
        serde_json::to_vec(&serde_json::json!({"keys": [{
            "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig",
            "kid": kid, "x": point, "y": point,
        }]}))
        .unwrap()
    };
    let dead = exited_pid();
    let live = std::process::id();
    let parent = std::os::unix::process::parent_id();
    let hex = "0123456789abcdef0123456789abcdef";

    // River Pilot's own, from a process that is gone: the key file, and a staging file that was
    // complete when its writer died.
    let leftover = format!("river-pilot-{dead}-{hex}");
    std::fs::write(dir.join(format!("{leftover}.jwk")), jwk_set(&leftover)).unwrap();
    let staged = format!("river-pilot-{dead}-{}", "f".repeat(32));
    std::fs::write(
        dir.join(format!("{staged}.{}.tmp", uuid::Uuid::new_v4())),
        jwk_set(&staged),
    )
    .unwrap();

    // Kept: a key of a live process, this one's and its parent's; a file whose content is not
    // the key its name says; one Android Studio or anyone else wrote; a link; a folder; a name
    // that is only nearly River Pilot's.
    let kept = [
        (
            format!("river-pilot-{live}-{hex}.jwk"),
            Some(format!("river-pilot-{live}-{hex}")),
        ),
        (
            format!("river-pilot-{parent}-{hex}.jwk"),
            Some(format!("river-pilot-{parent}-{hex}")),
        ),
        (
            format!("river-pilot-{dead}-{}.jwk", "a".repeat(32)),
            Some("someone-else".into()),
        ),
        ("studio-1234.jwk".into(), Some("studio-1234".into())),
        (
            format!("river-pilot-{dead}-{}.json", "b".repeat(32)),
            Some(format!("river-pilot-{dead}-{}", "b".repeat(32))),
        ),
        (
            format!("river-pilot-{dead}-{}.jwk", "C".repeat(32)),
            Some(format!("river-pilot-{dead}-{}", "C".repeat(32))),
        ),
        (
            format!("river-pilot-x{dead}-{hex}.jwk"),
            Some(format!("river-pilot-x{dead}-{hex}")),
        ),
    ];
    for (name, kid) in &kept {
        std::fs::write(dir.join(name), jwk_set(kid.as_deref().unwrap())).unwrap();
    }
    let partial = format!("river-pilot-{dead}-{}", "d".repeat(32));
    std::fs::write(dir.join(format!("{partial}.jwk")), b"{\"keys\": [").unwrap();
    let target = tempfile::NamedTempFile::new().unwrap();
    let linked = format!("river-pilot-{dead}-{}", "e".repeat(32));
    std::fs::write(target.path(), jwk_set(&linked)).unwrap();
    std::os::unix::fs::symlink(target.path(), dir.join(format!("{linked}.jwk"))).unwrap();
    let folder = format!("river-pilot-{dead}-{}.jwk", "9".repeat(32));
    std::fs::create_dir(dir.join(&folder)).unwrap();

    let mut before: Vec<String> = names(dir);
    sweep_leftovers(dir, pid_gone);
    let after = names(dir);
    before.retain(|name| {
        !name.starts_with(&format!("{leftover}.")) && !name.starts_with(&format!("{staged}."))
    });
    assert_eq!(after, before, "only River Pilot's own leftovers go");
    assert!(target.path().exists(), "a link's target is never touched");

    // A registration sweeps too.
    std::fs::write(dir.join(format!("{leftover}.jwk")), jwk_set(&leftover)).unwrap();
    let auth = jwk::register(dir, None, &Cancel::default()).unwrap();
    assert!(!dir.join(format!("{leftover}.jwk")).exists());
    drop(auth);
    assert_eq!(names(dir), before);
}

/// A public JWK set as River Pilot writes it for `kid`.
fn river_pilot_jwk_set(kid: &str) -> Vec<u8> {
    let point = URL_SAFE_NO_PAD.encode([7u8; 32]);
    serde_json::to_vec(&serde_json::json!({"keys": [{
        "kty": "EC", "crv": "P-256", "alg": "ES256", "use": "sig",
        "kid": kid, "x": point, "y": point,
    }]}))
    .unwrap()
}

/// A key file whose writer may be running but cannot be signalled from here (pid 1, which only
/// root may signal) is kept.
#[test]
fn a_sweep_keeps_a_key_whose_writer_it_may_not_signal() {
    if rustix::process::geteuid().is_root() {
        eprintln!("skipped: root may signal pid 1");
        return;
    }
    let jwks = tempfile::tempdir().unwrap();
    let kid = "river-pilot-1-0123456789abcdef0123456789abcdef";
    let file = jwks.path().join(format!("{kid}.jwk"));
    std::fs::write(&file, river_pilot_jwk_set(kid)).unwrap();
    sweep_leftovers(jwks.path(), pid_gone);
    assert!(file.exists(), "a key file whose writer may run was removed");
}

/// A leftover larger than the sweep's cap is kept, though everything else about it is River Pilot's.
#[test]
fn a_sweep_keeps_a_leftover_larger_than_its_cap() {
    let jwks = tempfile::tempdir().unwrap();
    let dead = exited_pid();
    let kid = format!("river-pilot-{dead}-0123456789abcdef0123456789abcdef");
    let file = jwks.path().join(format!("{kid}.jwk"));
    // The JWK set River Pilot writes, then enough white space after it to pass 64 KiB.
    let mut bytes = river_pilot_jwk_set(&kid);
    bytes.resize(64 * 1024 + 1, b' ');
    assert!(holds_public_jwk(&bytes, &kid));
    std::fs::write(&file, &bytes).unwrap();
    sweep_leftovers(jwks.path(), pid_gone);
    assert!(file.exists(), "a leftover past the cap was removed");

    // At the cap, it goes.
    bytes.truncate(64 * 1024);
    std::fs::write(&file, &bytes).unwrap();
    sweep_leftovers(jwks.path(), pid_gone);
    assert!(!file.exists(), "a leftover within the cap was kept");
}

/// A key file whose write fails after its rename put it in place does not stay.
#[test]
fn a_key_file_whose_write_fails_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    if rustix::process::geteuid().is_root() {
        eprintln!("skipped: root opens a folder it may not read");
        return;
    }
    let jwks = tempfile::tempdir().unwrap();
    // Writable and searchable but not readable: the file is made and renamed into place, and
    // syncing the folder after, which opens it, fails.
    std::fs::set_permissions(jwks.path(), std::fs::Permissions::from_mode(0o300)).unwrap();
    let registered = jwk::register(jwks.path(), None, &Cancel::default());
    std::fs::set_permissions(jwks.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(&registered, Err(Error::Framework(text)) if text.starts_with("writing the emulator JWK")),
        "{:?}",
        registered.as_ref().err()
    );
    assert_eq!(
        names(jwks.path()),
        Vec::<String>::new(),
        "a failed write left its key file"
    );
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// The pid of a process that has exited and been reaped.
fn exited_pid() -> u32 {
    let output = Grouped::new("/bin/sh")
        .args(["-c", "echo $$"])
        .output_blocking(Some(EVENT_WAIT), Leftovers::Kill)
        .unwrap();
    let pid = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .unwrap();
    assert!(pid_gone(pid));
    pid
}

#[test]
fn leftover_names_are_only_the_ones_river_pilot_gives() {
    let hex = "0123456789abcdef0123456789abcdef";
    let kid = format!("river-pilot-42-{hex}");
    assert_eq!(
        leftover_name(&format!("{kid}.jwk")),
        Some((42, kid.as_str()))
    );
    let staged = format!("{kid}.{}.tmp", uuid::Uuid::new_v4());
    assert_eq!(leftover_name(&staged), Some((42, kid.as_str())));
    for name in [
        format!("river-pilot-0-{hex}.jwk"),
        format!("river-pilot--{hex}.jwk"),
        format!("river-pilot-42-{}.jwk", &hex[1..]),
        format!("river-pilot-42-{hex}0.jwk"),
        format!("river-pilot-42-{hex}.jwk.bak"),
        format!("river-pilot-42-{hex}.notauuid.tmp"),
        format!("River-Pilot-42-{hex}.jwk"),
        "river-pilot-42.jwk".into(),
        "active.jwk".into(),
    ] {
        assert_eq!(leftover_name(&name), None, "{name}");
    }
}

/// The emulator's `grpc.token` is a secret: debug output leaves it out, and its header is
/// marked sensitive, so the HTTP/2 stack neither indexes nor prints it.
#[test]
fn the_grpc_token_stays_out_of_debug_output_and_is_sent_sensitive() {
    let token = "s3cr3t-emulator-token";
    let running = parse_discovery_ini(
        77,
        &format!("port.serial=5554\ngrpc.port=8554\ngrpc.token={token}\navd.id=Pixel_10\n"),
    )
    .unwrap();
    for printed in [format!("{running:?}"), format!("{:?}", running.endpoint)] {
        assert!(!printed.contains(token), "{printed}");
        assert!(printed.contains("<redacted>"), "{printed}");
    }
    let auth = Auth::from_endpoint(&running.endpoint, &Cancel::default()).unwrap();
    let header = auth.header_value("/x").unwrap().unwrap();
    assert!(header.is_sensitive());
    assert!(!format!("{header:?}").contains(token));
    assert_eq!(header.to_str().unwrap(), format!("Bearer {token}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_android_session_inside_tokio_runtime_does_not_panic() {
    let state = Arc::new(Mutex::new(MockState {
        expected_auth: Some("Bearer async-drop".into()),
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let endpoint = EndpointInfo {
        token: Some("async-drop".into()),
        ..plain_endpoint(server.port)
    };
    let cancel = Cancel::default();
    let pressures = touch_pressures(&state);
    let session = tokio::task::spawn_blocking(move || {
        let session =
            Session::open_endpoint(&endpoint, None, StreamOptions::default(), &cancel).unwrap();
        session.touch(Phase::Down, 50.0, 50.0, &cancel).unwrap();
        session
    })
    .await
    .unwrap();
    // Dropped right on an async worker, with a finger down, it does not panic.
    session.close();
    drop(session);
    tokio::task::spawn_blocking(move || {
        await_event("the lift", &pressures, |pressure| *pressure == 0);
    })
    .await
    .unwrap();
    assert_eq!(state.lock().touches.len(), 2);
    assert_eq!(state.lock().touches[1].touches[0].pressure, 0);
    tokio::task::spawn_blocking(move || drop(server))
        .await
        .unwrap();
}

#[test]
fn agent_session_does_not_start_stream_until_subscribed() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let cancel = Cancel::default();
    let session = Session::open_endpoint(
        &plain_endpoint(server.port),
        None,
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    session.touch(Phase::Down, 10.0, 20.0, &cancel).unwrap();
    session.touch(Phase::Up, 10.0, 20.0, &cancel).unwrap();
    let _ = session.snapshot(&cancel).unwrap();
    assert_eq!(
        state.lock().stream_calls,
        0,
        "an unsubscribed tool session must not open streamScreenshot"
    );

    let (subscriber, sizes) = frame_sizes();
    session.subscribe(subscriber);
    await_event("a frame", &sizes, |_| true);
    assert_eq!(state.lock().stream_calls, 1);
}

#[test]
fn streamed_rotation_updates_screen_and_touch_coordinates() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        stream_landscape: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let cancel = Cancel::default();
    // Opens in portrait (1080x2400 at 3x: 360x800 pt).
    let session = Session::open_endpoint(
        &plain_endpoint(server.port),
        None,
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    assert_eq!(session.screen(), Screen::from_pixels(1080, 2400, 3.0));

    // A landscape frame (16x8) turns the session's screen to 2400x1080.
    let (subscriber, sizes) = frame_sizes();
    session.subscribe(subscriber);
    await_event("a landscape frame", &sizes, |size| *size == Some((16, 8)));
    assert_eq!(session.screen(), Screen::from_pixels(2400, 1080, 3.0));

    // x = 700 pt, past portrait's 360 pt width, lands at 2100 px, not clamped to 1079.
    session.touch(Phase::Down, 700.0, 100.0, &cancel).unwrap();
    session.touch(Phase::Up, 700.0, 100.0, &cancel).unwrap();
    let touches = &state.lock().touches;
    assert_eq!(touches[0].touches[0].x, 2100);
    assert_eq!(touches[0].touches[0].y, 300);
}

/// With its AVD's keyboard input off, where the emulator drops every gRPC key, Back, Home, Lock
/// and the volume buttons go through adb's `input keyevent`, and typing fails at once with what
/// to change.
#[test]
fn a_session_with_keyboard_input_off_presses_buttons_through_adb_and_refuses_typing() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        keyboard: Some("no"),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new("exit 0");
    let cancel = Cancel::default();
    let session = Session::open_endpoint_with_identity(
        &plain_endpoint(server.port),
        None,
        None,
        None,
        Some(sdk.keys()),
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    session.button(Button::Back, &cancel).unwrap();
    session.button(Button::Home, &cancel).unwrap();
    session.button(Button::Lock, &cancel).unwrap();
    session.button(Button::VolumeUp, &cancel).unwrap();
    session.button(Button::VolumeDown, &cancel).unwrap();
    assert_eq!(
        sdk.adb_keys(),
        [
            "-s emulator-5554 shell input keyevent KEYCODE_BACK",
            "-s emulator-5554 shell input keyevent KEYCODE_HOME",
            "-s emulator-5554 shell input keyevent KEYCODE_POWER",
            "-s emulator-5554 shell input keyevent KEYCODE_VOLUME_UP",
            "-s emulator-5554 shell input keyevent KEYCODE_VOLUME_DOWN",
        ]
    );

    for typed in [
        session.text("hi\n", &cancel),
        session.key(Key::Return, &cancel),
    ] {
        assert!(
            matches!(&typed, Err(Error::Device(text)) if text.contains("keyboard input off (hw.keyboard=no")),
            "{typed:?}"
        );
    }
    assert!(state.lock().keys.is_empty(), "a key went over gRPC");
}

/// A button pressed through `adb` (keyboard input off) is canceled like any other call: at
/// once, its command's group with it.
#[test]
fn a_button_pressed_through_adb_is_canceled_at_once() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        keyboard: Some("no"),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new("exit 0");
    std::fs::write(sdk.path("key-gate"), b"").unwrap();
    let opened = Cancel::default();
    let session = Arc::new(
        Session::open_endpoint_with_identity(
            &plain_endpoint(server.port),
            None,
            None,
            None,
            Some(sdk.keys()),
            StreamOptions::default(),
            &opened,
        )
        .unwrap(),
    );
    let cancel = Cancel::default();
    let (done, pressed) = std::sync::mpsc::channel();
    let pressing = Arc::clone(&session);
    let pressed_with = cancel.clone();
    let press = std::thread::spawn(move || {
        let _ = done.send(pressing.button(Button::Back, &pressed_with));
    });
    wait_for("the press to reach adb", || sdk.path("key.pid").exists());
    cancel.cancel();
    assert_eq!(
        pressed.recv_timeout(EVENT_WAIT).unwrap(),
        Err(Error::Canceled)
    );
    press.join().unwrap();
    assert!(
        ends(read_pid(&sdk.path("key.pid"))),
        "the canceled press's adb lived on"
    );
    assert!(sdk.adb_keys().is_empty(), "the canceled press went through");
}

/// Where the running emulator does not say, the AVD's config decides; where neither does,
/// keyboard input is on.
#[test]
fn a_sessions_keyboard_setting_falls_back_to_its_avd_config() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new("exit 0");
    let cancel = Cancel::default();
    let open = |fallback_keyboard| {
        Session::open_endpoint_with_identity(
            &plain_endpoint(server.port),
            None,
            fallback_keyboard,
            None,
            Some(sdk.keys()),
            StreamOptions::default(),
            &cancel,
        )
        .unwrap()
    };
    let off = open(Some(false));
    assert!(matches!(off.text("a", &cancel), Err(Error::Device(_))));
    off.button(Button::Back, &cancel).unwrap();
    assert_eq!(sdk.adb_keys().len(), 1);

    let unsaid = open(None);
    unsaid.text("a", &cancel).unwrap();
    unsaid.button(Button::Back, &cancel).unwrap();
    assert_eq!(sdk.adb_keys().len(), 1, "a button went through adb");
    let keys: Vec<String> = state.lock().keys.iter().map(|k| k.key.clone()).collect();
    assert_eq!(keys, ["", "GoBack"]);

    // The running emulator's own setting comes first.
    state.lock().keyboard = Some("yes");
    let on = open(Some(false));
    on.text("b", &cancel).unwrap();
}

#[test]
fn check_input_rejects_session_when_avd_identity_changes_on_reused_port() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        avd_id: Some("Pixel_A".into()),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let identity = SessionIdentity {
        udid: "android:Pixel_A".into(),
        avd_name: "Pixel_A".into(),
        pid: None,
        port: server.port,
        authenticated: false,
    };
    let cancel = Cancel::default();
    let session = Session::open_endpoint_with_identity(
        &plain_endpoint(server.port),
        None,
        None,
        Some(identity),
        None,
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    session.check_input(&cancel).unwrap();

    // Pixel_A stops and Pixel_B takes its gRPC port.
    state.lock().avd_id = Some("Pixel_B".into());
    // The pane's inputs, with no check_input first, refuse Pixel_B too and send nothing.
    assert!(matches!(
        session.touch(Phase::Down, 10.0, 20.0, &cancel),
        Err(Error::Device(_))
    ));
    assert!(matches!(
        session.text("secret", &cancel),
        Err(Error::Device(_))
    ));
    assert!(matches!(
        session.key(Key::Return, &cancel),
        Err(Error::Device(_))
    ));
    assert!(matches!(
        session.button(Button::Back, &cancel),
        Err(Error::Device(_))
    ));
    assert!(matches!(
        session.check_input(&cancel),
        Err(Error::Device(_))
    ));
    assert!(state.lock().touches.is_empty());
    assert!(state.lock().keys.is_empty());
}

#[test]
fn pane_inputs_fail_after_frame_stream_disconnects() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        stream_end_immediately: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let cancel = Cancel::default();
    let session = Session::open_endpoint(
        &plain_endpoint(server.port),
        None,
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    session.subscribe(Box::new(|_| {}));

    // The finite stream closes and stops the session.
    wait_for("the touch refused", || {
        matches!(
            session.touch(Phase::Down, 10.0, 20.0, &cancel),
            Err(Error::Device(_))
        )
    });
    assert!(matches!(session.text("hi", &cancel), Err(Error::Device(_))));
    assert!(matches!(
        session.key(Key::Return, &cancel),
        Err(Error::Device(_))
    ));
    assert!(matches!(
        session.button(Button::Home, &cancel),
        Err(Error::Device(_))
    ));
}

// --- Programs: each in a group of its own, ended with it ---

/// Whether `pid` runs: there, and not a zombie waiting to be reaped.
fn running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| !matches!(state, 'Z' | 'X'))
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        Grouped::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output_blocking(Some(EVENT_WAIT), Leftovers::Kill)
            .is_ok_and(|output| {
                let stat = String::from_utf8_lossy(&output.stdout);
                !stat.trim().is_empty() && !stat.trim_start().starts_with('Z')
            })
    }
}

/// Whether `pid` stops running within a few seconds.
pub(crate) fn ends(pid: u32) -> bool {
    let deadline = Instant::now() + EVENT_WAIT;
    while running(pid) {
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// The pid a fake program wrote in `path` before the call it ran under returned: there by then,
/// or never.
pub(crate) fn read_pid(path: &Path) -> u32 {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("no pid in {}: {error}", path.display()));
    text.trim()
        .parse()
        .unwrap_or_else(|error| panic!("no pid in {}: {error}", path.display()))
}

/// A command that leaves a process of its own behind: `sleep` in the background, its pid in
/// `pid_file`, then waits for it.
fn leaves_a_sleeper(pid_file: &Path) -> Grouped {
    let mut command = Grouped::new("/bin/sh");
    command
        .args(["-c", "sleep 30 & echo $! > \"$1\"; wait", "sh"])
        .arg(pid_file);
    command
}

/// A command past its limit fails as timed out, and its whole group goes with it: what it left
/// in the background too.
#[test]
fn run_command_kills_the_whole_group_past_its_limit() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleeper.pid");
    let started = Instant::now();
    let error = run_command(
        leaves_a_sleeper(&pid_file),
        &Cancel::default(),
        Duration::from_secs(3),
        "sleeper",
    )
    .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(error, Error::Device("sleeper timed out after 3.0s".into()));
    let sleeper = read_pid(&pid_file);
    assert!(
        ends(sleeper),
        "the command's background process outlived its limit"
    );
}

/// A canceled command ends at once, its whole group with it, and says it was canceled.
#[test]
fn run_command_kills_the_whole_group_when_canceled() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleeper.pid");
    let cancel = Cancel::default();
    let trigger = cancel.clone();
    let watched = pid_file.clone();
    let canceler = std::thread::spawn(move || {
        wait_for("the command to start its background process", || {
            watched.exists()
        });
        trigger.cancel();
    });
    let started = Instant::now();
    let error = run_command(
        leaves_a_sleeper(&pid_file),
        &cancel,
        Duration::from_secs(25),
        "sleeper",
    )
    .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(error, Error::Canceled);
    canceler.join().unwrap();
    assert!(
        ends(read_pid(&pid_file)),
        "the canceled command's background process lived on"
    );
}

/// A command that ends within its limit hands back its output; one that fails says why.
#[test]
fn run_command_returns_output_and_failures() {
    let mut command = Grouped::new("/bin/sh");
    command.args(["-c", "echo out; echo err >&2"]);
    assert_eq!(
        run_command(command, &Cancel::default(), EVENT_WAIT, "echo").unwrap(),
        "out\n"
    );
    let mut command = Grouped::new("/bin/sh");
    command.args(["-c", "echo nope >&2; exit 3"]);
    assert_eq!(
        run_command(command, &Cancel::default(), EVENT_WAIT, "fail"),
        Err(Error::Device("fail failed: nope".into()))
    );
    let canceled = Cancel::default();
    canceled.cancel();
    assert_eq!(
        run_command(Grouped::new("/bin/true"), &canceled, EVENT_WAIT, "true"),
        Err(Error::Canceled)
    );
}

/// A command that exits by itself takes what it left in the background with it.
#[test]
fn run_command_ends_what_a_command_left_behind_when_it_exits() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("sleeper.pid");
    let mut command = Grouped::new("/bin/sh");
    command
        .args([
            "-c",
            "sleep 30 >/dev/null 2>&1 & echo $! > \"$1\"; echo done",
            "sh",
        ])
        .arg(&pid_file);
    assert_eq!(
        run_command(command, &Cancel::default(), EVENT_WAIT, "leaver").unwrap(),
        "done\n"
    );
    assert!(
        ends(read_pid(&pid_file)),
        "a command that exited left its background process running"
    );
}

/// A fake Android SDK: an `emulator` and an `adb` that are shell scripts, an emulators'
/// discovery folder, and the files its emulator writes.
struct FakeSdk {
    root: tempfile::TempDir,
    host: Host,
}

impl FakeSdk {
    /// `boot` is what the fake emulator does when it starts an AVD (`$$` is its pid).
    fn new(boot: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let discovery = root.path().join("running");
        std::fs::create_dir(&discovery).unwrap();
        let script = |path: PathBuf, body: String| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(
            root.path().join("sdk/emulator/emulator"),
            format!(
                "if [ \"$1\" = -list-avds ]; then echo 'INFO    | a note'; echo Fake_AVD; exit 0; fi\n\
                 HERE='{here}'\n\
                 {boot}\n",
                here = root.path().display(),
            ),
        );
        script(
            root.path().join("sdk/platform-tools/adb"),
            format!(
                "case \"$*\" in\n\
                 *'getprop sys.boot_completed'*) echo 1 ;;\n\
                 *'input keyevent'*) if [ -e '{here}/key-gate' ]; then \
                 echo $$ > '{here}/key.pid'; \
                 while [ -d '{here}' ]; do sleep 0.05; done; fi; \
                 echo \"$*\" >> '{here}/adb-keys' ;;\n\
                 *'wait-for-broadcast-idle'*) \
                 if [ -e '{here}/offline-gate' ] && [ ! -e '{here}/idle' ]; then \
                 echo . >> '{here}/offline-asked'; echo 'error: device offline' >&2; exit 1; fi; \
                 [ -e '{here}/idle-gate' ] || \
                 {{ echo 'Unknown command: wait-for-broadcast-idle'; exit 255; }}; \
                 : > '{here}/idle-asked'; \
                 while [ ! -e '{here}/idle' ] && [ -d '{here}' ]; do sleep 0.05; done ;;\n\
                 *) exit 1 ;;\n\
                 esac\n",
                here = root.path().display(),
            ),
        );
        let sdk = sdk_at(root.path().join("sdk")).expect("the fake SDK");
        let host = Host {
            sdk,
            avd_home: None,
            discovery: Some(discovery),
        };
        Self { root, host }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Where a session presses keys through this SDK's `adb`.
    fn keys(&self) -> KeyTarget {
        KeyTarget {
            sdk: self.host.sdk.clone(),
            serial: "emulator-5554".into(),
        }
    }

    /// The `input keyevent` calls its `adb` took, one line each.
    fn adb_keys(&self) -> Vec<String> {
        std::fs::read_to_string(self.path("adb-keys"))
            .map(|text| text.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }
}

/// A test that fails part-way still ends its fake programs: the emulator's and `adb`'s loops
/// end on these files, and on their folder going with the `TempDir` after this.
impl Drop for FakeSdk {
    fn drop(&mut self) {
        for name in ["stop", "idle"] {
            let _ = std::fs::write(self.path(name), b"");
        }
    }
}

/// A boot whose emulator exits while it starts fails with the emulator's own output, and
/// the whole group it started goes: nothing it left runs on.
#[test]
fn a_failed_boot_leaves_nothing_running() {
    let sdk = FakeSdk::new(
        "sleep 30 &\necho $! > \"$HERE/helper.pid\"\necho 'no system image' >&2\nexit 3",
    );
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(30),
        &Cancel::default(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        Error::Device("Android emulator Fake_AVD exited while starting: no system image".into())
    );
    let helper = read_pid(&sdk.path("helper.pid"));
    assert!(
        ends(helper),
        "a failed boot left the emulator's process running"
    );
}

/// The emulator writes its log, fatal errors included, to stdout, not stderr: a failed boot's
/// error carries what it wrote there.
#[test]
fn a_failed_boot_carries_the_fatal_line_the_emulator_wrote_to_stdout() {
    let sdk = FakeSdk::new(
        "echo 'INFO         | Android emulator version 37.3.10.0'\n\
         echo 'FATAL        | Broken AVD system path. Check your ANDROID_SDK_ROOT value'\n\
         exit 1",
    );
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(30),
        &Cancel::default(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        Error::Device(
            "Android emulator Fake_AVD exited while starting: \
             INFO         | Android emulator version 37.3.10.0\n\
             FATAL        | Broken AVD system path. Check your ANDROID_SDK_ROOT value"
                .into()
        )
    );
}

/// The fake emulator's boot that, once told to (`flood`), writes 256 KiB to its stdout, far
/// more than a pipe holds, marks `flooded`, then runs on as `announces` does, writing a line to
/// its stdout each time it looks. Like the emulator, it ends if its output has no reader (a
/// write to a pipe no one reads fails), and blocks while one does not read.
fn floods_after_boot(port: u16) -> String {
    format!(
        "echo $$ > \"$HERE/emulator.pid\"\n\
         printf 'port.serial=5554\\ngrpc.port={port}\\navd.id=Fake_AVD\\n' > \"$HERE/running/pid_$$.ini\"\n\
         while [ ! -e \"$HERE/flood\" ] && [ ! -e \"$HERE/stop\" ] && [ -d \"$HERE\" ]; do sleep 0.05; done\n\
         dd if=/dev/zero bs=1024 count=256 2>/dev/null | tr '\\0' x || exit 1\n\
         : > \"$HERE/flooded\"\n\
         while [ ! -e \"$HERE/stop\" ] && [ -d \"$HERE\" ]; do echo . >> \"$HERE/beat\"; echo beat || exit 1; sleep 0.05; done\n\
         rm -f \"$HERE/running/pid_$$.ini\""
    )
}

/// A booted emulator's output is still read to its end: one that writes far more than a pipe
/// holds after its boot goes on running, and a session still opens on it.
#[test]
fn a_booted_emulators_output_keeps_being_read() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new(&floods_after_boot(server.port));
    boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(30),
        &Cancel::default(),
    )
    .unwrap();
    std::fs::write(sdk.path("flood"), b"").unwrap();
    wait_for("the booted emulator to write 256 KiB to its stdout", || {
        sdk.path("flooded").exists()
    });
    let before = beats(&sdk);
    wait_for("the emulator to run on", || beats(&sdk) > before + 2);
    let cancel = Cancel::default();
    let session = Session::open_endpoint_with_identity(
        &plain_endpoint(server.port),
        None,
        None,
        None,
        None,
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    drop(session);
    std::fs::write(sdk.path("stop"), b"").unwrap();
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));
}

/// A starting emulator's output is read to its end, keeping its last 8 KiB, and nothing
/// once the boot has settled.
#[test]
fn a_starting_emulators_error_output_keeps_its_last_8_kib() {
    let output: Vec<u8> = (0..20_000).map(|index| (index % 251) as u8).collect();
    let tail: OutputTail = Arc::new(Mutex::new(Some(VecDeque::new())));
    drain(std::io::Cursor::new(output.clone()), &tail);
    let kept: Vec<u8> = tail.lock().take().unwrap().into_iter().collect();
    assert_eq!(kept.len(), 8 * 1024);
    assert_eq!(kept, output[output.len() - 8 * 1024..]);

    let settled: OutputTail = Arc::new(Mutex::new(None));
    drain(std::io::Cursor::new(output), &settled);
    assert!(settled.lock().is_none());
}

/// A boot that runs past its limit, or is canceled, stops the emulator it started, its whole
/// group with it.
#[test]
fn a_timed_out_or_canceled_boot_stops_the_emulator_it_started() {
    let sdk = FakeSdk::new(
        "echo $$ > \"$HERE/emulator.pid\"\nsleep 30 &\necho $! > \"$HERE/helper.pid\"\nwait",
    );
    let started = Instant::now();
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(5),
        &Cancel::default(),
    )
    .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(
        error,
        Error::Device("Android emulator Fake_AVD did not finish booting within 5s".into())
    );
    let emulator = read_pid(&sdk.path("emulator.pid"));
    let helper = read_pid(&sdk.path("helper.pid"));
    assert!(ends(emulator), "a timed-out boot left its emulator running");
    assert!(
        ends(helper),
        "a timed-out boot left what its emulator started running"
    );

    std::fs::remove_file(sdk.path("emulator.pid")).unwrap();
    std::fs::remove_file(sdk.path("helper.pid")).unwrap();
    let cancel = Cancel::default();
    let trigger = cancel.clone();
    let watched = sdk.path("helper.pid");
    let canceler = std::thread::spawn(move || {
        wait_for("the emulator to start its helper", || watched.exists());
        trigger.cancel();
    });
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(60),
        &cancel,
    )
    .unwrap_err();
    canceler.join().unwrap();
    assert_eq!(error, Error::Canceled);
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));
    assert!(ends(read_pid(&sdk.path("helper.pid"))));
}

/// The fake emulator's boot: it announces itself to the discovery folder with the mock's gRPC
/// port, then runs until its stop file appears, adding a line to `beat` each time it looks.
fn announces(port: u16) -> String {
    format!(
        "echo $$ > \"$HERE/emulator.pid\"\n\
         printf 'port.serial=5554\\ngrpc.port={port}\\navd.id=Fake_AVD\\n' > \"$HERE/running/pid_$$.ini\"\n\
         while [ ! -e \"$HERE/stop\" ] && [ -d \"$HERE\" ]; do echo . >> \"$HERE/beat\"; sleep 0.05; done\n\
         rm -f \"$HERE/running/pid_$$.ini\""
    )
}

/// How many times the fake emulator has looked for its stop file.
fn beats(sdk: &FakeSdk) -> usize {
    std::fs::read_to_string(sdk.path("beat")).map_or(0, |text| text.lines().count())
}

/// A booted emulator is left running past the boot, listed as booted, and a shutdown through its
/// controller ends it, whereupon it is reaped.
#[test]
fn a_booted_emulator_runs_on_until_it_is_shut_down() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new(&announces(server.port));
    state.lock().on_shutdown = Some(sdk.path("stop"));

    boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(30),
        &Cancel::default(),
    )
    .unwrap();
    let emulator = read_pid(&sdk.path("emulator.pid"));
    // It goes on running after the boot returned: it looks for its stop file twice more.
    let returned = beats(&sdk);
    wait_for("the booted emulator to run on", || {
        beats(&sdk) >= returned + 2
    });
    assert!(running(emulator), "a booted emulator was stopped");

    let devices = devices_on(&sdk.host, &Cancel::default()).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].udid, "android:Fake_AVD");
    assert_eq!(devices[0].name, "Fake AVD");
    assert_eq!(devices[0].state, "Booted");
    assert!(devices[0].uptime_secs.is_some());

    shutdown_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(30),
        &Cancel::default(),
    )
    .unwrap();
    assert_eq!(state.lock().vm_states, vec![VM_STATE_SHUTDOWN]);
    assert!(!running(emulator));
}

/// Android reports booted before it has handled the broadcasts booting set off, and handling them
/// relaunches the activities on screen: a boot reports booted only once its broadcast queues are
/// idle. (Every other fake boot here has no such command and falls back to the boot flag.)
#[test]
fn a_boot_waits_for_the_broadcasts_booting_set_off() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = Arc::new(FakeSdk::new(&announces(server.port)));
    std::fs::write(sdk.path("idle-gate"), b"").unwrap();

    let (done, booted) = std::sync::mpsc::channel();
    let booting = Arc::clone(&sdk);
    let boot = std::thread::spawn(move || {
        let result = boot_on(
            &booting.host,
            "android:Fake_AVD",
            Duration::from_secs(30),
            &Cancel::default(),
        );
        let _ = done.send(result);
    });
    // The fake adb holds the wait until `idle` appears: the boot cannot have returned.
    wait_for("the boot to wait for the broadcasts", || {
        sdk.path("idle-asked").exists()
    });
    assert!(
        booted.try_recv().is_err(),
        "booted before the broadcasts were handled"
    );
    std::fs::write(sdk.path("idle"), b"").unwrap();
    booted.recv_timeout(EVENT_WAIT).unwrap().unwrap();
    boot.join().unwrap();

    std::fs::write(sdk.path("stop"), b"").unwrap();
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));
}

/// A boot that finds its emulator already running does not wait for that emulator's
/// broadcasts: it has handled them, or they are someone else's to wait on.
#[test]
fn a_boot_of_an_emulator_found_running_does_not_wait_for_its_broadcasts() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = Arc::new(FakeSdk::new(&announces(server.port)));
    assert!(
        boot_on(
            &sdk.host,
            "android:Fake_AVD",
            Duration::from_secs(30),
            &Cancel::default(),
        )
        .unwrap(),
        "a boot that started the emulator says so"
    );

    // From here a wait for the broadcasts would hold until `idle`, which never appears.
    std::fs::write(sdk.path("idle-gate"), b"").unwrap();
    let (done, booted) = std::sync::mpsc::channel();
    let booting = Arc::clone(&sdk);
    std::thread::spawn(move || {
        let _ = done.send(boot_on(
            &booting.host,
            "android:Fake_AVD",
            Duration::from_secs(30),
            &Cancel::default(),
        ));
    });
    assert!(
        !booted.recv_timeout(EVENT_WAIT).unwrap().unwrap(),
        "a boot that found the emulator running claims it"
    );
    assert!(
        !sdk.path("idle-asked").exists(),
        "a boot waited on an emulator it found running"
    );

    std::fs::write(sdk.path("stop"), b"").unwrap();
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));
}

/// The fake emulator's start, when it leaves a process of its own holding its output pipe
/// outside its group: in a session of its own, where no kill of the emulator's group reaches it.
/// That process writes its pid to `holder.pid` and runs until the fake SDK's folder goes. The
/// emulator then writes its error and does `then`.
fn leaves_an_outside_holder(then: &str) -> String {
    r#"perl -MPOSIX -e 'POSIX::setsid() or die; open(my $f, ">", "$ARGV[0]/holder.pid") or die; print $f $$; close $f; select(undef, undef, undef, 0.05) while -d $ARGV[0]' "$HERE" &
while [ ! -s "$HERE/holder.pid" ] && [ -d "$HERE" ]; do sleep 0.05; done
echo 'no system image' >&2
THEN"#
        .replace("THEN", then)
}

/// A failed boot does not wait for its output's pipe to close, which a process outside
/// the emulator's group can hold open for as long as it runs: once the group is dead, all the
/// emulator wrote is in the pipe, and the boot reads it and returns. A canceled boot returns at
/// once too.
#[test]
fn a_boot_does_not_wait_on_a_process_outside_it_holding_its_output() {
    let sdk = FakeSdk::new(&leaves_an_outside_holder("exit 3"));
    let started = Instant::now();
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(20),
        &Cancel::default(),
    )
    .unwrap_err();
    let took = started.elapsed();
    assert_eq!(
        error,
        Error::Device("Android emulator Fake_AVD exited while starting: no system image".into())
    );
    assert!(took < EVENT_WAIT, "the failed boot waited {took:?}");
    let holder = read_pid(&sdk.path("holder.pid"));
    drop(sdk);
    assert!(ends(holder), "the test's outside holder lived on");

    let sdk = FakeSdk::new(&leaves_an_outside_holder(
        "echo $$ > \"$HERE/emulator.pid\"\nwhile [ -d \"$HERE\" ]; do sleep 0.05; done",
    ));
    let cancel = Cancel::default();
    let trigger = cancel.clone();
    let watched = sdk.path("emulator.pid");
    let canceler = std::thread::spawn(move || {
        wait_for("the emulator to start", || watched.exists());
        trigger.cancel();
    });
    let started = Instant::now();
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(20),
        &cancel,
    )
    .unwrap_err();
    let took = started.elapsed();
    canceler.join().unwrap();
    assert_eq!(error, Error::Canceled);
    assert!(took < EVENT_WAIT, "the canceled boot took {took:?}");
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));
    let holder = read_pid(&sdk.path("holder.pid"));
    drop(sdk);
    assert!(ends(holder), "the test's outside holder lived on");
}

/// An emulator that exits while its boot waits for its broadcasts fails the boot, even when the
/// wait then returns as if they were handled.
#[test]
fn an_emulator_that_exits_during_the_broadcast_wait_fails_its_boot() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = Arc::new(FakeSdk::new(&announces(server.port)));
    std::fs::write(sdk.path("idle-gate"), b"").unwrap();
    let (done, booted) = std::sync::mpsc::channel();
    let booting = Arc::clone(&sdk);
    let boot = std::thread::spawn(move || {
        let _ = done.send(boot_on(
            &booting.host,
            "android:Fake_AVD",
            Duration::from_secs(30),
            &Cancel::default(),
        ));
    });
    wait_for("the boot to wait for the broadcasts", || {
        sdk.path("idle-asked").exists()
    });
    let emulator = read_pid(&sdk.path("emulator.pid"));
    std::fs::write(sdk.path("stop"), b"").unwrap();
    assert!(ends(emulator), "the fake emulator did not exit");
    std::fs::write(sdk.path("idle"), b"").unwrap();
    let result = booted.recv_timeout(EVENT_WAIT).unwrap();
    boot.join().unwrap();
    assert!(
        matches!(&result, Err(Error::Device(text))
            if text.starts_with("Android emulator Fake_AVD exited while starting")),
        "{result:?}"
    );
}

/// A wait for the broadcasts that runs out its limit is not idle: the boot fails at its own
/// limit and stops the emulator it started.
#[test]
fn a_broadcast_wait_that_runs_out_is_not_idle() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new(&announces(server.port));
    std::fs::write(sdk.path("idle-gate"), b"").unwrap();
    let error = boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(2),
        &Cancel::default(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        Error::Device("Android emulator Fake_AVD did not finish booting within 2s".into())
    );
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));
}

/// Only a device that says it has no such command falls back to the boot flag; any other
/// failure (here, the device offline) is not idle, and the boot asks again.
#[test]
fn a_broadcast_wait_that_fails_otherwise_is_asked_again() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = Arc::new(FakeSdk::new(&announces(server.port)));
    std::fs::write(sdk.path("offline-gate"), b"").unwrap();
    let (done, booted) = std::sync::mpsc::channel();
    let booting = Arc::clone(&sdk);
    let boot = std::thread::spawn(move || {
        let _ = done.send(boot_on(
            &booting.host,
            "android:Fake_AVD",
            Duration::from_secs(30),
            &Cancel::default(),
        ));
    });
    wait_for("the boot to ask again after the device was offline", || {
        std::fs::read_to_string(sdk.path("offline-asked"))
            .is_ok_and(|asked| asked.lines().count() >= 2)
    });
    assert!(
        booted.try_recv().is_err(),
        "booted while the device was offline"
    );
    std::fs::write(sdk.path("idle"), b"").unwrap();
    booted.recv_timeout(EVENT_WAIT).unwrap().unwrap();
    boot.join().unwrap();
    std::fs::write(sdk.path("stop"), b"").unwrap();
    assert!(ends(read_pid(&sdk.path("emulator.pid"))));

    assert!(command_unknown(
        "adb am wait-for-broadcast-idle failed: Unknown command: wait-for-broadcast-idle"
    ));
    assert!(!command_unknown(
        "adb am wait-for-broadcast-idle failed: error: device offline"
    ));
    assert!(!command_unknown(
        "adb am wait-for-broadcast-idle timed out after 3.0s"
    ));
}

/// A shutdown the emulator does not finish in time fails and leaves it running: nothing kills
/// it.
#[test]
fn a_shutdown_past_its_limit_leaves_the_emulator_running() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let sdk = FakeSdk::new(&announces(server.port));
    boot_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(30),
        &Cancel::default(),
    )
    .unwrap();
    let emulator = read_pid(&sdk.path("emulator.pid"));

    let error = shutdown_on(
        &sdk.host,
        "android:Fake_AVD",
        Duration::from_secs(1),
        &Cancel::default(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        Error::Device("Android emulator android:Fake_AVD did not shut down within 1s".into())
    );
    assert_eq!(state.lock().vm_states, vec![VM_STATE_SHUTDOWN]);
    assert!(
        running(emulator),
        "a shutdown past its limit killed the emulator"
    );

    // The test's own emulator ends as it was told to.
    std::fs::write(sdk.path("stop"), b"").unwrap();
    assert!(ends(emulator));
}

/// Hand-encoded protobuf fixtures matching `emulator_controller.proto` (Android Emulator
/// 36.5.10), to catch a field tag or wire type that drifts, apart from the mock.
#[test]
fn protobuf_wire_tags_match_emulator_controller_proto() {
    // VmRunState { state: SHUTDOWN (5) }: tag 1 varint (0x08), value 5.
    let vm = VmRunState {
        state: VM_STATE_SHUTDOWN,
    };
    assert_eq!(vm.encode_to_vec(), vec![0x08, 0x05]);
    assert_eq!(VmRunState::decode(&[0x08, 0x05][..]).unwrap(), vm);

    // TouchEvent { touches: [Touch { x: 100, y: 200, identifier: 0, pressure: 1024 }] }
    // Touch: field 1 = 100 (0x08 0x64), field 2 = 200 (0x10 0xc8 0x01), field 4 = 1024
    // (0x20 0x80 0x08); TouchEvent: field 1 length-delimited (0x0a, length 8).
    let expected_touch_wire = vec![0x0a, 0x08, 0x08, 0x64, 0x10, 0xc8, 0x01, 0x20, 0x80, 0x08];
    let touch = TouchEvent {
        touches: vec![Touch {
            x: 100,
            y: 200,
            identifier: 0,
            pressure: 1024,
            touch_major: 0,
            touch_minor: 0,
            expiration: 0,
            orientation: 0,
        }],
        display: 0,
    };
    assert_eq!(touch.encode_to_vec(), expected_touch_wire);
    assert_eq!(TouchEvent::decode(&expected_touch_wire[..]).unwrap(), touch);

    // KeyboardEvent { eventType: keypress (2), key: "GoBack" }: field 2 varint (0x10 0x02),
    // field 4 bytes (0x22 0x06 "GoBack").
    let mut expected_key_wire = vec![0x10, 0x02, 0x22, 0x06];
    expected_key_wire.extend_from_slice(b"GoBack");
    let key = KeyboardEvent {
        code_type: 0,
        event_type: KEY_EVENT_KEYPRESS,
        key_code: 0,
        key: "GoBack".into(),
        text: String::new(),
    };
    assert_eq!(key.encode_to_vec(), expected_key_wire);
    assert_eq!(KeyboardEvent::decode(&expected_key_wire[..]).unwrap(), key);

    // ImageFormat { format: RGB888 (2), width: 100, height: 200 }: field 1 varint (0x08 0x02),
    // field 3 varint (0x18 0x64), field 4 varint (0x20 0xc8 0x01).
    let expected_fmt_wire = vec![0x08, 0x02, 0x18, 0x64, 0x20, 0xc8, 0x01];
    let fmt = ImageFormat {
        format: IMG_FORMAT_RGB888,
        rotation: None,
        width: 100,
        height: 200,
        display: 0,
    };
    assert_eq!(fmt.encode_to_vec(), expected_fmt_wire);
    assert_eq!(ImageFormat::decode(&expected_fmt_wire[..]).unwrap(), fmt);

    // EmulatorStatus { version: "36.5", uptime: 1000, booted: true }: field 1 (0x0a 0x04
    // "36.5"), field 2 (0x10 0xe8 0x07), field 3 (0x18 0x01).
    let mut status_wire = vec![0x0a, 0x04];
    status_wire.extend_from_slice(b"36.5");
    status_wire.extend_from_slice(&[0x10, 0xe8, 0x07, 0x18, 0x01]);
    let status = EmulatorStatus::decode(&status_wire[..]).unwrap();
    assert_eq!(status.version, "36.5");
    assert_eq!(status.uptime, 1000);
    assert!(status.booted);

    // PhysicalModelValue { target: HINGE_ANGLE0 (10), value: ParameterValue { data: [110.0] } }:
    // field 1 varint (0x08 0x0a); field 3 length-delimited (0x1a, length 6), holding field 1
    // as packed floats (0x0a, length 4, the f32 little-endian).
    let mut hinge_wire = vec![0x08, 0x0a, 0x1a, 0x06, 0x0a, 0x04];
    hinge_wire.extend_from_slice(&110.0f32.to_le_bytes());
    let hinge = PhysicalModelValue {
        target: PHYSICAL_MODEL_HINGE_ANGLE0,
        status: 0,
        value: Some(ParameterValue { data: vec![110.0] }),
    };
    assert_eq!(hinge.encode_to_vec(), hinge_wire);
    assert_eq!(PhysicalModelValue::decode(&hinge_wire[..]).unwrap(), hinge);
    assert_eq!(PHYSICAL_MODEL_ROTATION, 1);
}

/// A quarter turn from the emulator's rotation about z, snapped to the nearest quarter.
#[test]
fn android_rotation_turns_a_quarter_from_the_nearest_quarter() {
    use RotationDirection::{Left, Right};
    for (from, right, left) in [
        (0.0, 90.0, -90.0),
        (90.0, 180.0, 0.0),
        (180.0, -90.0, 90.0),
        (-90.0, 0.0, 180.0),
        (270.0, 0.0, 180.0),
        (-180.0, -90.0, 90.0),
        (44.0, 90.0, -90.0),
        (46.0, 180.0, 0.0),
    ] {
        assert_eq!(next_android_rotation_z(from, Right), right, "{from} right");
        assert_eq!(next_android_rotation_z(from, Left), left, "{from} left");
    }
}

/// An AVD with a hinge sensor, or a hinge count above 0, is a foldable; others are not.
#[test]
fn an_avd_with_a_hinge_is_foldable() {
    let foldable = |text: &str| metadata_from_maps(&HashMap::new(), &parse_ini(text)).foldable;
    assert_eq!(
        foldable("hw.sensor.hinge = yes\nhw.lcd.width = 1800\nhw.lcd.height = 2200\n"),
        Some(FoldableInfo::flat())
    );
    assert_eq!(
        foldable("hw.sensor.hinge.count = 1\n"),
        Some(FoldableInfo::flat())
    );
    assert_eq!(
        foldable("hw.sensor.hinge = TRUE\n"),
        Some(FoldableInfo::flat())
    );
    assert_eq!(
        foldable("hw.sensor.hinge = no\nhw.sensor.hinge.count = 0\n"),
        None
    );
    assert_eq!(
        foldable("hw.lcd.width = 1080\nhw.lcd.height = 2400\n"),
        None
    );
    let config: HashMap<&str, &str> = [("hw.sensor.hinge", "1")].into();
    assert_eq!(foldable_from_config(&config), Some(FoldableInfo::flat()));
}

/// A session turns the device a quarter from the rotation the emulator says it has, or from
/// upright where the emulator cannot say.
#[test]
fn a_session_rotates_a_quarter_from_the_emulators_own_rotation() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        keyboard: Some("no"),
        rotation: Some(vec![0.0, 0.0, 90.0]),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let cancel = Cancel::default();
    let session = Session::open_endpoint(
        &plain_endpoint(server.port),
        None,
        StreamOptions::default(),
        &cancel,
    )
    .unwrap();
    session.rotate(RotationDirection::Right, &cancel).unwrap();
    session.rotate(RotationDirection::Left, &cancel).unwrap();
    // An emulator that does not implement reading it: from upright.
    state.lock().rotation = None;
    session.rotate(RotationDirection::Left, &cancel).unwrap();
    assert_eq!(
        state.lock().physical_models,
        [
            (PHYSICAL_MODEL_ROTATION, vec![0.0, 0.0, 180.0]),
            (PHYSICAL_MODEL_ROTATION, vec![0.0, 0.0, 0.0]),
            (PHYSICAL_MODEL_ROTATION, vec![0.0, 0.0, -90.0]),
        ]
    );
    // Rotating presses no key, so it works with keyboard input off.
    assert!(state.lock().keys.is_empty());
    let canceled = Cancel::default();
    canceled.cancel();
    assert_eq!(
        session.rotate(RotationDirection::Right, &canceled),
        Err(Error::Canceled)
    );
    assert_eq!(state.lock().physical_models.len(), 3);
}

/// The agent's rotate hands the call's cancel on: a stopped call ends a rotation the emulator
/// has not answered, and nothing is turned.
#[test]
fn the_tools_rotate_ends_when_its_call_is_stopped() {
    let (asked, rotating) = std::sync::mpsc::channel();
    let (go, held) = std::sync::mpsc::channel();
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        rotation: Some(vec![0.0, 0.0, 0.0]),
        physical_model_gate: Some((asked, held)),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let session = Session::open_endpoint(
        &plain_endpoint(server.port),
        None,
        StreamOptions::default(),
        &Cancel::default(),
    )
    .unwrap();
    let udid = "android:river_pilot_test_tool_rotate_stopped";
    crate::simulator::tool::keep_session(udid, crate::simulator::Session::android(session));
    let call = Cancel::default();
    let stopping = call.clone();
    let (done, rotated) = std::sync::mpsc::channel();
    let captures = tempfile::tempdir().unwrap();
    let folder = captures.path().to_path_buf();
    std::thread::spawn(move || {
        let operation = crate::simulator::tool::Operation::Rotate {
            udid: udid.to_owned(),
            direction: Some(RotationDirection::Right),
        };
        let _ = done.send(crate::simulator::tool::execute(operation, &folder, &call).is_err());
    });
    rotating
        .recv_timeout(EVENT_WAIT)
        .expect("the rotation never asked the emulator");
    stopping.cancel();
    let ended = rotated.recv_timeout(EVENT_WAIT);
    drop(go);
    crate::simulator::tool::forget_session(udid);
    assert_eq!(ended, Ok(true), "the stopped call's rotation went on");
    assert!(state.lock().physical_models.is_empty());
}

/// A display switch the stream's frame shape cannot show (the new display has the old one's
/// shape) is still seen from the frames' size: the screen is read again, and touches land on
/// the new display's pixels.
#[test]
fn a_switch_to_a_display_of_the_same_shape_is_seen_from_the_frames_size() {
    let (send_frames, more_frames) = tokio::sync::mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        // 1080 by 2400 to 1620 by 3600, streamed 36 by 80: the same shape, larger.
        unfolds_to: Some(((1620, 3600), (36, 80))),
        more_frames: Some(more_frames),
        send_frames: Some(send_frames),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let endpoint = plain_endpoint(server.port);
    let cancel = Cancel::default();
    let options = StreamOptions {
        max_width: Some(900),
        ..StreamOptions::default()
    };
    let pane = Session::open_endpoint(&endpoint, None, options, &cancel).unwrap();
    let (frame_sent, frames) = std::sync::mpsc::channel();
    pane.subscribe(Box::new(move |frame| {
        let _ = frame_sent.send((frame.width, frame.height));
    }));
    assert_eq!(frames.recv_timeout(EVENT_WAIT), Ok((8, 16)));
    let agent = Session::open_endpoint(&endpoint, None, StreamOptions::default(), &cancel).unwrap();
    agent.fold(180.0, &cancel).unwrap();
    assert_eq!(frames.recv_timeout(EVENT_WAIT), Ok((36, 80)));
    let switched = pane.screen();
    assert_eq!((switched.width_px, switched.height_px), (1620, 3600));
    agent.close();
    pane.close();
}

/// A foldable folded open by one session (an agent's) switches to its larger inner display: the
/// pane's streaming session reads the new size from its next frame, and its touches land on the
/// inner display's pixels.
#[test]
fn a_fold_by_one_session_reaches_another_sessions_stream_and_touches() {
    let (send_frames, more_frames) = tokio::sync::mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        unfolds_to: Some(((1800, 2200), (36, 44))),
        more_frames: Some(more_frames),
        send_frames: Some(send_frames),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let endpoint = plain_endpoint(server.port);
    let cancel = Cancel::default();
    let options = StreamOptions {
        max_width: Some(900),
        ..StreamOptions::default()
    };
    let pane = Session::open_endpoint(&endpoint, None, options, &cancel).unwrap();
    let (frame_sent, frames) = std::sync::mpsc::channel();
    pane.subscribe(Box::new(move |frame| {
        let _ = frame_sent.send((frame.width, frame.height));
    }));
    assert_eq!(frames.recv_timeout(EVENT_WAIT), Ok((8, 16)));
    assert_eq!(
        (pane.screen().width_px, pane.screen().height_px),
        (1080, 2400)
    );

    let agent = Session::open_endpoint(&endpoint, None, StreamOptions::default(), &cancel).unwrap();
    agent.fold(180.0, &cancel).unwrap();
    assert_eq!(
        (agent.screen().width_px, agent.screen().height_px),
        (1800, 2200)
    );
    assert_eq!(
        state.lock().physical_models,
        [(PHYSICAL_MODEL_HINGE_ANGLE0, vec![180.0])]
    );

    assert_eq!(frames.recv_timeout(EVENT_WAIT), Ok((36, 44)));
    let unfolded = pane.screen();
    assert_eq!((unfolded.width_px, unfolded.height_px), (1800, 2200));
    pane.touch(
        Phase::Down,
        unfolded.width_pt / 2.0,
        unfolded.height_pt / 2.0,
        &cancel,
    )
    .unwrap();
    let touch = state.lock().touches.last().unwrap().touches[0].clone();
    assert_eq!((touch.x, touch.y), (900, 1100));
    agent.close();
    pane.close();
}

/// A session whose last hold its own frame callback drops (as the pane's watcher of the screen
/// can) ends there, without the thread that runs the callback waiting on itself.
#[test]
fn a_session_dropped_by_its_own_frame_callback_ends() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let cancel = Cancel::default();
    let session = Arc::new(
        Session::open_endpoint(
            &plain_endpoint(server.port),
            None,
            StreamOptions::default(),
            &cancel,
        )
        .unwrap(),
    );
    let last = Arc::new(Mutex::new(Some(Arc::clone(&session))));
    let (dropped, ended) = std::sync::mpsc::channel();
    let holding = Arc::clone(&last);
    session.subscribe(Box::new(move |_| {
        if let Some(session) = holding.lock().take() {
            drop(session);
            let _ = dropped.send(());
        }
    }));
    drop(session);
    assert_eq!(
        ended.recv_timeout(EVENT_WAIT),
        Ok(()),
        "the session did not end in its own frame callback"
    );
}

/// A foldable folded open by the pane reaches an agent's kept session: its next screenshot has
/// the inner display's size, and so do its touches.
#[test]
fn a_fold_by_the_pane_reaches_an_agents_kept_session() {
    let state = Arc::new(Mutex::new(MockState {
        booted: true,
        unfolds_to: Some(((1800, 2200), (36, 44))),
        ..Default::default()
    }));
    let server = start_mock_server(Arc::clone(&state));
    let endpoint = plain_endpoint(server.port);
    let cancel = Cancel::default();
    let agent = Session::open_endpoint(&endpoint, None, StreamOptions::default(), &cancel).unwrap();
    assert_eq!(
        (agent.screen().width_px, agent.screen().height_px),
        (1080, 2400)
    );

    let pane = Session::open_endpoint(&endpoint, None, StreamOptions::default(), &cancel).unwrap();
    pane.fold(110.0, &cancel).unwrap();
    assert_eq!(
        (pane.screen().width_px, pane.screen().height_px),
        (1800, 2200)
    );

    let frame = agent.snapshot(&cancel).unwrap();
    assert_eq!((frame.width, frame.height), (1800, 2200));
    let unfolded = agent.screen();
    assert_eq!((unfolded.width_px, unfolded.height_px), (1800, 2200));
    agent
        .touch(
            Phase::Down,
            unfolded.width_pt / 2.0,
            unfolded.height_pt / 2.0,
            &cancel,
        )
        .unwrap();
    let touch = state.lock().touches.last().unwrap().touches[0].clone();
    assert_eq!((touch.x, touch.y), (900, 1100));

    // Closed again (0°): the hinge goes out, and nothing switches.
    pane.fold(0.0, &cancel).unwrap();
    assert_eq!(
        state.lock().physical_models.last(),
        Some(&(PHYSICAL_MODEL_HINGE_ANGLE0, vec![0.0]))
    );
    pane.close();
    agent.close();
}

#[test]
fn sdk_needs_both_programs_executable() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    assert!(sdk_at(root.path().to_path_buf()).is_none());
    let emulator = root.path().join("emulator/emulator");
    let adb = root.path().join("platform-tools/adb");
    for path in [&emulator, &adb] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "#!/bin/sh\n").unwrap();
    }
    assert!(
        sdk_at(root.path().to_path_buf()).is_none(),
        "not executable"
    );
    for path in [&emulator, &adb] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let sdk: Sdk = sdk_at(root.path().to_path_buf()).unwrap();
    assert_eq!(sdk.emulator, emulator);
    assert_eq!(sdk.adb, adb);
}

#[test]
fn install_and_launch_reject_leading_dash_and_pass_double_dash_to_resolve_activity() {
    use std::os::unix::fs::PermissionsExt;

    let cancel = Cancel::default();
    for bad_apk in [
        "-g",
        "--bypass-low-target-sdk-block",
        "-evil.apk",
        "",
        "a\0b",
    ] {
        let err = super::install("android:Pixel_10", bad_apk, &cancel).unwrap_err();
        assert!(
            matches!(err, Error::Input(_)),
            "expected Input error for apk {bad_apk:?}, got {err:?}"
        );
    }
    for bad_app in ["--user", "-a", "-evil/act", "", "com.a\0b"] {
        let err = super::launch("android:Pixel_10", bad_app, &cancel).unwrap_err();
        assert!(
            matches!(err, Error::Input(_)),
            "expected Input error for app_id {bad_app:?}, got {err:?}"
        );
    }

    // With a fake SDK and a running discovery entry pointing at our own PID:
    // 1. leading `-` inputs fail BEFORE invoking `adb`,
    // 2. valid `launch_on` passes `--` before the quoted package to `cmd package resolve-activity`,
    // 3. valid `install_on` runs `adb install -r <apk_path>`.
    let root = tempfile::tempdir().unwrap();
    let sdk_dir = root.path().join("sdk");
    let emulator = sdk_dir.join("emulator/emulator");
    let adb = sdk_dir.join("platform-tools/adb");
    let log = root.path().join("adb.log");
    let discovery = root.path().join("running");
    std::fs::create_dir_all(emulator.parent().unwrap()).unwrap();
    std::fs::create_dir_all(adb.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&discovery).unwrap();
    std::fs::write(&emulator, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(
        &adb,
        format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{}'\n\
             case \"$*\" in\n\
               *'resolve-activity'*) echo 'com.example.app/.MainActivity' ;;\n\
               *'am start'*) echo 'Status: ok' ;;\n\
               *'install'*) echo 'Success' ;;\n\
               *) echo 'unexpected' >&2; exit 1 ;;\n\
             esac\n",
            log.display()
        ),
    )
    .unwrap();
    for bin in [&emulator, &adb] {
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        discovery.join(format!("pid_{}.ini", std::process::id())),
        "port.serial=5554\ngrpc.port=8554\ngrpc.token=tok\navd.id=Pixel_10\n",
    )
    .unwrap();
    let host = Host {
        sdk: sdk_at(sdk_dir).unwrap(),
        avd_home: None,
        discovery: Some(discovery),
    };

    assert!(matches!(
        super::install_on(&host, "android:Pixel_10", "-g", &cancel),
        Err(Error::Input(_))
    ));
    assert!(matches!(
        super::launch_on(&host, "android:Pixel_10", "--user", &cancel),
        Err(Error::Input(_))
    ));
    assert!(!log.exists(), "leading-dash inputs must never invoke adb");

    super::install_on(&host, "android:Pixel_10", "/tmp/app.apk", &cancel).unwrap();
    super::launch_on(&host, "android:Pixel_10", "com.example.app", &cancel).unwrap();

    let lines: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0], "-s emulator-5554 install -r /tmp/app.apk");
    assert_eq!(
        lines[1],
        "-s emulator-5554 shell cmd package resolve-activity --brief -c android.intent.category.LAUNCHER -- 'com.example.app'"
    );
    assert_eq!(
        lines[2],
        "-s emulator-5554 shell am start -W -n 'com.example.app/.MainActivity'"
    );
}

#[test]
fn is_confirmed_off_preserves_ownership_on_unreadable_discovery_or_live_adb() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let sdk_dir = temp.path().join("sdk");
    let discovery = temp.path().join("discovery");
    let emulator = sdk_dir.join("emulator/emulator");
    let adb = sdk_dir.join("platform-tools/adb");
    let adb_mode = temp.path().join("adb_mode");
    std::fs::create_dir_all(emulator.parent().unwrap()).unwrap();
    std::fs::create_dir_all(adb.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&discovery).unwrap();
    std::fs::write(
        &emulator,
        "#!/bin/sh\necho 'Pixel_10'\necho 'Pixel_Other'\n",
    )
    .unwrap();
    std::fs::write(&adb_mode, "empty").unwrap();
    std::fs::write(
        &adb,
        format!(
            "#!/bin/sh\n\
             mode=$(cat '{}')\n\
             case \"$*\" in\n\
               'devices')\n\
                 echo 'List of devices attached'\n\
                 if [ \"$mode\" = 'live_pixel10' ]; then\n\
                   printf 'emulator-5554\\tdevice\\n'\n\
                 elif [ \"$mode\" = 'fail' ]; then\n\
                   exit 1\n\
                 fi\n\
                 ;;\n\
               *'-s emulator-5554 shell getprop'*) echo 'Pixel_10' ;;\n\
               *) exit 1 ;;\n\
             esac\n",
            adb_mode.display()
        ),
    )
    .unwrap();
    for bin in [&emulator, &adb] {
        std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let host = Host {
        sdk: sdk_at(sdk_dir).unwrap(),
        avd_home: None,
        discovery: Some(discovery.clone()),
    };
    let cancel = Cancel::default();

    // Clean empty discovery dir + clean empty `adb devices`: confirmed off (`true`).
    assert!(super::is_confirmed_off_on(
        &host,
        "android:Pixel_10",
        &cancel,
        |pid| pid == 4242
    ));

    // Unreadable `pid_4242.ini` for a live PID must return `false` (inconclusive, never confirmed off).
    let live_ini = discovery.join("pid_4242.ini");
    std::fs::write(
        &live_ini,
        "port.serial=5554\ngrpc.port=8554\ngrpc.token=tok\navd.id=Pixel_10\n",
    )
    .unwrap();
    std::fs::set_permissions(&live_ini, std::fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable_rejected = std::fs::read_to_string(&live_ini).is_err();
    if unreadable_rejected {
        assert!(
            !super::is_confirmed_off_on(&host, "android:Pixel_10", &cancel, |pid| pid == 4242),
            "unreadable live discovery file must never report confirmed off"
        );
    }
    std::fs::set_permissions(&live_ini, std::fs::Permissions::from_mode(0o600)).unwrap();

    // Malformed / half-written discovery file for a live PID must also return `false`.
    std::fs::write(&live_ini, "port.serial=5554\n").unwrap();
    assert!(!super::is_confirmed_off_on(
        &host,
        "android:Pixel_10",
        &cancel,
        |pid| pid == 4242
    ));

    // Dead PID discovery file is ignored; another live AVD (`Pixel_Other`) still confirms `Pixel_10` off.
    std::fs::remove_file(&live_ini).unwrap();
    std::fs::write(discovery.join("pid_9999.ini"), "corrupt").unwrap();
    std::fs::write(
        discovery.join("pid_4242.ini"),
        "port.serial=5556\ngrpc.port=8556\ngrpc.token=tok\navd.id=Pixel_Other\n",
    )
    .unwrap();
    assert!(super::is_confirmed_off_on(
        &host,
        "android:Pixel_10",
        &cancel,
        |pid| pid == 4242
    ));

    // Even with no matching discovery file, a live `emulator-5554` in `adb devices` or a failing `adb`
    // refuses `is_confirmed_off`.
    std::fs::write(&adb_mode, "live_pixel10").unwrap();
    assert!(!super::is_confirmed_off_on(
        &host,
        "android:Pixel_10",
        &cancel,
        |pid| pid == 4242
    ));
    std::fs::write(&adb_mode, "fail").unwrap();
    assert!(!super::is_confirmed_off_on(
        &host,
        "android:Pixel_10",
        &cancel,
        |pid| pid == 4242
    ));
}
