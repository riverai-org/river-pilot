const flushers = new Map<string, () => void>();

export function registerPlanDraft(key: string, flush: () => void): () => void {
  flushers.set(key, flush);
  return () => {
    if (flushers.get(key) === flush) flushers.delete(key);
  };
}

export function flushPlanDraft(key: string): void {
  flushers.get(key)?.();
}

export function flushAllPlanDrafts(): void {
  for (const flush of flushers.values()) flush();
}
