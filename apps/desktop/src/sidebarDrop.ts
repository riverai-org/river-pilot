interface RowBounds {
  top: number;
  bottom: number;
  warp: string | null;
}

export function sidebarDrop(
  y: number,
  sourceWarp: string | null,
  rows: RowBounds[],
  warps: RowBounds[],
): { to: number; warp: string | null } {
  const target = warps.find((warp) => y >= warp.top && y <= warp.bottom);
  let to = rows.filter((row) => y > (row.top + row.bottom) / 2).length;
  if (target && target.warp !== sourceWarp) {
    const first = rows.findIndex((row) => row.warp === target.warp);
    if (first >= 0 && y < rows[first].top) {
      to = rows.findLastIndex((row) => row.warp === target.warp) + 1;
    }
  }
  return { to, warp: target?.warp ?? null };
}

interface ThreadBounds {
  top: number;
  bottom: number;
  thread: string;
}

/**
 * The share of a row's height, centred on it, where a dragged thread opens
 * side by side with that row's thread instead of reordering. The outer
 * thirds keep reordering, and dropping into a warp works as before.
 */
export const SPLIT_BAND = 1 / 3;

/**
 * The thread a dragged thread opens beside when dropped at `y`: the row
 * whose middle band holds `y`. Rows of the dragged thread itself are not
 * passed in.
 */
export function splitDrop(y: number, rows: readonly ThreadBounds[]): string | null {
  for (const row of rows) {
    const height = row.bottom - row.top;
    if (height <= 0) continue;
    const middle = (row.top + row.bottom) / 2;
    if (Math.abs(y - middle) <= (height * SPLIT_BAND) / 2) return row.thread;
  }
  return null;
}
