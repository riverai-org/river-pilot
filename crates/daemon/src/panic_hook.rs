//! The daemon's panic hook: what the process prints when a thread panics.
//!
//! Rust's default hook prints a panic's message as it is, with where it
//! happened, to stderr, before any `catch_unwind` sees the panic, and the
//! daemon's stderr is its log. A panic's message can carry anything, such
//! as a URL's credentials. The daemon's own report of a panic it catches
//! (`river_pilot_core::link::serve::panicked`) redacts it, but the default hook
//! has printed it by then. `install` replaces the default hook with one that
//! prints where the panic happened and its message taken through the
//! redaction every other error text gets (`credentials::scrub`), and nothing
//! else. It changes only what is printed: a panic unwinds, and is caught or
//! ends its thread, as before.
//!
//! A hook runs on every panic in the process, one in a thread-local's
//! destructor as a thread ends included, and a panic inside a hook aborts
//! the process. So this one touches no thread-local, keeps nothing from one
//! panic to the next, and cannot panic: it reads only what `install` filled
//! before it went in, takes no lock, formats without `std::fmt`, and writes
//! to stderr's descriptor itself, ignoring a failed write.
//!
//! Nor does it abort when memory runs out, where Rust's own hook, which
//! allocates nothing, would print and let the panic unwind. Its one
//! allocation is the scrubbed message (`credentials::try_scrub_into`), and
//! every reservation for that is fallible: when one fails, the hook prints
//! where the panic happened and `NO_MEMORY` in place of the message, from
//! bytes it already has, and the panic unwinds as before.

#[cfg(unix)]
use std::io::IoSlice;
use std::{any::Any, collections::TryReserveError, panic::Location, sync::OnceLock};

/// What the hook takes a panic's text through before printing it, appending
/// the result to the string it is given, and failing rather than aborting
/// when it has no memory for it. The daemon's is
/// `credentials::try_scrub_into`, which needs nothing read at startup: what
/// goes in `SCRUB` is that function itself.
pub(crate) struct Scrub(pub(crate) fn(&str, &mut String) -> Result<(), TryReserveError>);

/// The hook's `Scrub`, filled before the hook is installed. The hook only
/// reads it as it is (`OnceLock::get`), never waiting for it or filling it.
static SCRUB: OnceLock<Scrub> = OnceLock::new();

/// Starts each panic the hook prints.
pub const PANICKED_AT: &str = "a thread panicked at ";

/// Printed in place of a panic's text when the hook finds no `Scrub` to
/// take it through, as before or while one is filled: never the text as it
/// is.
pub(crate) const WITHHELD: &str = "[the panic's message is withheld: nothing redacts it yet]";

/// Printed in place of a panic's text when there was no memory to scrub it
/// into: never the text as it is.
pub(crate) const NO_MEMORY: &str = "[the panic's message is withheld: no memory to redact it]";

/// Printed in place of a panic's message that is not text (`&str` or
/// `String`).
pub(crate) const NOT_TEXT: &str = "[the panic's message is not text]";

/// Replaces Rust's default panic hook with the daemon's, once: a later call
/// changes nothing. Each binary that runs the daemon calls it as the first
/// statement of its `main`, before it reads its arguments, whatever it then
/// runs: `river-pilot-daemon`, and the app's `river-pilot`, whose window, CLI and tool
/// parents get it as its daemon does.
pub fn install() {
    install_with(|| Scrub(river_pilot_core::credentials::try_scrub_into));
}

/// `install`, with the `Scrub` that `gather` makes. It is in `SCRUB` before
/// the hook goes in, so the hook never needs to make it.
pub(crate) fn install_with(gather: impl FnOnce() -> Scrub) {
    let mut gathered = false;
    SCRUB.get_or_init(|| {
        gathered = true;
        gather()
    });
    if gathered {
        std::panic::set_hook(Box::new(hook));
    }
}

fn hook(info: &std::panic::PanicHookInfo<'_>) {
    let mut digits = [0; DIGITS];
    let mut scrubbed = String::new();
    write_to_stderr(line(
        info.location(),
        info.payload(),
        &SCRUB,
        &mut digits,
        &mut scrubbed,
    ));
}

/// The most decimal digits a line number (`u32`) has.
pub(crate) const DIGITS: usize = 10;

/// The one line the hook prints for a panic at `location` carrying
/// `payload`, in the pieces it is written in: `PANICKED_AT`, `file:line`,
/// then the panic's text through the `Scrub` in `scrub` (`NOT_TEXT` when it
/// is not text, `WITHHELD` when `scrub` holds none yet, `NO_MEMORY` when the
/// `Scrub` had no memory for it). The text keeps any line breaks of its
/// own. The line number goes into `digits`, and the scrubbed text into
/// `scrubbed`, the hook's only allocation; every other piece is bytes the
/// hook already has.
pub(crate) fn line<'a>(
    location: Option<&'a Location<'a>>,
    payload: &'a (dyn Any + Send),
    scrub: &OnceLock<Scrub>,
    digits: &'a mut [u8; DIGITS],
    scrubbed: &'a mut String,
) -> [&'a [u8]; 7] {
    let text = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str));
    let message: &[u8] = match (text, scrub.get()) {
        (None, _) => NOT_TEXT.as_bytes(),
        (Some(_), None) => WITHHELD.as_bytes(),
        (Some(text), Some(Scrub(scrub))) => match scrub(text, scrubbed) {
            Ok(()) => {
                let scrubbed: &'a String = scrubbed;
                scrubbed.as_bytes()
            }
            Err(_) => NO_MEMORY.as_bytes(),
        },
    };
    let (file, colon, number): (&[u8], &[u8], &[u8]) = match location {
        Some(location) => (
            location.file().as_bytes(),
            b":",
            decimal(location.line(), digits),
        ),
        None => (b"an unknown place", b"", b""),
    };
    [
        PANICKED_AT.as_bytes(),
        file,
        colon,
        number,
        b": ",
        message,
        b"\n",
    ]
}

/// `number` in decimal digits, written into `digits` from its end, without
/// `std::fmt`, which reaches formatting code a hook has no need to run.
pub(crate) fn decimal(number: u32, digits: &mut [u8; DIGITS]) -> &[u8] {
    let mut rest = number;
    let mut start = DIGITS;
    for (at, digit) in digits.iter_mut().enumerate().rev() {
        // `rest % 10` is a digit: it fits a `u8`, and so does `b'0'` plus it.
        *digit = b'0' + (rest % 10) as u8;
        rest /= 10;
        start = at;
        if rest == 0 {
            break;
        }
    }
    digits.get(start..).unwrap_or_default()
}

/// Writes `pieces` to stderr's descriptor as one write (`writev`), through
/// no lock or buffer of std's, retrying only an interrupted write, and
/// writing on from where a short one stopped. A failed write is ignored:
/// there is nowhere left to report it.
#[cfg(unix)]
fn write_to_stderr(mut pieces: [&[u8]; 7]) {
    let stderr = rustix::stdio::stderr();
    while pieces.iter().any(|piece| !piece.is_empty()) {
        let written = match rustix::io::writev(stderr, &pieces.map(IoSlice::new)) {
            Ok(0) => return,
            Ok(written) => written,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return,
        };
        // What was written, dropped from the front.
        let mut left = written;
        for piece in &mut pieces {
            let taken = left.min(piece.len());
            *piece = piece.get(taken..).unwrap_or_default();
            left -= taken;
        }
    }
}

#[cfg(windows)]
fn write_to_stderr(pieces: [&[u8]; 7]) {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::WriteFile,
        System::Console::{GetStdHandle, STD_ERROR_HANDLE},
    };
    // SAFETY: writing directly to stderr handle without locks or heap allocation.
    let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
    if stderr.is_null() || stderr == INVALID_HANDLE_VALUE {
        return;
    }
    let write_all = |mut buf: &[u8]| -> bool {
        while !buf.is_empty() {
            let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    stderr,
                    buf.as_ptr(),
                    len,
                    &raw mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                return false;
            }
            buf = buf.get(written as usize..).unwrap_or_default();
        }
        true
    };
    let total: usize = pieces.iter().map(|p| p.len()).sum();
    if total <= 512 {
        let mut stack = [0u8; 512];
        let mut pos = 0;
        for piece in pieces {
            stack[pos..pos + piece.len()].copy_from_slice(piece);
            pos += piece.len();
        }
        let _ = write_all(&stack[..pos]);
        return;
    }
    for piece in pieces {
        if !write_all(piece) {
            return;
        }
    }
}
