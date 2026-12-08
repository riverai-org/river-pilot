#![cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
//! Sandboxed, interactive HTML file previews served from the `river-pilot-page:`
//! custom URI scheme.
//!
//! Each open HTML preview gets its own random 128-bit session host
//! (`river-pilot-page://<session>/...`) rendered inside `<iframe sandbox="allow-scripts">`
//! (never `allow-same-origin`), so the page runs in a unique opaque origin
//! isolated from River Pilot's DOM, storage, and `__TAURI_INTERNALS__`. The HTML bytes
//! are served untouched (no markup rewriting or script injection into the file)
//! with a strict response `Content-Security-Policy` that blocks all network
//! traffic, nested frames, forms, and `<base>` tags while allowing inline
//! scripts/styles and workspace images scoped to that preview's session.
//!
//! Plain `<a href>` link clicks and `quote_selection` (`⌘E` / `Ctrl+E`) text
//! selection are observed from an isolated WebKit script world
//! (`river-pilot-preview-world`) whose native message handler (`riverPilotPreview`) does
//! not exist in the page's JavaScript world.

use std::collections::{HashMap, VecDeque};

use base64::{Engine, engine::general_purpose::STANDARD};
use parking_lot::Mutex;
use river_pilot_core::session::Request;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tauri::{AppHandle, Emitter};
use tauri::{
    Manager, Runtime, UriSchemeContext, UriSchemeResponder, Url,
    http::{Request as HttpRequest, Response as HttpResponse, StatusCode, header},
};
use tracing::debug;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use tracing::error;
#[cfg(target_os = "linux")]
use tracing::warn;
use uuid::Uuid;

use crate::app::Hub;

/// Active custom URI scheme serving interactive HTML previews into the main window.
pub fn scheme() -> &'static str {
    river_pilot_core::flavor::current().page_scheme
}

/// Event emitted to the main window when the isolated preview script observes a
/// trusted link click or a selection change inside a `river-pilot-page:` iframe.
pub const EVENT: &str = "river-pilot-page-preview";

/// Name of the isolated WebKit script world for link and selection observation.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const WORLD: &str = "river-pilot-preview-world";

/// Name of the native WebKit script message handler registered exclusively in
/// `WORLD` (never exposed to the page's own JS world).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const HANDLER: &str = "riverPilotPreview";

/// Path prefix encoding a preview's base directory so relative `<img src>` URLs
/// (including `../`) resolve cleanly without colliding with absolute `/...` paths.
const DOC_PREFIX: &str = "/__doc__";

/// Synthetic document filename inside a preview session.
const INDEX_NAME: &str = "__riverPilot_index__.html";

/// Maximum concurrent preview sessions held in memory.
const MAX_SESSIONS: usize = 64;

/// Maximum UTF-8 bytes accepted for a link `href` reported from a preview.
const MAX_HREF_BYTES: usize = 8 * 1024;

/// Maximum UTF-8 bytes accepted for a selection reported from a preview.
const MAX_SELECTION_BYTES: usize = 256 * 1024;

/// Maximum find matches reported from a preview (matches `MATCH_LIMIT` in `findInChat.ts`).
const MAX_FIND_MATCHES: u32 = 2000;

/// Maximum UTF-8 bytes of extracted preview text sent to the parent regex worker.
const MAX_FIND_TEXT_BYTES: usize = 2 * 1024 * 1024;

/// Image MIME types permitted when serving workspace images to a preview.
const ALLOWED_IMAGE_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/svg+xml",
];

/// Builds the read-only script injected only into the isolated
/// `river-pilot-preview-world` script world for the active flavor's preview
/// scheme (`river-pilot-page:` for OSS, or a downstream scheme).
/// It never mutates the page DOM and is invisible to page scripts.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn preview_world_script() -> String {
    let page_scheme = scheme();
    PREVIEW_WORLD_SCRIPT_TEMPLATE.replace("__RIVER_PILOT_PAGE_SCHEME__", page_scheme)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
const PREVIEW_WORLD_SCRIPT_TEMPLATE: &str = r#"(() => {
  if (location.protocol !== '__RIVER_PILOT_PAGE_SCHEME__:') return;
  const session = location.host;
  const handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.riverPilotPreview;
  if (!session || !handler) return;
  const MAX_SELECTION_BYTES = 262144;
  const encoder = new TextEncoder();
  const addListener = EventTarget.prototype.addEventListener;
  const getById = Document.prototype.getElementById;
  const getByName = Document.prototype.getElementsByName;
  const closest = Element.prototype.closest;
  const getAttr = Element.prototype.getAttribute;
  const send = (payload) => {
    try { handler.postMessage(JSON.stringify(payload)); } catch {}
  };

  const now = Date.now;
  // The time is the isolated world's own clock, which page scripts cannot
  // reach: the window takes a page message only after a gesture it names.
  const reportInteract = (event) => {
    // A held key repeats: one press is one gesture.
    if (!event.isTrusted || event.repeat) return;
    send({ kind: 'interact', session, at: now() });
  };
  addListener.call(document, 'pointerdown', reportInteract, true);
  addListener.call(document, 'keydown', reportInteract, true);
  addListener.call(document, 'keydown', (event) => {
    if (
      event.isTrusted &&
      !event.defaultPrevented &&
      !event.repeat &&
      event.key === 'Escape' &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.altKey &&
      !event.shiftKey
    ) {
      send({ kind: 'escape', session });
    }
  }, false);

  const isMac = /mac/i.test(navigator.platform || '');
  addListener.call(document, 'click', (event) => {
    if (!event.isTrusted || event.defaultPrevented || event.button !== 0 || event.shiftKey || event.altKey) return;
    const external = isMac ? (event.metaKey && !event.ctrlKey) : (event.ctrlKey && !event.metaKey);
    if (!external && (event.metaKey || event.ctrlKey)) return;
    const target = event.target instanceof Element ? event.target : event.target && event.target.parentElement;
    const link = target instanceof Element ? closest.call(target, 'a[href], area[href]') : null;
    if (!link) return;
    const href = (getAttr.call(link, 'href') || '').trim();
    if (!href) return;
    if (link.namespaceURI === 'http://www.w3.org/1999/xhtml' && link.localName === 'a') {
      const sel = window.getSelection();
      if (link.textContent && link.textContent.trim() && sel && !sel.isCollapsed && sel.rangeCount > 0) {
        try {
          if (sel.getRangeAt(0).intersectsNode(link)) return;
        } catch {}
      }
      event.preventDefault();
      if (href.startsWith('#')) {
        if (external) return;
        try {
          const id = decodeURIComponent(href.slice(1));
          const el = id ? (getById.call(document, id) || getByName.call(document, id)[0]) : null;
          if (el) el.scrollIntoView();
        } catch {}
        return;
      }
      send(external ? { kind: 'link', session, href, external: true } : { kind: 'link', session, href });
      return;
    }
    event.preventDefault();
  }, false);

  let lastSelection = '';
  let suppressFindSelection = false;
  const reportSelection = () => {
    if (suppressFindSelection) return;
    const sel = window.getSelection();
    const raw = sel && !sel.isCollapsed && sel.rangeCount > 0 ? sel.toString() : '';
    const trimmed = raw.trim() ? raw : '';
    const normalized =
      trimmed && trimmed.length <= MAX_SELECTION_BYTES && encoder.encode(trimmed).length <= MAX_SELECTION_BYTES
        ? trimmed
        : '';
    if (normalized === lastSelection) return;
    lastSelection = normalized;
    send({ kind: 'selection', session, text: normalized });
  };
  addListener.call(document, 'selectionchange', reportSelection, false);

  const FIND_LIMIT = 2000;
  const FIND_MARK_LIMIT = 500;
  const FIND_TIME_BUDGET_MS = 200;
  const MAX_FIND_TEXT_BYTES = 2 * 1024 * 1024;
  const FIND_UNREAD = new Set([
    'style', 'script', 'noscript', 'template', 'defs', 'title', 'desc', 'input', 'select', 'textarea',
  ]);
  const FIND_BLOCKS = new Set([
    'address', 'article', 'aside', 'blockquote', 'br', 'caption', 'dd', 'details', 'div', 'dl',
    'dt', 'figcaption', 'figure', 'footer', 'h1', 'h2', 'h3', 'h4', 'h5', 'h6', 'header', 'hr',
    'li', 'main', 'nav', 'ol', 'p', 'pre', 'section', 'summary', 'table', 'tbody', 'td', 'text',
    'tfoot', 'th', 'thead', 'tr', 'ul',
  ]);
  let findId = 0;
  let findRanges = [];
  let findCurrent = 0;
  let findMore = false;
  let findAnchor = null;
  let findIndex = null;
  let findIndexRev = 0;
  let findObserver = null;
  let activeSearch = null;
  let findRefreshTimer = 0;
  let findStylesInstalled = false;
  let clearSuppressTimer = 0;
  let usedSelectionFallback = false;
  let savedSelectionRanges = null;
  let lastSentRev = 0;
  let lastSentText = '';
  let lastSentTruncated = false;
  let findRetryCount = 0;

  const installFindStyles = () => {
    if (findStylesInstalled) return;
    findStylesInstalled = true;
    const css =
      '::highlight(river-pilot-find){background-color:rgb(245 197 66 / 45%);}' +
      '::highlight(river-pilot-find-current){background-color:rgb(245 140 20 / 85%);color:#1c1c1c;}';
    try {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(css);
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
      return;
    } catch {}
    try {
      const style = document.createElement('style');
      style.setAttribute('data-river-pilot-find', '');
      style.textContent = css;
      (document.head || document.documentElement).appendChild(style);
    } catch {}
  };

  const restoreFallbackSelection = () => {
    if (!usedSelectionFallback) return;
    usedSelectionFallback = false;
    const saved = savedSelectionRanges;
    savedSelectionRanges = null;
    try {
      const sel = window.getSelection();
      if (!sel) return;
      if (clearSuppressTimer) {
        clearTimeout(clearSuppressTimer);
        clearSuppressTimer = 0;
      }
      suppressFindSelection = true;
      sel.removeAllRanges();
      if (saved) {
        for (const r of saved) {
          try {
            if (r.startContainer.isConnected && r.endContainer.isConnected) sel.addRange(r);
          } catch {}
        }
      }
      const raw = !sel.isCollapsed && sel.rangeCount > 0 ? sel.toString() : '';
      const trimmed = raw.trim() ? raw : '';
      const normalized =
        trimmed && trimmed.length <= MAX_SELECTION_BYTES && encoder.encode(trimmed).length <= MAX_SELECTION_BYTES
          ? trimmed
          : '';
      if (normalized !== lastSelection) {
        lastSelection = normalized;
        send({ kind: 'selection', session, text: normalized });
      }
      clearSuppressTimer = setTimeout(() => {
        clearSuppressTimer = 0;
        suppressFindSelection = false;
      }, 0);
    } catch {
      suppressFindSelection = false;
    }
  };

  const clearFindHighlights = () => {
    try {
      if (window.CSS && CSS.highlights) {
        CSS.highlights.delete('river-pilot-find');
        CSS.highlights.delete('river-pilot-find-current');
      }
    } catch {}
    restoreFallbackSelection();
    findRanges = [];
    findCurrent = 0;
    findMore = false;
  };

  const clearFindMarks = () => {
    activeSearch = null;
    if (findRefreshTimer) {
      clearTimeout(findRefreshTimer);
      findRefreshTimer = 0;
    }
    clearFindHighlights();
    findAnchor = null;
    findIndex = null;
    if (findObserver) {
      findObserver.disconnect();
      findObserver = null;
    }
  };

  const paintFindMarks = () => {
    if (!findRanges.length) {
      clearFindHighlights();
      return;
    }
    const active = findRanges[findCurrent];
    if (typeof Highlight !== 'undefined' && window.CSS && CSS.highlights) {
      installFindStyles();
      const total = findRanges.length;
      const half = Math.floor(FIND_MARK_LIMIT / 2);
      const start = Math.max(0, Math.min(findCurrent - half, total - FIND_MARK_LIMIT));
      const end = Math.min(total, start + FIND_MARK_LIMIT);
      const all = new Highlight();
      all.priority = 0;
      for (let i = start; i < end; i++) all.add(findRanges[i]);
      const cur = new Highlight(active);
      cur.priority = 1;
      CSS.highlights.set('river-pilot-find', all);
      CSS.highlights.set('river-pilot-find-current', cur);
      return;
    }
    try {
      const sel = window.getSelection();
      if (sel && active) {
        if (!usedSelectionFallback) {
          savedSelectionRanges = [];
          for (let i = 0; i < sel.rangeCount; i++) {
            try { savedSelectionRanges.push(sel.getRangeAt(i).cloneRange()); } catch {}
          }
          usedSelectionFallback = true;
        }
        if (clearSuppressTimer) clearTimeout(clearSuppressTimer);
        suppressFindSelection = true;
        sel.removeAllRanges();
        sel.addRange(active);
        const matchText = sel.toString();
        const normalized = matchText.trim() ? matchText : '';
        if (normalized !== lastSelection) {
          lastSelection = normalized;
          send({ kind: 'selection', session, text: normalized });
        }
        clearSuppressTimer = setTimeout(() => {
          clearSuppressTimer = 0;
          suppressFindSelection = false;
        }, 0);
      }
    } catch {
      suppressFindSelection = false;
    }
  };

  const revealFindRange = (range, cover) => {
    for (let el = range.startContainer.parentElement; el; el = el.parentElement) {
      if (el.localName === 'details' && !el.open) el.open = true;
    }
    const isScroll = (v) => v === 'auto' || v === 'scroll' || v === 'overlay';
    for (let el = range.startContainer.parentElement; el && el !== document.body && el !== document.documentElement; el = el.parentElement) {
      const wide = el.scrollWidth > el.clientWidth;
      const tall = el.scrollHeight > el.clientHeight;
      if (!wide && !tall) continue;
      const st = getComputedStyle(el);
      const box = el.getBoundingClientRect();
      const rect = range.getBoundingClientRect();
      if (wide && isScroll(st.overflowX)) {
        if (rect.left < box.left) el.scrollLeft += rect.left - box.left - 24;
        else if (rect.right > box.right) el.scrollLeft += rect.right - box.right + 24;
      }
      if (tall && isScroll(st.overflowY)) {
        if (rect.top < box.top) el.scrollTop += rect.top - box.top - 24;
        else if (rect.bottom > box.bottom) el.scrollTop += rect.bottom - box.bottom + 24;
      }
    }
    const rect = range.getBoundingClientRect();
    const visibleTop = Math.max(0, Number.isFinite(cover) ? cover : 0);
    const visibleBottom = window.innerHeight || document.documentElement.clientHeight || 0;
    const visibleRight = window.innerWidth || document.documentElement.clientWidth || 0;
    let dx = 0;
    let dy = 0;
    if (visibleRight > 0 && (rect.height > 0 || rect.width > 0)) {
      if (rect.left < 0 || rect.right > visibleRight) {
        dx = (rect.left + rect.right) / 2 - visibleRight / 2;
      }
    }
    if (visibleBottom > visibleTop && (rect.height > 0 || rect.width > 0)) {
      if (rect.top < visibleTop || rect.bottom > visibleBottom) {
        dy = (rect.top + rect.bottom) / 2 - (visibleTop + visibleBottom) / 2;
      }
    }
    if (dx !== 0 || dy !== 0) {
      window.scrollBy(dx, dy);
    }
  };

  const collectFindIndex = () => {
    const parts = [];
    const nodes = [];
    const starts = [];
    const lengths = [];
    const maps = [];
    let pos = 0;
    let lastWasSpace = true;
    let truncated = false;
    let visited = 0;
    const t0 = performance.now();
    const pushSep = () => {
      if (pos > 0 && parts[parts.length - 1] !== '\n') {
        parts.push('\n');
        pos += 1;
        lastWasSpace = true;
      }
    };
    const walk = (node, pre) => {
      if (truncated) return;
      if ((++visited & 255) === 0 && performance.now() - t0 > FIND_TIME_BUDGET_MS) {
        truncated = true;
        return;
      }
      if (node.nodeType === Node.TEXT_NODE) {
        let raw = node.data || '';
        if (!raw) return;
        const remaining = MAX_FIND_TEXT_BYTES - pos;
        if (remaining <= 0) {
          truncated = true;
          return;
        }
        if (raw.length > remaining) {
          raw = raw.slice(0, remaining);
          if (/[\ud800-\udbff]$/.test(raw)) raw = raw.slice(0, -1);
          truncated = true;
        }
        if (!raw) return;
        if (pre) {
          nodes.push(node);
          starts.push(pos);
          lengths.push(raw.length);
          maps.push(null);
          parts.push(raw);
          pos += raw.length;
          lastWasSpace = /\s$/.test(raw);
          return;
        }
        let out = '';
        const map = [];
        for (let i = 0; i < raw.length; i++) {
          const ch = raw[i];
          if (ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === '\f') {
            if (!lastWasSpace) {
              map.push(i);
              out += ' ';
              lastWasSpace = true;
            }
          } else {
            map.push(i);
            out += ch;
            lastWasSpace = false;
          }
        }
        if (!out) return;
        map.push(raw.length);
        nodes.push(node);
        starts.push(pos);
        lengths.push(out.length);
        maps.push(map);
        parts.push(out);
        pos += out.length;
        return;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) return;
      const el = node;
      const tag = (el.localName || '').toLowerCase();
      if (FIND_UNREAD.has(tag) || el.hasAttribute('hidden')) return;
      const st = getComputedStyle(el);
      if (st.display === 'none' || st.visibility === 'hidden') return;
      const ws = st.whiteSpace || '';
      const childPre = ws === 'pre' || ws === 'pre-wrap' || ws === 'break-spaces';
      const block = FIND_BLOCKS.has(tag);
      if (block) pushSep();
      for (let child = el.firstChild; child; child = child.nextSibling) {
        walk(child, childPre);
        if (truncated) return;
      }
      if (block) pushSep();
    };
    if (document.body) walk(document.body, false);
    const text = parts.join('');
    return { text, lower: null, nodes, starts, lengths, maps, truncated };
  };

  const ensureFindIndex = () => {
    if (!findIndex) {
      findIndex = collectFindIndex();
      findIndexRev += 1;
      if (!findObserver && document.body && typeof MutationObserver !== 'undefined') {
        findObserver = new MutationObserver(() => {
          findIndex = null;
          findRanges = [];
          if (!activeSearch) return;
          if (!findRefreshTimer) {
            findRefreshTimer = setTimeout(() => {
              findRefreshTimer = 0;
              const current = activeSearch;
              if (!current) return;
              if (current.mode === 'literal') {
                runLiteralFind(current.id, current.query, current.matchCase, current.cover);
              } else {
                readFindText(current.id, false, current.cover);
              }
            }, 250);
          }
        });
        findObserver.observe(document.body, {
          childList: true,
          subtree: true,
          characterData: true,
          attributes: true,
          attributeFilter: ['hidden', 'style', 'class'],
        });
      }
    }
    return findIndex;
  };

  const locateNode = (starts, lengths, offset) => {
    let lo = 0;
    let hi = starts.length - 1;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      if (offset < starts[mid]) hi = mid - 1;
      else if (offset >= starts[mid] + lengths[mid]) lo = mid + 1;
      else return mid;
    }
    return -1;
  };

  const finishFrameFind = (id, idx, offsets, more, cover) => {
    const ranges = [];
    const pairs = Math.min(offsets.length - (offsets.length & 1), FIND_LIMIT * 2);
    for (let i = 0; i < pairs; i += 2) {
      const sOff = offsets[i];
      const eOff = offsets[i + 1];
      if (typeof sOff !== 'number' || typeof eOff !== 'number' || eOff <= sOff) continue;
      const sIdx = locateNode(idx.starts, idx.lengths, sOff);
      const eIdx = locateNode(idx.starts, idx.lengths, eOff - 1);
      if (sIdx !== -1 && eIdx !== -1) {
        const sRel = sOff - idx.starts[sIdx];
        const eRel = eOff - idx.starts[eIdx];
        const sMap = idx.maps[sIdx];
        const eMap = idx.maps[eIdx];
        const range = document.createRange();
        range.setStart(idx.nodes[sIdx], sMap ? sMap[sRel] : sRel);
        range.setEnd(idx.nodes[eIdx], eMap ? eMap[eRel] : eRel);
        ranges.push(range);
      }
    }
    const isMore = Boolean(more || idx.truncated);
    if (!ranges.length) {
      clearFindHighlights();
      findMore = isMore;
      send({ kind: 'find', session, id, count: 0, current: 0, more: isMore });
      return;
    }
    findRanges = ranges;
    findMore = isMore;
    let chosen = -1;
    if (findAnchor && findAnchor.node && findAnchor.node.isConnected) {
      try {
        const pt = document.createRange();
        const len = findAnchor.node.length ?? findAnchor.node.childNodes.length;
        pt.setStart(findAnchor.node, Math.min(findAnchor.offset, len));
        let lo = 0;
        let hi = ranges.length;
        while (lo < hi) {
          const mid = (lo + hi) >> 1;
          if (ranges[mid].compareBoundaryPoints(Range.START_TO_START, pt) >= 0) hi = mid;
          else lo = mid + 1;
        }
        chosen = Math.min(lo, ranges.length - 1);
      } catch {}
    }
    if (chosen === -1) {
      const top = Math.max(0, Number.isFinite(cover) ? cover : 0);
      const bottom = window.innerHeight || document.documentElement.clientHeight || 0;
      for (let i = 0; i < ranges.length; i++) {
        const r = ranges[i].getBoundingClientRect();
        if (r.bottom > top && r.top < bottom && (r.height > 0 || r.width > 0)) {
          chosen = i;
          break;
        }
      }
      if (chosen === -1) chosen = 0;
    }
    findCurrent = chosen;
    findAnchor = { node: ranges[chosen].startContainer, offset: ranges[chosen].startOffset };
    paintFindMarks();
    revealFindRange(ranges[chosen], cover);
    send({ kind: 'find', session, id, count: ranges.length, current: findCurrent, more: findMore });
  };

  const lowerIndexOf = (idx) => {
    if (idx.lower) return idx.lower;
    const folded = idx.text.toLowerCase();
    if (folded.length === idx.text.length) {
      idx.lower = { text: folded, map: null };
      return idx.lower;
    }
    // Preserve exact UTF-16 offsets when case folding changes string length (e.g. "İ" -> "i\u0307").
    const parts = [];
    const map = [];
    for (let i = 0; i < idx.text.length; i++) {
      const ch = idx.text[i];
      const low = ch.toLowerCase();
      parts.push(low);
      for (let j = 0; j < low.length; j++) map.push(i);
    }
    map.push(idx.text.length);
    idx.lower = { text: parts.join(''), map };
    return idx.lower;
  };

  // Literal search uses a single linear-time forward indexOf pass (no user RegExp on the preview thread).
  const runLiteralFind = (id, query, matchCase, cover) => {
    findId = id;
    if (findRefreshTimer) {
      clearTimeout(findRefreshTimer);
      findRefreshTimer = 0;
    }
    if (typeof query !== 'string' || !query || query.length > 16384) {
      activeSearch = null;
      clearFindHighlights();
      send({ kind: 'find', session, id, count: 0, current: 0 });
      return;
    }
    activeSearch = { mode: 'literal', id, query, matchCase: Boolean(matchCase), cover };
    const idx = ensureFindIndex();
    const folded = matchCase ? null : lowerIndexOf(idx);
    const needle = matchCase ? query : query.toLowerCase();
    const haystack = folded ? folded.text : idx.text;
    const offsetMap = folded ? folded.map : null;
    const offsets = [];
    let more = false;
    // A needle without '\n' can never span across a line break, so one forward pass suffices.
    if (needle.length > 0 && !needle.includes('\n')) {
      let at = haystack.indexOf(needle);
      while (at !== -1) {
        if (offsets.length >= FIND_LIMIT * 2) {
          more = true;
          break;
        }
        const rawStart = offsetMap ? offsetMap[at] : at;
        const rawEnd = offsetMap ? offsetMap[at + needle.length] : at + needle.length;
        if (rawEnd > rawStart) offsets.push(rawStart, rawEnd);
        at = haystack.indexOf(needle, at + needle.length);
      }
    }
    finishFrameFind(id, idx, offsets, more, cover);
  };

  const readFindText = (id, isRetry, cover) => {
    if (!isRetry) findRetryCount = 0;
    findId = id;
    if (findRefreshTimer) {
      clearTimeout(findRefreshTimer);
      findRefreshTimer = 0;
    }
    activeSearch = { mode: 'regex', id, cover: cover ?? (activeSearch ? activeSearch.cover : 0) };
    const idx = ensureFindIndex();
    let text = idx.text;
    let truncated = idx.truncated;
    if (text.length > MAX_FIND_TEXT_BYTES || encoder.encode(text).length > MAX_FIND_TEXT_BYTES) {
      truncated = true;
      let hi = Math.min(text.length, MAX_FIND_TEXT_BYTES);
      while (hi > 0 && encoder.encode(text.slice(0, hi)).length > MAX_FIND_TEXT_BYTES) {
        hi = Math.floor(hi * 0.9);
      }
      text = text.slice(0, hi);
      if (/[\ud800-\udbff]$/.test(text)) text = text.slice(0, -1);
    }
    lastSentRev = findIndexRev;
    lastSentText = text;
    lastSentTruncated = truncated;
    send({ kind: 'find_text', session, id, revision: findIndexRev, text, truncated });
  };

  const applyFindOffsets = (id, revision, offsets, more, cover) => {
    // Reject delayed worker replies for an older snapshot revision.
    if (id !== findId || !Array.isArray(offsets) || revision !== lastSentRev) return;
    if (activeSearch && activeSearch.id === id) activeSearch.cover = cover;
    if (!findIndex || revision !== findIndexRev) {
      const fresh = ensureFindIndex();
      const unchanged = lastSentTruncated
        ? fresh.text.startsWith(lastSentText)
        : fresh.text === lastSentText;
      if (!unchanged) {
        if (findRetryCount < 2) {
          findRetryCount += 1;
          readFindText(id, true, cover);
          return;
        }
        // Retries exhausted on a continuously mutating page: never apply stale offsets to changed text.
        clearFindHighlights();
        findMore = true;
        send({ kind: 'find', session, id, count: 0, current: 0, more: true });
        return;
      }
      finishFrameFind(id, fresh, offsets, Boolean(more), cover);
      return;
    }
    finishFrameFind(id, findIndex, offsets, Boolean(more), cover);
  };

  const stepFrameFind = (id, delta, cover) => {
    if (id !== findId || !findRanges.length) return;
    const len = findRanges.length;
    const step = Number.isFinite(delta) ? Math.trunc(delta) : 1;
    findCurrent = ((findCurrent + step) % len + len) % len;
    const active = findRanges[findCurrent];
    findAnchor = { node: active.startContainer, offset: active.startOffset };
    paintFindMarks();
    revealFindRange(active, cover);
    send({ kind: 'find', session, id, count: len, current: findCurrent, more: findMore });
  };

  const hashes = [location.hash];
  let hashPos = 0;
  let lastHistoryLength = history.length;
  addListener.call(window, 'hashchange', () => {
    const next = location.hash;
    const len = history.length;
    const grew = len > lastHistoryLength;
    lastHistoryLength = len;
    if (!grew && hashPos > 0 && hashes[hashPos - 1] === next) {
      hashPos -= 1;
      send({ kind: 'history', session, delta: -1, pos: hashPos });
    } else if (!grew && hashPos + 1 < hashes.length && hashes[hashPos + 1] === next) {
      hashPos += 1;
      send({ kind: 'history', session, delta: 1, pos: hashPos });
    } else {
      hashes.splice(hashPos + 1);
      hashes.push(next);
      hashPos = hashes.length - 1;
    }
  }, false);

  addListener.call(window, 'message', (event) => {
    if (!event.isTrusted || event.source !== window.parent) return;
    const data = event.data;
    if (!data || typeof data !== 'object') return;
    if (data.type === 'river-pilot.clearSelection') {
      const sel = window.getSelection();
      if (sel) sel.removeAllRanges();
      lastSelection = '';
      send({ kind: 'selection', session, text: '' });
    } else if (data.type === 'river-pilot.find') {
      if (typeof data.id === 'number') runLiteralFind(data.id, data.query, Boolean(data.matchCase), data.cover);
    } else if (data.type === 'river-pilot.findRead') {
      if (typeof data.id === 'number') readFindText(data.id, false, data.cover);
    } else if (data.type === 'river-pilot.findApply') {
      if (typeof data.id === 'number' && typeof data.revision === 'number') {
        applyFindOffsets(data.id, data.revision, data.offsets, data.more, data.cover);
      }
    } else if (data.type === 'river-pilot.findStep') {
      if (typeof data.id === 'number') stepFrameFind(data.id, data.delta, data.cover);
    } else if (data.type === 'river-pilot.findClear') {
      clearFindMarks();
    }
  }, false);
})();"#;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewOpen {
    pub session: String,
    pub url: String,
    /// Lowercase hex SHA-256 of the exact HTML bytes this session serves: the
    /// provenance a page reply from this preview names.
    pub sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PreviewBridgeEvent {
    Link {
        session: String,
        href: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        external: bool,
    },
    Selection {
        session: String,
        text: String,
    },
    History {
        session: String,
        delta: i8,
        pos: u32,
    },
    /// A trusted pointer or key press in the page, at `at` (milliseconds since
    /// the epoch, as the isolated world's clock read it).
    Interact {
        session: String,
        at: u64,
    },
    /// A trusted unhandled Escape key pressed inside the preview frame.
    Escape {
        session: String,
    },
    /// Match count and active index reported by in-frame find (`river-pilot.find`).
    Find {
        session: String,
        id: u32,
        count: u32,
        current: u32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        more: bool,
    },
    /// Extracted visible text reported to the parent window for cancellable worker regex search.
    FindText {
        session: String,
        id: u32,
        revision: u32,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
}

struct PreviewSession {
    /// Raw HTML bytes served once on the initial document fetch.
    html: Option<Vec<u8>>,
    /// Exact URL path for the HTML document within this session.
    index_path: String,
    /// Base directory for relative workspace images (`Request::ReadImage.cwd`).
    cwd: Option<String>,
    /// Owning daemon host for workspace images (`None` = local daemon).
    host: Option<String>,
    /// Whether inline page scripts and session-scoped workspace images are
    /// permitted. Interactive HTML files set `true`; rich HTML briefs set
    /// `false` so `default-src 'none'` blocks all page scripts and local reads.
    allow_scripts: bool,
}

#[derive(Default)]
struct SessionStore {
    order: VecDeque<String>,
    sessions: HashMap<String, PreviewSession>,
}

/// Active HTML preview sessions held in memory for the main window.
#[derive(Default)]
pub struct PagePreviews {
    inner: Mutex<SessionStore>,
}

impl PagePreviews {
    /// Registers a new preview session and returns its unique session id and
    /// `river-pilot-page://` document URL. When `allow_scripts` is `false`,
    /// the document is served with a scriptless `default-src 'none'` CSP and
    /// cannot read workspace images.
    pub fn open(
        &self,
        html: String,
        cwd: Option<String>,
        host: Option<String>,
        allow_scripts: bool,
    ) -> PreviewOpen {
        let session = Uuid::new_v4().simple().to_string();
        let sha256 = sha256_hex(html.as_bytes());
        let cwd = if allow_scripts {
            cwd.filter(|value| !value.is_empty())
        } else {
            None
        };
        let host = if allow_scripts { host } else { None };
        let index_path = document_path(cwd.as_deref());
        let url = preview_url_for(&session, &index_path, cfg!(windows));
        let mut store = self.inner.lock();
        while store.sessions.len() >= MAX_SESSIONS {
            let Some(oldest) = store.order.pop_front() else {
                break;
            };
            store.sessions.remove(&oldest);
        }
        store.order.push_back(session.clone());
        store.sessions.insert(
            session.clone(),
            PreviewSession {
                html: Some(html.into_bytes()),
                index_path,
                cwd,
                host,
                allow_scripts,
            },
        );
        PreviewOpen {
            session,
            url,
            sha256,
        }
    }

    /// Removes a preview session so no further document or image loads succeed
    /// for it.
    pub fn close(&self, session: &str) {
        let mut store = self.inner.lock();
        if store.sessions.remove(session).is_some() {
            store.order.retain(|id| id != session);
        }
    }

    /// Whether `session` is currently registered.
    pub fn contains(&self, session: &str) -> bool {
        self.inner.lock().sessions.contains_key(session)
    }

    fn resolve_request(&self, session_id: &str, request_path: &str) -> Option<ResolvedRequest> {
        let mut store = self.inner.lock();
        let session = store.sessions.get_mut(session_id)?;
        if request_path == session.index_path {
            let html = session.html.take()?;
            return Some(ResolvedRequest::Html {
                session: session_id.to_owned(),
                bytes: html,
                allow_scripts: session.allow_scripts,
            });
        }
        if !session.allow_scripts {
            return None;
        }
        let image_path = resolve_image_path(request_path, session.cwd.as_deref())?;
        Some(ResolvedRequest::Image {
            path: image_path,
            cwd: session.cwd.clone().unwrap_or_default(),
            host: session.host.clone(),
        })
    }
}

enum ResolvedRequest {
    Html {
        session: String,
        bytes: Vec<u8>,
        allow_scripts: bool,
    },
    Image {
        path: String,
        cwd: String,
        host: Option<String>,
    },
}

/// Registers an HTML document for sandboxed preview under a fresh one-shot
/// `river-pilot-page:` session.
#[tauri::command]
pub fn page_preview_open(
    html: String,
    cwd: Option<String>,
    host: Option<String>,
    allow_scripts: Option<bool>,
    previews: tauri::State<'_, PagePreviews>,
) -> PreviewOpen {
    previews.open(html, cwd, host, allow_scripts.unwrap_or(true))
}

/// Closes a previously opened `river-pilot-page:` preview session.
#[tauri::command]
pub fn page_preview_close(session: String, previews: tauri::State<'_, PagePreviews>) {
    previews.close(&session);
}

/// Builds the iframe URL for a preview session. On macOS/Linux WebKit uses the
/// custom scheme directly (`river-pilot-page://{session}{index_path}`); on
/// Windows WebView2 `wry` intercepts `http://{scheme}.{session}.localhost/...`
/// and reverts it to `{scheme}://{session}.localhost/...` for our protocol
/// handler, keeping `{session}` in the host so root-relative `<img src="/...">`
/// URLs preserve session routing and unique per-session CSP origins.
fn preview_url_for(session: &str, index_path: &str, windows: bool) -> String {
    format!("{}{index_path}", preview_origin_for(session, windows))
}

fn preview_origin_for(session: &str, windows: bool) -> String {
    let page_scheme = scheme();
    if windows {
        format!("http://{page_scheme}.{session}.localhost")
    } else {
        format!("{page_scheme}://{session}")
    }
}

/// Extracts `(session_id, request_path)` from a custom-protocol request URI.
/// Handles both `{scheme}://{session}{path}` (macOS/Linux) and
/// `{scheme}://{session}.localhost{path}` (reverted by `wry` from Windows
/// WebView2's `http://{scheme}.{session}.localhost{path}`).
fn parse_preview_uri<'a>(host: &'a str, path: &'a str) -> Option<(&'a str, &'a str)> {
    let session = host.strip_suffix(".localhost").unwrap_or(host);
    (!session.is_empty()).then_some((session, path))
}

fn is_windows_preview_host(host: &str, page_scheme: &str) -> bool {
    let Some(rest) = host.strip_prefix(page_scheme) else {
        return false;
    };
    let Some(rest) = rest.strip_prefix('.') else {
        return false;
    };
    let Some(session) = rest.strip_suffix(".localhost") else {
        return false;
    };
    session.len() == 32
        && session
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Response `Content-Security-Policy` for a preview HTML document.
pub fn document_csp(session: &str) -> String {
    document_csp_for(session, cfg!(windows))
}

/// Response `Content-Security-Policy` for a scriptless HTML brief document.
///
/// `default-src 'none'` (without `script-src`) blocks all page scripts, inline
/// handlers, and external fetches; `sandbox allow-scripts` (without
/// `allow-same-origin`) keeps the frame in an opaque origin while letting
/// WebKit's isolated `river-pilot-preview-world` deliver trusted link clicks
/// and text selection events.
pub fn brief_document_csp() -> &'static str {
    "default-src 'none'; style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; form-action 'none'; base-uri 'none'; frame-src 'none'; sandbox allow-scripts"
}

fn document_csp_for(session: &str, windows: bool) -> String {
    let img_origin = preview_origin_for(session, windows);
    format!(
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src {img_origin} data: blob:; font-src data:; media-src data: blob:; form-action 'none'; base-uri 'none'; frame-src 'none'; sandbox allow-scripts"
    )
}

/// Main-window `on_navigation` allowlist: permits River Pilot's own app shell
/// (`tauri://localhost`, plus `http://tauri.localhost` on Windows WebView2),
/// `about:` (including `about:blank`/`about:srcdoc`), preview iframes
/// (`river-pilot-page:`, plus `http://{page_scheme}.{32-hex-session}.localhost`
/// on Windows), and the Vite dev server in dev builds. Blocks any web or
/// `file:` navigation of the main window or its sub-frames.
pub fn allow_main_navigation(url: &Url) -> bool {
    allow_navigation(url, tauri::is_dev())
}

pub fn allow_navigation(url: &Url, dev: bool) -> bool {
    allow_navigation_for(url, dev, cfg!(windows))
}

fn allow_navigation_for(url: &Url, dev: bool, windows: bool) -> bool {
    let page_scheme = scheme();
    let dev_port = river_pilot_core::flavor::current().dev_port;
    match url.scheme() {
        "tauri" | "about" => true,
        s if s == page_scheme => true,
        "http" => {
            if windows
                && url.port().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && let Some(host) = url.host_str()
                && (host == "tauri.localhost" || is_windows_preview_host(host, page_scheme))
            {
                return true;
            }
            dev && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
                && url.port() == Some(dev_port)
        }
        _ => false,
    }
}

/// Asynchronous custom URI scheme handler for `river-pilot-page://`.
pub fn protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    request: HttpRequest<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    if ctx.webview_label() != "main" {
        responder.respond(not_found());
        return;
    }
    if request.method() != tauri::http::Method::GET {
        responder.respond(not_found());
        return;
    }
    let Some(host) = request.uri().host() else {
        responder.respond(not_found());
        return;
    };
    let Some((session_id, request_path)) = parse_preview_uri(host, request.uri().path()) else {
        responder.respond(not_found());
        return;
    };
    let previews = ctx.app_handle().state::<PagePreviews>();
    let Some(resolved) = previews.resolve_request(session_id, request_path) else {
        responder.respond(not_found());
        return;
    };
    match resolved {
        ResolvedRequest::Html {
            session,
            bytes,
            allow_scripts,
        } => {
            responder.respond(html_response(&session, bytes, allow_scripts));
        }
        ResolvedRequest::Image { path, cwd, host } => {
            let Some(hub) = ctx
                .app_handle()
                .try_state::<Hub>()
                .map(|state| state.0.clone())
            else {
                responder.respond(not_found());
                return;
            };
            tauri::async_runtime::spawn(async move {
                let response = match hub
                    .request(Request::ReadImage {
                        path: path.clone(),
                        cwd,
                        host,
                    })
                    .await
                {
                    Ok(value) => value["url"]
                        .as_str()
                        .and_then(decode_image_data_url)
                        .map(|(mime, bytes)| image_response(mime, bytes))
                        .unwrap_or_else(not_found),
                    Err(error) => {
                        debug!(%path, error = %format!("{error:#}"), "preview image not available");
                        not_found()
                    }
                };
                responder.respond(response);
            });
        }
    }
}

fn html_response(session: &str, bytes: Vec<u8>, allow_scripts: bool) -> HttpResponse<Vec<u8>> {
    let csp = if allow_scripts {
        document_csp(session)
    } else {
        brief_document_csp().to_owned()
    };
    HttpResponse::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header("Content-Security-Policy", csp)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(bytes)
        .expect("static HTML response headers are valid")
}

fn image_response(mime: &str, bytes: Vec<u8>) -> HttpResponse<Vec<u8>> {
    HttpResponse::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, mime)
        .header("Content-Security-Policy", "default-src 'none'; sandbox")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(bytes)
        .expect("static image response headers are valid")
}

fn not_found() -> HttpResponse<Vec<u8>> {
    HttpResponse::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Vec::new())
        .expect("static 404 response headers are valid")
}

/// Lowercase hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Extracts a Windows UNC or extended-length root prefix (`\\?\UNC\`, `\\?\`,
/// or `\\`) along with the remaining path tail.
fn windows_root_prefix(p: &str) -> Option<(&'static str, &str)> {
    if let Some(rest) = p
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| p.strip_prefix(r"\\?\unc\"))
    {
        return Some((r"\\?\UNC\", rest));
    }
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        return Some((r"\\?\", rest));
    }
    if let Some(rest) = p.strip_prefix(r"\\") {
        return Some((r"\\", rest));
    }
    None
}

/// Whether `p` is a Windows filesystem path (drive prefix like `C:\` / `C:/`,
/// UNC `\\server\share`, or extended-length `\\?\...`), as opposed to a POSIX
/// `/...` path where `\` is a valid literal filename character.
fn is_windows_path(p: &str) -> bool {
    let b = p.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
        || windows_root_prefix(p).is_some()
}

/// Builds the session's document path, encoding `cwd` under `/__doc__` so
/// relative `<img>` URLs preserve directory hierarchy and `../` traversal.
/// Splits on `\` only for Windows paths so literal backslashes in local or
/// remote Unix directories are preserved verbatim, and strips any UNC or
/// extended-length (`\\?\`) root prefix before encoding so `resolve_image_path`
/// can reconstruct it losslessly.
fn document_path(cwd: Option<&str>) -> String {
    let Some(dir) = cwd.filter(|value| !value.is_empty()) else {
        return format!("/{INDEX_NAME}");
    };
    let mut path = String::from(DOC_PREFIX);
    if is_windows_path(dir) {
        let tail = windows_root_prefix(dir).map_or(dir, |(_, rest)| rest);
        for segment in tail
            .split(['/', '\\'])
            .filter(|segment| !segment.is_empty())
        {
            path.push('/');
            percent_encode_segment(segment, &mut path);
        }
    } else {
        for segment in dir.split('/').filter(|segment| !segment.is_empty()) {
            path.push('/');
            percent_encode_segment(segment, &mut path);
        }
    }
    path.push('/');
    path.push_str(INDEX_NAME);
    path
}

/// Reconstructs a decoded Windows filesystem path from a URL path segment
/// sequence (restoring any UNC / extended-length root from `cwd`, or stripping
/// the leading `/` before a drive prefix `"/C:/foo"` -> `"C:/foo"`).
fn reconstruct_windows_path(decoded: String, cwd: Option<&str>) -> String {
    if let Some((prefix, _)) = cwd.and_then(windows_root_prefix) {
        let tail = decoded.trim_start_matches('/').replace('/', "\\");
        return format!("{prefix}{tail}");
    }
    let bytes = decoded.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/'
    {
        return decoded[1..].to_owned();
    }
    decoded
}

/// Maps a non-document `river-pilot-page://` URL path back to a filesystem path for
/// `Request::ReadImage`.
fn resolve_image_path(request_path: &str, cwd: Option<&str>) -> Option<String> {
    if request_path.is_empty() || request_path == "/" {
        return None;
    }
    let windows_cwd = cwd.is_some_and(is_windows_path);
    if let Some(rest) = request_path.strip_prefix(DOC_PREFIX) {
        if rest.is_empty() || rest == "/" {
            return None;
        }
        if !rest.starts_with('/') {
            return None;
        }
        // Only valid when the preview had a base directory.
        cwd.filter(|value| !value.is_empty())?;
        let decoded = percent_decode(rest)?;
        return Some(if windows_cwd {
            reconstruct_windows_path(decoded, cwd)
        } else {
            decoded
        });
    }
    // Absolute path (`<img src="/tmp/foo.png">`).
    let decoded = percent_decode(request_path)?;
    Some(if windows_cwd {
        reconstruct_windows_path(decoded, None)
    } else {
        decoded
    })
}

fn percent_encode_segment(segment: &str, out: &mut String) {
    for byte in segment.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let decoded = String::from_utf8(out).ok()?;
    if decoded.contains('\0') {
        return None;
    }
    Some(decoded)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes a `data:<mime>;base64,<payload>` URL produced by `files::read_image`.
fn decode_image_data_url(url: &str) -> Option<(&'static str, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, encoded) = rest.split_once(',')?;
    let mime = meta.strip_suffix(";base64")?;
    let allowed = ALLOWED_IMAGE_MIMES
        .iter()
        .copied()
        .find(|candidate| *candidate == mime)?;
    let bytes = STANDARD.decode(encoded).ok()?;
    Some((allowed, bytes))
}

/// Validates a JSON message received from the isolated preview script world and
/// returns the parsed event if its session is active and within bounds.
fn parse_bridge_message(raw: &str, previews: &PagePreviews) -> Option<PreviewBridgeEvent> {
    let event: PreviewBridgeEvent = serde_json::from_str(raw).ok()?;
    match event {
        PreviewBridgeEvent::Link {
            session,
            href,
            external,
        } => {
            if !previews.contains(&session) || href.is_empty() || href.len() > MAX_HREF_BYTES {
                return None;
            }
            Some(PreviewBridgeEvent::Link {
                session,
                href,
                external,
            })
        }
        PreviewBridgeEvent::Selection { session, text } => {
            if !previews.contains(&session) {
                return None;
            }
            // Oversized selections clear any previously cached selection instead of
            // leaving stale text quotable.
            let text = if text.len() > MAX_SELECTION_BYTES {
                String::new()
            } else {
                text
            };
            Some(PreviewBridgeEvent::Selection { session, text })
        }
        PreviewBridgeEvent::History {
            session,
            delta,
            pos,
        } => (previews.contains(&session) && matches!(delta, -1 | 1)).then_some(
            PreviewBridgeEvent::History {
                session,
                delta,
                pos,
            },
        ),
        PreviewBridgeEvent::Interact { session, at } => previews
            .contains(&session)
            .then_some(PreviewBridgeEvent::Interact { session, at }),
        PreviewBridgeEvent::Escape { session } => previews
            .contains(&session)
            .then_some(PreviewBridgeEvent::Escape { session }),
        PreviewBridgeEvent::Find {
            session,
            id,
            count,
            current,
            more,
        } => {
            if !previews.contains(&session) || count > MAX_FIND_MATCHES {
                return None;
            }
            if (count == 0 && current != 0) || (count > 0 && current >= count) {
                return None;
            }
            Some(PreviewBridgeEvent::Find {
                session,
                id,
                count,
                current,
                more,
            })
        }
        PreviewBridgeEvent::FindText {
            session,
            id,
            revision,
            text,
            truncated,
        } => {
            if !previews.contains(&session) || text.len() > MAX_FIND_TEXT_BYTES {
                return None;
            }
            Some(PreviewBridgeEvent::FindText {
                session,
                id,
                revision,
                text,
                truncated,
            })
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn handle_bridge_message<R: Runtime>(app: &AppHandle<R>, raw: &str) {
    let previews = app.state::<PagePreviews>();
    let Some(event) = parse_bridge_message(raw, &previews) else {
        return;
    };
    if let Err(error) = app.emit(EVENT, event) {
        error!(%error, "emitting preview bridge event");
    }
}

/// Installs the isolated-world preview script and native message handler on the
/// Linux WebKitGTK main webview.
#[cfg(target_os = "linux")]
pub fn install_linux(window: &tauri::WebviewWindow) -> anyhow::Result<()> {
    use anyhow::Context;
    use webkit2gtk::{
        UserContentInjectedFrames, UserContentManagerExt, UserScript, UserScriptInjectionTime,
        WebViewExt,
    };

    let app = window.app_handle().clone();
    window
        .with_webview(move |webview| {
            let Some(manager) = webview.inner().user_content_manager() else {
                warn!("WebKitGTK main webview has no user content manager");
                return;
            };
            if !manager.register_script_message_handler_in_world(HANDLER, WORLD) {
                warn!("failed to register isolated preview message handler");
                return;
            }
            let app_for_msg = app.clone();
            manager.connect_script_message_received(Some(HANDLER), move |_, result| {
                if let Some(value) = result.js_value() {
                    let raw = value.to_string();
                    handle_bridge_message(&app_for_msg, &raw);
                }
            });
            let world_script = preview_world_script();
            let script = UserScript::for_world(
                &world_script,
                UserContentInjectedFrames::AllFrames,
                UserScriptInjectionTime::End,
                WORLD,
                &[],
                &[],
            );
            manager.add_script(&script);
        })
        .context("Installing isolated preview bridge on WebKitGTK")
}

/// Installs the isolated-world preview script and native message handler on the
/// macOS `WKWebViewConfiguration` before the main `WKWebView` is created.
#[cfg(target_os = "macos")]
pub fn install_macos(
    config: &objc2_web_kit::WKWebViewConfiguration,
    app: AppHandle,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use objc2::{
        DefinedClass, MainThreadMarker, MainThreadOnly, define_class, rc::Retained,
        runtime::ProtocolObject,
    };
    use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
    use objc2_web_kit::{
        WKContentWorld, WKScriptMessage, WKScriptMessageHandler, WKUserContentController,
        WKUserScript, WKUserScriptInjectionTime,
    };

    struct HandlerIvars {
        app: AppHandle,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements and `PreviewMessageHandler`
        // has no custom `Drop`.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RiverPilotPreviewMessageHandler"]
        #[ivars = HandlerIvars]
        struct PreviewMessageHandler;

        unsafe impl NSObjectProtocol for PreviewMessageHandler {}

        unsafe impl WKScriptMessageHandler for PreviewMessageHandler {
            #[unsafe(method(userContentController:didReceiveScriptMessage:))]
            fn did_receive(
                &self,
                _controller: &WKUserContentController,
                message: &WKScriptMessage,
            ) {
                // SAFETY: `body` returns the Objective-C payload passed to
                // `postMessage`; we downcast to `NSString`.
                let body = unsafe { message.body() };
                if let Ok(text) = body.downcast::<NSString>() {
                    handle_bridge_message(&self.ivars().app, &text.to_string());
                }
            }
        }
    );

    let mtm = MainThreadMarker::new()
        .context("Installing isolated preview bridge off the main thread")?;
    let handler: Retained<PreviewMessageHandler> = {
        let allocated = PreviewMessageHandler::alloc(mtm).set_ivars(HandlerIvars { app });
        // SAFETY: `init` is `NSObject`'s designated initializer.
        unsafe { objc2::msg_send![super(allocated), init] }
    };
    // SAFETY: all calls are standard WKUserContentController / WKContentWorld /
    // WKUserScript main-thread APIs on the live `WKWebViewConfiguration`.
    unsafe {
        let controller = config.userContentController();
        let world = WKContentWorld::worldWithName(&NSString::from_str(WORLD), mtm);
        controller.addScriptMessageHandler_contentWorld_name(
            ProtocolObject::from_ref(&*handler),
            &world,
            &NSString::from_str(HANDLER),
        );
        let world_script = preview_world_script();
        let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
            WKUserScript::alloc(mtm),
            &NSString::from_str(&world_script),
            WKUserScriptInjectionTime::AtDocumentEnd,
            false,
            &world,
        );
        controller.addUserScript(&script);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_serves_html_once_with_strict_csp_and_session_scoped_images() {
        let previews = PagePreviews::default();
        let opened = previews.open(
            "<p>hello</p>".to_owned(),
            Some("/ws/report images".to_owned()),
            None,
            true,
        );
        let expected_origin = preview_origin_for(&opened.session, cfg!(windows));
        assert!(
            opened.url.starts_with(&format!("{expected_origin}/")),
            "unexpected preview URL: {}",
            opened.url
        );
        assert!(
            opened
                .url
                .ends_with(&format!("/__doc__/ws/report%20images/{INDEX_NAME}"))
        );
        assert!(previews.contains(&opened.session));

        let path = opened.url.strip_prefix(&expected_origin).unwrap();
        let first = previews.resolve_request(&opened.session, path);
        match first {
            Some(ResolvedRequest::Html {
                session,
                bytes,
                allow_scripts,
            }) => {
                assert_eq!(session, opened.session);
                assert_eq!(bytes, b"<p>hello</p>");
                assert!(allow_scripts);
                let response = html_response(&session, bytes, allow_scripts);
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(
                    response.headers().get(header::CONTENT_TYPE).unwrap(),
                    "text/html; charset=utf-8"
                );
                assert_eq!(
                    response
                        .headers()
                        .get(header::X_CONTENT_TYPE_OPTIONS)
                        .unwrap(),
                    "nosniff"
                );
                assert_eq!(
                    response.headers().get(header::CACHE_CONTROL).unwrap(),
                    "no-store"
                );
                let csp = response
                    .headers()
                    .get("Content-Security-Policy")
                    .unwrap()
                    .to_str()
                    .unwrap();
                assert!(csp.contains("default-src 'none'"), "{csp}");
                assert!(csp.contains("script-src 'unsafe-inline'"), "{csp}");
                assert!(
                    csp.contains(&format!("img-src {expected_origin} data: blob:")),
                    "{csp}"
                );
                assert!(csp.contains("sandbox allow-scripts"), "{csp}");
                assert!(csp.contains("frame-src 'none'"), "{csp}");
                assert!(csp.contains("form-action 'none'"), "{csp}");
                assert!(csp.contains("base-uri 'none'"), "{csp}");
            }
            _ => panic!("expected HTML response on first fetch"),
        }

        // Second HTML fetch is rejected (one-shot), while images in the same
        // open session still resolve.
        assert!(previews.resolve_request(&opened.session, path).is_none());
        match previews.resolve_request(
            &opened.session,
            "/__doc__/ws/report%20images/plots/blue%20chart.png",
        ) {
            Some(ResolvedRequest::Image { path, cwd, host }) => {
                assert_eq!(path, "/ws/report images/plots/blue chart.png");
                assert_eq!(cwd, "/ws/report images");
                assert_eq!(host, None);
            }
            _ => panic!("expected relative image resolution after HTML load"),
        }

        // Absolute image paths resolve directly, preserving session host.
        match previews.resolve_request(&opened.session, "/tmp/absolute.png") {
            Some(ResolvedRequest::Image { path, cwd, .. }) => {
                assert_eq!(path, "/tmp/absolute.png");
                assert_eq!(cwd, "/ws/report images");
            }
            _ => panic!("expected absolute image resolution"),
        }

        previews.close(&opened.session);
        assert!(!previews.contains(&opened.session));
        assert!(
            previews
                .resolve_request(&opened.session, "/tmp/absolute.png")
                .is_none()
        );
    }

    #[test]
    fn preview_without_dir_rejects_doc_prefix_but_resolves_absolute_images() {
        let previews = PagePreviews::default();
        let opened = previews.open(
            "<p>daily</p>".to_owned(),
            None,
            Some("peer-1".to_owned()),
            true,
        );
        assert_eq!(
            opened.url,
            preview_url_for(&opened.session, &format!("/{INDEX_NAME}"), cfg!(windows))
        );
        assert!(
            previews
                .resolve_request(&opened.session, "/__doc__/plots/a.png")
                .is_none()
        );
        match previews.resolve_request(&opened.session, "/tmp/chart.png") {
            Some(ResolvedRequest::Image { path, cwd, host }) => {
                assert_eq!(path, "/tmp/chart.png");
                assert_eq!(cwd, "");
                assert_eq!(host.as_deref(), Some("peer-1"));
            }
            _ => panic!("expected absolute image with forwarded host"),
        }
    }

    #[test]
    fn scriptless_brief_preview_blocks_scripts_and_workspace_images() {
        let previews = PagePreviews::default();
        let opened = previews.open(
            "<!DOCTYPE html><html><body>Brief</body></html>".to_owned(),
            Some("/ws/secret".to_owned()),
            Some("peer-1".to_owned()),
            false,
        );
        let expected_origin = preview_origin_for(&opened.session, cfg!(windows));
        assert_eq!(
            opened.url,
            preview_url_for(&opened.session, &format!("/{INDEX_NAME}"), cfg!(windows))
        );
        let path = opened.url.strip_prefix(&expected_origin).unwrap();
        match previews.resolve_request(&opened.session, path) {
            Some(ResolvedRequest::Html {
                session,
                bytes,
                allow_scripts,
            }) => {
                assert_eq!(session, opened.session);
                assert!(!allow_scripts);
                let response = html_response(&session, bytes, allow_scripts);
                let csp = response
                    .headers()
                    .get("Content-Security-Policy")
                    .unwrap()
                    .to_str()
                    .unwrap();
                assert!(csp.contains("default-src 'none'"), "{csp}");
                assert!(
                    !csp.contains("script-src"),
                    "brief CSP must not allow scripts: {csp}"
                );
                assert!(csp.contains("style-src 'unsafe-inline'"), "{csp}");
                assert!(csp.contains("img-src data: blob:;"), "{csp}");
                assert!(!csp.contains("allow-same-origin"), "{csp}");
            }
            _ => panic!("expected scriptless HTML response"),
        }
        assert!(
            previews
                .resolve_request(&opened.session, "/tmp/chart.png")
                .is_none(),
            "scriptless brief previews must not serve workspace images"
        );
        assert!(
            previews
                .resolve_request(&opened.session, "/__doc__/ws/secret/a.png")
                .is_none(),
            "scriptless brief previews must not resolve __doc__ paths"
        );
    }

    #[test]
    fn a_session_names_the_sha256_of_the_bytes_it_serves() {
        let previews = PagePreviews::default();
        let opened = previews.open("abc".to_owned(), None, None, true);
        assert_eq!(
            opened.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let other = previews.open("abd".to_owned(), None, None, true);
        assert_ne!(other.sha256, opened.sha256);
    }

    #[test]
    fn evicts_oldest_session_past_bound() {
        let previews = PagePreviews::default();
        let first = previews.open("<p>0</p>".to_owned(), None, None, true);
        for index in 1..=MAX_SESSIONS {
            previews.open(format!("<p>{index}</p>"), None, None, true);
        }
        assert!(!previews.contains(&first.session));
        assert_eq!(previews.inner.lock().sessions.len(), MAX_SESSIONS);
    }

    #[test]
    fn decode_image_data_url_only_accepts_allowed_image_mimes() {
        let png = STANDARD.encode(b"\x89PNG\r\n\x1a\n");
        let (mime, bytes) = decode_image_data_url(&format!("data:image/png;base64,{png}")).unwrap();
        assert_eq!(mime, "image/png");
        assert_eq!(bytes, b"\x89PNG\r\n\x1a\n");

        let response = image_response(mime, bytes);
        assert!(
            response
                .headers()
                .get("Access-Control-Allow-Origin")
                .is_none()
        );
        assert_eq!(
            response.headers().get("Content-Security-Policy").unwrap(),
            "default-src 'none'; sandbox"
        );

        let html = STANDARD.encode(b"<script>alert(1)</script>");
        assert!(decode_image_data_url(&format!("data:text/html;base64,{html}")).is_none());
        assert!(decode_image_data_url("data:image/png;base64,not!valid!base64").is_none());
        assert!(decode_image_data_url("https://example.com/a.png").is_none());
    }

    #[test]
    fn allow_navigation_restricts_main_window_and_subframes() {
        let allowed = [
            "tauri://localhost/index.html",
            "about:blank",
            "about:srcdoc",
            "river-pilot-page://0123456789abcdef0123456789abcdef/__riverPilot_index__.html",
        ];
        for raw in allowed {
            let url = Url::parse(raw).unwrap();
            assert!(allow_navigation(&url, false), "release should allow {raw}");
            assert!(allow_navigation(&url, true), "dev should allow {raw}");
        }
        let dev_only = Url::parse("http://127.0.0.1:1420/").unwrap();
        assert!(!allow_navigation(&dev_only, false));
        assert!(allow_navigation(&dev_only, true));

        let blocked = [
            "https://example.com/",
            "http://example.com/",
            "http://127.0.0.1:8080/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<script>1</script>",
        ];
        for raw in blocked {
            let url = Url::parse(raw).unwrap();
            assert!(!allow_navigation(&url, false), "release should block {raw}");
            assert!(!allow_navigation(&url, true), "dev should block {raw}");
        }

        // Windows WebView2 packaged app and preview origins.
        let win_app = Url::parse("http://tauri.localhost/index.html").unwrap();
        assert!(allow_navigation_for(&win_app, false, true));
        assert!(allow_navigation_for(&win_app, true, true));
        assert!(!allow_navigation_for(&win_app, false, false));

        let session = "0123456789abcdef0123456789abcdef";
        let win_preview_url =
            preview_url_for(session, &document_path(Some(r"C:\Users\ada\proj")), true);
        assert_eq!(
            win_preview_url,
            format!(
                "http://{}.{session}.localhost/__doc__/C%3A/Users/ada/proj/{INDEX_NAME}",
                scheme()
            )
        );
        let win_preview = Url::parse(&win_preview_url).unwrap();
        assert!(allow_navigation_for(&win_preview, false, true));
        assert!(allow_navigation_for(&win_preview, true, true));
        assert!(!allow_navigation_for(&win_preview, false, false));

        // Root-relative `<img src="/tmp/chart.png">` resolves against the
        // host-scoped Windows preview origin, preserving both session routing
        // and the session-scoped CSP `img-src`.
        let root_img = win_preview.join("/tmp/chart.png").unwrap();
        assert_eq!(
            root_img.as_str(),
            format!("http://{}.{session}.localhost/tmp/chart.png", scheme())
        );
        let win_csp = document_csp_for(session, true);
        assert!(
            win_csp.contains(&format!(
                "img-src http://{}.{session}.localhost data: blob:",
                scheme()
            )),
            "{win_csp}"
        );
        // Simulate wry's `revert_uri_work_around` (`http://{scheme}.` -> `{scheme}://`).
        let reverted = root_img
            .as_str()
            .strip_prefix(&format!("http://{}.", scheme()))
            .map(|rest| format!("{}://{rest}", scheme()))
            .unwrap();
        let reverted_url = Url::parse(&reverted).unwrap();
        assert_eq!(
            parse_preview_uri(reverted_url.host_str().unwrap(), reverted_url.path()),
            Some((session, "/tmp/chart.png"))
        );

        for bad_win in [
            "http://tauri.localhost:8080/index.html",
            "http://tauri.localhost.evil.com/index.html",
            "http://evil.localhost/index.html",
            "http://user@tauri.localhost/index.html",
            "https://tauri.localhost/index.html",
            &format!("http://{}.localhost/index.html", scheme()),
            &format!("http://{}.not-a-hex-session.localhost/index.html", scheme()),
        ] {
            let url = Url::parse(bad_win).unwrap();
            assert!(
                !allow_navigation_for(&url, false, true),
                "Windows release should block {bad_win}"
            );
            assert!(
                !allow_navigation_for(&url, true, true),
                "Windows dev should block {bad_win}"
            );
        }

        // Windows backslash cwd resolution (including trailing backslash from FileEditor).
        assert_eq!(
            document_path(Some(r"C:\Users\ada\proj")),
            "/__doc__/C%3A/Users/ada/proj/__riverPilot_index__.html"
        );
        assert_eq!(
            document_path(Some(r"C:\work\")),
            "/__doc__/C%3A/work/__riverPilot_index__.html"
        );
        assert_eq!(
            resolve_image_path(
                "/__doc__/C%3A/Users/ada/proj/chart.png",
                Some(r"C:\Users\ada\proj")
            ),
            Some("C:/Users/ada/proj/chart.png".to_owned())
        );
        // Windows UNC (`\\server\share\report`) and extended-length (`\\?\C:\...`,
        // `\\?\UNC\server\share\...`) roots round-trip losslessly for relative images.
        let unc_cwd = r"\\server\share\report";
        let unc_doc = document_path(Some(unc_cwd));
        assert_eq!(
            unc_doc,
            "/__doc__/server/share/report/__riverPilot_index__.html"
        );
        let unc_url = Url::parse(&preview_url_for(session, &unc_doc, true)).unwrap();
        assert_eq!(
            resolve_image_path(unc_url.join("chart.png").unwrap().path(), Some(unc_cwd)),
            Some(r"\\server\share\report\chart.png".to_owned())
        );
        assert_eq!(
            resolve_image_path(
                unc_url.join("../other/pic.png").unwrap().path(),
                Some(unc_cwd)
            ),
            Some(r"\\server\share\other\pic.png".to_owned())
        );

        let verbatim_cwd = r"\\?\C:\very\long\report";
        let verbatim_doc = document_path(Some(verbatim_cwd));
        assert_eq!(
            verbatim_doc,
            "/__doc__/C%3A/very/long/report/__riverPilot_index__.html"
        );
        let verbatim_url = Url::parse(&preview_url_for(session, &verbatim_doc, true)).unwrap();
        assert_eq!(
            resolve_image_path(
                verbatim_url.join("chart.png").unwrap().path(),
                Some(verbatim_cwd)
            ),
            Some(r"\\?\C:\very\long\report\chart.png".to_owned())
        );

        let verbatim_unc_cwd = r"\\?\UNC\server\share\report";
        let verbatim_unc_doc = document_path(Some(verbatim_unc_cwd));
        assert_eq!(
            verbatim_unc_doc,
            "/__doc__/server/share/report/__riverPilot_index__.html"
        );
        let verbatim_unc_url =
            Url::parse(&preview_url_for(session, &verbatim_unc_doc, true)).unwrap();
        assert_eq!(
            resolve_image_path(
                verbatim_unc_url.join("chart.png").unwrap().path(),
                Some(verbatim_unc_cwd)
            ),
            Some(r"\\?\UNC\server\share\report\chart.png".to_owned())
        );

        // Unix cwd preserves literal backslashes in directory names (local and remote).
        assert_eq!(
            document_path(Some(r"/ws/report\images")),
            "/__doc__/ws/report%5Cimages/__riverPilot_index__.html"
        );
        assert_eq!(
            resolve_image_path(
                "/__doc__/ws/report%5Cimages/chart.png",
                Some(r"/ws/report\images")
            ),
            Some(r"/ws/report\images/chart.png".to_owned())
        );
    }

    #[test]
    fn parse_bridge_message_validates_active_session_and_bounds() {
        let previews = PagePreviews::default();
        let opened = previews.open("<p>hi</p>".to_owned(), None, None, true);

        let link = serde_json::json!({
            "kind": "link",
            "session": opened.session,
            "href": "https://github.com/river-pilot/repo"
        })
        .to_string();
        let parsed_plain = parse_bridge_message(&link, &previews);
        assert_eq!(
            parsed_plain,
            Some(PreviewBridgeEvent::Link {
                session: opened.session.clone(),
                href: "https://github.com/river-pilot/repo".to_owned(),
                external: false,
            })
        );
        assert!(
            serde_json::to_value(parsed_plain.unwrap())
                .unwrap()
                .get("external")
                .is_none()
        );

        let external_link = serde_json::json!({
            "kind": "link",
            "session": opened.session,
            "href": "https://github.com/river-pilot/repo",
            "external": true
        })
        .to_string();
        let parsed_external = parse_bridge_message(&external_link, &previews);
        assert_eq!(
            parsed_external,
            Some(PreviewBridgeEvent::Link {
                session: opened.session.clone(),
                href: "https://github.com/river-pilot/repo".to_owned(),
                external: true,
            })
        );
        assert_eq!(
            serde_json::to_value(parsed_external.unwrap()).unwrap()["external"],
            serde_json::json!(true)
        );

        let selection = serde_json::json!({
            "kind": "selection",
            "session": opened.session,
            "text": "Ship the fix"
        })
        .to_string();
        assert_eq!(
            parse_bridge_message(&selection, &previews),
            Some(PreviewBridgeEvent::Selection {
                session: opened.session.clone(),
                text: "Ship the fix".to_owned(),
            })
        );

        let find_hit = serde_json::json!({
            "kind": "find",
            "session": opened.session,
            "id": 3,
            "count": 4,
            "current": 1,
            "more": false
        })
        .to_string();
        assert_eq!(
            parse_bridge_message(&find_hit, &previews),
            Some(PreviewBridgeEvent::Find {
                session: opened.session.clone(),
                id: 3,
                count: 4,
                current: 1,
                more: false,
            })
        );
        // Zero matches requires current == 0; out-of-range current or oversized count are rejected.
        assert_eq!(
            parse_bridge_message(
                &serde_json::json!({"kind":"find","session":opened.session,"id":4,"count":0,"current":0})
                    .to_string(),
                &previews
            ),
            Some(PreviewBridgeEvent::Find {
                session: opened.session.clone(),
                id: 4,
                count: 0,
                current: 0,
                more: false,
            })
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"find","session":opened.session,"id":5,"count":0,"current":1})
                    .to_string(),
                &previews
            )
            .is_none()
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"find","session":opened.session,"id":6,"count":2,"current":2})
                    .to_string(),
                &previews
            )
            .is_none()
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"find","session":opened.session,"id":7,"count":MAX_FIND_MATCHES + 1,"current":0})
                    .to_string(),
                &previews
            )
            .is_none()
        );
        let find_text = serde_json::json!({
            "kind": "find_text",
            "session": opened.session,
            "id": 8,
            "revision": 1,
            "text": "Garnet report",
            "truncated": false
        })
        .to_string();
        assert_eq!(
            parse_bridge_message(&find_text, &previews),
            Some(PreviewBridgeEvent::FindText {
                session: opened.session.clone(),
                id: 8,
                revision: 1,
                text: "Garnet report".to_owned(),
                truncated: false,
            })
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"find_text","session":"unknown","id":9,"revision":1,"text":"hi"})
                    .to_string(),
                &previews
            )
            .is_none()
        );
        assert_eq!(
            parse_bridge_message(
                &serde_json::json!({"kind":"escape","session":opened.session}).to_string(),
                &previews
            ),
            Some(PreviewBridgeEvent::Escape {
                session: opened.session.clone(),
            })
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"escape","session":"unknown"}).to_string(),
                &previews
            )
            .is_none()
        );

        // Unknown session, empty href, and oversized payloads are dropped.
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"link","session":"unknown","href":"https://a.com"})
                    .to_string(),
                &previews
            )
            .is_none()
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"link","session":opened.session,"href":""}).to_string(),
                &previews
            )
            .is_none()
        );
        // Oversized selection clears the cached selection rather than being dropped.
        assert_eq!(
            parse_bridge_message(
                &serde_json::json!({
                    "kind": "selection",
                    "session": opened.session,
                    "text": "x".repeat(MAX_SELECTION_BYTES + 1)
                })
                .to_string(),
                &previews
            ),
            Some(PreviewBridgeEvent::Selection {
                session: opened.session.clone(),
                text: String::new(),
            })
        );

        assert_eq!(
            parse_bridge_message(
                &serde_json::json!({"kind":"history","session":opened.session,"delta":-1,"pos":0})
                    .to_string(),
                &previews
            ),
            Some(PreviewBridgeEvent::History {
                session: opened.session.clone(),
                delta: -1,
                pos: 0,
            })
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"history","session":opened.session,"delta":0,"pos":0})
                    .to_string(),
                &previews
            )
            .is_none()
        );
        assert_eq!(
            parse_bridge_message(
                &serde_json::json!({"kind":"interact","session":opened.session,"at":1_764_640_000_000_u64})
                    .to_string(),
                &previews
            ),
            Some(PreviewBridgeEvent::Interact {
                session: opened.session.clone(),
                at: 1_764_640_000_000,
            })
        );
        // A gesture names when it happened; one without a time is refused.
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"interact","session":opened.session}).to_string(),
                &previews
            )
            .is_none()
        );
        assert!(
            parse_bridge_message(
                &serde_json::json!({"kind":"interact","session":"unknown","at":1}).to_string(),
                &previews
            )
            .is_none()
        );
    }
}
