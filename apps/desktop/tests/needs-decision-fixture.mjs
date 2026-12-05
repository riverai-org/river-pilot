import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { URL } from 'node:url';
import { browser } from '@wdio/globals';

export async function startDecisionFixture(invoke, threadId, needs) {
  const gate = `needs-decision-${randomUUID()}`;
  const url = new URL(`/test/gates/${gate}`, process.env.RIVER_PILOT_TEST_MODEL_URL);
  await invoke('act', {
    action: {
      action: 'send',
      id: threadId,
      prompt: `needs decision fixture ${JSON.stringify({ needs, gate })}`,
      skills: [],
      attachments: [],
    },
  });
  await browser.waitUntil(
    async () => {
      const response = await fetch(url, { signal: globalThis.AbortSignal.timeout(3000) });
      assert.ok(response.ok, `Read decision fixture gate: ${response.status}`);
      return (await response.json()).waiting;
    },
    { timeoutMsg: `Decision fixture ${threadId} did not continue after notify_user` },
  );
  let released = false;
  return async () => {
    if (released) return;
    const response = await fetch(url, {
      method: 'POST',
      signal: globalThis.AbortSignal.timeout(3000),
    });
    assert.ok(response.ok, `Release decision fixture gate: ${response.status}`);
    released = true;
    await browser.waitUntil(
      async () =>
        (await invoke('workflow', { threadId, operation: 'details', input: {} })).thread.status ===
        'idle',
      { timeoutMsg: `Decision fixture ${threadId} did not finish after gate release` },
    );
  };
}
