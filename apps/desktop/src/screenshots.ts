import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { type RefObject, useEffect, useLayoutEffect, useRef } from 'react';
import { storedPreference } from './storedPreference';

/**
 * This device's choice of whether a screenshot taken while River Pilot is in front goes into
 * the message being written. On unless turned off in Settings.
 */
const attaching = storedPreference('river-pilot-attach-screenshots', (saved) =>
  saved === 'off' ? 'off' : 'on',
);

export const useAttachScreenshots = () => attaching.use() === 'on';

export function setAttachScreenshots(attach: boolean) {
  attaching.set(attach ? 'on' : 'off');
}

/** What the app announces when a screenshot is saved (`screenshots.rs`). */
export const SCREENSHOT_EVENT = 'river-pilot-screenshot';

interface Taken {
  token: string;
  name: string;
  mediaType: string;
}

/**
 * Hands each screenshot the user takes to `attach` while `active` and `box`, the message box,
 * has the focus in the window that has it: a screenshot taken while Settings, a dialog or any
 * other field has it is left alone. Every window hears of it; the first to read it has it, as
 * the app gives each screenshot once.
 */
export function useScreenshots(
  active: boolean,
  box: RefObject<HTMLElement | null>,
  attach: (files: File[]) => void,
) {
  const latest = useRef(attach);
  useLayoutEffect(() => {
    latest.current = attach;
  });
  useEffect(() => {
    if (!active) return;
    let stop: (() => void) | undefined;
    let gone = false;
    listen<Taken>(SCREENSHOT_EVENT, ({ payload }) => {
      if (!document.hasFocus() || attaching.get() !== 'on') return;
      if (!box.current || document.activeElement !== box.current) return;
      invoke<ArrayBuffer>('read_screenshot', { token: payload.token }).then(
        (bytes) => latest.current([new File([bytes], payload.name, { type: payload.mediaType })]),
        (error: unknown) => console.debug('reading a screenshot:', error),
      );
    }).then(
      (unlisten) => {
        if (gone) unlisten();
        else stop = unlisten;
      },
      (error: unknown) => console.debug('listening for screenshots:', error),
    );
    return () => {
      gone = true;
      stop?.();
    };
  }, [active, box]);
}
