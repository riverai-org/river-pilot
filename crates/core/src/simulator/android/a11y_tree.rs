//! Pure-Rust Android accessibility tree normalization, container label absorption, session-scoped
//! `@eN` reference tracking (with `RecyclerView` / `LazyColumn` recycling protection), dual
//! content/interaction hashes, compact diffs, and strict selector resolution.

use std::collections::{HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::simulator::Screen;

const TYPE_APPLICATION: i32 = 1;
const TYPE_INPUT_METHOD: i32 = 2;
const TYPE_SYSTEM: i32 = 3;

const ACTION_FOCUS: i32 = 1;
const ACTION_CLICK: i32 = 16;
const ACTION_LONG_CLICK: i32 = 32;
const ACTION_SCROLL_FORWARD: i32 = 4096;
const ACTION_SCROLL_BACKWARD: i32 = 8192;
const ACTION_PASTE: i32 = 32768;
const ACTION_SET_TEXT: i32 = 2097152;
const ACTION_SCROLL_UP: i32 = 16908344;
const ACTION_SCROLL_LEFT: i32 = 16908345;
const ACTION_SCROLL_DOWN: i32 = 16908346;
const ACTION_SCROLL_RIGHT: i32 = 16908347;

/// Per-node text/description preview truncation limit in compact `inspect` output.
pub(crate) const MAX_NODE_TEXT_CHARS: usize = 512;
const RECENT_HIDDEN_REFS_CAP: usize = 256;
const DIFF_CHURN_THRESHOLD: f64 = 0.60;
const HASH_VERSION: &str = "v1";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawCapture {
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub windows: Vec<RawWindow>,
    #[serde(default)]
    pub nodes: Vec<RawNode>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RawWindow {
    pub id: i32,
    #[serde(rename = "type")]
    pub kind: i32,
    #[serde(default)]
    pub layer: i32,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub pkg: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    pub b: [i32; 4],
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct RawNode {
    pub w: i32,
    pub p: i32,
    #[serde(default)]
    pub sn: i64,
    #[serde(default)]
    pub pkg: Option<String>,
    #[serde(default)]
    pub cls: Option<String>,
    #[serde(default)]
    pub rid: Option<String>,
    #[serde(default)]
    pub txt: Option<String>,
    #[serde(default, rename = "txtLen")]
    pub txt_len: Option<usize>,
    #[serde(default)]
    pub desc: Option<String>,
    #[serde(default)]
    pub hint: Option<String>,
    #[serde(default)]
    pub st: Option<String>,
    #[serde(default)]
    pub rd: Option<String>,
    pub b: [i32; 4],
    #[serde(default)]
    pub f: String,
    #[serde(default)]
    pub a: Vec<i32>,
    #[serde(default)]
    pub rng: Option<[f64; 4]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RectPt {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl RectPt {
    pub fn center(&self) -> (f64, f64) {
        (
            round1(self.x + self.width * 0.5),
            round1(self.y + self.height * 0.5),
        )
    }

    fn contains_point(&self, px: f64, py: f64) -> bool {
        px >= self.x && px <= self.x + self.width && py >= self.y && py <= self.y + self.height
    }

    fn center_distance(&self, other: &Self) -> f64 {
        let (cx1, cy1) = self.center();
        let (cx2, cy2) = other.center();
        (cx1 - cx2).hypot(cy1 - cy2)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertSummary {
    pub package: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeSummary {
    pub min: f64,
    pub max: f64,
    pub current: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementSummary {
    pub ref_id: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub bounds: RectPt,
    pub enabled: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub checkable: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub checked: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub selected: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub focused: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub scrollable: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub password: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub under_keyboard: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<RangeSummary>,
    #[serde(skip)]
    pub(crate) target: NodeHandle,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct NodeHandle {
    pub window_id: i32,
    pub raw_node_index: usize,
    pub source_node_id: i64,
    pub raw_rid: Option<String>,
    pub package: String,
    pub inside_scrollable: bool,
    pub clickable_ancestor_raw_index: Option<usize>,
    pub row_context: Option<String>,
    pub full_label: Option<String>,
    pub full_value: Option<String>,
    pub full_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementChange {
    pub ref_id: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub changes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeDiff {
    pub base_interaction_hash: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<ElementSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<ElementChange>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedSnapshot {
    pub foreground_app: Option<String>,
    pub keyboard_shown: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<AlertSummary>,
    pub content_hash: String,
    pub interaction_hash: String,
    pub format: &'static str,
    pub elements: Vec<ElementSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<TreeDiff>,
}

#[derive(Debug, Clone)]
struct RememberedRef {
    ref_id: String,
    window_id: i32,
    source_node_id: i64,
    package: String,
    role: String,
    resource_id: Option<String>,
    full_label: Option<String>,
    row_context: Option<String>,
    bounds: RectPt,
}

#[derive(Debug, Clone)]
struct InspectBaseline {
    interaction_hash: String,
    elements: Vec<ElementSummary>,
    /// `true` iff every non-interactive element is also current in the caller's view.
    includes_non_interactive: bool,
}

const MAX_CALLER_BASELINES: usize = 32;

/// Session-scoped `@eN` reference assigner and previous-snapshot store for one `(udid, pid)`.
#[derive(Debug, Clone)]
pub(crate) struct RefTracker {
    pid: Option<u32>,
    next_id: u32,
    /// Latest tree used strictly for monotonic `@eN` continuity across all captures.
    ref_elements: Vec<ElementSummary>,
    /// Per-caller last externally returned unqueried `inspect` baseline (`interaction_hash`,
    /// delivered `elements`, and `interactive_only`), isolated by caller/thread ID so interleaved
    /// `inspect` calls on a shared device never advance or clobber another thread's diff baseline.
    inspect_baselines: VecDeque<(String, InspectBaseline)>,
    recent_hidden: VecDeque<RememberedRef>,
}

impl Default for RefTracker {
    fn default() -> Self {
        Self {
            pid: None,
            next_id: 1,
            ref_elements: Vec::new(),
            inspect_baselines: VecDeque::new(),
            recent_hidden: VecDeque::new(),
        }
    }
}

impl RefTracker {
    pub(crate) fn reset_if_pid_changed(&mut self, pid: Option<u32>) {
        if self.pid != pid {
            *self = Self {
                pid,
                next_id: 1,
                ref_elements: Vec::new(),
                inspect_baselines: VecDeque::new(),
                recent_hidden: VecDeque::new(),
            };
        }
    }

    fn baseline_for(&self, caller: &str) -> Option<InspectBaseline> {
        self.inspect_baselines
            .iter()
            .find(|(k, _)| k == caller)
            .map(|(_, b)| b.clone())
    }

    fn set_baseline(&mut self, caller: &str, baseline: InspectBaseline) {
        self.inspect_baselines.retain(|(k, _)| k != caller);
        if self.inspect_baselines.len() >= MAX_CALLER_BASELINES {
            self.inspect_baselines.pop_front();
        }
        self.inspect_baselines
            .push_back((caller.to_owned(), baseline));
    }

    fn clear_baseline(&mut self, caller: &str) {
        self.inspect_baselines.retain(|(k, _)| k != caller);
    }

    pub(crate) fn last_elements(&self) -> &[ElementSummary] {
        &self.ref_elements
    }

    /// Normalizes `raw` for internal selector resolution: preserves `@eN` ref continuity without
    /// advancing any caller's `inspect(diff: true)` baseline.
    pub(crate) fn normalize_for_selector(
        &mut self,
        raw: &RawCapture,
        screen: &Screen,
        pid: Option<u32>,
    ) -> NormalizedSnapshot {
        self.normalize_inner(raw, screen, pid, "", false, false, None, false)
    }

    #[cfg(test)]
    pub(crate) fn normalize(
        &mut self,
        raw: &RawCapture,
        screen: &Screen,
        pid: Option<u32>,
        interactive_only: bool,
        want_diff: bool,
        query: Option<&str>,
    ) -> NormalizedSnapshot {
        self.normalize_for_caller(raw, screen, pid, "", interactive_only, want_diff, query)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn normalize_for_caller(
        &mut self,
        raw: &RawCapture,
        screen: &Screen,
        pid: Option<u32>,
        caller: &str,
        interactive_only: bool,
        want_diff: bool,
        query: Option<&str>,
    ) -> NormalizedSnapshot {
        self.normalize_inner(
            raw,
            screen,
            pid,
            caller,
            interactive_only,
            want_diff,
            query,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn normalize_inner(
        &mut self,
        raw: &RawCapture,
        screen: &Screen,
        pid: Option<u32>,
        caller: &str,
        interactive_only: bool,
        want_diff: bool,
        query: Option<&str>,
        update_inspect_baseline: bool,
    ) -> NormalizedSnapshot {
        self.reset_if_pid_changed(pid);

        let built = build_elements(raw, screen);
        let mut elements = built.elements;
        self.assign_refs(&mut elements);
        self.ref_elements = elements.clone();

        let content_hash = compute_content_hash(
            built.foreground_app.as_deref(),
            built.keyboard_shown,
            &built.alerts,
            &elements,
        );
        let interaction_hash = compute_interaction_hash(
            built.foreground_app.as_deref(),
            built.keyboard_shown,
            &built.alerts,
            &elements,
        );

        let prior_baseline = self.baseline_for(caller);
        let filtered = filter_elements(&elements, interactive_only, query);

        let can_emit_diff = want_diff
            && query.is_none()
            && prior_baseline.as_ref().is_some_and(|b| {
                !b.elements.is_empty() && (interactive_only || b.includes_non_interactive)
            });

        if can_emit_diff && let Some(base) = prior_baseline {
            let prev_filtered = filter_elements(&base.elements, interactive_only, None);
            if let Some(diff) = compute_diff(&base.interaction_hash, &prev_filtered, &filtered) {
                if update_inspect_baseline {
                    self.set_baseline(
                        caller,
                        InspectBaseline {
                            interaction_hash: interaction_hash.clone(),
                            elements,
                            includes_non_interactive: !interactive_only
                                && base.includes_non_interactive,
                        },
                    );
                }
                return NormalizedSnapshot {
                    foreground_app: built.foreground_app,
                    keyboard_shown: built.keyboard_shown,
                    alerts: built.alerts,
                    content_hash,
                    interaction_hash,
                    format: "diff",
                    elements: Vec::new(),
                    diff: Some(diff),
                };
            }
        }

        if update_inspect_baseline {
            if query.is_some() {
                // A `query`-filtered call returns only matching elements; force this caller's next
                // unqueried `inspect` to return a full snapshot before resuming diffs.
                self.clear_baseline(caller);
            } else {
                self.set_baseline(
                    caller,
                    InspectBaseline {
                        interaction_hash: interaction_hash.clone(),
                        elements,
                        includes_non_interactive: !interactive_only,
                    },
                );
            }
        }

        NormalizedSnapshot {
            foreground_app: built.foreground_app,
            keyboard_shown: built.keyboard_shown,
            alerts: built.alerts,
            content_hash,
            interaction_hash,
            format: "full",
            elements: filtered,
            diff: None,
        }
    }

    fn assign_refs(&mut self, next: &mut [ElementSummary]) {
        let prev = &self.ref_elements;
        let mut used_prev = vec![false; prev.len()];
        let mut assigned = vec![false; next.len()];

        // Pass 1: Platform identity `(window_id, source_node_id)` with anti-recycling check.
        for (ni, el) in next.iter_mut().enumerate() {
            let sn = el.target.source_node_id;
            if sn == 0 {
                continue;
            }
            if let Some((pi, p)) = prev.iter().enumerate().find(|(pi, p)| {
                !used_prev[*pi]
                    && p.target.window_id == el.target.window_id
                    && p.target.source_node_id == sn
                    && p.role == el.role
                    && (if el.target.inside_scrollable {
                        full_label_of(p) == full_label_of(el)
                            && p.target.row_context == el.target.row_context
                    } else {
                        full_label_of(p) == full_label_of(el)
                            || p.bounds.center_distance(&el.bounds) <= 8.0
                    })
            }) {
                el.ref_id = p.ref_id.clone();
                used_prev[pi] = true;
                assigned[ni] = true;
            }
        }

        // Count resource_id uniqueness per package in prev and next for Pass 2.
        let mut prev_rid_counts: HashMap<(&str, &str), usize> = HashMap::new();
        for p in prev {
            if let Some(rid) = p.resource_id.as_deref()
                && !rid.starts_with("android:id/")
            {
                *prev_rid_counts
                    .entry((p.target.package.as_str(), rid))
                    .or_default() += 1;
            }
        }
        let mut next_rid_counts: HashMap<(String, String), usize> = HashMap::new();
        for n in next.iter() {
            if let Some(rid) = n.resource_id.as_deref()
                && !rid.starts_with("android:id/")
            {
                *next_rid_counts
                    .entry((n.target.package.clone(), rid.to_owned()))
                    .or_default() += 1;
            }
        }

        // Pass 2: Unique app-given `resource_id` + same `role` within the same package.
        for (ni, el) in next.iter_mut().enumerate() {
            if assigned[ni] {
                continue;
            }
            let Some(rid) = el.resource_id.as_deref() else {
                continue;
            };
            if rid.starts_with("android:id/") {
                continue;
            }
            let key_owned = (el.target.package.clone(), rid.to_owned());
            if next_rid_counts.get(&key_owned).copied().unwrap_or(0) != 1 {
                continue;
            }
            if prev_rid_counts
                .get(&(el.target.package.as_str(), rid))
                .copied()
                .unwrap_or(0)
                != 1
            {
                continue;
            }
            if let Some((pi, p)) = prev.iter().enumerate().find(|(pi, p)| {
                !used_prev[*pi]
                    && p.target.package == el.target.package
                    && p.role == el.role
                    && p.resource_id.as_deref() == Some(rid)
                    && (!el.target.inside_scrollable
                        || (full_label_of(p) == full_label_of(el)
                            && p.target.row_context == el.target.row_context))
            }) {
                el.ref_id = p.ref_id.clone();
                used_prev[pi] = true;
                assigned[ni] = true;
            }
        }

        // Pass 3: Same `(package, role, resource_id, label)` with closest bounds (<= 24 pt).
        for (ni, el) in next.iter_mut().enumerate() {
            if assigned[ni] {
                continue;
            }
            let best = prev
                .iter()
                .enumerate()
                .filter(|(pi, p)| {
                    !used_prev[*pi]
                        && p.target.package == el.target.package
                        && p.role == el.role
                        && p.resource_id == el.resource_id
                        && full_label_of(p) == full_label_of(el)
                        && (!el.target.inside_scrollable
                            || p.target.row_context == el.target.row_context)
                })
                .map(|(pi, p)| (pi, p.bounds.center_distance(&el.bounds)))
                .filter(|(_, dist)| *dist <= 24.0)
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((pi, _)) = best {
                el.ref_id = prev[pi].ref_id.clone();
                used_prev[pi] = true;
                assigned[ni] = true;
            }
        }

        // Record unmatched `prev` elements into `recent_hidden` so closing a dialog/popup restores refs.
        for (pi, p) in prev.iter().enumerate() {
            if !used_prev[pi] {
                self.recent_hidden.retain(|r| r.ref_id != p.ref_id);
                if self.recent_hidden.len() >= RECENT_HIDDEN_REFS_CAP {
                    self.recent_hidden.pop_front();
                }
                self.recent_hidden.push_back(RememberedRef {
                    ref_id: p.ref_id.clone(),
                    window_id: p.target.window_id,
                    source_node_id: p.target.source_node_id,
                    package: p.target.package.clone(),
                    role: p.role.clone(),
                    resource_id: p.resource_id.clone(),
                    full_label: full_label_of(p).map(ToOwned::to_owned),
                    row_context: p.target.row_context.clone(),
                    bounds: p.bounds,
                });
            }
        }

        // Pass 4: Reclaim from `recent_hidden` within 8 pt, else mint a new monotonic `@eN`.
        let already_live: HashSet<String> = next
            .iter()
            .enumerate()
            .filter(|(idx, _)| assigned[*idx])
            .map(|(_, e)| e.ref_id.clone())
            .collect();
        let mut claimed_hidden: HashSet<String> = HashSet::new();

        for (ni, el) in next.iter_mut().enumerate() {
            if assigned[ni] {
                continue;
            }
            if let Some(pos) = self.recent_hidden.iter().rposition(|r| {
                !already_live.contains(&r.ref_id)
                    && !claimed_hidden.contains(&r.ref_id)
                    && r.package == el.target.package
                    && r.role == el.role
                    && r.resource_id == el.resource_id
                    && r.full_label.as_deref() == full_label_of(el)
                    && (!el.target.inside_scrollable || r.row_context == el.target.row_context)
                    && (r.bounds.center_distance(&el.bounds) <= 8.0
                        || (r.source_node_id != 0
                            && r.window_id == el.target.window_id
                            && r.source_node_id == el.target.source_node_id
                            && !el.target.inside_scrollable))
            }) {
                let reclaimed = self.recent_hidden.remove(pos).expect("position valid");
                claimed_hidden.insert(reclaimed.ref_id.clone());
                el.ref_id = reclaimed.ref_id;
                assigned[ni] = true;
            } else {
                let id = format!("@e{}", self.next_id);
                self.next_id += 1;
                el.ref_id = id;
                assigned[ni] = true;
            }
        }
    }
}

struct BuiltTree {
    foreground_app: Option<String>,
    keyboard_shown: bool,
    alerts: Vec<AlertSummary>,
    elements: Vec<ElementSummary>,
}

fn build_elements(raw: &RawCapture, screen: &Screen) -> BuiltTree {
    let scale = if screen.scale > 0.0 {
        screen.scale
    } else {
        1.0
    };
    let screen_w_pt = if screen.width_pt > 0.0 {
        screen.width_pt
    } else {
        f64::from(screen.width_px) / scale
    };
    let screen_h_pt = if screen.height_pt > 0.0 {
        screen.height_pt
    } else {
        f64::from(screen.height_px) / scale
    };

    let mut windows_by_id: HashMap<i32, &RawWindow> = HashMap::new();
    let mut ime_bounds: Option<RectPt> = None;
    let mut ignored_windows: HashSet<i32> = HashSet::new();

    for win in &raw.windows {
        windows_by_id.insert(win.id, win);
        if let Some(rect) = px_to_screen_pt(win.b, scale, screen_w_pt, screen_h_pt) {
            if win.kind == TYPE_INPUT_METHOD {
                ime_bounds = Some(rect);
                ignored_windows.insert(win.id);
            } else if is_system_bar_window(win, rect, screen_w_pt, screen_h_pt) {
                ignored_windows.insert(win.id);
            }
        }
    }

    let keyboard_shown = ime_bounds.is_some();

    // Build children adjacency list per node index.
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); raw.nodes.len()];
    let mut roots_by_window: HashMap<i32, Vec<usize>> = HashMap::new();
    for (idx, node) in raw.nodes.iter().enumerate() {
        if ignored_windows.contains(&node.w) {
            continue;
        }
        if node.p >= 0 && (node.p as usize) < raw.nodes.len() {
            children_of[node.p as usize].push(idx);
        } else {
            roots_by_window.entry(node.w).or_default().push(idx);
        }
    }

    // Order windows topmost layer first.
    let mut ordered_windows: Vec<&RawWindow> = raw
        .windows
        .iter()
        .filter(|w| !ignored_windows.contains(&w.id))
        .collect();
    ordered_windows.sort_by(|a, b| b.layer.cmp(&a.layer).then_with(|| a.id.cmp(&b.id)));

    let mut alerts = Vec::new();
    let mut alert_window_ids = HashSet::new();
    for win in &ordered_windows {
        if let Some(alert) = detect_alert_window(
            win,
            &raw.nodes,
            &roots_by_window,
            &children_of,
            screen_w_pt,
            screen_h_pt,
            scale,
        ) {
            alert_window_ids.insert(win.id);
            alerts.push(alert);
        }
    }

    let foreground_app = ordered_windows
        .iter()
        .filter(|w| w.kind == TYPE_APPLICATION && !alert_window_ids.contains(&w.id))
        .find(|w| w.active || w.focused)
        .or_else(|| {
            ordered_windows
                .iter()
                .find(|w| w.kind == TYPE_APPLICATION && !alert_window_ids.contains(&w.id))
        })
        .or_else(|| ordered_windows.first())
        .and_then(|w| w.pkg.clone())
        .or_else(|| {
            raw.nodes
                .iter()
                .find_map(|n| n.pkg.clone().filter(|p| !p.is_empty()))
        });

    let mut elements = Vec::new();
    let mut suppressed = HashSet::new();
    if ordered_windows.is_empty() && !raw.nodes.is_empty() {
        for (idx, node) in raw.nodes.iter().enumerate() {
            if node.p < 0 {
                collect_elements_from(
                    idx,
                    &raw.nodes,
                    &children_of,
                    scale,
                    screen_w_pt,
                    screen_h_pt,
                    ime_bounds,
                    None,
                    None,
                    &mut suppressed,
                    &mut elements,
                );
            }
        }
    } else {
        for win in &ordered_windows {
            if let Some(roots) = roots_by_window.get(&win.id) {
                let ime_occludes_win = ime_bounds.filter(|_| win.kind == TYPE_APPLICATION);
                for &root_idx in roots {
                    collect_elements_from(
                        root_idx,
                        &raw.nodes,
                        &children_of,
                        scale,
                        screen_w_pt,
                        screen_h_pt,
                        ime_occludes_win,
                        None,
                        None,
                        &mut suppressed,
                        &mut elements,
                    );
                }
            }
        }
    }

    BuiltTree {
        foreground_app,
        keyboard_shown,
        alerts,
        elements,
    }
}

fn is_system_bar_window(win: &RawWindow, rect: RectPt, screen_w: f64, screen_h: f64) -> bool {
    if win.kind != TYPE_SYSTEM {
        return false;
    }
    let pkg = win.pkg.as_deref().unwrap_or("");
    if pkg != "com.android.systemui" {
        return false;
    }
    let full_width = rect.width >= screen_w * 0.9;
    let thin = rect.height <= (screen_h * 0.10).max(52.0);
    let at_edge = rect.y <= 2.0 || (rect.y + rect.height) >= screen_h - 2.0;
    full_width && thin && at_edge
}

fn detect_alert_window(
    win: &RawWindow,
    nodes: &[RawNode],
    roots_by_window: &HashMap<i32, Vec<usize>>,
    children_of: &[Vec<usize>],
    screen_w: f64,
    screen_h: f64,
    scale: f64,
) -> Option<AlertSummary> {
    let pkg = win.pkg.as_deref().unwrap_or("");
    let is_perm_or_installer = matches!(
        pkg,
        "com.android.permissioncontroller"
            | "com.google.android.permissioncontroller"
            | "com.android.packageinstaller"
            | "com.google.android.packageinstaller"
    );
    let is_framework = matches!(pkg, "android" | "com.android.systemui");
    if !is_perm_or_installer && !is_framework {
        return None;
    }
    if let Some(rect) = px_to_screen_pt(win.b, scale, screen_w, screen_h)
        && !is_perm_or_installer
        && rect.width * rect.height >= screen_w * screen_h * 0.92
    {
        return None;
    }

    let roots = roots_by_window.get(&win.id)?;
    let mut stack: Vec<usize> = roots.iter().copied().rev().collect();
    let mut has_dialog_marker = is_perm_or_installer;
    let mut priority_title: Option<String> = None;
    let mut first_text: Option<String> = None;

    while let Some(idx) = stack.pop() {
        let node = &nodes[idx];
        let short_id = node
            .rid
            .as_deref()
            .and_then(|r| r.split_once(":id/").map(|(_, s)| s))
            .unwrap_or("");
        if matches!(
            short_id,
            "permission_message"
                | "alertTitle"
                | "aerr_title"
                | "aerr_close"
                | "aerr_wait"
                | "parentPanel"
        ) {
            has_dialog_marker = true;
        }
        let text = clean_text(node.txt.as_deref()).or_else(|| clean_text(node.desc.as_deref()));
        if let Some(ref t) = text {
            if priority_title.is_none()
                && matches!(
                    short_id,
                    "permission_message" | "alertTitle" | "aerr_title" | "message" | "title"
                )
            {
                priority_title = Some(t.clone());
            }
            if first_text.is_none() && !node_is_actionable(node) {
                first_text = Some(t.clone());
            }
        }
        for &child in children_of[idx].iter().rev() {
            stack.push(child);
        }
    }

    if !has_dialog_marker {
        return None;
    }
    let title = priority_title
        .or(first_text)
        .or_else(|| clean_text(win.title.as_deref()))?;
    Some(AlertSummary {
        package: pkg.to_owned(),
        title,
    })
}

#[allow(clippy::too_many_arguments)]
fn collect_elements_from(
    idx: usize,
    nodes: &[RawNode],
    children_of: &[Vec<usize>],
    scale: f64,
    screen_w: f64,
    screen_h: f64,
    ime_bounds: Option<RectPt>,
    scrollable_ancestor: Option<usize>,
    clickable_ancestor: Option<usize>,
    suppressed: &mut HashSet<usize>,
    out: &mut Vec<ElementSummary>,
) {
    let node = &nodes[idx];
    let visible_flag = node.f.contains('V');
    let raw_bounds = px_to_screen_pt(node.b, scale, screen_w, screen_h);

    let Some(bounds) = raw_bounds else {
        // A layout wrapper with 0x0 bounds can still hold visible children in Compose/View trees.
        for &c in &children_of[idx] {
            collect_elements_from(
                c,
                nodes,
                children_of,
                scale,
                screen_w,
                screen_h,
                ime_bounds,
                scrollable_ancestor,
                clickable_ancestor,
                suppressed,
                out,
            );
        }
        return;
    };

    let (cx, cy) = bounds.center();
    let covered_by_ime = ime_bounds.is_some_and(|ime| ime.contains_point(cx, cy));
    let is_scrollable = node_is_currently_scrollable(node);
    let is_item_container = is_scrollable || node_is_recycling_container(node);
    let child_scrollable_ancestor = if is_item_container {
        Some(idx)
    } else {
        scrollable_ancestor
    };
    if !visible_flag && !covered_by_ime {
        // Clipped, alpha-0, or `RecyclerView` viewport wrappers can report `!isVisibleToUser()`
        // while still holding visible interactive children; suppress the wrapper itself and
        // continue traversing its descendants.
        for &c in &children_of[idx] {
            collect_elements_from(
                c,
                nodes,
                children_of,
                scale,
                screen_w,
                screen_h,
                ime_bounds,
                child_scrollable_ancestor,
                clickable_ancestor,
                suppressed,
                out,
            );
        }
        return;
    }

    let now_inside_scrollable = scrollable_ancestor.is_some() || is_item_container;

    let actionable = node_is_actionable(node);
    let mut role = classify_role(node);
    if role == "group" && actionable {
        if let Some(promoted) = find_child_role_desc(idx, nodes, children_of) {
            role = promoted;
        } else if node.f.contains('c') || node.f.contains('l') {
            role = "button";
        }
    }

    let own_text = clean_text(node.txt.as_deref());
    let own_desc = clean_text(node.desc.as_deref());
    let own_hint = clean_text(node.hint.as_deref());
    let editable = node.f.contains('E') || role == "textfield" || role == "password";

    let mut label = if editable {
        own_desc.clone().or_else(|| own_hint.clone())
    } else {
        own_text.clone().or_else(|| own_desc.clone())
    };
    let value = if node.f.contains('p') {
        let len = node.txt_len.unwrap_or(0);
        (len > 0).then(|| "•••".to_owned())
    } else if editable {
        own_text.clone()
    } else {
        clean_text(node.st.as_deref())
    };
    let mut hint = if editable && label.as_ref() != own_hint.as_ref() {
        own_hint
    } else if !editable && own_text.is_some() && own_desc.is_some() && own_text != own_desc {
        own_desc
    } else {
        own_hint
    };

    let is_suppressed = suppressed.contains(&idx);
    if !is_suppressed && actionable && !editable && !is_scrollable {
        let mut inert_texts = Vec::new();
        let mut absorbed_here = HashSet::new();
        gather_inert_descendant_texts(
            idx,
            nodes,
            children_of,
            &mut inert_texts,
            &mut absorbed_here,
        );
        if label.is_none() && !inert_texts.is_empty() {
            suppressed.extend(absorbed_here);
            label = Some(inert_texts.remove(0));
            if !inert_texts.is_empty() {
                let extra = inert_texts.join(" · ");
                hint = Some(match hint {
                    Some(existing) if !existing.is_empty() => format!("{existing} · {extra}"),
                    _ => extra,
                });
            }
        } else if let Some(ref existing_lbl) = label {
            // Suppress inert children that merely repeat the parent's label, while still
            // traversing descendants so nested interactive controls are never dropped.
            mark_repeating_inert_children(idx, existing_lbl, nodes, children_of, suppressed);
        }
    }

    let actions = collect_action_names(node);
    let keep_self = !is_suppressed
        && (actionable
            || is_scrollable
            || editable
            || label.is_some()
            || value.is_some()
            || node.rng.is_some()
            || role == "webview");

    let self_is_clickable_container = keep_self
        && !is_scrollable
        && (node.f.contains('c')
            || node.f.contains('l')
            || node.a.contains(&ACTION_CLICK)
            || node.a.contains(&ACTION_LONG_CLICK));

    if keep_self {
        let pkg = node.pkg.clone().unwrap_or_default();
        let clean_rid = clean_resource_id(node.rid.as_deref());
        let range = node.rng.map(|r| RangeSummary {
            min: round2(r[1]),
            max: round2(r[2]),
            current: round2(r[3]),
        });
        let row_context = scrollable_ancestor
            .map(|_| compute_enclosing_item_context(idx, nodes, children_of))
            .unwrap_or(None);
        out.push(ElementSummary {
            ref_id: String::new(),
            role: role.to_owned(),
            resource_id: clean_rid,
            label: label
                .as_deref()
                .map(|s| truncate_chars(s, MAX_NODE_TEXT_CHARS)),
            value: value
                .as_deref()
                .map(|s| truncate_chars(s, MAX_NODE_TEXT_CHARS)),
            hint: hint
                .as_deref()
                .map(|s| truncate_chars(s, MAX_NODE_TEXT_CHARS)),
            bounds,
            enabled: node.f.contains('e'),
            checkable: node.f.contains('k'),
            checked: node.f.contains('K'),
            selected: node.f.contains('s'),
            focused: node.f.contains('F'),
            scrollable: is_scrollable,
            password: node.f.contains('p'),
            under_keyboard: covered_by_ime,
            actions,
            range,
            target: NodeHandle {
                window_id: node.w,
                raw_node_index: idx,
                source_node_id: node.sn,
                raw_rid: node.rid.clone(),
                package: pkg,
                inside_scrollable: now_inside_scrollable,
                clickable_ancestor_raw_index: clickable_ancestor,
                row_context,
                full_label: label,
                full_value: value,
                full_hint: hint,
            },
        });
    }

    let child_clickable_ancestor = if self_is_clickable_container {
        Some(idx)
    } else {
        clickable_ancestor
    };

    // Order sibling children top-to-bottom in 8 pt bands, then left-to-right. Absorbed inert
    // wrappers are still traversed so any nested interactive controls inside them remain visible.
    let mut child_list: Vec<usize> = children_of[idx].clone();
    child_list.sort_by(|&a, &b| {
        let ay = ((f64::from(nodes[a].b[1] + nodes[a].b[3]) * 0.5) / scale / 8.0).floor() as i64;
        let by = ((f64::from(nodes[b].b[1] + nodes[b].b[3]) * 0.5) / scale / 8.0).floor() as i64;
        ay.cmp(&by).then_with(|| nodes[a].b[0].cmp(&nodes[b].b[0]))
    });

    for child_idx in child_list {
        collect_elements_from(
            child_idx,
            nodes,
            children_of,
            scale,
            screen_w,
            screen_h,
            ime_bounds,
            child_scrollable_ancestor,
            child_clickable_ancestor,
            suppressed,
            out,
        );
    }
}

fn node_is_currently_scrollable(node: &RawNode) -> bool {
    node.f.contains('S')
        || node.a.contains(&ACTION_SCROLL_FORWARD)
        || node.a.contains(&ACTION_SCROLL_BACKWARD)
        || node.a.contains(&ACTION_SCROLL_DOWN)
        || node.a.contains(&ACTION_SCROLL_UP)
}

/// Identifies adapter/recycling item containers (`RecyclerView`, `ListView`, `GridView`,
/// `AdapterView`, `ViewPager`, `ScrollView`, `Spinner`) even when their current item count fits
/// within the viewport and Android omits `isScrollable` / `ACTION_SCROLL_*`.
fn node_is_recycling_container(node: &RawNode) -> bool {
    let cls = node.cls.as_deref().unwrap_or("");
    let short = cls.rsplit('.').next().unwrap_or(cls);
    let lower = short.to_ascii_lowercase();
    lower.contains("recyclerview")
        || lower.contains("listview")
        || lower.contains("gridview")
        || lower.contains("adapterview")
        || lower.contains("viewpager")
        || lower.contains("scrollview")
        || lower.contains("spinner")
}

/// Computes the bound item context across every enclosing scrollable or recycling container along
/// `idx`'s ancestor chain (outermost to innermost, separated by `\x1e`), so entering a nested
/// container (such as a `HorizontalScrollView` action bar inside a `RecyclerView` row) never
/// discards the outer row's bound item identity (such as `"Order 1"` -> `"Order 28"`).
fn compute_enclosing_item_context(
    idx: usize,
    nodes: &[RawNode],
    children_of: &[Vec<usize>],
) -> Option<String> {
    let mut item_roots = Vec::new();
    let mut cur = idx;
    let mut steps = 0usize;
    while steps < nodes.len() {
        steps += 1;
        let p = nodes[cur].p;
        if p < 0 {
            break;
        }
        let p_usize = p as usize;
        if p_usize >= nodes.len() || nodes[p_usize].w != nodes[idx].w {
            break;
        }
        if node_is_currently_scrollable(&nodes[p_usize])
            || node_is_recycling_container(&nodes[p_usize])
        {
            item_roots.push(cur);
        }
        cur = p_usize;
    }
    if item_roots.is_empty() {
        return None;
    }
    item_roots.reverse();
    let mut levels = Vec::with_capacity(item_roots.len());
    let mut any_non_empty = false;
    for root in item_roots {
        let mut tokens = Vec::new();
        collect_row_context_tokens(root, nodes, children_of, &mut tokens);
        if !tokens.is_empty() {
            any_non_empty = true;
        }
        levels.push(tokens.join("\x1f"));
    }
    any_non_empty.then(|| levels.join("\x1e"))
}

fn push_node_row_tokens(node: &RawNode, out: &mut Vec<String>) {
    if !node.f.contains('V') {
        return;
    }
    if node.f.contains('E') {
        // Editable fields contribute their static `desc`/`hint`, not transient typed text.
        if let Some(d) = clean_text(node.desc.as_deref()) {
            out.push(d);
        }
        if let Some(h) = clean_text(node.hint.as_deref()) {
            out.push(h);
        }
        return;
    }
    if let Some(t) = clean_text(node.txt.as_deref()) {
        out.push(t);
    }
    if let Some(d) = clean_text(node.desc.as_deref()) {
        out.push(d);
    }
    if let Some(s) = clean_text(node.st.as_deref()) {
        out.push(s);
    }
}

fn collect_row_context_tokens(
    root: usize,
    nodes: &[RawNode],
    children_of: &[Vec<usize>],
    out: &mut Vec<String>,
) {
    push_node_row_tokens(&nodes[root], out);
    for &c in &children_of[root] {
        collect_row_context_tokens(c, nodes, children_of, out);
    }
}

fn gather_inert_descendant_texts(
    parent_idx: usize,
    nodes: &[RawNode],
    children_of: &[Vec<usize>],
    texts: &mut Vec<String>,
    absorbed: &mut HashSet<usize>,
) {
    for &child_idx in &children_of[parent_idx] {
        let child = &nodes[child_idx];
        if !child.f.contains('V') {
            continue;
        }
        if node_is_actionable(child) || child.f.contains('S') || child.f.contains('E') {
            continue;
        }
        if let Some(t) =
            clean_text(child.txt.as_deref()).or_else(|| clean_text(child.desc.as_deref()))
            && !texts.iter().any(|existing| existing == &t)
        {
            texts.push(t);
        }
        absorbed.insert(child_idx);
        gather_inert_descendant_texts(child_idx, nodes, children_of, texts, absorbed);
    }
}

fn mark_repeating_inert_children(
    parent_idx: usize,
    parent_label: &str,
    nodes: &[RawNode],
    children_of: &[Vec<usize>],
    absorbed: &mut HashSet<usize>,
) {
    let norm_parent = normalize_match_text(parent_label);
    for &child_idx in &children_of[parent_idx] {
        let child = &nodes[child_idx];
        if node_is_actionable(child) || child.f.contains('S') || child.f.contains('E') {
            continue;
        }
        let child_txt =
            clean_text(child.txt.as_deref()).or_else(|| clean_text(child.desc.as_deref()));
        let repeats = match child_txt {
            Some(t) => normalize_match_text(&t) == norm_parent,
            None => children_of[child_idx].is_empty(),
        };
        if repeats {
            absorbed.insert(child_idx);
        }
    }
}

fn find_child_role_desc(
    parent_idx: usize,
    nodes: &[RawNode],
    children_of: &[Vec<usize>],
) -> Option<&'static str> {
    for &c in &children_of[parent_idx] {
        if let Some(rd) = nodes[c].rd.as_deref()
            && let Some(mapped) = map_role_desc(rd)
        {
            return Some(mapped);
        }
    }
    None
}

fn map_role_desc(rd: &str) -> Option<&'static str> {
    let lower = rd.trim().to_ascii_lowercase();
    if lower.contains("switch") {
        Some("switch")
    } else if lower.contains("checkbox") || lower.contains("check box") {
        Some("checkbox")
    } else if lower.contains("radio") {
        Some("radio")
    } else if lower.contains("tab") {
        Some("tab")
    } else if lower.contains("dropdown") || lower.contains("spinner") {
        Some("menu")
    } else if lower.contains("button") {
        Some("button")
    } else {
        None
    }
}

fn classify_role(node: &RawNode) -> &'static str {
    if node.f.contains('p') {
        return "password";
    }
    if let Some(rd) = node.rd.as_deref()
        && let Some(mapped) = map_role_desc(rd)
    {
        return mapped;
    }
    let cls = node.cls.as_deref().unwrap_or("");
    let short = cls.rsplit('.').next().unwrap_or(cls);
    if node.f.contains('E') || short.contains("EditText") {
        return "textfield";
    }
    if short.contains("Switch") || short.contains("ToggleButton") {
        return "switch";
    }
    if short.contains("RadioButton") {
        return "radio";
    }
    if short.contains("CheckBox") || short.contains("CheckedTextView") {
        return "checkbox";
    }
    if node.f.contains('k') {
        return "switch";
    }
    if short.contains("SeekBar") || short.contains("Slider") || node.rng.is_some() {
        return "slider";
    }
    if short.contains("WebView") {
        return "webview";
    }
    if short.contains("Button") || short.contains("ImageButton") {
        return "button";
    }
    if short.contains("Spinner") {
        return "menu";
    }
    if short.contains("TabWidget") {
        return "tab";
    }
    if node.f.contains('h') {
        return "heading";
    }
    if short.contains("RecyclerView")
        || short.contains("ListView")
        || short.contains("ScrollView")
        || node.f.contains('S')
    {
        return "list";
    }
    if short.contains("ImageView") && !node.f.contains('c') {
        return "image";
    }
    if short.contains("TextView") && !node.f.contains('c') && !node.f.contains('l') {
        return "text";
    }
    "group"
}

fn node_is_actionable(node: &RawNode) -> bool {
    node.f.contains('c')
        || node.f.contains('l')
        || node.f.contains('E')
        || node.f.contains('k')
        || node.a.contains(&ACTION_CLICK)
        || node.a.contains(&ACTION_LONG_CLICK)
        || node.a.contains(&ACTION_SET_TEXT)
}

fn collect_action_names(node: &RawNode) -> Vec<String> {
    let mut out = Vec::new();
    let push = |out: &mut Vec<String>, name: &str| {
        if !out.iter().any(|existing| existing == name) {
            out.push(name.to_owned());
        }
    };
    if node.f.contains('c') || node.a.contains(&ACTION_CLICK) {
        push(&mut out, "tap");
    }
    if node.f.contains('l') || node.a.contains(&ACTION_LONG_CLICK) {
        push(&mut out, "long_press");
    }
    if node.f.contains('E') || node.a.contains(&ACTION_SET_TEXT) || node.a.contains(&ACTION_PASTE) {
        push(&mut out, "type");
    }
    if node.f.contains('S')
        || node.a.contains(&ACTION_SCROLL_FORWARD)
        || node.a.contains(&ACTION_SCROLL_DOWN)
        || node.a.contains(&ACTION_SCROLL_RIGHT)
    {
        push(&mut out, "scroll_forward");
    }
    if node.f.contains('S')
        || node.a.contains(&ACTION_SCROLL_BACKWARD)
        || node.a.contains(&ACTION_SCROLL_UP)
        || node.a.contains(&ACTION_SCROLL_LEFT)
    {
        push(&mut out, "scroll_backward");
    }
    if node.a.contains(&ACTION_FOCUS) && out.is_empty() && node.f.contains('f') {
        push(&mut out, "focus");
    }
    out
}

fn px_to_screen_pt(b: [i32; 4], scale: f64, screen_w: f64, screen_h: f64) -> Option<RectPt> {
    let x1 = (f64::from(b[0]) / scale).clamp(0.0, screen_w);
    let y1 = (f64::from(b[1]) / scale).clamp(0.0, screen_h);
    let x2 = (f64::from(b[2]) / scale).clamp(0.0, screen_w);
    let y2 = (f64::from(b[3]) / scale).clamp(0.0, screen_h);
    let w = x2 - x1;
    let h = y2 - y1;
    if w <= 0.5 || h <= 0.5 {
        return None;
    }
    Some(RectPt {
        x: round1(x1),
        y: round1(y1),
        width: round1(w),
        height: round1(h),
    })
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn clean_text(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    // Fold Android hair spaces / narrow no-break spaces to plain ASCII spaces.
    let normalized: String = raw
        .chars()
        .map(|c| match c {
            '\u{00A0}' | '\u{2009}' | '\u{200A}' | '\u{202F}' => ' ',
            other => other,
        })
        .collect();
    let trimmed = normalized.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn clean_resource_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max_chars).collect();
    let omitted = text.chars().count() - max_chars;
    format!("{kept}…(+{omitted} chars)")
}

pub(crate) fn normalize_match_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        let mapped = match ch {
            '\u{2018}' | '\u{2019}' | '\u{02BC}' => '\'',
            '\u{201C}' | '\u{201D}' => '"',
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' => continue,
            c if c.is_whitespace()
                || matches!(c, '\u{00A0}' | '\u{2009}' | '\u{200A}' | '\u{202F}') =>
            {
                ' '
            }
            other => other,
        };
        if mapped == ' ' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in mapped.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn filter_elements(
    elements: &[ElementSummary],
    interactive_only: bool,
    query: Option<&str>,
) -> Vec<ElementSummary> {
    let norm_query = query.map(normalize_match_text).filter(|q| !q.is_empty());
    elements
        .iter()
        .filter(|el| !interactive_only || is_interactive_element(el))
        .filter(|el| match &norm_query {
            None => true,
            Some(q) => element_matches_substring(el, q),
        })
        .cloned()
        .collect()
}

fn is_interactive_element(el: &ElementSummary) -> bool {
    !el.actions.is_empty()
        || el.scrollable
        || el.checkable
        || el.role == "textfield"
        || el.role == "password"
}

fn full_label_of(el: &ElementSummary) -> Option<&str> {
    el.target.full_label.as_deref().or(el.label.as_deref())
}

fn full_value_of(el: &ElementSummary) -> Option<&str> {
    el.target.full_value.as_deref().or(el.value.as_deref())
}

fn full_hint_of(el: &ElementSummary) -> Option<&str> {
    el.target.full_hint.as_deref().or(el.hint.as_deref())
}

fn element_matches_substring(el: &ElementSummary, norm_query: &str) -> bool {
    [
        full_label_of(el),
        full_value_of(el),
        full_hint_of(el),
        el.resource_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|field| normalize_match_text(field).contains(norm_query))
}

fn compute_content_hash(
    foreground: Option<&str>,
    keyboard: bool,
    alerts: &[AlertSummary],
    elements: &[ElementSummary],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"content:");
    hasher.update(foreground.unwrap_or("").as_bytes());
    hasher.update([u8::from(keyboard)]);
    for a in alerts {
        hasher.update(a.package.as_bytes());
        hasher.update(b":");
        hasher.update(a.title.as_bytes());
        hasher.update(b";");
    }
    for el in elements {
        hasher.update(el.role.as_bytes());
        hasher.update(b"|");
        hasher.update(el.resource_id.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"|");
        hasher.update(full_label_of(el).unwrap_or("").as_bytes());
        hasher.update(b"|");
        hasher.update(full_value_of(el).unwrap_or("").as_bytes());
        hasher.update(b"|");
        hasher.update(full_hint_of(el).unwrap_or("").as_bytes());
        hasher.update(
            format!(
                "|{:.1},{:.1},{:.1},{:.1}|{}{}{}{}{}{}\n",
                el.bounds.x,
                el.bounds.y,
                el.bounds.width,
                el.bounds.height,
                u8::from(el.enabled),
                u8::from(el.checked),
                u8::from(el.selected),
                u8::from(el.focused),
                u8::from(el.under_keyboard),
                u8::from(el.scrollable),
            )
            .as_bytes(),
        );
    }
    let digest = hasher.finalize();
    format!("{HASH_VERSION}:{}", hex::encode(&digest[..8]))
}

fn compute_interaction_hash(
    foreground: Option<&str>,
    keyboard: bool,
    alerts: &[AlertSummary],
    elements: &[ElementSummary],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"interaction:");
    hasher.update(foreground.unwrap_or("").as_bytes());
    hasher.update([u8::from(keyboard)]);
    for a in alerts {
        hasher.update(a.package.as_bytes());
        hasher.update(b":");
        hasher.update(a.title.as_bytes());
        hasher.update(b";");
    }
    for el in elements {
        if !is_interactive_element(el) {
            continue;
        }
        hasher.update(el.role.as_bytes());
        hasher.update(b"|rid:");
        hasher.update(el.resource_id.as_deref().unwrap_or("").as_bytes());
        hasher.update(b"|lbl:");
        hasher.update(full_label_of(el).unwrap_or("").as_bytes());
        if let Some(ref row_ctx) = el.target.row_context {
            hasher.update(b"|row:");
            hasher.update(row_ctx.as_bytes());
        }
        // Quantize bounds to 4 dp buckets so sub-dp layout jitter does not invalidate the hash.
        let qx = (el.bounds.x / 4.0).round() as i64;
        let qy = (el.bounds.y / 4.0).round() as i64;
        let qw = (el.bounds.width / 4.0).round() as i64;
        let qh = (el.bounds.height / 4.0).round() as i64;
        hasher.update(
            format!(
                "|{qx},{qy},{qw},{qh}|{}{}{}{}{}|{}\n",
                u8::from(el.enabled),
                u8::from(el.focused),
                u8::from(el.checked),
                u8::from(el.selected),
                u8::from(el.under_keyboard),
                el.actions.join(","),
            )
            .as_bytes(),
        );
    }
    let digest = hasher.finalize();
    format!("{HASH_VERSION}:{}", hex::encode(&digest[..8]))
}

fn compute_diff(
    base_interaction_hash: &str,
    prev: &[ElementSummary],
    next: &[ElementSummary],
) -> Option<TreeDiff> {
    let prev_by_ref: HashMap<&str, &ElementSummary> =
        prev.iter().map(|e| (e.ref_id.as_str(), e)).collect();
    let next_by_ref: HashMap<&str, &ElementSummary> =
        next.iter().map(|e| (e.ref_id.as_str(), e)).collect();

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();

    for p in prev {
        if !next_by_ref.contains_key(p.ref_id.as_str()) {
            removed.push(p.ref_id.clone());
        }
    }

    for n in next {
        match prev_by_ref.get(n.ref_id.as_str()) {
            None => added.push(n.clone()),
            Some(p) => {
                let mut diffs = Vec::new();
                if p.role != n.role {
                    diffs.push(format!("role: {:?} -> {:?}", p.role, n.role));
                }
                if p.resource_id != n.resource_id {
                    diffs.push(format!(
                        "resourceId: {:?} -> {:?}",
                        p.resource_id.as_deref().unwrap_or(""),
                        n.resource_id.as_deref().unwrap_or("")
                    ));
                }
                if p.label != n.label {
                    diffs.push(format!(
                        "label: {:?} -> {:?}",
                        p.label.as_deref().unwrap_or(""),
                        n.label.as_deref().unwrap_or("")
                    ));
                }
                if p.value != n.value {
                    diffs.push(format!(
                        "value: {:?} -> {:?}",
                        p.value.as_deref().unwrap_or(""),
                        n.value.as_deref().unwrap_or("")
                    ));
                }
                if p.hint != n.hint {
                    diffs.push(format!(
                        "hint: {:?} -> {:?}",
                        p.hint.as_deref().unwrap_or(""),
                        n.hint.as_deref().unwrap_or("")
                    ));
                }
                if (p.bounds.x - n.bounds.x).abs() >= 0.5
                    || (p.bounds.y - n.bounds.y).abs() >= 0.5
                    || (p.bounds.width - n.bounds.width).abs() >= 0.5
                    || (p.bounds.height - n.bounds.height).abs() >= 0.5
                {
                    diffs.push(format!(
                        "bounds: [{:.1},{:.1},{:.1},{:.1}] -> [{:.1},{:.1},{:.1},{:.1}]",
                        p.bounds.x,
                        p.bounds.y,
                        p.bounds.width,
                        p.bounds.height,
                        n.bounds.x,
                        n.bounds.y,
                        n.bounds.width,
                        n.bounds.height
                    ));
                }
                if p.enabled != n.enabled {
                    diffs.push(format!("enabled: {} -> {}", p.enabled, n.enabled));
                }
                if p.checkable != n.checkable {
                    diffs.push(format!("checkable: {} -> {}", p.checkable, n.checkable));
                }
                if p.checked != n.checked {
                    diffs.push(format!("checked: {} -> {}", p.checked, n.checked));
                }
                if p.selected != n.selected {
                    diffs.push(format!("selected: {} -> {}", p.selected, n.selected));
                }
                if p.focused != n.focused {
                    diffs.push(format!("focused: {} -> {}", p.focused, n.focused));
                }
                if p.scrollable != n.scrollable {
                    diffs.push(format!("scrollable: {} -> {}", p.scrollable, n.scrollable));
                }
                if p.password != n.password {
                    diffs.push(format!("password: {} -> {}", p.password, n.password));
                }
                if p.under_keyboard != n.under_keyboard {
                    diffs.push(format!(
                        "underKeyboard: {} -> {}",
                        p.under_keyboard, n.under_keyboard
                    ));
                }
                if p.actions != n.actions {
                    diffs.push(format!("actions: {:?} -> {:?}", p.actions, n.actions));
                }
                if p.range != n.range {
                    diffs.push(format!("range: {:?} -> {:?}", p.range, n.range));
                }
                if !diffs.is_empty() {
                    changed.push(ElementChange {
                        ref_id: n.ref_id.clone(),
                        role: n.role.clone(),
                        label: n.label.clone(),
                        changes: diffs,
                    });
                }
            }
        }
    }

    let denom = prev.len().max(next.len()).max(1) as f64;
    let churn = (added.len() + removed.len()) as f64 / denom;
    if churn >= DIFF_CHURN_THRESHOLD {
        return None;
    }

    Some(TreeDiff {
        base_interaction_hash: base_interaction_hash.to_owned(),
        added,
        removed,
        changed,
    })
}

/// Selector inputs shared by Android `tap`, `swipe`, and `type`.
#[derive(Debug, Clone, Default)]
pub(crate) struct SelectorQuery<'a> {
    pub ref_id: Option<&'a str>,
    pub resource_id: Option<&'a str>,
    pub text: Option<&'a str>,
    pub exact: bool,
    pub if_interaction: Option<&'a str>,
    pub require_enabled: bool,
    pub allow_under_keyboard: bool,
}

impl SelectorQuery<'_> {
    pub(crate) fn is_present(&self) -> bool {
        self.ref_id.is_some() || self.resource_id.is_some() || self.text.is_some()
    }
}

#[derive(Debug)]
pub(crate) enum SelectorError {
    StaleInteraction {
        expected: String,
        actual: String,
        snapshot: Box<NormalizedSnapshot>,
    },
    NotFound(String),
    Ambiguous(String),
    Disabled(String),
    UnderKeyboard(String),
}

impl SelectorError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::StaleInteraction {
                expected,
                actual,
                snapshot,
            } => {
                let preview = serde_json::to_string(&snapshot).unwrap_or_default();
                format!(
                    "stale_interaction: expected interactionHash {expected:?}, current screen has {actual:?}; fresh snapshot: {preview}"
                )
            }
            Self::NotFound(msg)
            | Self::Ambiguous(msg)
            | Self::Disabled(msg)
            | Self::UnderKeyboard(msg) => msg,
        }
    }
}

/// Resolves `query` against a fresh `snapshot` (using `all_elements`, which carries `@eN` refs).
pub(crate) fn resolve_selector(
    query: &SelectorQuery<'_>,
    snapshot: &NormalizedSnapshot,
    all_elements: &[ElementSummary],
) -> std::result::Result<ElementSummary, SelectorError> {
    if let Some(expected) = query
        .if_interaction
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && expected != snapshot.interaction_hash
    {
        return Err(SelectorError::StaleInteraction {
            expected: expected.to_owned(),
            actual: snapshot.interaction_hash.clone(),
            snapshot: Box::new(snapshot.clone()),
        });
    }

    let matched = if let Some(raw_ref) = query.ref_id.map(str::trim).filter(|s| !s.is_empty()) {
        let canonical = if raw_ref.starts_with('@') {
            raw_ref.to_owned()
        } else {
            format!("@{raw_ref}")
        };
        all_elements
            .iter()
            .find(|e| e.ref_id.eq_ignore_ascii_case(&canonical))
            .cloned()
            .ok_or_else(|| {
                SelectorError::NotFound(format!(
                    "stale_or_missing_ref: element {canonical} is not on the current screen ({})",
                    candidate_hint(all_elements)
                ))
            })?
    } else if let Some(raw_rid) = query.resource_id.map(str::trim).filter(|s| !s.is_empty()) {
        let needle = raw_rid.strip_prefix('#').unwrap_or(raw_rid);
        let candidates: Vec<&ElementSummary> = all_elements
            .iter()
            .filter(|e| {
                e.resource_id.as_deref().is_some_and(|rid| {
                    rid == needle
                        || rid
                            .split_once(":id/")
                            .is_some_and(|(_, short)| short == needle)
                })
            })
            .collect();
        pick_unique_candidate(candidates, &format!("resource_id {needle:?}"), all_elements)?
    } else if let Some(raw_text) = query.text.map(str::trim).filter(|s| !s.is_empty()) {
        let norm_needle = normalize_match_text(raw_text);
        let exact_hits: Vec<&ElementSummary> = all_elements
            .iter()
            .filter(|e| element_has_exact_text(e, &norm_needle))
            .collect();
        if !exact_hits.is_empty() {
            // Prefer interactive exact hits over inert ones when both exist.
            let actionable_exact: Vec<&ElementSummary> = exact_hits
                .iter()
                .copied()
                .filter(|e| is_interactive_element(e))
                .collect();
            let pool = if !actionable_exact.is_empty() {
                actionable_exact
            } else {
                exact_hits
            };
            pick_unique_candidate(pool, &format!("text {raw_text:?}"), all_elements)?
        } else if query.exact {
            return Err(SelectorError::NotFound(format!(
                "not_found: no element matches exact text {raw_text:?} ({})",
                candidate_hint(all_elements)
            )));
        } else {
            let sub_hits: Vec<&ElementSummary> = all_elements
                .iter()
                .filter(|e| element_matches_substring(e, &norm_needle))
                .collect();
            let actionable_sub: Vec<&ElementSummary> = sub_hits
                .iter()
                .copied()
                .filter(|e| is_interactive_element(e))
                .collect();
            let pool = if actionable_sub.len() == 1 {
                actionable_sub
            } else {
                sub_hits
            };
            pick_unique_candidate(pool, &format!("text {raw_text:?}"), all_elements)?
        }
    } else {
        return Err(SelectorError::NotFound(
            "no selector provided (pass ref_id, resource_id, or text)".into(),
        ));
    };

    // If an inert text node was matched, promote to an enclosing actionable element in the same window.
    let resolved = if !is_interactive_element(&matched) {
        promote_to_clickable_container(&matched, all_elements).unwrap_or(matched)
    } else {
        matched
    };

    if query.require_enabled && !resolved.enabled {
        return Err(SelectorError::Disabled(format!(
            "element_disabled: {} ({:?}) is currently disabled",
            resolved.ref_id,
            resolved
                .label
                .as_deref()
                .or(resolved.resource_id.as_deref())
                .unwrap_or(&resolved.role)
        )));
    }
    if !query.allow_under_keyboard && resolved.under_keyboard {
        return Err(SelectorError::UnderKeyboard(format!(
            "element_under_keyboard: {} ({:?}) is occluded by the soft keyboard; dismiss the keyboard (button: \"back\" or key: \"escape\") before acting on it",
            resolved.ref_id,
            resolved
                .label
                .as_deref()
                .or(resolved.resource_id.as_deref())
                .unwrap_or(&resolved.role)
        )));
    }

    Ok(resolved)
}

fn element_has_exact_text(el: &ElementSummary, norm_needle: &str) -> bool {
    [full_label_of(el), full_value_of(el), full_hint_of(el)]
        .into_iter()
        .flatten()
        .any(|t| normalize_match_text(t) == norm_needle)
}

fn pick_unique_candidate(
    candidates: Vec<&ElementSummary>,
    desc: &str,
    all_elements: &[ElementSummary],
) -> std::result::Result<ElementSummary, SelectorError> {
    match candidates.len() {
        0 => Err(SelectorError::NotFound(format!(
            "not_found: no element matches {desc} ({})",
            candidate_hint(all_elements)
        ))),
        1 => Ok(candidates[0].clone()),
        _ => {
            let list: Vec<String> = candidates
                .iter()
                .take(6)
                .map(|c| {
                    format!(
                        "{} {} label={:?} resourceId={:?}",
                        c.ref_id,
                        c.role,
                        c.label.as_deref().unwrap_or(""),
                        c.resource_id.as_deref().unwrap_or("")
                    )
                })
                .collect();
            Err(SelectorError::Ambiguous(format!(
                "ambiguous_selector: {desc} matched {} elements: [{}]; narrow with ref_id, resource_id, or exact=true",
                candidates.len(),
                list.join("; ")
            )))
        }
    }
}

fn promote_to_clickable_container(
    leaf: &ElementSummary,
    all_elements: &[ElementSummary],
) -> Option<ElementSummary> {
    // Only promote an inert text leaf to a genuine clickable view-hierarchy ancestor recorded
    // during traversal — never to a `ScrollView`/`RecyclerView` or an unrelated overlapping view.
    let anc_raw_idx = leaf.target.clickable_ancestor_raw_index?;
    all_elements
        .iter()
        .find(|cand| {
            cand.target.window_id == leaf.target.window_id
                && cand.target.raw_node_index == anc_raw_idx
                && !cand.scrollable
                && cand.actions.iter().any(|a| a == "tap" || a == "long_press")
        })
        .cloned()
}

fn candidate_hint(elements: &[ElementSummary]) -> String {
    let shown: Vec<String> = elements
        .iter()
        .filter(|e| is_interactive_element(e))
        .take(5)
        .map(|e| {
            format!(
                "{} {} {:?}",
                e.ref_id,
                e.role,
                e.label
                    .as_deref()
                    .or(e.resource_id.as_deref())
                    .unwrap_or("")
            )
        })
        .collect();
    if shown.is_empty() {
        "screen has no interactive elements".to_owned()
    } else {
        format!("interactive candidates: {}", shown.join(", "))
    }
}
