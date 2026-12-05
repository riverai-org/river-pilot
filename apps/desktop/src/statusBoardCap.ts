/**
 * Rows Live history holds at most; a catch-up may hold as many again while
 * it reads. In a module of its own so the status board's tests can page to
 * a smaller cap; tests/status-board-cap.test.tsx trims at this one.
 */
export const CAP = 10_000;
