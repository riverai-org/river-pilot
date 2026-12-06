//! Local file drag-and-drop on Linux.
//!
//! WebKitGTK receives dragged file URIs from GTK3 (`drag-data-received`,
//! `text/uri-list` / `application/vnd.portal.filetransfer`), but for the
//! app's `http://tauri.localhost` origin it delivers DOM `dragenter`,
//! `dragover`, and `drop` events without `'Files'` in `dataTransfer.types`
//! and with an empty `dataTransfer.files`. The page's file-drop zone never
//! recognizes the drag, `dropGuard.ts` refuses `'text/uri-list'` outside
//! text inputs, and WebKitGTK tells GTK/X11/Wayland to reject the drop.
//!
//! This module observes the GTK3 drag signals on the main web view, emits
//! hover and drop events in web-view pixels (as `pinch.rs` does), syncs the
//! page's drop-zone acceptance back to `gdk::drag_status`, and exposes a
//! one-time token for reading only the files the user actually dropped.
//! `Drop` is emitted synchronously from the GTK drop handler with in-memory
//! metadata so the page captures the recipient thread and registers pending
//! uploads before any filesystem I/O runs.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use anyhow::{Context, Result};
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use parking_lot::Mutex;
use river_pilot_core::session::ATTACHMENT_LIMIT;
use serde::Serialize;
use tauri::{Emitter, Manager};
use tracing::error;
use uuid::Uuid;

/// The event the page replays as DOM file drag-and-drop (`linuxFileDrop.ts`).
pub const EVENT: &str = "river-pilot-linux-file-drop";

/// WebKitGTK's `Target::URIList` info tag on `WebKitWebView`'s drag target list
/// (covers both `text/uri-list` and `application/vnd.portal.filetransfer`).
const WEBKIT_URI_LIST_INFO: u32 = 2;

/// Maximum unconsumed drop tokens retained in memory.
const MAX_PENDING_DROPS: usize = 8;

/// Binary response tag from `read_dropped_file`: dropped path is not a regular
/// file (for example a folder) and should be skipped without an error.
const TAG_SKIPPED: u8 = 0;

/// Binary response tag from `read_dropped_file`: followed by a 2-byte big-endian
/// UTF-8 media-type length, the media type bytes, and the raw file bytes.
const TAG_FILE: u8 = 1;

/// One step of a Linux local-file drag, in the web view's own pixels.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum LinuxFileDrop {
    Enter {
        x: f64,
        y: f64,
        width: f64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        tentative: bool,
    },
    Over {
        x: f64,
        y: f64,
        width: f64,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        tentative: bool,
    },
    Leave,
    /// Emitted synchronously before a lazy Wayland `drag_get_data` call so the
    /// page captures the drop recipient and tracks a pending upload before URI
    /// retrieval completes.
    #[serde(rename_all = "camelCase")]
    DropStart {
        drop_id: String,
        x: f64,
        y: f64,
        width: f64,
    },
    /// Cancels a previously emitted `DropStart` whose URI retrieval yielded no
    /// local files or was superseded. When a lazy drop resolved to non-file
    /// URIs (e.g. `https://...`), `fallback_uris` carries them so a text field
    /// target still receives the dropped link.
    #[serde(rename_all = "camelCase")]
    DropCancel {
        drop_id: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        fallback_uris: Vec<String>,
    },
    #[serde(rename_all = "camelCase")]
    Drop {
        #[serde(skip_serializing_if = "Option::is_none")]
        drop_id: Option<String>,
        x: f64,
        y: f64,
        width: f64,
        token: String,
        files: Vec<DroppedFileMeta>,
    },
}

/// Metadata for one dropped local file handed to the page alongside a token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DroppedFileMeta {
    pub name: String,
    pub media_type: String,
}

/// One-time store of local file paths the user genuinely dropped onto the
/// window, keyed by an unguessable token so the page can only read dropped
/// files and never arbitrary paths on disk.
#[derive(Default)]
pub struct DroppedFiles {
    entries: Mutex<VecDeque<(String, Vec<PathBuf>)>>,
}

impl DroppedFiles {
    fn insert(&self, paths: Vec<PathBuf>) -> String {
        let token = Uuid::new_v4().to_string();
        let mut entries = self.entries.lock();
        while entries.len() >= MAX_PENDING_DROPS {
            entries.pop_front();
        }
        entries.push_back((token.clone(), paths));
        token
    }

    fn path_at(&self, token: &str, index: usize) -> Option<PathBuf> {
        let entries = self.entries.lock();
        entries
            .iter()
            .find(|(candidate, _)| candidate == token)
            .and_then(|(_, paths)| paths.get(index).cloned())
    }

    fn discard(&self, token: &str) {
        let mut entries = self.entries.lock();
        entries.retain(|(candidate, _)| candidate != token);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragPhase {
    /// No active drag context on the web view.
    Idle,
    /// `drag-motion` seen for `active_context`, awaiting initial URI data.
    /// `tentative_entered` is true when the drag advertised a URI target so
    /// the page is already negotiating drop-zone acceptance before data arrives.
    AwaitingData { tentative_entered: bool },
    /// Local file paths received and `Enter` emitted to the page.
    Entered,
    /// `drag-leave` received for `active_context`, awaiting drop, same-context
    /// re-entry, or idle finalization.
    Leaving { had_entered: bool },
}

#[derive(Clone, Debug, PartialEq)]
struct PendingDrop<C> {
    drop_id: String,
    x: f64,
    y: f64,
    width: f64,
    time: u32,
    context: C,
}

#[derive(Debug, PartialEq)]
enum DataEffect<C> {
    None,
    /// URI data proved this drag carries no local files (e.g. a web URL);
    /// clear any tentative file-drop hover so WebKitGTK handles it natively.
    LeaveTentative,
    /// Tentative URI hover is now confirmed as local files; re-evaluate hover
    /// with `tentative: false` so editable fields outside chat drop zones
    /// switch from link-acceptable to file-refused.
    ConfirmOver {
        x: f64,
        y: f64,
        width: f64,
    },
    Enter {
        x: f64,
        y: f64,
        width: f64,
    },
    FinishPending {
        drop_id: String,
        context: C,
        time: u32,
        x: f64,
        y: f64,
        width: f64,
        paths: Vec<PathBuf>,
        fallback_uris: Vec<String>,
    },
}

#[derive(Debug, PartialEq)]
struct MotionEffect {
    emit_leave_previous: bool,
    emit_enter: Option<(f64, f64, f64, bool)>,
    emit_over: Option<(f64, f64, f64, bool)>,
    drag_status: Option<bool>,
}

#[derive(Debug, PartialEq)]
enum DropEffect<C> {
    DropNow {
        paths: Vec<PathBuf>,
        x: f64,
        y: f64,
        width: f64,
        cancelled_previous: Option<PendingDrop<C>>,
    },
    RequestData {
        drop_id: String,
        cancelled_previous: Option<PendingDrop<C>>,
    },
    Unhandled,
}

/// Pure GTK3 drag state machine parameterized by drag-context identity `C`
/// (`gdk::DragContext` at runtime, `u32` in unit tests). Every callback checks
/// context identity and generation so a stale response from a previous or
/// cancelled drag can neither revive `Entered` nor hijack another drag.
struct DragState<C> {
    phase: DragPhase,
    generation: u64,
    paths: Option<Vec<PathBuf>>,
    position: (f64, f64),
    width: f64,
    accepted: Option<bool>,
    active_context: Option<(C, u32)>,
    saw_uri_data_for: Option<C>,
    pending_drop: Option<PendingDrop<C>>,
}

impl<C: Clone + PartialEq> DragState<C> {
    fn new() -> Self {
        Self {
            phase: DragPhase::Idle,
            generation: 0,
            paths: None,
            position: (0.0, 0.0),
            width: 0.0,
            accepted: None,
            active_context: None,
            saw_uri_data_for: None,
            pending_drop: None,
        }
    }

    fn reset_hover(&mut self) {
        self.phase = DragPhase::Idle;
        self.generation = self.generation.wrapping_add(1);
        self.paths = None;
        self.accepted = None;
        self.active_context = None;
        self.saw_uri_data_for = None;
    }

    fn set_accepted(&mut self, accepted: bool) -> Option<(C, u32)> {
        self.accepted = Some(accepted);
        if matches!(
            self.phase,
            DragPhase::AwaitingData {
                tentative_entered: true
            } | DragPhase::Entered
                | DragPhase::Leaving { had_entered: true }
        ) {
            self.active_context.clone()
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn on_data_received(
        &mut self,
        context: &C,
        paths: Vec<PathBuf>,
        fallback_uris: Vec<String>,
        x: f64,
        y: f64,
        width: f64,
        time: u32,
    ) -> DataEffect<C> {
        if self
            .pending_drop
            .as_ref()
            .is_some_and(|pending| &pending.context == context)
            && let Some(pending) = self.pending_drop.take()
        {
            return DataEffect::FinishPending {
                drop_id: pending.drop_id,
                context: pending.context,
                time: pending.time,
                x: pending.x,
                y: pending.y,
                width: pending.width,
                paths,
                fallback_uris,
            };
        }

        // Only accept hover URI data for the active drag while it is actively
        // inside the widget (not idle and not leaving).
        let matches_active = self
            .active_context
            .as_ref()
            .is_some_and(|(active, _)| active == context);
        if !matches_active
            || !matches!(
                self.phase,
                DragPhase::AwaitingData { .. } | DragPhase::Entered
            )
        {
            return DataEffect::None;
        }

        let was_tentative = matches!(
            self.phase,
            DragPhase::AwaitingData {
                tentative_entered: true
            }
        );
        self.saw_uri_data_for = Some(context.clone());
        if paths.is_empty() {
            if was_tentative {
                self.phase = DragPhase::AwaitingData {
                    tentative_entered: false,
                };
                self.accepted = None;
                return DataEffect::LeaveTentative;
            }
            return DataEffect::None;
        }

        self.paths = Some(paths);
        self.phase = DragPhase::Entered;
        self.generation = self.generation.wrapping_add(1);
        if x != 0.0 || y != 0.0 {
            self.position = (x, y);
        }
        self.width = width;
        self.active_context = Some((context.clone(), time));
        let (px, py) = self.position;
        if was_tentative {
            return DataEffect::ConfirmOver {
                x: px,
                y: py,
                width: self.width,
            };
        }
        DataEffect::Enter {
            x: px,
            y: py,
            width: self.width,
        }
    }

    fn on_motion(
        &mut self,
        context: &C,
        x: f64,
        y: f64,
        width: f64,
        time: u32,
        has_uri_target: bool,
    ) -> MotionEffect {
        let mut emit_leave_previous = false;
        let mut emit_enter = None;
        let same_context = self
            .active_context
            .as_ref()
            .is_some_and(|(active, _)| active == context);
        if !same_context {
            if self.active_context.is_some() {
                emit_leave_previous = matches!(
                    self.phase,
                    DragPhase::AwaitingData {
                        tentative_entered: true
                    } | DragPhase::Entered
                        | DragPhase::Leaving { had_entered: true }
                );
                self.reset_hover();
            }
            // Start negotiating acceptance immediately when a drag advertises a
            // URI target so lazy Wayland sources (which withhold URI data until
            // release) receive a valid COPY drag status and can deliver `drop`.
            self.phase = DragPhase::AwaitingData {
                tentative_entered: has_uri_target,
            };
            self.generation = self.generation.wrapping_add(1);
            if has_uri_target {
                emit_enter = Some((x, y, width, true));
            }
        } else if let DragPhase::Leaving { had_entered } = self.phase {
            // Same drag re-entered before its idle leave ran: invalidate the
            // scheduled leave regardless of whether URI data has arrived yet.
            self.phase = if self.paths.is_some() {
                DragPhase::Entered
            } else {
                let confirmed_non_file = self.saw_uri_data_for.as_ref() == Some(context);
                DragPhase::AwaitingData {
                    tentative_entered: had_entered && !confirmed_non_file,
                }
            };
            self.generation = self.generation.wrapping_add(1);
        }

        self.position = (x, y);
        self.width = width;
        self.active_context = Some((context.clone(), time));
        let tentative = matches!(
            self.phase,
            DragPhase::AwaitingData {
                tentative_entered: true
            }
        );
        let hovering = tentative || self.phase == DragPhase::Entered;
        if hovering {
            MotionEffect {
                emit_leave_previous,
                emit_enter,
                emit_over: if emit_enter.is_none() {
                    Some((x, y, width, tentative))
                } else {
                    None
                },
                drag_status: self.accepted,
            }
        } else {
            MotionEffect {
                emit_leave_previous,
                emit_enter: None,
                emit_over: None,
                drag_status: None,
            }
        }
    }

    fn on_leave(&mut self, context: &C) -> Option<(u64, bool)> {
        let matches_active = self
            .active_context
            .as_ref()
            .is_some_and(|(active, _)| active == context);
        if !matches_active {
            return None;
        }
        let had_entered = match self.phase {
            DragPhase::Idle => return None,
            DragPhase::AwaitingData { tentative_entered } => tentative_entered,
            DragPhase::Entered => true,
            DragPhase::Leaving { had_entered } => had_entered,
        };
        self.phase = DragPhase::Leaving { had_entered };
        self.generation = self.generation.wrapping_add(1);
        Some((self.generation, had_entered))
    }

    fn on_leave_idle(&mut self, generation: u64, emit_leave: bool) -> bool {
        if self.generation != generation {
            return false;
        }
        if matches!(self.phase, DragPhase::Leaving { .. }) {
            self.reset_hover();
            emit_leave
        } else {
            false
        }
    }

    fn on_drop(
        &mut self,
        context: &C,
        x: f64,
        y: f64,
        width: f64,
        time: u32,
        has_uri_target: bool,
    ) -> DropEffect<C> {
        let matches_active = self
            .active_context
            .as_ref()
            .is_some_and(|(active, _)| active == context);
        if matches_active
            && matches!(
                self.phase,
                DragPhase::Entered | DragPhase::Leaving { had_entered: true }
            )
            && let Some(paths) = self.paths.take()
        {
            self.reset_hover();
            let cancelled_previous = self.pending_drop.take();
            return DropEffect::DropNow {
                paths,
                x,
                y,
                width,
                cancelled_previous,
            };
        }

        // Some Wayland drag sources withhold URI data until drop.
        // Skip drags whose URI data we already inspected and found
        // to be non-local (e.g. a web link dropped into a textarea).
        if self.saw_uri_data_for.as_ref() != Some(context) && has_uri_target {
            self.reset_hover();
            let drop_id = Uuid::new_v4().to_string();
            let cancelled_previous = self.pending_drop.replace(PendingDrop {
                drop_id: drop_id.clone(),
                x,
                y,
                width,
                time,
                context: context.clone(),
            });
            return DropEffect::RequestData {
                drop_id,
                cancelled_previous,
            };
        }

        DropEffect::Unhandled
    }
}

struct DropController {
    app: tauri::AppHandle,
    state: DragState<gdk::DragContext>,
}

impl DropController {
    fn new(app: tauri::AppHandle) -> Self {
        Self {
            app,
            state: DragState::new(),
        }
    }

    fn emit(&self, payload: LinuxFileDrop) {
        if let Err(error) = self.app.emit(EVENT, payload) {
            error!(%error, "forwarding a Linux file drag event to the page");
        }
    }

    fn set_accepted(&mut self, accepted: bool) {
        if let Some((context, time)) = self.state.set_accepted(accepted) {
            let action = if accepted {
                gdk::DragAction::COPY
            } else {
                gdk::DragAction::empty()
            };
            context.drag_status(action, time);
        }
    }
}

thread_local! {
    /// The main web view's GTK3 drag controller, touched only on the GTK main thread.
    static MAIN_CONTROLLER: RefCell<Weak<RefCell<DropController>>> = const { RefCell::new(Weak::new()) };
}

/// Connects GTK3 drag-and-drop listeners to the main window's web view so
/// local file drags reach the page as DOM file drops.
pub fn forward(window: &tauri::WebviewWindow) -> Result<()> {
    let app = window.app_handle().clone();
    window
        .with_webview(move |webview| {
            let view = webview.inner();
            let controller = Rc::new(RefCell::new(DropController::new(app)));
            MAIN_CONTROLLER.with(|slot| {
                *slot.borrow_mut() = Rc::downgrade(&controller);
            });

            {
                let controller = Rc::clone(&controller);
                view.connect_drag_data_received(move |view, context, x, y, data, info, time| {
                    if info != WEBKIT_URI_LIST_INFO && !is_uri_target(data.target()) {
                        return;
                    }
                    let uris: Vec<String> =
                        data.uris().into_iter().map(|uri| uri.to_string()).collect();
                    let paths = local_file_paths(&uris);
                    let fallback_uris = if paths.is_empty() {
                        non_file_uris(&uris)
                    } else {
                        Vec::new()
                    };
                    let width = f64::from(view.allocated_width());

                    let effect = controller.borrow_mut().state.on_data_received(
                        context,
                        paths,
                        fallback_uris,
                        f64::from(x),
                        f64::from(y),
                        width,
                        time,
                    );
                    match effect {
                        DataEffect::None => {}
                        DataEffect::LeaveTentative => {
                            controller.borrow().emit(LinuxFileDrop::Leave);
                        }
                        DataEffect::ConfirmOver { x, y, width } => {
                            controller.borrow().emit(LinuxFileDrop::Over {
                                x,
                                y,
                                width,
                                tentative: false,
                            });
                        }
                        DataEffect::Enter { x, y, width } => {
                            controller.borrow().emit(LinuxFileDrop::Enter {
                                x,
                                y,
                                width,
                                tentative: false,
                            });
                        }
                        DataEffect::FinishPending {
                            drop_id,
                            context,
                            time,
                            x,
                            y,
                            width,
                            paths,
                            fallback_uris,
                        } => {
                            let success = !paths.is_empty() || !fallback_uris.is_empty();
                            context.drag_finish(success, false, time);
                            if !paths.is_empty() {
                                let app = controller.borrow().app.clone();
                                emit_drop_immediately(&app, Some(drop_id), paths, x, y, width);
                            } else {
                                controller.borrow().emit(LinuxFileDrop::DropCancel {
                                    drop_id,
                                    fallback_uris,
                                });
                            }
                        }
                    }
                });
            }

            {
                let controller = Rc::clone(&controller);
                view.connect_drag_motion(move |view, context, x, y, time| {
                    let width = f64::from(view.allocated_width());
                    let has_uri_target = preferred_uri_target(context).is_some();
                    let effect = controller.borrow_mut().state.on_motion(
                        context,
                        f64::from(x),
                        f64::from(y),
                        width,
                        time,
                        has_uri_target,
                    );
                    if effect.emit_leave_previous {
                        controller.borrow().emit(LinuxFileDrop::Leave);
                    }
                    if let Some(accepted) = effect.drag_status {
                        let action = if accepted {
                            gdk::DragAction::COPY
                        } else {
                            gdk::DragAction::empty()
                        };
                        context.drag_status(action, time);
                    }
                    if let Some((px, py, width, tentative)) = effect.emit_enter {
                        controller.borrow().emit(LinuxFileDrop::Enter {
                            x: px,
                            y: py,
                            width,
                            tentative,
                        });
                    } else if let Some((px, py, width, tentative)) = effect.emit_over {
                        controller.borrow().emit(LinuxFileDrop::Over {
                            x: px,
                            y: py,
                            width,
                            tentative,
                        });
                    }
                    false
                });
            }

            {
                let controller = Rc::clone(&controller);
                view.connect_drag_leave(move |_, context, _| {
                    let Some((generation, emit_leave)) =
                        controller.borrow_mut().state.on_leave(context)
                    else {
                        return;
                    };
                    let controller = Rc::clone(&controller);
                    glib::idle_add_local_once(move || {
                        let should_emit = controller
                            .borrow_mut()
                            .state
                            .on_leave_idle(generation, emit_leave);
                        if should_emit {
                            controller.borrow().emit(LinuxFileDrop::Leave);
                        }
                    });
                });
            }

            {
                let controller = Rc::clone(&controller);
                view.connect_drag_drop(move |view, context, x, y, time| {
                    let width = f64::from(view.allocated_width());
                    let target = preferred_uri_target(context);
                    let effect = controller.borrow_mut().state.on_drop(
                        context,
                        f64::from(x),
                        f64::from(y),
                        width,
                        time,
                        target.is_some(),
                    );
                    match effect {
                        DropEffect::DropNow {
                            paths,
                            x,
                            y,
                            width,
                            cancelled_previous,
                        } => {
                            if let Some(old) = cancelled_previous {
                                old.context.drag_finish(false, false, old.time);
                                controller.borrow().emit(LinuxFileDrop::DropCancel {
                                    drop_id: old.drop_id,
                                    fallback_uris: Vec::new(),
                                });
                            }
                            let app = controller.borrow().app.clone();
                            // Returning `true` stops WebKitGTK's `connect_after` drop handler,
                            // so this bridge owns finishing the GTK drag context unconditionally.
                            context.drag_finish(true, false, time);
                            emit_drop_immediately(&app, None, paths, x, y, width);
                            true
                        }
                        DropEffect::RequestData {
                            drop_id,
                            cancelled_previous,
                        } => {
                            if let Some(target) = target {
                                if let Some(old) = cancelled_previous {
                                    old.context.drag_finish(false, false, old.time);
                                    controller.borrow().emit(LinuxFileDrop::DropCancel {
                                        drop_id: old.drop_id,
                                        fallback_uris: Vec::new(),
                                    });
                                }
                                // Notify the page before starting async URI retrieval so it
                                // captures the drop recipient and tracks a pending batch now.
                                controller.borrow().emit(LinuxFileDrop::DropStart {
                                    drop_id,
                                    x: f64::from(x),
                                    y: f64::from(y),
                                    width,
                                });
                                view.drag_get_data(context, &target, time);
                                true
                            } else {
                                false
                            }
                        }
                        DropEffect::Unhandled => false,
                    }
                });
            }
        })
        .context("Reaching the main webview to forward Linux file drops")
}

/// Updates the active GTK3 drag context's status to match whether the element
/// under the pointer accepts dropped files.
#[tauri::command]
pub fn set_linux_file_drop_accepted(
    window: tauri::WebviewWindow,
    accepted: bool,
) -> std::result::Result<(), String> {
    window
        .with_webview(move |_| {
            MAIN_CONTROLLER.with(|slot| {
                if let Some(controller) = slot.borrow().upgrade() {
                    controller.borrow_mut().set_accepted(accepted);
                }
            });
        })
        .map_err(|error| error.to_string())
}

/// Reads one dropped local file authorized by `token` on a blocking thread and
/// returns a tagged binary frame (`[TAG_SKIPPED]` for non-regular files such as
/// directories, or `[TAG_FILE][u16 BE mime len][mime utf8][file bytes]`).
#[tauri::command]
pub async fn read_dropped_file(
    token: String,
    index: usize,
    dropped: tauri::State<'_, DroppedFiles>,
) -> std::result::Result<tauri::ipc::Response, String> {
    let path = dropped
        .path_at(&token, index)
        .ok_or_else(|| "Dropped file token is missing or expired".to_owned())?;
    let payload = tokio::task::spawn_blocking(move || read_dropped_payload(&path))
        .await
        .map_err(|error| format!("Reading dropped file: {error}"))?
        .map_err(|error| format!("{error:#}"))?;
    Ok(tauri::ipc::Response::new(payload))
}

/// Releases a one-time drop token once the page finishes reading or refuses it.
#[tauri::command]
pub fn discard_dropped_files(token: String, dropped: tauri::State<'_, DroppedFiles>) {
    dropped.discard(&token);
}

/// Mints a one-time drop token and emits `LinuxFileDrop::Drop` immediately
/// using pure in-memory path metadata (no disk I/O), so the page captures the
/// recipient thread and registers pending uploads synchronously before any
/// filesystem stat/open/read work runs.
fn emit_drop_immediately(
    app: &tauri::AppHandle,
    drop_id: Option<String>,
    paths: Vec<PathBuf>,
    x: f64,
    y: f64,
    width: f64,
) {
    if paths.is_empty() {
        let fallback = match drop_id {
            Some(drop_id) => LinuxFileDrop::DropCancel {
                drop_id,
                fallback_uris: Vec::new(),
            },
            None => LinuxFileDrop::Leave,
        };
        let _ = app.emit(EVENT, fallback);
        return;
    }
    let files = metadata_from_paths(&paths);
    let token = app.state::<DroppedFiles>().insert(paths);
    if let Err(error) = app.emit(
        EVENT,
        LinuxFileDrop::Drop {
            drop_id,
            x,
            y,
            width,
            token: token.clone(),
            files,
        },
    ) {
        error!(%error, "delivering dropped Linux files to the page");
        app.state::<DroppedFiles>().discard(&token);
    }
}

fn is_uri_target(atom: gdk::Atom) -> bool {
    let name = atom.name();
    matches!(
        name.as_str(),
        "text/uri-list" | "application/vnd.portal.filetransfer"
    )
}

fn preferred_uri_target(context: &gdk::DragContext) -> Option<gdk::Atom> {
    let targets = context.list_targets();
    targets
        .iter()
        .find(|atom| atom.name().as_str() == "text/uri-list")
        .or_else(|| {
            targets
                .iter()
                .find(|atom| atom.name().as_str() == "application/vnd.portal.filetransfer")
        })
        .cloned()
}

/// Extracts local filesystem paths from `file://` URIs, skipping web links
/// and remote-host file URIs.
fn local_file_paths(uris: &[String]) -> Vec<PathBuf> {
    uris.iter()
        .filter_map(|uri| {
            let trimmed = uri.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                return None;
            }
            let (path, hostname) = glib::filename_from_uri(trimmed).ok()?;
            let is_local = hostname
                .as_deref()
                .is_none_or(|host| host.is_empty() || host.eq_ignore_ascii_case("localhost"));
            if !is_local || path.as_os_str().is_empty() {
                return None;
            }
            Some(path)
        })
        .collect()
}

/// Extracts non-`file://` URIs (such as `https://...` links) from a URI list
/// so a delayed link drop into a text field is preserved instead of swallowed.
fn non_file_uris(uris: &[String]) -> Vec<String> {
    uris.iter()
        .filter_map(|uri| {
            let trimmed = uri.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('#')
                || glib::filename_from_uri(trimmed).is_ok()
            {
                return None;
            }
            Some(trimmed.to_owned())
        })
        .collect()
}

/// Builds initial display names and extension-based media types purely in
/// memory without touching the filesystem.
fn metadata_from_paths(paths: &[PathBuf]) -> Vec<DroppedFileMeta> {
    paths
        .iter()
        .map(|path| DroppedFileMeta {
            name: path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| "file".to_owned()),
            media_type: media_type_from_extension(path)
                .unwrap_or("application/octet-stream")
                .to_owned(),
        })
        .collect()
}

/// Reads a dropped path on a blocking thread and encodes the tagged binary
/// frame (`TAG_SKIPPED` for directories / non-regular entries, `TAG_FILE` with
/// resolved media type and bytes for regular files up to `ATTACHMENT_LIMIT`).
fn read_dropped_payload(path: &Path) -> Result<Vec<u8>> {
    let meta = fs_err::metadata(path)?;
    if !meta.is_file() {
        return Ok(vec![TAG_SKIPPED]);
    }
    if meta.len() > ATTACHMENT_LIMIT as u64 {
        anyhow::bail!("Attachment exceeds 20 MiB");
    }
    let file = fs_err::File::open(path)?;
    let opened_meta = file.metadata()?;
    if !opened_meta.is_file() {
        return Ok(vec![TAG_SKIPPED]);
    }
    let mut bytes = Vec::new();
    file.take((ATTACHMENT_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Reading dropped file {}", path.display()))?;
    if bytes.len() > ATTACHMENT_LIMIT {
        anyhow::bail!("Attachment exceeds 20 MiB");
    }
    let media_type = media_type_from_extension(path)
        .or_else(|| sniff_image_type(&bytes))
        .unwrap_or("application/octet-stream");
    Ok(encode_file_payload(media_type, &bytes))
}

fn encode_file_payload(media_type: &str, bytes: &[u8]) -> Vec<u8> {
    let mime_bytes = media_type.as_bytes();
    let mime_len = u16::try_from(mime_bytes.len()).unwrap_or(0);
    let mut out = Vec::with_capacity(1 + 2 + usize::from(mime_len) + bytes.len());
    out.push(TAG_FILE);
    out.extend_from_slice(&mime_len.to_be_bytes());
    out.extend_from_slice(&mime_bytes[..usize::from(mime_len)]);
    out.extend_from_slice(bytes);
    out
}

fn media_type_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)?;
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        "bmp" => Some("image/bmp"),
        "ico" => Some("image/x-icon"),
        "pdf" => Some("application/pdf"),
        "json" => Some("application/json"),
        "csv" => Some("text/csv"),
        "txt" | "log" => Some("text/plain"),
        "md" | "markdown" => Some("text/markdown"),
        "html" | "htm" => Some("text/html"),
        "css" => Some("text/css"),
        "xml" => Some("application/xml"),
        "yaml" | "yml" => Some("application/yaml"),
        "toml" => Some("application/toml"),
        "zip" => Some("application/zip"),
        "gz" => Some("application/gzip"),
        "tar" => Some("application/x-tar"),
        "mp4" => Some("video/mp4"),
        "webm" => Some("video/webm"),
        "mp3" => Some("audio/mpeg"),
        "wav" => Some("audio/wav"),
        _ => None,
    }
}

fn sniff_image_type(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if head.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_payload(payload: &[u8]) -> Option<(String, Vec<u8>)> {
        match *payload.first()? {
            TAG_SKIPPED => None,
            TAG_FILE => {
                let len = usize::from(u16::from_be_bytes([payload[1], payload[2]]));
                let mime = std::str::from_utf8(&payload[3..3 + len]).ok()?.to_owned();
                Some((mime, payload[3 + len..].to_vec()))
            }
            other => panic!("unexpected tag {other}"),
        }
    }

    #[test]
    fn parses_local_file_uris_and_skips_links_and_remote_hosts() {
        let uris = vec![
            "file:///home/ada/Screenshot%20From%202026-12-05%2019-21-57.png".to_owned(),
            "file://localhost/tmp/caf%C3%A9.txt".to_owned(),
            "https://example.com/docs".to_owned(),
            "file://other-host/share/secret.txt".to_owned(),
            "# comment".to_owned(),
            "".to_owned(),
        ];
        assert_eq!(
            local_file_paths(&uris),
            vec![
                PathBuf::from("/home/ada/Screenshot From 2026-12-05 19-21-57.png"),
                PathBuf::from("/tmp/café.txt"),
            ]
        );
    }

    #[test]
    fn derives_initial_metadata_without_touching_disk() {
        let paths = vec![
            PathBuf::from("/nonexistent/shot.PNG"),
            PathBuf::from("/nonexistent/notes.txt"),
            PathBuf::from("/nonexistent/extensionless"),
        ];
        assert_eq!(
            metadata_from_paths(&paths),
            vec![
                DroppedFileMeta {
                    name: "shot.PNG".to_owned(),
                    media_type: "image/png".to_owned(),
                },
                DroppedFileMeta {
                    name: "notes.txt".to_owned(),
                    media_type: "text/plain".to_owned(),
                },
                DroppedFileMeta {
                    name: "extensionless".to_owned(),
                    media_type: "application/octet-stream".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn reads_bounded_payloads_skips_directories_sniffs_images_and_rejects_oversized() {
        let dir = tempfile::tempdir().expect("temp dir");
        let subdir = dir.path().join("folder");
        fs_err::create_dir(&subdir).expect("subdir");
        assert_eq!(
            decode_payload(&read_dropped_payload(&subdir).expect("dir skipped")),
            None
        );

        let small = dir.path().join("small.txt");
        fs_err::write(&small, b"hello world").expect("small");
        assert_eq!(
            decode_payload(&read_dropped_payload(&small).expect("read small")),
            Some(("text/plain".to_owned(), b"hello world".to_vec()))
        );

        let empty = dir.path().join("empty.txt");
        fs_err::write(&empty, b"").expect("empty");
        assert_eq!(
            decode_payload(&read_dropped_payload(&empty).expect("read empty")),
            Some(("text/plain".to_owned(), Vec::new()))
        );

        let sniffed = dir.path().join("extensionless");
        fs_err::write(&sniffed, b"GIF89a\x01\x00").expect("gif");
        assert_eq!(
            decode_payload(&read_dropped_payload(&sniffed).expect("read gif")),
            Some(("image/gif".to_owned(), b"GIF89a\x01\x00".to_vec()))
        );

        let huge = dir.path().join("huge.bin");
        let file = fs_err::File::create(&huge).expect("huge");
        file.set_len((ATTACHMENT_LIMIT + 1) as u64)
            .expect("set_len");
        let error = read_dropped_payload(&huge).expect_err("oversized rejected");
        assert!(error.to_string().contains("20 MiB"), "{error}");
    }

    #[test]
    fn dropped_file_tokens_are_bounded_and_discardable() {
        let store = DroppedFiles::default();
        let mut tokens = Vec::new();
        for i in 0..=MAX_PENDING_DROPS {
            tokens.push(store.insert(vec![PathBuf::from(format!("/tmp/file-{i}.txt"))]));
        }
        // The oldest token was evicted when MAX_PENDING_DROPS was exceeded.
        assert_eq!(store.path_at(&tokens[0], 0), None);
        let latest = tokens.last().expect("latest");
        assert_eq!(
            store.path_at(latest, 0),
            Some(PathBuf::from(format!("/tmp/file-{MAX_PENDING_DROPS}.txt")))
        );
        store.discard(latest);
        assert_eq!(store.path_at(latest, 0), None);
    }

    #[test]
    fn serializes_events_with_expected_wire_shape() {
        let drop = LinuxFileDrop::Drop {
            drop_id: None,
            x: 120.0,
            y: 240.0,
            width: 1440.0,
            token: "tok".to_owned(),
            files: vec![DroppedFileMeta {
                name: "a.png".to_owned(),
                media_type: "image/png".to_owned(),
            }],
        };
        assert_eq!(
            serde_json::to_value(drop).expect("serialize"),
            serde_json::json!({
                "phase": "drop",
                "x": 120.0,
                "y": 240.0,
                "width": 1440.0,
                "token": "tok",
                "files": [{ "name": "a.png", "mediaType": "image/png" }],
            })
        );
        let start = LinuxFileDrop::DropStart {
            drop_id: "d1".to_owned(),
            x: 10.0,
            y: 20.0,
            width: 800.0,
        };
        assert_eq!(
            serde_json::to_value(start).expect("serialize start"),
            serde_json::json!({
                "phase": "drop_start",
                "dropId": "d1",
                "x": 10.0,
                "y": 20.0,
                "width": 800.0,
            })
        );
        let cancel = LinuxFileDrop::DropCancel {
            drop_id: "d1".to_owned(),
            fallback_uris: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(cancel).expect("serialize cancel"),
            serde_json::json!({
                "phase": "drop_cancel",
                "dropId": "d1",
            })
        );
        let cancel_with_url = LinuxFileDrop::DropCancel {
            drop_id: "d2".to_owned(),
            fallback_uris: vec!["https://example.com".to_owned()],
        };
        assert_eq!(
            serde_json::to_value(cancel_with_url).expect("serialize cancel with url"),
            serde_json::json!({
                "phase": "drop_cancel",
                "dropId": "d2",
                "fallbackUris": ["https://example.com"],
            })
        );
    }

    #[test]
    fn negotiates_acceptance_before_lazy_uri_data_and_preserves_delayed_url_drops() {
        let mut state = DragState::<u32>::new();
        let drag = 42;

        // First motion with a URI target emits tentative Enter immediately,
        // before any URI data arrives from a lazy Wayland source.
        let m1 = state.on_motion(&drag, 300.0, 200.0, 1000.0, 10, true);
        assert_eq!(m1.emit_enter, Some((300.0, 200.0, 1000.0, true)));
        assert_eq!(m1.emit_over, None);
        assert_eq!(
            state.phase,
            DragPhase::AwaitingData {
                tentative_entered: true
            }
        );

        // Frontend reports drop-zone acceptance before data arrives: Rust must
        // update drag_status on the active context so GTK/Wayland permits drop.
        assert_eq!(state.set_accepted(true), Some((drag, 10)));
        let m2 = state.on_motion(&drag, 310.0, 205.0, 1000.0, 11, true);
        assert_eq!(m2.emit_enter, None);
        assert_eq!(m2.emit_over, Some((310.0, 205.0, 1000.0, true)));
        assert_eq!(m2.drag_status, Some(true));

        // Release while still awaiting URI data enters RequestData.
        let drop_id = match state.on_drop(&drag, 310.0, 205.0, 1000.0, 12, true) {
            DropEffect::RequestData {
                drop_id,
                cancelled_previous,
            } => {
                assert_eq!(cancelled_previous, None);
                drop_id
            }
            other => panic!("expected RequestData, got {other:?}"),
        };

        // Delayed URI reply carries an HTTPS URL (not a local file): FinishPending
        // preserves fallback_uris so a text field still receives the link.
        let uris = vec!["https://example.com/docs".to_owned()];
        assert_eq!(local_file_paths(&uris), Vec::<PathBuf>::new());
        assert_eq!(non_file_uris(&uris), vec!["https://example.com/docs"]);
        assert_eq!(
            state.on_data_received(
                &drag,
                local_file_paths(&uris),
                non_file_uris(&uris),
                0.0,
                0.0,
                1000.0,
                13,
            ),
            DataEffect::FinishPending {
                drop_id,
                context: drag,
                time: 12,
                x: 310.0,
                y: 205.0,
                width: 1000.0,
                paths: Vec::new(),
                fallback_uris: vec!["https://example.com/docs".to_owned()],
            }
        );
    }

    #[test]
    fn eager_non_file_url_clears_tentative_hover_and_leaves_drop_to_webkit() {
        let mut state = DragState::<u32>::new();
        let drag = 99;
        let m1 = state.on_motion(&drag, 200.0, 150.0, 1000.0, 1, true);
        assert_eq!(m1.emit_enter, Some((200.0, 150.0, 1000.0, true)));
        assert_eq!(
            state.on_data_received(
                &drag,
                Vec::new(),
                vec!["https://example.com".to_owned()],
                0.0,
                0.0,
                1000.0,
                2,
            ),
            DataEffect::LeaveTentative
        );
        assert_eq!(
            state.phase,
            DragPhase::AwaitingData {
                tentative_entered: false
            }
        );
        assert_eq!(
            state.on_drop(&drag, 200.0, 150.0, 1000.0, 3, true),
            DropEffect::Unhandled
        );
    }

    #[test]
    fn leaving_before_initial_uri_reply_blocks_stale_entry_and_preserves_reentry() {
        // Sequence 1: motion(A) -> leave(A) -> data(A) before idle must NOT revive Entered
        // and must NOT invalidate the scheduled cleanup.
        let mut state = DragState::<u32>::new();
        let ctx_a = 1;
        state.on_motion(&ctx_a, 100.0, 200.0, 1000.0, 10, false);
        let (leave_gen, emit_leave) = state.on_leave(&ctx_a).expect("leave scheduled");
        assert!(!emit_leave);
        assert_eq!(
            state.on_data_received(
                &ctx_a,
                vec![PathBuf::from("/tmp/a.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                11,
            ),
            DataEffect::None
        );
        assert_eq!(state.phase, DragPhase::Leaving { had_entered: false });
        assert!(!state.on_leave_idle(leave_gen, emit_leave));
        assert_eq!(state.phase, DragPhase::Idle);
        assert_eq!(state.active_context, None);

        // Sequence 2: motion(A) -> leave(A) -> motion(A) -> old leave-idle before any URI reply
        // must keep A active and accept A's subsequent URI reply.
        state.on_motion(&ctx_a, 100.0, 200.0, 1000.0, 20, false);
        let (stale_gen, stale_emit) = state.on_leave(&ctx_a).expect("leave scheduled");
        assert!(!stale_emit);
        state.on_motion(&ctx_a, 110.0, 210.0, 1000.0, 21, false);
        assert!(!state.on_leave_idle(stale_gen, stale_emit));
        assert_eq!(
            state.phase,
            DragPhase::AwaitingData {
                tentative_entered: false
            }
        );
        assert_eq!(state.active_context, Some((ctx_a, 21)));
        assert_eq!(
            state.on_data_received(
                &ctx_a,
                vec![PathBuf::from("/tmp/a.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                22,
            ),
            DataEffect::Enter {
                x: 110.0,
                y: 210.0,
                width: 1000.0,
            }
        );
    }

    #[test]
    fn delayed_data_after_leave_or_reset_never_revives_entered() {
        let mut state = DragState::<u32>::new();
        let ctx_a = 1;
        state.on_motion(&ctx_a, 100.0, 200.0, 1000.0, 10, false);
        let (generation, emit_leave) = state.on_leave(&ctx_a).expect("leave scheduled");
        assert!(!emit_leave);
        assert!(!state.on_leave_idle(generation, emit_leave));

        // Stale URI reply for drag A arrives after leave/reset.
        assert_eq!(
            state.on_data_received(
                &ctx_a,
                vec![PathBuf::from("/tmp/a.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                11,
            ),
            DataEffect::None
        );
        assert_eq!(state.phase, DragPhase::Idle);
        assert_eq!(state.paths, None);

        // Even while Leaving (before idle fires), stale URI data must not revive Entered.
        state.on_motion(&ctx_a, 100.0, 200.0, 1000.0, 20, false);
        assert_eq!(
            state.on_data_received(
                &ctx_a,
                vec![PathBuf::from("/tmp/a.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                21,
            ),
            DataEffect::Enter {
                x: 100.0,
                y: 200.0,
                width: 1000.0,
            }
        );
        let (gen2, emit_leave2) = state.on_leave(&ctx_a).expect("leave");
        assert!(emit_leave2);
        assert_eq!(
            state.on_data_received(
                &ctx_a,
                vec![PathBuf::from("/tmp/stale.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                22,
            ),
            DataEffect::None
        );
        assert!(state.on_leave_idle(gen2, emit_leave2));
        assert_eq!(state.phase, DragPhase::Idle);
    }

    #[test]
    fn stale_drag_a_callbacks_never_hijack_drag_b_hover_or_pending_drop() {
        let mut state = DragState::<u32>::new();
        let drag_a = 1;
        let drag_b = 2;

        // Drag A hovers, then Drag B takes over before Drag A's leave idle runs.
        state.on_motion(&drag_a, 50.0, 50.0, 1000.0, 1, true);
        state.on_data_received(
            &drag_a,
            vec![PathBuf::from("/tmp/a.png")],
            Vec::new(),
            0.0,
            0.0,
            1000.0,
            2,
        );
        let motion_b = state.on_motion(&drag_b, 300.0, 300.0, 1000.0, 3, true);
        assert!(motion_b.emit_leave_previous);
        assert_eq!(motion_b.emit_enter, Some((300.0, 300.0, 1000.0, true)));

        // Late drag-leave and drag-data-received for Drag A must not touch Drag B.
        assert_eq!(state.on_leave(&drag_a), None);
        assert_eq!(
            state.on_data_received(
                &drag_a,
                vec![PathBuf::from("/tmp/a2.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                4,
            ),
            DataEffect::None
        );
        assert_eq!(
            state.phase,
            DragPhase::AwaitingData {
                tentative_entered: true
            }
        );

        // Drag B drops lazily (withheld URI data until drop).
        let drop_id = match state.on_drop(&drag_b, 300.0, 300.0, 1000.0, 5, true) {
            DropEffect::RequestData {
                drop_id,
                cancelled_previous,
            } => {
                assert_eq!(cancelled_previous, None);
                drop_id
            }
            other => panic!("expected RequestData, got {other:?}"),
        };
        // Late callback for Drag A must NOT consume Drag B's pending_drop.
        assert_eq!(
            state.on_data_received(
                &drag_a,
                vec![PathBuf::from("/tmp/a3.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                6,
            ),
            DataEffect::None
        );
        // Drag B's own URI callback completes Drag B's pending_drop.
        assert_eq!(
            state.on_data_received(
                &drag_b,
                vec![PathBuf::from("/tmp/b.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                7,
            ),
            DataEffect::FinishPending {
                drop_id,
                context: drag_b,
                time: 5,
                x: 300.0,
                y: 300.0,
                width: 1000.0,
                paths: vec![PathBuf::from("/tmp/b.png")],
                fallback_uris: Vec::new(),
            }
        );
    }

    #[test]
    fn accepted_copy_drop_emits_drop_now_and_clears_state() {
        let mut state = DragState::<u32>::new();
        let drag = 7;
        let m1 = state.on_motion(&drag, 400.0, 250.0, 1200.0, 100, true);
        assert_eq!(m1.emit_enter, Some((400.0, 250.0, 1200.0, true)));
        assert_eq!(
            state.on_data_received(
                &drag,
                vec![PathBuf::from("/tmp/shot.png")],
                Vec::new(),
                0.0,
                0.0,
                1200.0,
                101,
            ),
            DataEffect::ConfirmOver {
                x: 400.0,
                y: 250.0,
                width: 1200.0,
            }
        );
        assert_eq!(state.set_accepted(true), Some((drag, 101)));
        let (generation, emit_leave) = state.on_leave(&drag).expect("pre-drop leave");
        assert!(emit_leave);
        assert_eq!(
            state.on_drop(&drag, 400.0, 250.0, 1200.0, 102, true),
            DropEffect::DropNow {
                paths: vec![PathBuf::from("/tmp/shot.png")],
                x: 400.0,
                y: 250.0,
                width: 1200.0,
                cancelled_previous: None,
            }
        );
        // The pre-drop idle leave is now stale and must not emit Leave.
        assert!(!state.on_leave_idle(generation, emit_leave));
        assert_eq!(state.phase, DragPhase::Idle);
    }

    #[test]
    fn superseding_pending_drop_returns_old_context_and_ignores_its_late_callback() {
        let mut state = DragState::<u32>::new();
        let drag_a = 10;
        let drag_b = 20;

        let drop_a = match state.on_drop(&drag_a, 100.0, 100.0, 1000.0, 50, true) {
            DropEffect::RequestData {
                drop_id,
                cancelled_previous,
            } => {
                assert_eq!(cancelled_previous, None);
                drop_id
            }
            other => panic!("expected RequestData for drag A, got {other:?}"),
        };

        let drop_b = match state.on_drop(&drag_b, 200.0, 200.0, 1000.0, 60, true) {
            DropEffect::RequestData {
                drop_id,
                cancelled_previous,
            } => {
                let old = cancelled_previous.expect("superseded pending drop A");
                assert_eq!(old.drop_id, drop_a);
                assert_eq!(old.context, drag_a);
                assert_eq!(old.time, 50);
                drop_id
            }
            other => panic!("expected RequestData for drag B, got {other:?}"),
        };

        // Late URI callback for superseded drag A must not complete anything again.
        assert_eq!(
            state.on_data_received(
                &drag_a,
                vec![PathBuf::from("/tmp/a.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                61,
            ),
            DataEffect::None
        );

        // Drag B still completes cleanly with its own drop_id and context.
        assert_eq!(
            state.on_data_received(
                &drag_b,
                vec![PathBuf::from("/tmp/b.png")],
                Vec::new(),
                0.0,
                0.0,
                1000.0,
                62,
            ),
            DataEffect::FinishPending {
                drop_id: drop_b,
                context: drag_b,
                time: 60,
                x: 200.0,
                y: 200.0,
                width: 1000.0,
                paths: vec![PathBuf::from("/tmp/b.png")],
                fallback_uris: Vec::new(),
            }
        );
    }
}
