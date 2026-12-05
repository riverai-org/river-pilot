//! The simulator's HID wire format, independent of the platform so it is tested everywhere.
//!
//! Since CoreSimulator 1155.4 (Xcode 27) the guest drops the legacy Indigo mach messages, so
//! touches, keys and buttons go as plain XPC dictionaries to the guest's `dtuhidd` digitizer
//! service. Ported from idb (MIT, Meta Platforms): FBSimulatorControl/HID/DTUHIDModels.swift,
//! SimulatorDigitizerHIDTransport.swift, SimulatorDTUHIDConnection.swift (the liveness barrier),
//! SimulatorHIDButtonIdentity.swift (button usages) and SimulatorKeyStroke.swift (US layout).

// SPDX-SnippetBegin
// SPDX-SnippetCopyrightText: Copyright (c) Meta Platforms, Inc. and affiliates.
// SPDX-License-Identifier: MIT
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How long a tap holds the contact down.
pub(crate) const TAP_HOLD: Duration = Duration::from_millis(50);

/// Points of travel per swipe sample (idb's default).
const SWIPE_STEP_POINTS: f64 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Phase {
    Down,
    Move,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Key {
    Return,
    Delete,
    Escape,
    Tab,
    Left,
    Right,
    Up,
    Down,
}

impl Key {
    /// USB HID keyboard usage (page 0x07).
    pub(crate) fn usage(self) -> u32 {
        match self {
            Self::Return => 0x28,
            Self::Escape => 0x29,
            Self::Delete => 0x2A,
            Self::Tab => 0x2B,
            Self::Right => 0x4F,
            Self::Left => 0x50,
            Self::Down => 0x51,
            Self::Up => 0x52,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Button {
    Home,
    Lock,
    /// Android's Back; an iOS simulator has none.
    Back,
    VolumeUp,
    VolumeDown,
}

/// The intermediate points of a swipe, one per `SWIPE_STEP_POINTS` of travel, ending at `to`.
pub(crate) fn swipe_points(from: (f64, f64), to: (f64, f64)) -> Vec<(f64, f64)> {
    let distance = (to.0 - from.0).hypot(to.1 - from.1);
    let steps = ((distance / SWIPE_STEP_POINTS) as usize).max(2);
    (1..=steps)
        .map(|step| {
            let t = step as f64 / steps as f64;
            (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Keystroke {
    pub usage: u32,
    pub shift: bool,
}

/// The keystrokes that type `text` on a US keyboard, or which character cannot be typed.
pub(crate) fn keystrokes(text: &str) -> Result<Vec<Keystroke>, String> {
    text.chars()
        .enumerate()
        .map(|(offset, character)| {
            keystroke(character).ok_or_else(|| {
                format!(
                    "character {character:?} at offset {offset} cannot be typed on the US keyboard"
                )
            })
        })
        .collect()
}

fn keystroke(character: char) -> Option<Keystroke> {
    let plain = |usage| {
        Some(Keystroke {
            usage,
            shift: false,
        })
    };
    let shifted = |usage| Some(Keystroke { usage, shift: true });
    match character {
        'a'..='z' => plain(character as u32 - 'a' as u32 + 0x04),
        'A'..='Z' => shifted(character as u32 - 'A' as u32 + 0x04),
        '1'..='9' => plain(character as u32 - '1' as u32 + 0x1E),
        '0' => plain(0x27),
        '\n' => plain(0x28),
        '\t' => plain(0x2B),
        ' ' => plain(0x2C),
        '-' => plain(0x2D),
        '=' => plain(0x2E),
        '[' => plain(0x2F),
        ']' => plain(0x30),
        '\\' => plain(0x31),
        ';' => plain(0x33),
        '\'' => plain(0x34),
        '`' => plain(0x35),
        ',' => plain(0x36),
        '.' => plain(0x37),
        '/' => plain(0x38),
        '!' => shifted(0x1E),
        '@' => shifted(0x1F),
        '#' => shifted(0x20),
        '$' => shifted(0x21),
        '%' => shifted(0x22),
        '^' => shifted(0x23),
        '&' => shifted(0x24),
        '*' => shifted(0x25),
        '(' => shifted(0x26),
        ')' => shifted(0x27),
        '_' => shifted(0x2D),
        '+' => shifted(0x2E),
        '{' => shifted(0x2F),
        '}' => shifted(0x30),
        '|' => shifted(0x31),
        ':' => shifted(0x33),
        '"' => shifted(0x34),
        '~' => shifted(0x35),
        '<' => shifted(0x36),
        '>' => shifted(0x37),
        '?' => shifted(0x38),
        _ => None,
    }
}

// The wire format and the helpers only the macOS implementation uses; tests run them everywhere.
#[cfg(any(target_os = "macos", test))]
pub(crate) use wire::*;

#[cfg(any(target_os = "macos", test))]
mod wire {
    use super::{Button, Keystroke, Phase};
    use crate::simulator::{Result, Screen};

    pub(crate) const DIGITIZER_SERVICE: &str = "com.apple.coredevice.feature.remote.hid.digitizer";

    impl Button {
        /// HID Consumer-page (0x0C) usage: Menu for home, Power for lock, Volume Increment and
        /// Decrement for the volume buttons. Android's Back has none.
        fn usage(self) -> Option<u64> {
            match self {
                Self::Home => Some(0x40),
                Self::Lock => Some(0x30),
                Self::VolumeUp => Some(0xE9),
                Self::VolumeDown => Some(0xEA),
                Self::Back => None,
            }
        }
    }

    const CONSUMER_PAGE: u64 = 0x0C;
    const LEFT_SHIFT: u32 = 0xE1;

    /// The value tree of one XPC message, converted to `xpc_object_t` only at the send.
    #[derive(Debug, Clone, PartialEq)]
    pub(crate) enum XpcValue {
        Bool(bool),
        U64(u64),
        F64(f64),
        Str(&'static str),
        Data(Vec<u8>),
        Dict(Vec<(&'static str, XpcValue)>),
    }

    impl XpcValue {
        #[cfg(test)]
        pub(crate) fn get(&self, key: &str) -> Option<&XpcValue> {
            match self {
                Self::Dict(entries) => entries
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| value),
                _ => None,
            }
        }
    }

    /// `dtuhidd`'s `HIDButtonState` is 1-based: 0 is rejected at decode.
    fn button_state(down: bool) -> u64 {
        if down { 1 } else { 2 }
    }

    fn envelope(message_type: &'static str, is_barrier: bool, payload: XpcValue) -> XpcValue {
        service_envelope(message_type, is_barrier, DIGITIZER_SERVICE, payload)
    }

    /// A message for one of the guest's HID services, `service` naming it.
    pub(crate) fn service_envelope(
        message_type: &'static str,
        is_barrier: bool,
        service: &'static str,
        payload: XpcValue,
    ) -> XpcValue {
        XpcValue::Dict(vec![
            ("messageType", XpcValue::Str(message_type)),
            ("isBarrier", XpcValue::Bool(is_barrier)),
            ("featureIdentifier", XpcValue::Str(service)),
            ("payload", payload),
        ])
    }

    /// A barrier key event with usage 0 ("no key"): answered by a live `dtuhidd` without the guest
    /// seeing a keypress, which is the only way to tell a working service from a black hole.
    pub(crate) fn liveness_message() -> XpcValue {
        envelope(
            "IndigoKeyboardButtonEvent",
            true,
            XpcValue::Dict(vec![
                ("usageCode", XpcValue::U64(0)),
                ("state", XpcValue::U64(button_state(false))),
            ]),
        )
    }

    pub(crate) fn key_message(usage: u32, down: bool) -> XpcValue {
        envelope(
            "IndigoKeyboardButtonEvent",
            false,
            XpcValue::Dict(vec![
                ("usageCode", XpcValue::U64(u64::from(usage))),
                ("state", XpcValue::U64(button_state(down))),
            ]),
        )
    }

    /// `None` for a button an iOS simulator does not have.
    pub(crate) fn button_message(button: Button, down: bool) -> Option<XpcValue> {
        let usage = button.usage()?;
        Some(envelope(
            "IndigoButtonEvent",
            false,
            XpcValue::Dict(vec![
                ("usagePage", XpcValue::U64(CONSUMER_PAGE)),
                ("usageCode", XpcValue::U64(usage)),
                ("state", XpcValue::U64(button_state(down))),
            ]),
        ))
    }

    /// Maps normalized upright screen coordinates `(ux, uy)` back into raw framebuffer ratios
    /// `(rx, ry)` for an IOSurface rotated upright with EXIF orientation `exif`:
    /// - `1` (identity): `(ux, uy)`
    /// - `6` (90° CW, Landscape Left): `(uy, 1 - ux)`
    /// - `8` (90° CCW, Landscape Right): `(1 - uy, ux)`
    /// - `3` (180°, Portrait Upside Down): `(1 - ux, 1 - uy)`
    pub(crate) fn raw_touch_ratios(ux: f64, uy: f64, exif: i32) -> (f64, f64) {
        match exif {
            6 => (uy, 1.0 - ux),
            8 => (1.0 - uy, ux),
            3 => (1.0 - ux, 1.0 - uy),
            _ => (ux, uy),
        }
    }

    /// A single-finger digitizer event at a point (in upright points) on `screen`, sent to `target`
    /// (`0` = `mainScreen` / cover display, or the display's `screenID`, e.g. `3` for iPhone Duo's
    /// inner `LCD-1`), un-rotating coordinates by `exif` back into the raw framebuffer space.
    pub(crate) fn touch_message(
        event: ContactEvent,
        screen: &Screen,
        target: u64,
        exif: i32,
        x: f64,
        y: f64,
    ) -> XpcValue {
        let ratio = |value: f64, extent: f64| (value / extent).clamp(0.0, 1.0);
        let (rx, ry) =
            raw_touch_ratios(ratio(x, screen.width_pt), ratio(y, screen.height_pt), exif);
        envelope(
            "IndigoDigitizerEvent",
            false,
            XpcValue::Dict(vec![
                (
                    "pointOne",
                    XpcValue::Dict(vec![("x", XpcValue::F64(rx)), ("y", XpcValue::F64(ry))]),
                ),
                ("eventType", XpcValue::U64(event as u64)),
                ("edge", XpcValue::U64(0)),
                ("target", XpcValue::U64(target)),
            ]),
        )
    }

    /// `IndigoDigitizerEvent.eventType`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum ContactEvent {
        Start = 0,
        Position = 1,
        End = 2,
    }

    /// Turns the caller's down/move/up into the digitizer's start/position/end: the first contact of
    /// a gesture is a start whether it arrives as down or move.
    #[derive(Debug, Default)]
    pub(crate) struct Contact {
        touching: bool,
    }

    impl Contact {
        /// Whether a finger is down: a start went out and no end has.
        pub(crate) fn touching(&self) -> bool {
            self.touching
        }

        pub(crate) fn event(&mut self, phase: Phase) -> ContactEvent {
            match phase {
                Phase::Down | Phase::Move => {
                    let event = if self.touching {
                        ContactEvent::Position
                    } else {
                        ContactEvent::Start
                    };
                    self.touching = true;
                    event
                }
                Phase::Up => {
                    self.touching = false;
                    ContactEvent::End
                }
            }
        }
    }

    /// Sends a stroke's key events in order through `send`. When one fails, each key whose down
    /// went out, or may have, and whose up has not is let go through `release`, last first: a
    /// key stays held until its own key-up has gone out.
    pub(crate) fn press(
        stroke: Keystroke,
        mut send: impl FnMut(u32, bool) -> Result<()>,
        mut release: impl FnMut(u32),
    ) -> Result<()> {
        let mut held = Vec::new();
        for (usage, down) in stroke.events() {
            if down {
                held.push(usage);
            }
            if let Err(error) = send(usage, down) {
                for usage in held.into_iter().rev() {
                    release(usage);
                }
                return Err(error);
            }
            if !down {
                held.retain(|key| *key != usage);
            }
        }
        Ok(())
    }

    impl Keystroke {
        /// The key events for this stroke, in order: shift wraps the key.
        pub(crate) fn events(self) -> Vec<(u32, bool)> {
            let mut events = vec![(self.usage, true), (self.usage, false)];
            if self.shift {
                events.insert(0, (LEFT_SHIFT, true));
                events.push((LEFT_SHIFT, false));
            }
            events
        }
    }

    /// The pixel size of a baseline or progressive JPEG, from its SOF marker.
    pub(crate) fn jpeg_size(jpeg: &[u8]) -> Option<(u32, u32)> {
        let mut at = 2;
        if jpeg.get(..2)? != [0xFF, 0xD8] {
            return None;
        }
        while at + 4 <= jpeg.len() {
            if jpeg[at] != 0xFF {
                return None;
            }
            let marker = jpeg[at + 1];
            let length = usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]));
            if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                let segment = jpeg.get(at + 4..at + 9)?;
                let height = u16::from_be_bytes([segment[1], segment[2]]);
                let width = u16::from_be_bytes([segment[3], segment[4]]);
                return Some((u32::from(width), u32::from(height)));
            }
            at += 2 + length;
        }
        None
    }

    /// Seconds in a `ps` elapsed time: `[[dd-]hh:]mm:ss`.
    pub(crate) fn elapsed_secs(elapsed: &str) -> Option<u64> {
        let (days, clock) = match elapsed.split_once('-') {
            Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
            None => (0, elapsed),
        };
        let mut secs = 0;
        for part in clock.split(':') {
            secs = secs * 60 + part.parse::<u64>().ok()?;
        }
        Some(days * 86_400 + secs)
    }
}
// SPDX-SnippetEnd

/// Which way to turn a simulator, a quarter turn at a time: `Right` clockwise, `Left`
/// counter-clockwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RotationDirection {
    Left,
    Right,
}

/// The named poses of a foldable simulator (iPhone Duo, or an Android foldable AVD).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FoldPose {
    Closed,
    HalfOpen,
    Open,
}

/// The fewest and most degrees a hinge opens: closed flat to open flat.
const HINGE_CLOSED: f64 = 0.0;
const HINGE_OPEN: f64 = 180.0;

impl FoldPose {
    /// The hinge angle of the pose, in degrees.
    pub fn default_angle(self) -> f64 {
        match self {
            Self::Closed => HINGE_CLOSED,
            Self::HalfOpen => 110.0,
            Self::Open => HINGE_OPEN,
        }
    }
}

/// The hinge angle a fold asks for: `angle` when given, which must lie within 0 to 180 degrees,
/// else the pose's.
pub fn resolve_hinge_angle(pose: Option<FoldPose>, angle: Option<f64>) -> Result<f64, String> {
    match (pose, angle) {
        (_, Some(degrees)) => {
            if !degrees.is_finite() || !(HINGE_CLOSED..=HINGE_OPEN).contains(&degrees) {
                return Err(format!(
                    "hinge angle must be between 0 and 180 degrees, got {degrees}"
                ));
            }
            Ok(degrees)
        }
        (Some(pose), None) => Ok(pose.default_angle()),
        (None, None) => {
            Err("specify either `pose` (closed, half_open, open) or `angle` (0-180)".into())
        }
    }
}

#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) use vendor::*;

/// The vendor-defined HID service that turns an iPhone Duo's hinge (Xcode 27.1's CoreDevicePop
/// plugin), and its message.
#[cfg(any(target_os = "macos", all(test, unix)))]
mod vendor {
    use super::{XpcValue, service_envelope};

    pub(crate) const VENDOR_DEFINED_SERVICE: &str =
        "com.apple.coredevice.feature.remote.hid.vendordefined";
    /// The vendor usage page and usage of the iPhone Duo's hinge angle.
    pub(crate) const DUO_HINGE_USAGE_PAGE: u64 = 0xFF61;
    pub(crate) const DUO_HINGE_USAGE: u64 = 0x5B;

    /// An `IndigoVendorDefinedEvent`, as CoreDeviceUtilities sends it: `usagePage`, `usage`,
    /// `version` and the serialized `data`.
    pub(crate) fn vendor_defined_message(
        usage_page: u64,
        usage: u64,
        version: u64,
        data: Vec<u8>,
    ) -> XpcValue {
        service_envelope(
            "IndigoVendorDefinedEvent",
            false,
            VENDOR_DEFINED_SERVICE,
            XpcValue::Dict(vec![
                ("usagePage", XpcValue::U64(usage_page)),
                ("usage", XpcValue::U64(usage)),
                ("version", XpcValue::U64(version)),
                ("data", XpcValue::Data(data)),
            ]),
        )
    }
}
