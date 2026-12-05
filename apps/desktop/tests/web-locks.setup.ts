/**
 * jsdom has no Web Locks (`navigator.locks`), which usage analytics need to
 * change the install's pending offs one window at a time (`usage.ts`), and
 * without which they stay off. Tests get one lock manager for the whole
 * test file, as every window of an install shares one: exclusive locks,
 * granted in the order asked, held until the callback's promise settles.
 */
class Locks {
  private held = new Map<string, number>();
  private waiting = new Map<string, (() => void)[]>();
  private clients = 0;

  async request<T>(
    name: string,
    second: LockOptions | ((lock: Lock | null) => T | Promise<T>),
    third?: (lock: Lock | null) => T | Promise<T>,
  ): Promise<T> {
    const callback = (typeof second === 'function' ? second : third)!;
    const options = typeof second === 'function' ? {} : second;
    if (this.held.has(name)) {
      if (options.ifAvailable) return callback(null);
      await new Promise<void>((resolve) => {
        const queue = this.waiting.get(name) ?? [];
        queue.push(resolve);
        this.waiting.set(name, queue);
      });
    }
    this.held.set(name, ++this.clients);
    try {
      return await callback({ name, mode: options.mode ?? 'exclusive' } as Lock);
    } finally {
      const next = this.waiting.get(name)?.shift();
      if (next) next();
      else this.held.delete(name);
    }
  }

  query(): Promise<LockManagerSnapshot> {
    return Promise.resolve({
      held: [...this.held.keys()].map((name) => ({ name, mode: 'exclusive' as const })),
      pending: [...this.waiting].flatMap(([name, queue]) =>
        queue.map(() => ({ name, mode: 'exclusive' as const })),
      ),
    });
  }
}

if (typeof navigator !== 'undefined' && !('locks' in navigator))
  Object.defineProperty(navigator, 'locks', {
    configurable: true,
    value: new Locks(),
  });
