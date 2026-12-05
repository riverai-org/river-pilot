import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, symlink, unlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI__.core.invoke(command, args).then(
        (value) => done({ value }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  if (response.error) throw new Error(response.error);
  return response.value;
}

const FRAME = '.workspace-panel:not([hidden]) .file-preview iframe.html-preview';
const frame = () => $(FRAME);

async function installProbeListener() {
  await browser.execute(() => {
    window.__stateProbes = [];
    if (window.__stateProbeInstalled) return;
    window.__stateProbeInstalled = true;
    window.addEventListener('message', (event) => {
      if (event.data && typeof event.data === 'object' && event.data.__stateProbe) {
        window.__stateProbes.push({
          origin: event.origin,
          data: event.data,
        });
      }
    });
  });
}

async function clearProbes() {
  await browser.execute(() => {
    window.__stateProbes = [];
  });
}

async function waitForProbe(predicate, timeoutMsg) {
  let matched = null;
  await browser.waitUntil(
    async () => {
      const probes = await browser.execute(() => window.__stateProbes);
      matched = [...probes].reverse().find(predicate) ?? null;
      return matched !== null;
    },
    { timeoutMsg },
  );
  return matched;
}

/**
 * Builds a real interactive HTML dashboard with `<details>` cards and tall
 * scrollable content using the `river-pilot.state` / `river-pilot.state.get` /
 * `river-pilot.state.restore` protocol (zero HTML injection).
 */
function makePage({
  version,
  stateId = 'live-dashboard',
  title = `Dashboard ${version}`,
  updatedAt = '2026-12-04T00:00:00Z',
}) {
  const metaTag = stateId ? `<meta name="river-pilot-state-id" content="${stateId}" />` : '';
  return `<!doctype html>
<html>
  <head>
    ${metaTag}
    <title>${title}</title>
    <style>
      body { margin: 0; padding: 16px; font: 15px/1.4 sans-serif; }
      details { border: 1px solid #888; margin: 12px 0; padding: 8px 12px; }
      summary { cursor: pointer; padding: 8px 0; font-weight: 600; }
      .spacer { height: 700px; background: linear-gradient(#eef, #dde); margin: 16px 0; }
    </style>
  </head>
  <body>
    <h1>Dashboard ${version}</h1>
    <p id="ts">Updated: ${updatedAt}</p>
    <details id="card-1">
      <summary id="sum-1">Card 1</summary>
      <p>Card 1 details for ${version}</p>
    </details>
    <details id="card-2">
      <summary id="sum-2">Card 2</summary>
      <p>Card 2 expanded details for ${version}</p>
    </details>
    <div class="spacer">Top spacer</div>
    <details id="card-3">
      <summary id="sum-3">Card 3</summary>
      <p>Card 3 details for ${version}</p>
    </details>
    <div class="spacer">Bottom spacer</div>
    <script>
      (() => {
        const VERSION = ${JSON.stringify(version)};
        let restoring = false;
        let restored = false;

        let localStorageErr = 'allowed';
        try {
          void localStorage.length;
        } catch (err) {
          localStorageErr = err.name;
        }

        const openIds = () =>
          [...document.querySelectorAll('details[id]')].filter((d) => d.open).map((d) => d.id);

        const snapshot = () => ({
          open: openIds(),
          scrollY: Math.round(window.scrollY),
        });

        const reportProbe = (kind) => {
          const sum2 = document.getElementById('sum-2').getBoundingClientRect();
          parent.postMessage(
            {
              __stateProbe: kind,
              version: VERSION,
              origin: self.origin,
              localStorageErr,
              openIds: openIds(),
              scrollY: Math.round(window.scrollY),
              restored,
              sum2: { x: sum2.left + sum2.width / 2, y: sum2.top + sum2.height / 2 },
            },
            '*',
          );
        };

        const saveNow = () => {
          if (restoring) return;
          parent.postMessage({ type: 'river-pilot.state', state: snapshot() }, '*');
          reportProbe('saved');
        };

        window.addEventListener('message', (event) => {
          if (event.source !== window.parent || !event.data) return;
          if (event.data.type === 'river-pilot.state.restore') {
            const state = event.data.state;
            if (!state || typeof state !== 'object') return;
            restoring = true;
            restored = true;
            if (Array.isArray(state.open)) {
              const open = new Set(state.open);
              for (const d of document.querySelectorAll('details[id]')) d.open = open.has(d.id);
            }
            if (typeof state.scrollY === 'number') window.scrollTo(0, state.scrollY);
            requestAnimationFrame(() => {
              restoring = false;
              reportProbe('restored');
            });
          } else if (event.data.type === 'test-scroll') {
            window.scrollTo(0, event.data.y);
          } else if (event.data.type === 'test-open-card2') {
            document.getElementById('sum-2').click();
          } else if (event.data.type === 'test-query') {
            reportProbe('query');
          }
        });

        document.addEventListener('toggle', saveNow, true);
        window.addEventListener('scroll', saveNow, { passive: true });

        parent.postMessage({ type: 'river-pilot.state.get' }, '*');
        requestAnimationFrame(() => reportProbe('loaded'));
      })();
    </script>
  </body>
</html>`;
}

describe('Interactive HTML preview page-state persistence', () => {
  it('preserves open <details> and scroll position across live disk rewrites, thread switches, and reload with strict isolation', async () => {
    await $('.sidebar').waitForExist();
    await installProbeListener();

    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    const threadA = randomUUID();
    const threadB = randomUUID();
    await invoke('workflow', {
      threadId: threadA,
      operation: 'create',
      input: { title: 'Dashboard A', cwd: workspace },
    });
    await invoke('workflow', {
      threadId: threadB,
      operation: 'create',
      input: { title: 'Dashboard B', cwd: workspace },
    });

    const dashPath = join(workspace, 'live-dashboard.html');
    const otherPath = join(workspace, 'other-dashboard.html');
    const subDir = join(workspace, 'nested-dir');
    const dotDotPath = join(subDir, '..', 'live-dashboard.html');
    const aliasPath = join(workspace, 'alias-dashboard.html');
    const retargetPath = join(workspace, 'retarget-link.html');
    await mkdir(subDir, { recursive: true });
    await writeFile(dashPath, makePage({ version: 'v1', updatedAt: '2026-12-04T01:00:00Z' }));
    await writeFile(
      otherPath,
      makePage({ version: 'other-file', updatedAt: '2026-12-04T01:00:00Z' }),
    );
    await symlink(dashPath, aliasPath);
    await symlink(dashPath, retargetPath);

    const openInThread = async (threadId, documentPath) => {
      await clearProbes();
      await $(`[data-thread="${threadId}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${threadId}"]`).waitForExist();
      await invoke('workflow', {
        threadId,
        operation: 'ui',
        input: { action: 'open_document', document: documentPath },
      });
      await browser.waitUntil(
        () =>
          browser.execute((selector) => {
            const el = document.querySelector(selector);
            return el !== null && el.getBoundingClientRect().height > 0;
          }, FRAME),
        { timeoutMsg: `HTML preview iframe did not display for ${documentPath}` },
      );
    };

    // 1. Open v1 in threadA with pageReplies OFF (default) — verify opaque sandbox & empty defaults.
    await openInThread(threadA, dashPath);
    const v1Loaded = await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'v1',
      'v1 dashboard did not load',
    );
    assert.equal(v1Loaded.origin, 'null');
    assert.equal(v1Loaded.data.origin, 'null');
    assert.equal(v1Loaded.data.localStorageErr, 'SecurityError');
    assert.deepEqual(v1Loaded.data.openIds, []);
    assert.equal(v1Loaded.data.scrollY, 0);
    assert.equal(v1Loaded.data.restored, false);
    assert.equal(await $('.html-preview-permission').isExisting(), false);

    const v1Src = await frame().getAttribute('src');
    assert.match(v1Src, /^river-pilot-page:\/\/[0-9a-f]{32}\//);

    // 2. User opens <details id="card-2"> and scrolls down inside the real iframe.
    if (process.platform === 'linux') {
      const target = await browser.execute(
        (selector, sum2) => {
          const box = document.querySelector(selector).getBoundingClientRect();
          return { x: box.left + sum2.x, y: box.top + sum2.y, width: window.innerWidth };
        },
        FRAME,
        v1Loaded.data.sum2,
      );
      await invoke('test_gdk_input', {
        input: {
          kind: 'drag',
          x: target.x,
          y: target.y,
          toX: target.x,
          toY: target.y,
          width: target.width,
        },
      });
    } else {
      await browser.execute((selector) => {
        document
          .querySelector(selector)
          .contentWindow.postMessage({ type: 'test-open-card2' }, '*');
      }, FRAME);
    }

    await waitForProbe(
      (p) => p.data.__stateProbe === 'saved' && p.data.openIds.includes('card-2'),
      'clicking card-2 did not save expanded <details> state',
    );

    await browser.execute((selector) => {
      document
        .querySelector(selector)
        .contentWindow.postMessage({ type: 'test-scroll', y: 420 }, '*');
    }, FRAME);
    const afterScroll = await waitForProbe(
      (p) =>
        p.data.__stateProbe === 'saved' &&
        p.data.openIds.includes('card-2') &&
        p.data.scrollY >= 350,
      'scrolling the preview did not save scroll position',
    );
    const savedScrollY = afterScroll.data.scrollY;
    assert.ok(savedScrollY >= 350, `expected scrollY >= 350, got ${savedScrollY}`);

    // 3. Rewrite the HTML file on disk (new content, new dynamic <title>, new timestamp)
    //    and verify live reload mounts a fresh session while preserving <details> + scrollY!
    await clearProbes();
    await writeFile(
      dashPath,
      makePage({
        version: 'v2',
        title: 'Dashboard v2 (updated count)',
        updatedAt: '2026-12-04T02:30:00Z',
      }),
    );

    const v2Restored = await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'v2 rewrite did not receive river-pilot.state.restore',
    );
    assert.equal(v2Restored.data.restored, true);
    assert.deepEqual(v2Restored.data.openIds, ['card-2']);
    assert.ok(
      Math.abs(v2Restored.data.scrollY - savedScrollY) <= 4,
      `expected scrollY ~${savedScrollY} after rewrite, got ${v2Restored.data.scrollY}`,
    );
    const v2Src = await frame().getAttribute('src');
    assert.notEqual(v2Src, v1Src, 'file rewrite must open a fresh opaque-origin session');

    // 4. Cross-thread isolation: opening the exact same file in threadB must NOT see threadA's state.
    await openInThread(threadB, dashPath);
    const threadBLoaded = await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'v2',
      'threadB did not load dashboard',
    );
    assert.equal(threadBLoaded.data.restored, false);
    assert.deepEqual(threadBLoaded.data.openIds, []);
    assert.equal(threadBLoaded.data.scrollY, 0);

    // 5. Switch back to threadA -> state is restored immediately.
    await clearProbes();
    await $(`[data-thread="${threadA}"] .thread-select`).click();
    await $(`.thread-row.selected[data-thread="${threadA}"]`).waitForExist();
    const switchBackRestored = await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'switching back to threadA did not restore state',
    );
    assert.deepEqual(switchBackRestored.data.openIds, ['card-2']);
    assert.ok(Math.abs(switchBackRestored.data.scrollY - savedScrollY) <= 4);

    // 6. Wait for coalesced localStorage flush, then full window refresh (simulated restart).
    await browser.waitUntil(
      () =>
        browser.execute(() => {
          const raw = window.localStorage.getItem('river-pilot-page-state');
          return raw !== null && raw.includes('card-2');
        }),
      { timeoutMsg: 'page state did not flush to localStorage' },
    );
    await browser.refresh();
    await $('.sidebar').waitForExist();
    await installProbeListener();

    await openInThread(threadA, dashPath);
    const afterRestart = await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'restarting the window did not restore persisted page state',
    );
    assert.deepEqual(afterRestart.data.openIds, ['card-2']);
    assert.ok(Math.abs(afterRestart.data.scrollY - savedScrollY) <= 4);

    // 7. Cross-file isolation: a different file with the exact same stateId never sees dashPath's state.
    await openInThread(threadA, otherPath);
    const otherLoaded = await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'other-file',
      'other-dashboard.html did not load',
    );
    assert.equal(otherLoaded.data.restored, false);
    assert.deepEqual(otherLoaded.data.openIds, []);
    assert.equal(otherLoaded.data.scrollY, 0);

    // 8. Symlink and `..` canonicalization resolve to the canonical target's state in threadA,
    //    and retargeting a symlink to another file never leaks the old target's state.
    await openInThread(threadA, aliasPath);
    const aliasRestored = await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'symlink alias did not resolve to canonical file state',
    );
    assert.deepEqual(aliasRestored.data.openIds, ['card-2']);

    await openInThread(threadA, otherPath);
    await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'other-file',
      'other-dashboard.html did not reload before dot-dot check',
    );
    await openInThread(threadA, dotDotPath);
    const dotDotRestored = await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'dot-dot path did not resolve to canonical file state',
    );
    assert.deepEqual(dotDotRestored.data.openIds, ['card-2']);

    // Retarget symlink from dashPath -> otherPath: opening the same symlink path must NOT see dashPath's state.
    await openInThread(threadA, otherPath);
    await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'other-file',
      'other-dashboard.html did not load before retarget check',
    );
    await openInThread(threadA, retargetPath);
    const retargetBefore = await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'retarget symlink pointing at dashPath did not restore dashPath state',
    );
    assert.deepEqual(retargetBefore.data.openIds, ['card-2']);

    await unlink(retargetPath);
    await symlink(otherPath, retargetPath);
    await openInThread(threadA, retargetPath);
    const retargetAfter = await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'other-file',
      'retargeted symlink did not load other-dashboard.html',
    );
    assert.equal(retargetAfter.data.restored, false);
    assert.deepEqual(retargetAfter.data.openIds, []);
    assert.equal(retargetAfter.data.scrollY, 0);

    // 9. Same path, different page (different title and no matching stateId) drops old state.
    await openInThread(threadA, dashPath);
    await waitForProbe(
      (p) => p.data.__stateProbe === 'restored' && p.data.version === 'v2',
      'dashPath did not restore before replacement',
    );
    await clearProbes();
    await writeFile(
      dashPath,
      makePage({
        version: 'different-page',
        stateId: '',
        title: 'Unrelated Benchmark Report',
        updatedAt: '2026-12-04T03:00:00Z',
      }),
    );
    const replacedLoaded = await waitForProbe(
      (p) => p.data.__stateProbe === 'loaded' && p.data.version === 'different-page',
      'replacement page at same path did not load',
    );
    assert.equal(replacedLoaded.data.restored, false);
    assert.deepEqual(replacedLoaded.data.openIds, []);
    assert.equal(replacedLoaded.data.scrollY, 0);

    // Zero permission stripes appeared throughout (pageReplies remained off; zero escalation).
    assert.equal(await $('.html-preview-permission').isExisting(), false);
  });
});
