//! Keeps Linux WebKitGTK's viewport and backing store synchronized with the
//! enclosing GTK window across sleep/resume, display/monitor changes, scale
//! factor transitions, hide/show remaps, and discrete window state changes.
//!
//! On Linux (especially Wayland with `decorations(false)`), `tao` does not
//! emit `ScaleFactorChanged` and WebKitGTK's out-of-process `DrawingAreaProxy`
//! / DMA-BUF backing store can retain a stale viewport size or device scale
//! factor after suspend/resume or output reconfiguration, clipping content at
//! the right and bottom edges. Moreover, `WebKitWebViewBase::size_allocate`
//! short-circuits when `m_size == size`, so a plain `queue_resize()` is a
//! no-op once GTK's own allocation already matches the new window size.
//!
//! To force WebKitGTK to flush a fresh `UpdateBackingStoreState` (current
//! logical size and `deviceScaleFactor`) without resizing the compositor
//! window or crossing width-based responsive breakpoints, we briefly allocate
//! the web view 1 px shorter using the container's settled dimensions at the
//! web view's own origin and restore the full dimensions on the next frame.

/// Minimum increase in `CLOCK_BOOTTIME - CLOCK_MONOTONIC` (i.e. kernel suspend
/// duration) treated as a system sleep/wake cycle rather than clock-read jitter.
const WAKE_SUSPEND_THRESHOLD_NS: i128 = 1_000_000_000;

/// Coalescing delay after GTK/Wayland geometry or display events so bursts of
/// configure/monitor notifications settle into a single resync pass.
#[cfg(target_os = "linux")]
const SETTLE_DELAY: std::time::Duration = std::time::Duration::from_millis(120);

/// One-frame hold between the 1 px webview allocation nudge and restoring the
/// full container allocation so WebKitGTK's main-loop state-update timer
/// dispatches `UpdateBackingStoreState` before the restore arrives.
#[cfg(target_os = "linux")]
const RESTORE_DELAY: std::time::Duration = std::time::Duration::from_millis(20);

/// Low-frequency poll interval (GLib second-granularity coalesced timer) for
/// detecting system suspend/resume even when the window remains mapped,
/// focused, and geometrically unchanged across wake.
#[cfg(target_os = "linux")]
const WAKE_POLL_INTERVAL_SECS: u32 = 2;

/// Tracks cumulative kernel suspend time (`CLOCK_BOOTTIME - CLOCK_MONOTONIC`)
/// to detect system sleep/wake without wall-clock/NTP false positives.
#[derive(Debug, Default)]
struct WakeDetector {
    last_suspend_offset_ns: Option<i128>,
}

impl WakeDetector {
    /// Records a `(boottime_ns, monotonic_ns)` clock sample and returns `true`
    /// when the system spent at least `WAKE_SUSPEND_THRESHOLD_NS` suspended
    /// since the previous sample.
    fn observe(&mut self, boottime_ns: i128, monotonic_ns: i128) -> bool {
        let offset = boottime_ns.saturating_sub(monotonic_ns);
        let woke = self
            .last_suspend_offset_ns
            .is_some_and(|prev| offset.saturating_sub(prev) >= WAKE_SUSPEND_THRESHOLD_NS);
        self.last_suspend_offset_ns = Some(offset);
        woke
    }
}

/// Logical dimensions in GTK widget coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Size {
    width: i32,
    height: i32,
}

/// Logical rectangle in a widget's own allocation coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

impl Rect {
    fn size(self) -> Size {
        Size {
            width: self.width,
            height: self.height,
        }
    }
}

/// Action to take once GTK geometry events have settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResyncAction {
    /// Window is hidden/unmapped, degenerate, or already synchronized.
    None,
    /// GTK's webview allocation size diverged from its container; re-allocate
    /// to the container's dimensions at the webview's own `(x, y)` origin.
    Allocate(Rect),
    /// Briefly allocate `height - 1` (at the webview's own origin, preserving
    /// width so horizontal layout breakpoints never flash) and restore via
    /// `queue_resize()` so WebKitGTK flushes `UpdateBackingStoreState`.
    NudgeAndResize(Rect),
}

fn target_rect(container: Size, webview: Rect) -> Rect {
    Rect {
        x: webview.x,
        y: webview.y,
        width: container.width,
        height: container.height,
    }
}

fn decide_resync(
    container: Size,
    webview: Rect,
    force_nudge: bool,
    visible_and_mapped: bool,
) -> ResyncAction {
    if !visible_and_mapped || container.width <= 1 || container.height <= 1 {
        return ResyncAction::None;
    }
    let target = target_rect(container, webview);
    if force_nudge {
        return ResyncAction::NudgeAndResize(Rect {
            height: target.height - 1,
            ..target
        });
    }
    if webview.size() != container {
        return ResyncAction::Allocate(target);
    }
    ResyncAction::None
}

/// Coalesces rapid GTK/Wayland triggers and prevents re-entrant nudging while
/// a 1 px nudge is awaiting its restore pass.
#[derive(Debug, Default)]
struct ResyncCoalescer {
    pending_nudge: bool,
    restoring: bool,
    reschedule_after_restore: bool,
}

impl ResyncCoalescer {
    /// Records an incoming trigger. Returns `true` if the caller should (re)arm
    /// the settle timer now; returns `false` if a restore pass is in flight
    /// (in which case the resync is deferred until restore finishes).
    fn record_trigger(&mut self, force_nudge: bool) -> bool {
        self.pending_nudge |= force_nudge;
        if self.restoring {
            self.reschedule_after_restore = true;
            return false;
        }
        true
    }

    /// Evaluates what to do when the settle timer fires. Preserves
    /// `pending_nudge` if the window is currently hidden/unmapped so the nudge
    /// still runs once the window becomes visible again.
    fn settle(&mut self, container: Size, webview: Rect, visible_and_mapped: bool) -> ResyncAction {
        if self.restoring {
            self.reschedule_after_restore = true;
            return ResyncAction::None;
        }
        if !visible_and_mapped || container.width <= 1 || container.height <= 1 {
            return ResyncAction::None;
        }
        let action = decide_resync(container, webview, self.pending_nudge, true);
        self.pending_nudge = false;
        if matches!(action, ResyncAction::NudgeAndResize(_)) {
            self.restoring = true;
        }
        action
    }

    /// Completes an in-flight restore pass. Returns `true` if another trigger
    /// arrived while restoring and a fresh settle pass should be scheduled.
    fn finish_restore(&mut self) -> bool {
        self.restoring = false;
        std::mem::take(&mut self.reschedule_after_restore)
    }
}

/// Combines suspend/wake clock detection with resync coalescing so periodic
/// wake polling and GTK window callbacks share one state machine.
#[derive(Debug, Default)]
struct ResyncPolicy {
    wake: WakeDetector,
    coalescer: ResyncCoalescer,
}

impl ResyncPolicy {
    fn observe_clock(&mut self, boottime_ns: i128, monotonic_ns: i128) -> bool {
        self.wake.observe(boottime_ns, monotonic_ns)
    }

    /// Samples `(boottime_ns, monotonic_ns)` on the independent wake timer.
    /// Returns `true` when suspend time elapsed and a settle pass should be
    /// armed without waiting for any window event.
    fn on_wake_poll(&mut self, boottime_ns: i128, monotonic_ns: i128) -> bool {
        self.wake.observe(boottime_ns, monotonic_ns) && self.record_trigger(true)
    }

    fn record_trigger(&mut self, force_nudge: bool) -> bool {
        self.coalescer.record_trigger(force_nudge)
    }

    fn settle(&mut self, container: Size, webview: Rect, visible_and_mapped: bool) -> ResyncAction {
        self.coalescer
            .settle(container, webview, visible_and_mapped)
    }

    fn finish_restore(&mut self) -> bool {
        self.coalescer.finish_restore()
    }
}

/// Discrete GTK window-state transitions that warrant a WebKitGTK resync.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WindowStateFlags {
    iconified: bool,
    maximized: bool,
    fullscreen: bool,
    tiled: bool,
}

fn window_state_needs_resync(changed: WindowStateFlags, new_state: WindowStateFlags) -> bool {
    if new_state.iconified {
        return false;
    }
    changed.iconified || changed.maximized || changed.fullscreen || changed.tiled
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{cell::RefCell, rc::Rc};

    use anyhow::{Context, Result};
    use gtk::{gdk, glib, prelude::*};
    use tracing::{debug, warn};

    use super::{
        RESTORE_DELAY, Rect, ResyncAction, ResyncPolicy, SETTLE_DELAY, Size,
        WAKE_POLL_INTERVAL_SECS, WindowStateFlags, target_rect, window_state_needs_resync,
    };

    fn read_clocks_ns() -> Option<(i128, i128)> {
        fn read_clock(clock_id: libc::clockid_t) -> Option<i128> {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: `ts` is a valid mutable pointer to `libc::timespec`.
            let rc = unsafe { libc::clock_gettime(clock_id, &raw mut ts) };
            (rc == 0).then(|| i128::from(ts.tv_sec) * 1_000_000_000 + i128::from(ts.tv_nsec))
        }
        Some((
            read_clock(libc::CLOCK_BOOTTIME)?,
            read_clock(libc::CLOCK_MONOTONIC)?,
        ))
    }

    fn size_of(allocation: gtk::Allocation) -> Size {
        Size {
            width: allocation.width(),
            height: allocation.height(),
        }
    }

    fn rect_of(allocation: gtk::Allocation) -> Rect {
        Rect {
            x: allocation.x(),
            y: allocation.y(),
            width: allocation.width(),
            height: allocation.height(),
        }
    }

    fn state_flags(state: gdk::WindowState) -> WindowStateFlags {
        let tiled_mask = gdk::WindowState::TILED
            | gdk::WindowState::TOP_TILED
            | gdk::WindowState::RIGHT_TILED
            | gdk::WindowState::BOTTOM_TILED
            | gdk::WindowState::LEFT_TILED;
        WindowStateFlags {
            iconified: state.contains(gdk::WindowState::ICONIFIED),
            maximized: state.contains(gdk::WindowState::MAXIMIZED),
            fullscreen: state.contains(gdk::WindowState::FULLSCREEN),
            tiled: state.intersects(tiled_mask),
        }
    }

    struct Controller {
        window: glib::WeakRef<gtk::Window>,
        container: glib::WeakRef<gtk::Widget>,
        webview: glib::WeakRef<webkit2gtk::WebView>,
        policy: ResyncPolicy,
        was_mapped: bool,
        wake_timer: Option<glib::SourceId>,
        settle_timer: Option<glib::SourceId>,
        restore_timer: Option<glib::SourceId>,
    }

    impl Controller {
        fn new(
            window: &gtk::Window,
            container: &gtk::Widget,
            webview: &webkit2gtk::WebView,
        ) -> Self {
            let mut policy = ResyncPolicy::default();
            if let Some((boottime, monotonic)) = read_clocks_ns() {
                policy.observe_clock(boottime, monotonic);
            }
            Self {
                window: window.downgrade(),
                container: container.downgrade(),
                webview: webview.downgrade(),
                policy,
                was_mapped: false,
                wake_timer: None,
                settle_timer: None,
                restore_timer: None,
            }
        }

        fn check_wake(&mut self) -> bool {
            read_clocks_ns()
                .is_some_and(|(boottime, monotonic)| self.policy.observe_clock(boottime, monotonic))
        }

        fn cancel_timers(&mut self) {
            if let Some(id) = self.wake_timer.take() {
                id.remove();
            }
            if let Some(id) = self.settle_timer.take() {
                id.remove();
            }
            if let Some(id) = self.restore_timer.take() {
                id.remove();
            }
        }
    }

    fn arm_settle(controller: &Rc<RefCell<Controller>>, reason: &'static str) {
        let mut state = controller.borrow_mut();
        if let Some(existing) = state.settle_timer.take() {
            existing.remove();
        }
        let weak = Rc::downgrade(controller);
        state.settle_timer = Some(glib::timeout_add_local_once(SETTLE_DELAY, move || {
            let Some(controller) = weak.upgrade() else {
                return;
            };
            run_settle(&controller, reason);
        }));
    }

    fn schedule(controller: &Rc<RefCell<Controller>>, force_nudge: bool, reason: &'static str) {
        let should_arm = controller.borrow_mut().policy.record_trigger(force_nudge);
        if should_arm {
            arm_settle(controller, reason);
        }
    }

    fn run_settle(controller: &Rc<RefCell<Controller>>, reason: &'static str) {
        let (window, container, webview, action) = {
            let mut state = controller.borrow_mut();
            state.settle_timer = None;
            let (Some(window), Some(container), Some(webview)) = (
                state.window.upgrade(),
                state.container.upgrade(),
                state.webview.upgrade(),
            ) else {
                return;
            };
            let visible_and_mapped =
                window.is_visible() && webview.is_realized() && webview.is_mapped();
            let container_size = size_of(container.allocation());
            let webview_rect = rect_of(webview.allocation());
            let action = state
                .policy
                .settle(container_size, webview_rect, visible_and_mapped);
            (window, container, webview, action)
        };

        match action {
            ResyncAction::None => {}
            ResyncAction::Allocate(target) => {
                debug!(
                    reason,
                    width = target.width,
                    height = target.height,
                    scale = window.scale_factor(),
                    "resyncing Linux webview allocation to container"
                );
                webview.size_allocate(&gtk::Allocation::new(
                    target.x,
                    target.y,
                    target.width,
                    target.height,
                ));
                container.queue_resize();
                webview.queue_resize();
                webview.queue_draw();
            }
            ResyncAction::NudgeAndResize(nudged) => {
                debug!(
                    reason,
                    width = nudged.width,
                    height = nudged.height + 1,
                    scale = window.scale_factor(),
                    "nudging Linux WebKitGTK backing store after display/wake transition"
                );
                webview.size_allocate(&gtk::Allocation::new(
                    nudged.x,
                    nudged.y,
                    nudged.width,
                    nudged.height,
                ));
                webview.queue_draw();

                let weak = Rc::downgrade(controller);
                let mut state = controller.borrow_mut();
                if let Some(existing) = state.restore_timer.take() {
                    existing.remove();
                }
                state.restore_timer =
                    Some(glib::timeout_add_local_once(RESTORE_DELAY, move || {
                        let Some(controller) = weak.upgrade() else {
                            return;
                        };
                        run_restore(&controller);
                    }));
            }
        }
    }

    fn run_restore(controller: &Rc<RefCell<Controller>>) {
        let (container, webview, reschedule) = {
            let mut state = controller.borrow_mut();
            state.restore_timer = None;
            let reschedule = state.policy.finish_restore();
            (
                state.container.upgrade(),
                state.webview.upgrade(),
                reschedule,
            )
        };
        if let (Some(container), Some(webview)) = (container, webview) {
            if webview.is_realized() && webview.is_mapped() {
                let container_size = size_of(container.allocation());
                if container_size.width > 1 && container_size.height > 1 {
                    let target = target_rect(container_size, rect_of(webview.allocation()));
                    webview.size_allocate(&gtk::Allocation::new(
                        target.x,
                        target.y,
                        target.width,
                        target.height,
                    ));
                }
            }
            container.queue_resize();
            webview.queue_resize();
            webview.queue_draw();
        }
        if reschedule {
            schedule(controller, false, "deferred-after-restore");
        }
    }

    /// Attaches Linux GTK/GDK resize, scale-factor, display-change, remap, and
    /// wake resync listeners to the main window's `WebKitWebView`.
    pub fn install(window: &tauri::WebviewWindow) -> Result<()> {
        window
            .with_webview(move |webview| {
                let view = webview.inner();
                let Some(container) = view.parent() else {
                    warn!("Linux WebKitWebView has no parent container; resize resync disabled");
                    return;
                };
                let Some(gtk_window) = view
                    .toplevel()
                    .and_then(|widget| widget.downcast::<gtk::Window>().ok())
                else {
                    warn!("Linux WebKitWebView has no enclosing GtkWindow; resize resync disabled");
                    return;
                };

                let controller = Rc::new(RefCell::new(Controller::new(
                    &gtk_window,
                    &container,
                    &view,
                )));

                {
                    let controller = controller.clone();
                    gtk_window.connect_scale_factor_notify(move |_| {
                        schedule(&controller, true, "scale-factor");
                    });
                }

                {
                    let controller = controller.clone();
                    gtk_window.connect_map(move |_| {
                        let (woke, remap) = {
                            let mut state = controller.borrow_mut();
                            let woke = state.check_wake();
                            let remap = std::mem::replace(&mut state.was_mapped, true);
                            (woke, remap)
                        };
                        schedule(
                            &controller,
                            woke || remap,
                            if woke { "wake-map" } else { "map" },
                        );
                    });
                }

                {
                    let controller = controller.clone();
                    gtk_window.connect_configure_event(move |_, _| {
                        let woke = controller.borrow_mut().check_wake();
                        schedule(
                            &controller,
                            woke,
                            if woke { "wake-configure" } else { "configure" },
                        );
                        false
                    });
                }

                {
                    let controller = controller.clone();
                    gtk_window.connect_window_state_event(move |_, event| {
                        let woke = controller.borrow_mut().check_wake();
                        let state_transition = window_state_needs_resync(
                            state_flags(event.changed_mask()),
                            state_flags(event.new_window_state()),
                        );
                        if woke || state_transition {
                            schedule(
                                &controller,
                                true,
                                if woke { "wake-state" } else { "window-state" },
                            );
                        }
                        glib::Propagation::Proceed
                    });
                }

                {
                    let controller = controller.clone();
                    gtk_window.connect_focus_in_event(move |_, _| {
                        let (woke, mismatched) = {
                            let mut state = controller.borrow_mut();
                            let woke = state.check_wake();
                            let mismatched = state
                                .container
                                .upgrade()
                                .zip(state.webview.upgrade())
                                .is_some_and(|(container, webview)| {
                                    size_of(container.allocation()) != size_of(webview.allocation())
                                });
                            (woke, mismatched)
                        };
                        if woke || mismatched {
                            schedule(
                                &controller,
                                woke,
                                if woke { "wake-focus" } else { "focus-mismatch" },
                            );
                        }
                        glib::Propagation::Proceed
                    });
                }

                let screen_handlers = GtkWindowExt::screen(&gtk_window).map(|screen| {
                    let monitors_id = {
                        let controller = controller.clone();
                        screen.connect_monitors_changed(move |_| {
                            schedule(&controller, true, "monitors-changed");
                        })
                    };
                    let size_id = {
                        let controller = controller.clone();
                        screen.connect_size_changed(move |_| {
                            schedule(&controller, true, "screen-size-changed");
                        })
                    };
                    (screen.downgrade(), monitors_id, size_id)
                });

                {
                    let weak = Rc::downgrade(&controller);
                    let wake_id =
                        glib::timeout_add_seconds_local(WAKE_POLL_INTERVAL_SECS, move || {
                            let Some(controller) = weak.upgrade() else {
                                return glib::ControlFlow::Break;
                            };
                            let should_arm = {
                                let mut state = controller.borrow_mut();
                                read_clocks_ns().is_some_and(|(boottime, monotonic)| {
                                    state.policy.on_wake_poll(boottime, monotonic)
                                })
                            };
                            if should_arm {
                                arm_settle(&controller, "wake-poll");
                            }
                            glib::ControlFlow::Continue
                        });
                    controller.borrow_mut().wake_timer = Some(wake_id);
                }

                {
                    let controller = controller.clone();
                    let screen_handlers = RefCell::new(screen_handlers);
                    gtk_window.connect_destroy(move |_| {
                        controller.borrow_mut().cancel_timers();
                        if let Some((screen, monitors_id, size_id)) =
                            screen_handlers.borrow_mut().take()
                            && let Some(screen) = screen.upgrade()
                        {
                            screen.disconnect(monitors_id);
                            screen.disconnect(size_id);
                        }
                    });
                }
            })
            .context("Reaching the main webview to install Linux resize resync")
    }
}

#[cfg(target_os = "linux")]
pub use linux::install;

#[cfg(test)]
mod tests {
    use super::{
        Rect, ResyncAction, ResyncCoalescer, ResyncPolicy, Size, WAKE_SUSPEND_THRESHOLD_NS,
        WakeDetector, WindowStateFlags, decide_resync, target_rect, window_state_needs_resync,
    };

    const SEC: i128 = 1_000_000_000;

    fn size(width: i32, height: i32) -> Size {
        Size { width, height }
    }

    fn rect(width: i32, height: i32) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    #[test]
    fn wake_detector_ignores_first_sample_and_normal_uptime_ticks() {
        let mut detector = WakeDetector::default();
        assert!(!detector.observe(100 * SEC, 100 * SEC));
        assert!(!detector.observe(110 * SEC, 110 * SEC));
        // Minor positive or negative scheduling jitter between the two clock reads.
        assert!(!detector.observe(120 * SEC + 500_000, 120 * SEC));
        assert!(!detector.observe(130 * SEC, 130 * SEC + 500_000));
    }

    #[test]
    fn wake_detector_triggers_once_per_suspend_resume_cycle() {
        let mut detector = WakeDetector::default();
        assert!(!detector.observe(50 * SEC, 50 * SEC));
        // System sleeps for 15s: boottime advances, monotonic pauses.
        assert!(detector.observe(65 * SEC, 50 * SEC));
        // Subsequent awake observations do not re-trigger.
        assert!(!detector.observe(70 * SEC, 55 * SEC));
        // A second sleep at exactly the threshold triggers again.
        assert!(detector.observe(70 * SEC + WAKE_SUSPEND_THRESHOLD_NS, 55 * SEC));
        assert!(!detector.observe(75 * SEC + WAKE_SUSPEND_THRESHOLD_NS, 60 * SEC));
    }

    #[test]
    fn decide_resync_skips_hidden_or_degenerate_allocations() {
        assert_eq!(
            decide_resync(size(1200, 800), rect(1440, 920), true, false),
            ResyncAction::None
        );
        assert_eq!(
            decide_resync(size(1, 800), rect(1, 800), true, true),
            ResyncAction::None
        );
        assert_eq!(
            decide_resync(size(1200, 0), rect(1200, 0), true, true),
            ResyncAction::None
        );
    }

    #[test]
    fn decide_resync_allocates_on_mismatch_and_nudges_height_in_webview_space() {
        // Matching without force_nudge: no-op so normal drag-resizing never flickers.
        assert_eq!(
            decide_resync(size(1200, 800), rect(1200, 800), false, true),
            ResyncAction::None
        );
        // GTK allocation size mismatch without force_nudge: re-allocate to container
        // dimensions while preserving the webview's own `(x, y)` origin.
        let offset_webview = Rect {
            x: 4,
            y: 28,
            width: 1440,
            height: 920,
        };
        assert_eq!(
            decide_resync(size(1200, 800), offset_webview, false, true),
            ResyncAction::Allocate(Rect {
                x: 4,
                y: 28,
                width: 1200,
                height: 800,
            })
        );
        // Matching size at a non-zero webview origin does not spuriously re-allocate.
        let matched_offset = Rect {
            x: 4,
            y: 28,
            width: 1200,
            height: 800,
        };
        assert_eq!(
            decide_resync(size(1200, 800), matched_offset, false, true),
            ResyncAction::None
        );
        // Forced resync (wake/scale/display/remap): 1 px height nudge preserves width
        // (avoiding horizontal layout breakpoint flashes) and webview origin.
        assert_eq!(
            decide_resync(size(1100, 800), matched_offset, true, true),
            ResyncAction::NudgeAndResize(Rect {
                x: 4,
                y: 28,
                width: 1100,
                height: 799,
            })
        );
        // Restore target uses container dimensions with webview's own origin.
        assert_eq!(
            target_rect(
                size(1100, 800),
                Rect {
                    x: 4,
                    y: 28,
                    width: 1100,
                    height: 799,
                }
            ),
            Rect {
                x: 4,
                y: 28,
                width: 1100,
                height: 800,
            }
        );
        // Forced resync when mismatched also derives nudge from container, never webview.
        assert_eq!(
            decide_resync(size(1200, 800), offset_webview, true, true),
            ResyncAction::NudgeAndResize(Rect {
                x: 4,
                y: 28,
                width: 1200,
                height: 799,
            })
        );
    }

    #[test]
    fn coalescer_preserves_pending_nudge_across_bursts_and_hidden_windows() {
        let mut coalescer = ResyncCoalescer::default();
        // Display change arrives while hidden, followed by plain configure events.
        assert!(coalescer.record_trigger(true));
        assert!(coalescer.record_trigger(false));
        // Settle while hidden must not drop pending_nudge.
        assert_eq!(
            coalescer.settle(size(1200, 800), rect(1200, 800), false),
            ResyncAction::None
        );
        // Once visible, the preserved nudge executes and enters restoring state.
        assert_eq!(
            coalescer.settle(size(1200, 800), rect(1200, 800), true),
            ResyncAction::NudgeAndResize(rect(1200, 799))
        );
        // Triggers arriving while restoring defer instead of stacking another -1 px shrink.
        assert!(!coalescer.record_trigger(true));
        assert_eq!(
            coalescer.settle(size(1200, 800), rect(1200, 799), true),
            ResyncAction::None
        );
        assert!(coalescer.finish_restore());
        // Follow-up settle after restore runs the deferred nudge from full container height.
        assert_eq!(
            coalescer.settle(size(1200, 800), rect(1200, 800), true),
            ResyncAction::NudgeAndResize(rect(1200, 799))
        );
        assert!(!coalescer.finish_restore());
    }

    #[test]
    fn window_state_needs_resync_triggers_on_visible_layout_transitions_only() {
        let none = WindowStateFlags::default();
        let iconified = WindowStateFlags {
            iconified: true,
            ..none
        };
        let maximized = WindowStateFlags {
            maximized: true,
            ..none
        };
        let fullscreen = WindowStateFlags {
            fullscreen: true,
            ..none
        };
        let tiled = WindowStateFlags {
            tiled: true,
            ..none
        };

        // Minimizing does not trigger; un-minimizing does.
        assert!(!window_state_needs_resync(iconified, iconified));
        assert!(window_state_needs_resync(iconified, none));
        // Maximize, restore, fullscreen, and tiling transitions trigger while visible.
        assert!(window_state_needs_resync(maximized, maximized));
        assert!(window_state_needs_resync(maximized, none));
        assert!(window_state_needs_resync(fullscreen, fullscreen));
        assert!(window_state_needs_resync(tiled, tiled));
        // Unrelated state changes (e.g. focused/above) do not trigger.
        assert!(!window_state_needs_resync(none, none));
    }

    #[test]
    fn wake_poll_triggers_nudge_and_restore_without_window_events() {
        let mut policy = ResyncPolicy::default();
        let steady_size = size(1200, 800);
        let steady_webview = rect(1200, 800);

        // Initial baseline sample and normal awake poll with unchanged geometry.
        assert!(!policy.observe_clock(100 * SEC, 100 * SEC));
        assert!(!policy.on_wake_poll(102 * SEC, 102 * SEC));
        assert_eq!(
            policy.settle(steady_size, steady_webview, true),
            ResyncAction::None
        );

        // System sleeps for 30s while the window stays mapped, focused, and
        // unchanged in size; the periodic wake poll detects it independently.
        assert!(policy.on_wake_poll(134 * SEC, 104 * SEC));
        assert_eq!(
            policy.settle(steady_size, steady_webview, true),
            ResyncAction::NudgeAndResize(rect(1200, 799))
        );
        assert!(!policy.finish_restore());

        // Subsequent awake poll and settle do not loop or re-nudge.
        assert!(!policy.on_wake_poll(136 * SEC, 106 * SEC));
        assert_eq!(
            policy.settle(steady_size, steady_webview, true),
            ResyncAction::None
        );
    }
}
