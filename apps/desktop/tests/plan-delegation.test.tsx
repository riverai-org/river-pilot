// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { PlanList, planRows } from '../src/PlanList';
import type { Artifact, Thread } from '../src/types';

it('keeps delegated plans out of source ownership and opens the current owner from its marked row', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  const plan = {
    id: 'plan',
    threadId: 'target',
    previousOwners: ['source'],
    kind: 'plan',
    title: 'Transferred plan',
    state: 'active',
    at: '2026-10-10',
  } as Artifact;
  const index = {
    plans: [plan],
    warps: [],
    threads: [
      { id: 'source', title: 'Source', status: 'idle' },
      { id: 'target', title: 'Target', status: 'idle' },
    ] as Thread[],
  };
  const open = vi.fn();
  try {
    expect(planRows(index, 'source')[0].delegated).toBe(true);
    expect(planRows(index, 'target')[0].delegated).toBe(false);
    await act(async () =>
      root.render(
        <PlanList
          index={index}
          error=""
          retry={() => {}}
          threadId="source"
          open={open}
          create={() => {}}
        />,
      ),
    );
    expect(container.querySelector('[title="Delegated to Target"]')).not.toBeNull();
    await act(async () =>
      container.querySelector<HTMLElement>('tr[aria-label="Transferred plan"]')!.click(),
    );
    expect(open).toHaveBeenCalledWith(plan);
    expect(container.textContent).toContain('0 active');
    await act(async () =>
      root.render(
        <PlanList
          index={index}
          error=""
          retry={() => {}}
          threadId="target"
          open={open}
          create={() => {}}
        />,
      ),
    );
    expect(container.querySelector('[title="Delegated to Target"]')).toBeNull();
    expect(container.textContent).toContain('1 active');
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});
