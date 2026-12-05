import { useEffect, useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { report } from './report';

/**
 * The licenses and notices of the third-party software this build ships, as
 * its bundle carries them in THIRD-PARTY-NOTICES.txt
 * (`scripts/third-party-notices.py`); `null` from a build that carries
 * none, such as a development build.
 */
export type Notices = string | null;

// The bundle's file does not change while the app runs: the window reads it
// once, and Settings shows it again at once.
let cached: Notices | undefined;
let pending: Promise<Notices> | undefined;

export function loadNotices(): Promise<Notices> {
  pending ??= invoke<Notices>('third_party_notices').then(
    (notices) => (cached = notices),
    (error: unknown) => {
      pending = undefined;
      throw error;
    },
  );
  return pending;
}

/** Forgets the notices read; for tests. */
export function forgetNotices() {
  cached = undefined;
  pending = undefined;
}

/**
 * Lines per block. The file runs to tens of thousands of lines; each block
 * is its own element, which lays out only near the visible part of the box
 * (`content-visibility`).
 */
export const BLOCK_LINES = 200;

export function noticeBlocks(text: string, lines = BLOCK_LINES): string[] {
  const all = text.replace(/\n$/, '').split('\n');
  const blocks: string[] = [];
  for (let start = 0; start < all.length; start += lines)
    blocks.push(all.slice(start, start + lines).join('\n'));
  return blocks;
}

export function ThirdPartyLicenses() {
  const [notices, setNotices] = useState<Notices | undefined>(cached);
  const [failed, setFailed] = useState(false);
  const blocks = useMemo(() => (notices ? noticeBlocks(notices) : []), [notices]);
  // Always subscribed: a read an earlier mount started may finish between
  // this mount's first render, which found nothing yet, and this effect.
  // Once read, the promise is settled and setting the same value is a no-op.
  useEffect(() => {
    let live = true;
    loadNotices().then(
      (next) => {
        if (live) setNotices(next);
      },
      (error: unknown) => {
        if (live) setFailed(true);
        void report(error);
      },
    );
    return () => {
      live = false;
    };
  }, []);
  if (failed)
    return (
      <p className="muted">
        This build’s licenses could not be read here; they ship in its THIRD-PARTY-NOTICES.txt.
      </p>
    );
  if (notices === undefined)
    return (
      <p className="muted" role="status">
        Reading the licenses…
      </p>
    );
  if (notices === null)
    return (
      <p className="muted">
        This development build carries no THIRD-PARTY-NOTICES.txt; release builds bundle it.
      </p>
    );
  return (
    <div
      className="third-party-notices"
      role="document"
      aria-label="Third-party licenses"
      tabIndex={0}
    >
      {blocks.map((block, index) => (
        <pre key={index}>{block}</pre>
      ))}
    </div>
  );
}
