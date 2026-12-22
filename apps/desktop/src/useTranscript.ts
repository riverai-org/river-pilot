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

export function useTranscript(
  cache: TranscriptCache,
  threadId: string,
  initial: Item[],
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
  const ensure = useEffectEvent(() => cache.ensure(threadId, initial));
  useEffect(() => {
    if (threadId) void ensure();
  }, [cache, threadId]);
  const load = useCallback(
    (beforeCommit?: () => void) =>
      state.loaded ? cache.earlier(threadId, beforeCommit) : cache.ensure(threadId, initial),
    [cache, threadId, initial, state.loaded],
  );
  return { ...state, state, load };
}
