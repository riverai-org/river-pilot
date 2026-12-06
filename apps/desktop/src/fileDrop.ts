import { useEffect, useRef, type DragEvent as ReactDragEvent, type RefObject } from 'react';
import { hasFiles } from './dropGuard';

/**
 * A file whose metadata is known synchronously on drop (for immediate composer
 * feedback and upload tracking) while its bytes load asynchronously from the host.
 * `load()` resolves to `null` when the dropped path is not a regular file (such as
 * a directory) and should be skipped without an error.
 */
export interface DeferredFile {
  readonly name: string;
  readonly type: string;
  load(): Promise<File | null>;
  cancel(): void;
}

/** Resolved payload of a lazy Linux drop once URI retrieval finishes. */
export type DeferredDropResult =
  { kind: 'files'; files: DeferredFile[] } | { kind: 'uris'; uris: string[] } | { kind: 'cancel' };

/**
 * A drop whose recipient is captured synchronously while the host finishes
 * retrieving dropped URIs from a lazy drag source; resolves with dropped
 * files, fallback URLs (when dropped on a text field), or cancellation.
 */
export interface DeferredDropBatch {
  readonly ready: Promise<DeferredDropResult>;
  /** The editable field under the pointer when the drop started, if any. */
  readonly editableTarget: Element | null;
}

/** Returns the nearest editable text field for `target`, or `null` if none or locked. */
export function editableField(target: Element | null): Element | null {
  const field = target?.closest(
    'input, textarea, [contenteditable]:not([contenteditable="false"])',
  );
  if (!field) return null;
  if (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) {
    return field.readOnly || field.disabled ? null : field;
  }
  return field instanceof HTMLElement && field.isContentEditable ? field : null;
}

/** Inserts fallback URLs into an editable text field if it is still connected and editable. */
export function insertFallbackUris(target: Element, uris: string[]) {
  const field = editableField(target);
  if (!field || !uris.length) return;
  const text = uris.join('\n');
  if (field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement) {
    field.focus({ preventScroll: true });
    document.execCommand('insertText', false, text);
    return;
  }
  if (field instanceof HTMLElement && field.isContentEditable) {
    field.focus({ preventScroll: true });
    document.execCommand('insertText', false, text);
  }
}

/** A file ready to attach: either a DOM `File` or a `DeferredFile`. */
export type AttachInput = File | DeferredFile;

export function isDeferredFile(file: AttachInput): file is DeferredFile {
  return 'load' in file;
}

const deferredByEvent = new WeakMap<Event, DeferredFile[]>();
const deferredBatchByEvent = new WeakMap<Event, DeferredDropBatch>();

/** Attaches `DeferredFile` entries to a synthetic drop event before dispatch. */
export function attachDeferredFiles(event: Event, files: DeferredFile[]) {
  deferredByEvent.set(event, files);
}

/** Consumes any `DeferredFile` entries attached to `event`, returning them once. */
export function consumeDeferredFiles(event: Event): DeferredFile[] | undefined {
  const files = deferredByEvent.get(event);
  if (files) deferredByEvent.delete(event);
  return files;
}

/** Whether `event` still holds unconsumed `DeferredFile` entries after dispatch. */
export function hasUnconsumedDeferredFiles(event: Event): boolean {
  return deferredByEvent.has(event);
}

/** Attaches a `DeferredDropBatch` to a synthetic drop event before dispatch. */
export function attachDeferredDropBatch(event: Event, batch: DeferredDropBatch) {
  deferredBatchByEvent.set(event, batch);
}

/** Consumes any `DeferredDropBatch` attached to `event`, returning it once. */
export function consumeDeferredDropBatch(event: Event): DeferredDropBatch | undefined {
  const batch = deferredBatchByEvent.get(event);
  if (batch) deferredBatchByEvent.delete(event);
  return batch;
}

/** Whether `event` still holds an unconsumed `DeferredDropBatch` after dispatch. */
export function hasUnconsumedDeferredDropBatch(event: Event): boolean {
  return deferredBatchByEvent.has(event);
}

/** The thread that receives files dropped on the conversation. */
export interface FileDropTarget {
  attach(files: AttachInput[]): void;
  attachPending?(batch: DeferredDropBatch): void;
  setDropping(dropping: boolean): void;
}

/**
 * Drag handlers for the conversation pane. Files go to the registered
 * target; without one, drops fall through to `guardFileDrops`. Handlers on
 * nested drop targets that stop propagation, such as a queued message being
 * edited, take precedence; the drag state still clears in the capture phase.
 */
export function useFileDropZone(target: RefObject<FileDropTarget | null>) {
  const depth = useRef(0);
  useEffect(() => {
    const clear = () => {
      if (depth.current === 0) return;
      depth.current = 0;
      target.current?.setDropping(false);
    };
    // WebView2 can drop a dragleave when a drag cancels or leaves the frameless
    // window quickly; clearing on window dragend/blur prevents a stuck outline.
    window.addEventListener('dragend', clear);
    window.addEventListener('blur', clear);
    return () => {
      window.removeEventListener('dragend', clear);
      window.removeEventListener('blur', clear);
    };
  }, [target]);
  return {
    onDragEnter(event: ReactDragEvent) {
      if (!hasFiles(event) || !target.current) return;
      depth.current += 1;
      target.current.setDropping(true);
    },
    onDragLeave(event: ReactDragEvent) {
      if (!hasFiles(event) || !target.current) return;
      const native = event.nativeEvent;
      // On real DragEvents, leaving for a node outside the drop zone or leaving
      // the drop zone element itself with `relatedTarget === null` clears the
      // outline even if shadow-DOM crossings inflated `depth`. Ignore bubbling
      // descendant `dragleave` events with `relatedTarget === null` (WebKit on
      // macOS reports `relatedTarget === null` on child crossings).
      const leftZone =
        typeof DragEvent !== 'undefined' &&
        native instanceof DragEvent &&
        (event.relatedTarget instanceof Node
          ? !event.currentTarget.contains(event.relatedTarget)
          : event.target === event.currentTarget && event.relatedTarget === null);
      depth.current = leftZone ? 0 : Math.max(0, depth.current - 1);
      if (depth.current === 0) target.current.setDropping(false);
    },
    onDragOver(event: ReactDragEvent) {
      if (!hasFiles(event) || !target.current) return;
      event.preventDefault();
      event.dataTransfer.dropEffect = 'copy';
    },
    onDropCapture() {
      depth.current = 0;
      target.current?.setDropping(false);
    },
    onDrop(event: ReactDragEvent) {
      if (!target.current) return;
      const batch = consumeDeferredDropBatch(event.nativeEvent);
      if (batch) {
        event.preventDefault();
        if (target.current.attachPending) {
          target.current.attachPending(batch);
        } else {
          const recipient = target.current;
          void batch.ready.then((result) => {
            if (result.kind === 'files' && result.files.length) recipient.attach(result.files);
          });
        }
        return;
      }
      const deferred = consumeDeferredFiles(event.nativeEvent);
      const files: AttachInput[] = deferred ?? Array.from(event.dataTransfer.files);
      if (!files.length) return;
      event.preventDefault();
      target.current.attach(files);
    },
  };
}
