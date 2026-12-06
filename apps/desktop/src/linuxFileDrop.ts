import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  attachDeferredDropBatch,
  attachDeferredFiles,
  consumeDeferredDropBatch,
  consumeDeferredFiles,
  editableField,
  hasUnconsumedDeferredDropBatch,
  hasUnconsumedDeferredFiles,
  insertFallbackUris,
  type DeferredDropBatch,
  type DeferredDropResult,
  type DeferredFile,
} from './fileDrop';
import { report } from './report';

/** A Linux local-file drag event forwarded from GTK3 (`file_drop.rs`). */
export const LINUX_FILE_DROP_EVENT = 'river-pilot-linux-file-drop';

export type DroppedFileMeta = {
  name: string;
  mediaType: string;
};

export type LinuxFileDrop =
  | { phase: 'enter'; x: number; y: number; width: number; tentative?: boolean }
  | { phase: 'over'; x: number; y: number; width: number; tentative?: boolean }
  | { phase: 'leave' }
  | { phase: 'drop_start'; dropId: string; x: number; y: number; width: number }
  | { phase: 'drop_cancel'; dropId: string; fallbackUris?: string[] }
  | {
      phase: 'drop';
      dropId?: string;
      x: number;
      y: number;
      width: number;
      token: string;
      files: DroppedFileMeta[];
    };

export interface LinuxFileDropDeps {
  at?(x: number, y: number): Element | null;
  pageWidth?(): number;
  readFile?(token: string, index: number): Promise<ArrayBuffer>;
  discard?(token: string): void;
  setAccepted?(accepted: boolean): void;
  now?(): number;
}

/** How long after a Linux file drop to ignore WebKitGTK's trailing empty native drop event. */
const NATIVE_DROP_SUPPRESS_MS = 250;

/**
 * Builds a synthetic DOM drag event carrying `Files` so existing drop zones
 * (`useFileDropZone`, split panes, nested targets) handle Linux file drops
 * identically to macOS and Windows.
 */
function makeFileDragEvent(
  type: 'dragenter' | 'dragleave' | 'dragover' | 'drop',
  clientX: number,
  clientY: number,
) {
  const transfer = {
    files: [] as File[],
    types: ['Files'] as readonly string[],
    dropEffect: 'none',
  };
  const event = new Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'dataTransfer', { value: transfer, configurable: true });
  Object.defineProperty(event, 'clientX', { value: clientX, configurable: true });
  Object.defineProperty(event, 'clientY', { value: clientY, configurable: true });
  return { event, transfer };
}

const TAG_SKIPPED = 0;
const TAG_FILE = 1;

/** Decodes the tagged binary response returned by `read_dropped_file`. */
export function decodeDroppedPayload(payload: ArrayBuffer, meta: DroppedFileMeta): File | null {
  const bytes = new Uint8Array(payload);
  if (bytes.length === 0) throw new Error('Dropped file response was empty');
  if (bytes[0] === TAG_SKIPPED) return null;
  if (bytes[0] !== TAG_FILE || bytes.length < 3) {
    throw new Error('Dropped file response was malformed');
  }
  const mimeLen = (bytes[1] << 8) | bytes[2];
  if (bytes.length < 3 + mimeLen) {
    throw new Error('Dropped file media type header was truncated');
  }
  const mediaType =
    mimeLen > 0 ? new TextDecoder().decode(bytes.subarray(3, 3 + mimeLen)) : meta.mediaType;
  return new File([bytes.subarray(3 + mimeLen)], meta.name, { type: mediaType });
}

/**
 * Creates ref-counted `DeferredFile` handles for one Linux drop token so the
 * recipient can be snapshotted synchronously at drop time, pending uploads are
 * registered before bytes finish loading, and the host token is discarded once
 * every file has settled or been cancelled.
 */
function createDeferredBatch(
  token: string,
  metas: DroppedFileMeta[],
  readFile: (token: string, index: number) => Promise<ArrayBuffer>,
  discard: (token: string) => void,
): DeferredFile[] {
  let remaining = metas.length;
  let discarded = false;
  const releaseOne = () => {
    remaining -= 1;
    if (remaining <= 0 && !discarded) {
      discarded = true;
      discard(token);
    }
  };
  return metas.map((meta, index) => {
    let settled = false;
    let loading: Promise<File | null> | undefined;
    const finish = () => {
      if (settled) return;
      settled = true;
      releaseOne();
    };
    return {
      name: meta.name,
      type: meta.mediaType,
      load() {
        if (!loading) {
          loading = readFile(token, index)
            .then((payload) => decodeDroppedPayload(payload, meta))
            .finally(finish);
        }
        return loading;
      },
      cancel() {
        finish();
      },
    };
  });
}

/**
 * Replays GTK3 local-file drags from `file_drop.rs` as standard DOM `Files`
 * drag events at the element under the pointer, while coordinating with
 * WebKitGTK's own broken `text/uri-list` drag events so the OS shows the right
 * cursor and allows drops over chat drop zones without allowing navigation.
 */
export function linuxFileDropReplayer(deps: LinuxFileDropDeps = {}) {
  const at = deps.at ?? ((x, y) => document.elementFromPoint(x, y));
  const pageWidth = deps.pageWidth ?? (() => window.innerWidth);
  const readFile =
    deps.readFile ??
    ((token: string, index: number) => invoke<ArrayBuffer>('read_dropped_file', { token, index }));
  const discard =
    deps.discard ??
    ((token: string) => {
      void invoke('discard_dropped_files', { token }).catch(() => {});
    });
  const setAccepted =
    deps.setAccepted ??
    ((accepted: boolean) => {
      void invoke('set_linux_file_drop_accepted', { accepted }).catch(() => {});
    });
  const now = deps.now ?? (() => Date.now());

  const replayed = new WeakSet<Event>();
  /**
   * Pending lazy URI drops (`drop_start`), storing the batch resolver (`null`
   * when refused as a file drop) and the captured target element so delayed
   * non-file URLs dropped into a text field can still be inserted there.
   */
  const pendingDrops = new Map<
    string,
    {
      resolve: ((result: DeferredDropResult) => void) | null;
      editableTarget: Element | null;
    }
  >();
  let active = false;
  let accepted: boolean | null = null;
  let hoverPath: Element[] = [];
  let suppressNativeDropUntil = 0;

  function resolve(x: number, y: number, width: number) {
    const css = width > 0 ? pageWidth() / width : 1;
    const clientX = x * css;
    const clientY = y * css;
    const raw = at(clientX, clientY);
    const target = raw && !raw.closest('[inert]') ? raw : null;
    return { target, clientX, clientY };
  }

  function pathOf(target: Element | null) {
    const path: Element[] = [];
    for (let el = target; el; el = el.parentElement) path.push(el);
    return path;
  }

  function dispatch(
    type: 'dragenter' | 'dragleave' | 'dragover' | 'drop',
    target: Element,
    clientX: number,
    clientY: number,
    payload?: { deferred?: DeferredFile[]; batch?: DeferredDropBatch },
  ) {
    const { event, transfer } = makeFileDragEvent(type, clientX, clientY);
    if (payload?.deferred) attachDeferredFiles(event, payload.deferred);
    if (payload?.batch) attachDeferredDropBatch(event, payload.batch);
    replayed.add(event);
    target.dispatchEvent(event);
    return { event, prevented: event.defaultPrevented, dropEffect: transfer.dropEffect };
  }

  function syncHover(target: Element | null, clientX: number, clientY: number) {
    const previous = hoverPath.find((el) => el.isConnected) ?? null;
    if (target !== previous) {
      // HTML5 DnD fires dragenter on the new element before dragleave on the old
      // one so nested drop zones keep depth > 0 while moving between children.
      if (target) dispatch('dragenter', target, clientX, clientY);
      if (previous) dispatch('dragleave', previous, clientX, clientY);
      hoverPath = pathOf(target);
    }
  }

  function probeOver(target: Element | null, clientX: number, clientY: number) {
    if (!target) return false;
    const result = dispatch('dragover', target, clientX, clientY);
    return result.prevented && result.dropEffect !== 'none';
  }

  function updateAccepted(next: boolean) {
    if (accepted === next) return;
    accepted = next;
    setAccepted(next);
  }

  function clearHover(clientX = 0, clientY = 0) {
    const previous = hoverPath.find((el) => el.isConnected) ?? null;
    hoverPath = [];
    accepted = null;
    if (previous) dispatch('dragleave', previous, clientX, clientY);
  }

  function handle(payload: LinuxFileDrop) {
    if (payload.phase === 'enter' || payload.phase === 'over') {
      active = true;
      const { target, clientX, clientY } = resolve(payload.x, payload.y, payload.width);
      syncHover(target, clientX, clientY);
      const fileAccepted = probeOver(target, clientX, clientY);
      // While URI data has not arrived yet (`tentative: true`), preserve
      // acceptance over editable fields outside chat drop zones so a lazy
      // HTTPS link drop can still reach `drop_start` and insert its URL.
      updateAccepted(fileAccepted || (!!payload.tentative && editableField(target) !== null));
      return;
    }

    if (payload.phase === 'leave') {
      active = false;
      clearHover();
      return;
    }

    if (payload.phase === 'drop_start') {
      // Capture the recipient and register a pending upload batch immediately,
      // before lazy Wayland URI retrieval resolves.
      active = false;
      suppressNativeDropUntil = now() + NATIVE_DROP_SUPPRESS_MS;
      const { target, clientX, clientY } = resolve(payload.x, payload.y, payload.width);
      const editableTarget = editableField(target);
      syncHover(target, clientX, clientY);
      const canDrop = probeOver(target, clientX, clientY);
      if (!canDrop || !target) {
        clearHover(clientX, clientY);
        pendingDrops.set(payload.dropId, { resolve: null, editableTarget });
        return;
      }
      hoverPath = [];
      accepted = null;
      let resolveBatch!: (result: DeferredDropResult) => void;
      const ready = new Promise<DeferredDropResult>((resolveResult) => {
        resolveBatch = resolveResult;
      });
      const { event } = dispatch('drop', target, clientX, clientY, {
        batch: { ready, editableTarget },
      });
      if (hasUnconsumedDeferredDropBatch(event)) {
        consumeDeferredDropBatch(event);
        resolveBatch({ kind: 'cancel' });
        pendingDrops.set(payload.dropId, { resolve: null, editableTarget });
      } else {
        pendingDrops.set(payload.dropId, { resolve: resolveBatch, editableTarget });
      }
      return;
    }

    if (payload.phase === 'drop_cancel') {
      const pending = pendingDrops.get(payload.dropId);
      pendingDrops.delete(payload.dropId);
      const uris = payload.fallbackUris?.length ? payload.fallbackUris : undefined;
      if (pending?.resolve) {
        if (uris && pending.editableTarget) {
          pending.resolve({ kind: 'uris', uris });
        } else {
          pending.resolve({ kind: 'cancel' });
        }
        return;
      }
      if (uris && pending?.editableTarget?.isConnected) {
        insertFallbackUris(pending.editableTarget, uris);
      }
      return;
    }

    // phase === 'drop'
    // If this completes a `drop_start`, deliver directly to its already-captured
    // recipient without hit-testing again.
    if (payload.dropId !== undefined) {
      const pending = pendingDrops.get(payload.dropId);
      pendingDrops.delete(payload.dropId);
      if (!pending?.resolve || payload.files.length === 0) {
        pending?.resolve?.({ kind: 'cancel' });
        discard(payload.token);
        return;
      }
      pending.resolve({
        kind: 'files',
        files: createDeferredBatch(payload.token, payload.files, readFile, discard),
      });
      return;
    }

    // Immediate drop: dispatch synchronously while the hovered recipient is
    // still current so bytes load behind the recipient's own pending upload
    // tracking without retargeting on thread switches or racing Send.
    active = false;
    suppressNativeDropUntil = now() + NATIVE_DROP_SUPPRESS_MS;
    const { target, clientX, clientY } = resolve(payload.x, payload.y, payload.width);
    syncHover(target, clientX, clientY);
    const canDrop = probeOver(target, clientX, clientY);
    if (!canDrop || !target || payload.files.length === 0) {
      clearHover(clientX, clientY);
      discard(payload.token);
      return;
    }

    hoverPath = [];
    accepted = null;
    const deferred = createDeferredBatch(payload.token, payload.files, readFile, discard);
    const { event } = dispatch('drop', target, clientX, clientY, { deferred });
    if (hasUnconsumedDeferredFiles(event)) {
      consumeDeferredFiles(event);
      discard(payload.token);
    }
  }

  /** Cancels any unresolved lazy drops on teardown so nothing waits indefinitely. */
  function dispose() {
    for (const pending of pendingDrops.values()) {
      pending.resolve?.({ kind: 'cancel' });
    }
    pendingDrops.clear();
  }

  /**
   * Intercepts WebKitGTK's own broken `text/uri-list` dragover/drop events
   * while a native Linux local-file drag is active so WebKitGTK mirrors our
   * drop-zone acceptance (showing `+` over chat and refusing elsewhere) and
   * never pastes raw `file://` text into text fields or navigates on drop.
   */
  function onNativeDragOver(event: DragEvent) {
    if (replayed.has(event) || !active) return;
    event.preventDefault();
    if (event.dataTransfer) {
      event.dataTransfer.dropEffect = accepted ? 'copy' : 'none';
    }
    event.stopImmediatePropagation();
  }

  function onNativeDrop(event: DragEvent) {
    if (replayed.has(event)) return;
    const hasNoDomFiles = (event.dataTransfer?.files?.length ?? 0) === 0;
    if (!active && !(hasNoDomFiles && now() <= suppressNativeDropUntil)) return;
    event.preventDefault();
    event.stopImmediatePropagation();
  }

  return {
    handle,
    dispose,
    onNativeDragOver,
    onNativeDrop,
  };
}

/** Replays Linux GTK3 file drags until the returned cleanup stops it. */
export function replayLinuxFileDrops(target: Window = window): () => void {
  const replayer = linuxFileDropReplayer();
  target.addEventListener('dragover', replayer.onNativeDragOver, true);
  target.addEventListener('drop', replayer.onNativeDrop, true);
  let stopped = false;
  const stop = Promise.resolve()
    .then(() =>
      listen<LinuxFileDrop>(LINUX_FILE_DROP_EVENT, ({ payload }) => {
        if (!stopped) replayer.handle(payload);
      }),
    )
    .catch((error: unknown) => {
      void report(error);
      return undefined;
    });
  return () => {
    stopped = true;
    replayer.dispose();
    target.removeEventListener('dragover', replayer.onNativeDragOver, true);
    target.removeEventListener('drop', replayer.onNativeDrop, true);
    void stop
      .then((unlisten) => unlisten?.())
      .catch((error: unknown) => {
        void report(error);
      });
  };
}
