import { describe, expect, it } from 'vitest';
import { createDocumentCache, documentCacheKey } from '../src/documentCache';

describe('documentCache', () => {
  it('isolates cache keys across hosts, workspaces, and remote SSH prefixes', () => {
    expect(documentCacheKey(null, '/home/dev/notes', '/home/dev/notes/dashboard.html')).not.toBe(
      documentCacheKey('vm-dev', '/home/dev/notes', '/home/dev/notes/dashboard.html'),
    );
    expect(documentCacheKey('vm-a', '/home/dev/notes', '/home/dev/notes/dashboard.html')).not.toBe(
      documentCacheKey('vm-b', '/home/dev/notes', '/home/dev/notes/dashboard.html'),
    );
    expect(documentCacheKey(null, '/repo-a', 'index.html')).not.toBe(
      documentCacheKey(null, '/repo-b', 'index.html'),
    );
    expect(documentCacheKey(null, 'sshbox:/repo', '/repo/a.html')).not.toBe(
      documentCacheKey(null, '/repo', '/repo/a.html'),
    );
    // Same host + same canonical absolute path shares one entry across different thread cwds.
    expect(documentCacheKey('vm-dev', '/home/dev/work', '/home/dev/notes/dashboard.html')).toBe(
      documentCacheKey('vm-dev', '/home/dev/notes', '/home/dev/notes/dashboard.html'),
    );
  });

  it('evicts least-recently-used entries when maxEntries is exceeded', () => {
    const cache = createDocumentCache({ maxEntries: 2, maxBytes: 1024, maxEntryBytes: 512 });
    cache.set('vm', '/ws', '/ws/a.html', { path: '/ws/a.html', content: 'aaa', hash: 'h1' });
    cache.set('vm', '/ws', '/ws/b.html', { path: '/ws/b.html', content: 'bbb', hash: 'h2' });
    // Touch a.html so b.html becomes least-recently-used.
    expect(cache.get('vm', '/ws', '/ws/a.html')?.content).toBe('aaa');

    cache.set('vm', '/ws', '/ws/c.html', { path: '/ws/c.html', content: 'ccc', hash: 'h3' });
    expect(cache.stats().entries).toBe(2);
    expect(cache.get('vm', '/ws', '/ws/b.html')).toBeUndefined();
    expect(cache.get('vm', '/ws', '/ws/a.html')?.content).toBe('aaa');
    expect(cache.get('vm', '/ws', '/ws/c.html')?.content).toBe('ccc');
  });

  it('enforces total UTF-8 byte budget and rejects oversized single entries cleanly', () => {
    const cache = createDocumentCache({ maxEntries: 10, maxBytes: 12, maxEntryBytes: 8 });
    // 'ééé' = 6 UTF-8 bytes
    expect(
      cache.set(null, '/ws', '/ws/1.html', { path: '/ws/1.html', content: 'ééé', hash: 'h1' }),
    ).toBe(true);
    expect(cache.stats()).toEqual({ entries: 1, bytes: 6 });

    expect(
      cache.set(null, '/ws', '/ws/2.html', { path: '/ws/2.html', content: '123456', hash: 'h2' }),
    ).toBe(true);
    expect(cache.stats()).toEqual({ entries: 2, bytes: 12 });

    // Adding 6 more bytes evicts 1.html (oldest) to stay <= 12 bytes.
    expect(
      cache.set(null, '/ws', '/ws/3.html', { path: '/ws/3.html', content: 'abcdef', hash: 'h3' }),
    ).toBe(true);
    expect(cache.get(null, '/ws', '/ws/1.html')).toBeUndefined();
    expect(cache.stats()).toEqual({ entries: 2, bytes: 12 });

    // Oversized single entry (> maxEntryBytes) is rejected and drops any prior cached version of that key.
    expect(
      cache.set(null, '/ws', '/ws/2.html', {
        path: '/ws/2.html',
        content: '123456789',
        hash: 'h-big',
      }),
    ).toBe(false);
    expect(cache.get(null, '/ws', '/ws/2.html')).toBeUndefined();
    expect(cache.stats()).toEqual({ entries: 1, bytes: 6 });
  });

  it('evicts only the specified host on disconnect and resets cleanly on clear', () => {
    const cache = createDocumentCache();
    cache.set('vm-1', '/ws', '/ws/dash.html', { path: '/ws/dash.html', content: 'vm1', hash: '1' });
    cache.set('vm-2', '/ws', '/ws/dash.html', { path: '/ws/dash.html', content: 'vm2', hash: '2' });
    cache.set(null, '/ws', '/ws/dash.html', { path: '/ws/dash.html', content: 'mac', hash: '3' });

    cache.evictHost('vm-1');
    expect(cache.get('vm-1', '/ws', '/ws/dash.html')).toBeUndefined();
    expect(cache.get('vm-2', '/ws', '/ws/dash.html')?.content).toBe('vm2');
    expect(cache.get(null, '/ws', '/ws/dash.html')?.content).toBe('mac');
    expect(cache.stats()).toEqual({ entries: 2, bytes: 6 });

    cache.clear();
    expect(cache.stats()).toEqual({ entries: 0, bytes: 0 });
  });

  it('rejects stale ticket writes and deletes after newer mutations, host eviction, or clear', () => {
    const cache = createDocumentCache();
    // 1. Newer write rejects older ticket write & delete.
    const oldTicket = cache.begin('vm-1');
    expect(
      cache.set('vm-1', '/ws', '/ws/a.html', { path: '/ws/a.html', content: 'v2', hash: 'h2' }),
    ).toBe(true);
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/a.html',
        { path: '/ws/a.html', content: 'v1', hash: 'h1' },
        oldTicket,
      ),
    ).toBe(false);
    expect(cache.delete('vm-1', '/ws', '/ws/a.html', oldTicket)).toBe(false);
    expect(cache.get('vm-1', '/ws', '/ws/a.html')?.content).toBe('v2');

    // 2. Host eviction even when no entries exist for that host rejects in-flight tickets.
    const emptyHostTicket = cache.begin('vm-empty');
    cache.evictHost('vm-empty');
    expect(
      cache.set(
        'vm-empty',
        '/ws',
        '/ws/b.html',
        { path: '/ws/b.html', content: 'stale', hash: 'hs' },
        emptyHostTicket,
      ),
    ).toBe(false);
    expect(cache.get('vm-empty', '/ws', '/ws/b.html')).toBeUndefined();

    // 3. Delete even when key is absent advances key invalidation and rejects older in-flight ticket.
    const beforeDeleteTicket = cache.begin('vm-2');
    cache.delete('vm-2', '/ws', '/ws/gone.html');
    expect(
      cache.set(
        'vm-2',
        '/ws',
        '/ws/gone.html',
        { path: '/ws/gone.html', content: 'resurrected', hash: 'hg' },
        beforeDeleteTicket,
      ),
    ).toBe(false);
    expect(cache.get('vm-2', '/ws', '/ws/gone.html')).toBeUndefined();

    // 4. Full clear rejects all prior in-flight tickets.
    const beforeClearTicket = cache.begin(null);
    cache.clear();
    expect(
      cache.set(
        null,
        '/ws',
        '/ws/local.html',
        { path: '/ws/local.html', content: 'old', hash: 'hl' },
        beforeClearTicket,
      ),
    ).toBe(false);
    expect(cache.stats()).toEqual({ entries: 0, bytes: 0 });
  });

  it('orders overlapping requests by start order in both completion orders, including newer missing-file deletes', () => {
    const cache = createDocumentCache();

    // 1. Older finishes first, then newer finishes: newer overwrites older.
    const older1 = cache.begin('vm-1');
    const newer1 = cache.begin('vm-1');
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/a.html',
        { path: '/ws/a.html', content: 'v1', hash: 'h1' },
        older1,
      ),
    ).toBe(true);
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/a.html',
        { path: '/ws/a.html', content: 'v2', hash: 'h2' },
        newer1,
      ),
    ).toBe(true);
    expect(cache.get('vm-1', '/ws', '/ws/a.html')?.content).toBe('v2');

    // 2. Newer finishes first, then older finishes: older is rejected.
    const older2 = cache.begin('vm-1');
    const newer2 = cache.begin('vm-1');
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/b.html',
        { path: '/ws/b.html', content: 'v2', hash: 'h2' },
        newer2,
      ),
    ).toBe(true);
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/b.html',
        { path: '/ws/b.html', content: 'v1', hash: 'h1' },
        older2,
      ),
    ).toBe(false);
    expect(cache.get('vm-1', '/ws', '/ws/b.html')?.content).toBe('v2');

    // 3. Older read succeeds, then newer read confirms file deletion: newer delete removes stale entry.
    const older3 = cache.begin('vm-1');
    const newer3 = cache.begin('vm-1');
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/c.html',
        { path: '/ws/c.html', content: 'stale-v1', hash: 'h1' },
        older3,
      ),
    ).toBe(true);
    expect(cache.delete('vm-1', '/ws', '/ws/c.html', newer3)).toBe(true);
    expect(cache.get('vm-1', '/ws', '/ws/c.html')).toBeUndefined();

    // 4. Newer delete completes first, then older read finishes: older read cannot resurrect entry.
    const older4 = cache.begin('vm-1');
    const newer4 = cache.begin('vm-1');
    expect(cache.delete('vm-1', '/ws', '/ws/d.html', newer4)).toBe(true);
    expect(
      cache.set(
        'vm-1',
        '/ws',
        '/ws/d.html',
        { path: '/ws/d.html', content: 'resurrected', hash: 'h1' },
        older4,
      ),
    ).toBe(false);
    expect(cache.get('vm-1', '/ws', '/ws/d.html')).toBeUndefined();
  });
});
