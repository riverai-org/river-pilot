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
  pinnedWarp?: string | null,
): { to: number; warp: string | null } {
  if (pinnedWarp) {
    const first = rows.findIndex((row) => row.warp === pinnedWarp);
    if (first < 0) return { to: 0, warp: pinnedWarp };
    const last = rows.findLastIndex((row) => row.warp === pinnedWarp);
    let to = first;
    for (let i = first; i <= last; i++) {
      if (rows[i].warp === pinnedWarp && y > (rows[i].top + rows[i].bottom) / 2) to = i + 1;
    }
    return { to, warp: pinnedWarp };
  }
  const target = warps.find((warp) => y >= warp.top && y <= warp.bottom);
  // Leave a strip above the first header where a thread can land outside
  // the warp, even when the list is flush against the search field.
  if (
    target &&
    target === warps[0] &&
    target.top <= (rows[0]?.top ?? Infinity) &&
    y < target.top + 10
  )
    return { to: 0, warp: null };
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
