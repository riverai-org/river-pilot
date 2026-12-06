import { memo } from 'react';
import { getCurrentWindow } from '@tauri-apps/api/window';

type ResizeDirection = Parameters<ReturnType<typeof getCurrentWindow>['startResizeDragging']>[0];

const EDGES: readonly { direction: ResizeDirection; className: string }[] = [
  { direction: 'North', className: 'edge-n' },
  { direction: 'South', className: 'edge-s' },
  { direction: 'East', className: 'edge-e' },
  { direction: 'West', className: 'edge-w' },
  { direction: 'NorthWest', className: 'edge-nw' },
  { direction: 'NorthEast', className: 'edge-ne' },
  { direction: 'SouthWest', className: 'edge-sw' },
  { direction: 'SouthEast', className: 'edge-se' },
];

/**
 * Thin invisible edge and corner hit targets for resizing a frameless Linux/Windows
 * window (where `decorations(false)` removes native resize borders). Unmounted
 * while maximized or fullscreen so screen-edge clicks reach the header and scrollbars.
 */
export const WindowResizeEdges = memo(function WindowResizeEdges({
  active,
  fail,
}: {
  active: boolean;
  fail(error: unknown): void;
}) {
  if (!active) return null;
  return (
    <>
      {EDGES.map(({ direction, className }) => (
        <div
          key={direction}
          className={`window-resize-edge ${className}`}
          aria-hidden="true"
          data-resize-direction={direction}
          data-tauri-drag-region="false"
          onPointerDown={(event) => {
            if (event.button !== 0) return;
            event.preventDefault();
            void getCurrentWindow().startResizeDragging(direction).catch(fail);
          }}
        />
      ))}
    </>
  );
});
