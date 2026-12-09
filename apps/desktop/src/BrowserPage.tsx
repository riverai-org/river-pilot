import { useEffect, useRef, useState } from 'react';
import { invoke as hostInvoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useUiZoom } from './uiZoom';
import type { WorkspaceTab } from './workspace';

type BrowserTab = Extract<WorkspaceTab, { kind: 'browser' }>;

/** What the host says changed in a tab's page; see `browser.rs`. */
type PageChange = { id: string; url?: string; title?: string; loading?: boolean };

const BLANK = 'about:blank';

// Asks are numbered from the clock, so those of a window that has reloaded still come after
// the ones the host heard from it before.
let turn = Date.now();

/**
 * Asks the host something of tab `id`'s page. Each ask carries its number, so the host
 * settles on the last one made however they arrive: a page it finishes making after its tab
 * was left or closed is not shown.
 */
export function browserCall<T = void>(
  command: string,
  id: string,
  args: Record<string, unknown> = {},
): Promise<T> {
  turn += 1;
  return hostInvoke<T>(command, { id, turn, ...args });
}

/**
 * The address a person meant: a full address as typed, a bare host with `https://` (`http://`
 * for this machine), and anything else as a web search.
 */
export function address(typed: string): string {
  const text = typed.trim();
  if (!text) return '';
  if (/^https?:\/\//i.test(text)) return text;
  if (/^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?(\/|$)/i.test(text)) return `http://${text}`;
  if (!/\s/.test(text) && /^[^/]+\.[^/.\s]+(\/|$|:)/.test(text)) return `https://${text}`;
  return `https://duckduckgo.com/?q=${encodeURIComponent(text)}`;
}

/**
 * What covers all of the window, the pane included: a dialog however it is marked, Settings,
 * the palette and New thread among them, and the thread list open as a sheet. The workspace
 * sheet is the pane itself, so it covers nothing of its own page.
 */
const DIALOGS =
  'dialog[open], [aria-modal="true"], [role="dialog"], .modal-backdrop, .app[data-sheet="threads"]';
/** A menu covers only where it is, and so do link/PR/outline popovers and one-time hints whose buttons must be reached. */
const MENUS =
  '[role="menu"], .context-menu, .chief-hint, .link-hover-bar, .link-missing-popover, .pr-preview, .document-outline-popover[data-state="open"]';

/**
 * Whether something of the window's lies over `box`. A web page is a native view above the
 * window, so it must give way: the pane shows a picture of the page in its place meanwhile.
 */
export function covered(box: DOMRect): boolean {
  // One that is in the document but not on screen, a closed popover among them, covers nothing.
  // Where the webview cannot say (macOS 14.0's), an element or an ancestor with no box says so.
  const shown = (cover: Element) => {
    if (cover.checkVisibility) return cover.checkVisibility();
    for (let part: Element | null = cover; part; part = part.parentElement)
      if (getComputedStyle(part).display === 'none') return false;
    return true;
  };
  if ([...window.document.querySelectorAll(DIALOGS)].some(shown)) return true;
  return [...window.document.querySelectorAll(MENUS)].some((menu) => {
    const over = menu.getBoundingClientRect();
    return (
      over.width > 0 &&
      over.left < box.right &&
      over.right > box.left &&
      over.top < box.bottom &&
      over.bottom > box.top
    );
  });
}

/**
 * A web page in the workspace pane. The page itself is a native webview the host lays over
 * this panel's frame; this is its address bar and the frame. The page is shown only while its
 * tab is the one on screen and nothing of the window's lies over the pane.
 */
export function BrowserPage({
  tab,
  active,
  update,
  fail,
}: {
  tab: BrowserTab;
  active: boolean;
  /** Keeps the tab's saved address and title in step with its page. */
  update(patch: { url?: string; title?: string }): void;
  fail(error: unknown): void;
}) {
  const id = tab.id;
  const frame = useRef<HTMLDivElement>(null);
  const field = useRef<HTMLInputElement>(null);
  const [typed, setTyped] = useState(tab.url);
  const [loading, setLoading] = useState(false);
  /** A picture of the page, shown in its place while something of the window's lies over it. */
  const [picture, setPicture] = useState<string>();
  /** Whether the host has a page for this tab, which a new address then navigates. */
  const opened = useRef(false);
  const zoom = useUiZoom() / 100;
  const latest = useRef({ update, fail, url: tab.url });
  useEffect(() => {
    latest.current = { update, fail, url: tab.url };
  });

  useEffect(() => {
    let stop: (() => void) | undefined;
    let ended = false;
    void listen<PageChange>('river-pilot-browser-page', ({ payload }) => {
      if (payload.id !== id) return;
      if (payload.loading !== undefined) setLoading(payload.loading);
      // A page that has just loaded is pictured, so a menu opened by a key has one to show.
      if (payload.loading === false)
        setTimeout(() => {
          browserCall<string | null>('browser_snapshot', id)
            .then((taken) => {
              if (taken && !ended) setPicture(taken);
            })
            .catch((error: unknown) => latest.current.fail(error));
        }, 500);
      const url = payload.url === BLANK ? undefined : payload.url;
      if (url && window.document.activeElement !== field.current) setTyped(url);
      if (url || payload.title !== undefined) latest.current.update({ url, title: payload.title });
    })
      .then((unlisten) => {
        if (ended) unlisten();
        else stop = unlisten;
      })
      .catch((error: unknown) => latest.current.fail(error));
    return () => {
      ended = true;
      stop?.();
    };
  }, [id]);

  const shown = active && !!tab.url;
  useEffect(() => {
    if (!shown) {
      browserCall('browser_hide', id).catch((error: unknown) => latest.current.fail(error));
      return;
    }
    let queued = 0;
    let onScreen = false;
    let asked = '';
    // The picture is taken while the page is on screen and the pointer comes back to the
    // window, which is before anything of the window's can open over the page.
    let moved = 0;
    let resized = 0;
    const picture = () => {
      if (!onScreen) return;
      browserCall<string | null>('browser_snapshot', id)
        .then((taken) => {
          if (taken) setPicture(taken);
        })
        .catch((error: unknown) => latest.current.fail(error));
    };
    const sync = () => {
      queued = 0;
      const box = frame.current?.getBoundingClientRect();
      if (!box) return;
      const hide = covered(box) || box.width < 1 || box.height < 1;
      onScreen = !hide;
      // The same ask as the last is not made again: the frame is looked at often.
      const url = latest.current.url;
      const ask = hide ? 'hide' : [url, box.left, box.top, box.width, box.height].join(' ');
      if (ask === asked) return;
      asked = ask;
      const call = hide
        ? browserCall('browser_hide', id)
        : browserCall<{ url: string; title?: string } | null>('browser_show', id, {
            url,
            frame: {
              x: box.left * zoom,
              y: box.top * zoom,
              width: box.width * zoom,
              height: box.height * zoom,
            },
          }).then((seen) => {
            const first = !opened.current;
            opened.current = true;
            // An address typed while the page was being made is where it goes once it is.
            if (first && latest.current.url !== url)
              return browserCall('browser_navigate', id, { url: latest.current.url });
            // A page that went elsewhere while its tab was out of the window says where it is.
            if (seen && seen.url !== BLANK && seen.url !== latest.current.url) {
              if (window.document.activeElement !== field.current) setTyped(seen.url);
              latest.current.update({ url: seen.url, title: seen.title });
            }
          });
      call.catch((error: unknown) => latest.current.fail(error));
    };
    const queue = () => {
      queued ||= requestAnimationFrame(sync);
    };
    sync();
    // The pointer moving in the window after a pause has usually come back from the page.
    const pointer = () => {
      const now = performance.now();
      if (now - moved > 400) picture();
      moved = now;
    };
    // A page of another size is another picture, once the size has settled.
    const sizes = new ResizeObserver(() => {
      queue();
      clearTimeout(resized);
      resized = window.setTimeout(picture, 400);
    });
    sizes.observe(frame.current!);
    sizes.observe(window.document.documentElement);
    // A menu or dialog opening anywhere in the window may lie over the page.
    const covers = new MutationObserver(queue);
    covers.observe(window.document.body, { childList: true, subtree: true });
    // The window's layout moves the frame without resizing it: mirrored, or a pane shown.
    const layout = window.document.querySelector('.app');
    if (layout) covers.observe(layout, { attributes: true });
    window.addEventListener('resize', queue);
    window.addEventListener('mousemove', pointer);
    window.addEventListener('focus', picture);
    // A popover already in the document opens and closes without changing it.
    window.document.addEventListener('toggle', queue, true);
    return () => {
      window.document.removeEventListener('toggle', queue, true);
      clearTimeout(resized);
      window.removeEventListener('mousemove', pointer);
      window.removeEventListener('focus', picture);
      cancelAnimationFrame(queued);
      sizes.disconnect();
      covers.disconnect();
      window.removeEventListener('resize', queue);
      browserCall('browser_hide', id).catch((error: unknown) => latest.current.fail(error));
    };
  }, [id, shown, zoom]);

  const go = (url: string) => {
    if (!url) return;
    setTyped(url);
    update({ url });
    if (opened.current) browserCall('browser_navigate', id, { url }).catch(fail);
    field.current?.blur();
  };
  const step = (steps: number) => {
    if (opened.current) browserCall('browser_step', id, { steps }).catch(fail);
  };

  return (
    <div className="browser-page">
      <form
        className="browser-bar"
        onSubmit={(event) => {
          event.preventDefault();
          go(address(typed));
        }}
      >
        <button
          type="button"
          aria-label="Back"
          title="Back"
          disabled={!tab.url}
          onClick={() => {
            step(-1);
          }}
        >
          <svg viewBox="0 0 20 20" aria-hidden="true">
            <path d="m12 5-5 5 5 5" />
          </svg>
        </button>
        <button
          type="button"
          aria-label="Forward"
          title="Forward"
          disabled={!tab.url}
          onClick={() => {
            step(1);
          }}
        >
          <svg viewBox="0 0 20 20" aria-hidden="true">
            <path d="m8 5 5 5-5 5" />
          </svg>
        </button>
        <button
          type="button"
          aria-label="Reload"
          title="Reload"
          disabled={!tab.url}
          onClick={() => {
            step(0);
          }}
        >
          <svg viewBox="0 0 20 20" aria-hidden="true">
            <path d="M15.5 10a5.5 5.5 0 1 1-1.6-3.9 M15.5 4v3h-3" />
          </svg>
        </button>
        <input
          ref={field}
          aria-label="Address"
          placeholder="Search or enter an address"
          value={typed}
          autoFocus={!tab.url}
          spellCheck={false}
          autoCapitalize="off"
          autoCorrect="off"
          aria-busy={loading}
          onChange={(event) => setTyped(event.target.value)}
          onFocus={(event) => event.target.select()}
        />
      </form>
      <div
        className="browser-frame"
        ref={frame}
        style={picture ? { backgroundImage: `url(${picture})` } : undefined}
      />
    </div>
  );
}
