const flushers = new Map<string, () => void>();

export function registerPlanDraft(key: string, flush: () => void): () => void {
  flushers.set(key, flush);
  return () => {
    flushers.delete(key);
  };
}

export function flushPlanDraft(key: string): void {
  flushers.get(key)?.();
}
