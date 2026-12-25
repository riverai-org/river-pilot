import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useSyncExternalStore,
} from 'react';
import type { Item } from './types';
import type { TranscriptCache } from './transcripts';

/**
 * `threadId`'s transcript from `cache`, read by page, or with `rows` shown
 * from its `turns` rows (`TranscriptCache.rows`), so no page is read.
 */
export function useTranscript(
  cache: TranscriptCache,
  threadId: string,
  initial: Item[],
  rows = false,
  onBeforeCommit?: () => void,
) {
  const beforeCommitRef = useRef(onBeforeCommit);
  useLayoutEffect(() => {
    beforeCommitRef.current = onBeforeCommit;
  }, [onBeforeCommit]);
  const subscribe = useCallback(
    (listener: () => void) =>
      cache.subscribe(threadId, listener, () => beforeCommitRef.current?.()),
    [cache, threadId],
  );
  const get = useCallback(() => cache.get(threadId), [cache, threadId]);
  const state = useSyncExternalStore(subscribe, get);
  const ensure = useEffectEvent(() => {
    if (rows) return cache.rows(threadId);
    cache.pages(threadId, initial);
    void cache.ensure(threadId, initial);
  });
  useEffect(() => {
    if (threadId) ensure();
  }, [cache, threadId, rows]);
  const load = useCallback(
    (beforeCommit?: () => void) =>
      state.loaded ? cache.earlier(threadId, beforeCommit) : cache.ensure(threadId, initial),
    [cache, threadId, initial, state.loaded],
  );
  return { ...state, state, load };
}
