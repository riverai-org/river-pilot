import { expect, it } from 'vitest';
import references from '../src/threadRefs.json';
import { THREAD_REFERENCES, threadReferences } from '../src/threadRefs';

const sorted = (paths: readonly string[]) => [...paths].sort();

it('lists exactly the thread fields the host’s types mark, and marks the rest not enforced', () => {
  // `threadRefs.json` is written by `river-pilot`'s Rust test from the types' schemas
  // (`apps/desktop/src-tauri/src/thread_references.rs`).
  const enforced = Object.fromEntries(
    Object.entries(THREAD_REFERENCES)
      .filter(([, entry]) => entry.enforced)
      .map(([command, entry]) => [
        command,
        entry.by === undefined
          ? sorted(entry.paths[''])
          : Object.fromEntries(
              Object.entries(entry.paths).map(([kind, paths]) => [kind, sorted(paths)]),
            ),
      ]),
  );
  const written = Object.fromEntries(
    Object.entries(references).map(([command, paths]) => [
      command,
      Array.isArray(paths)
        ? sorted(paths)
        : Object.fromEntries(
            Object.entries(paths as Record<string, string[]>).map(([kind, list]) => [
              kind,
              sorted(list),
            ]),
          ),
    ]),
  );
  expect(enforced).toEqual(written);
});

it('finds the fields of each kind of call, and of every kind of a command without its own', () => {
  expect(threadReferences('act', { action: { action: 'create_warp', threads: [] } })).toEqual([
    'action.threads[]',
  ]);
  expect(threadReferences('act', { action: { action: 'set_config', patch: {} } })).toEqual([]);
  expect(threadReferences('workflow', { threadId: 't', operation: 'details' })).toEqual([
    'threadId',
  ]);
  expect(threadReferences('workflow', { threadId: 't', operation: 'create' })).not.toContain(
    'threadId',
  );
  expect(threadReferences('backend', { method: 'daily_moments', params: {} })).toEqual([
    'params.thread',
  ]);
  expect(threadReferences('backend', { method: 'hosts', params: {} })).toEqual([]);
  expect(threadReferences('compose_save_draft', { draft: { threadId: 't' } })).toEqual([]);
});
