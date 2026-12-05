import { useRef, type DragEvent as ReactDragEvent, type RefObject } from 'react';
import { hasFiles } from './dropGuard';

/** The thread that receives files dropped on the conversation. */
export interface FileDropTarget {
  attach(files: File[]): void;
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
  return {
    onDragEnter(event: ReactDragEvent) {
      if (!hasFiles(event) || !target.current) return;
      depth.current += 1;
      target.current.setDropping(true);
    },
    onDragLeave(event: ReactDragEvent) {
      if (!hasFiles(event) || !target.current) return;
      depth.current = Math.max(0, depth.current - 1);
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
      if (!target.current || !event.dataTransfer.files.length) return;
      event.preventDefault();
      target.current.attach(Array.from(event.dataTransfer.files));
    },
  };
}
