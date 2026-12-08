import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, symlink, unlink, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { solidPng } from './png.mjs';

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
    window.__storageProbes = [];
    if (window.__storageProbeInstalled) return;
    window.__storageProbeInstalled = true;
    window.addEventListener('message', (event) => {
      if (event.data && typeof event.data === 'object' && event.data.__storageProbe) {
        window.__storageProbes.push({
          origin: event.origin,
          data: event.data,
        });
      }
    });
  });
}

async function clearProbes() {
  await browser.execute(() => {
    window.__storageProbes = [];
  });
}

async function waitForProbe(predicate, timeoutMsg) {
  let matched = null;
  await browser.waitUntil(
    async () => {
      const probes = await browser.execute(() => window.__storageProbes);
      matched = [...probes].reverse().find(predicate) ?? null;
      return matched !== null;
    },
    { timeoutMsg },
  );
  return matched;
}

function makeDashboard({ version, imgSrc = '' }) {
  const imgTag = imgSrc ? `<img id="local-img" src="${imgSrc}" />` : '';
  return `<!doctype html>
<html>
  <head>
    <title>Dashboard ${version}</title>
    <script>
      // Early <head> script verifies synchronous localStorage hydration BEFORE body parses.
      window.__early = (() => {
        const saved = localStorage.getItem('open');
        const direct = localStorage.note ?? null;
        let sessionErr = 'allowed';
        try { void sessionStorage.length; } catch (e) { sessionErr = e.name; }
        let parentDocErr = 'allowed';
        try { void parent.document.title; } catch (e) { parentDocErr = e.name; }
        let parentLsErr = 'allowed';
        try { void parent.localStorage.length; } catch (e) { parentLsErr = e.name; }
        return {
          origin: self.origin,
          savedOpen: saved ? JSON.parse(saved) : [],
          directNote: direct,
          burstFinal: localStorage.getItem('burstFinal'),
          length: localStorage.length,
          keys: Object.keys(localStorage),
          sessionErr,
          parentDocErr,
          parentLsErr,
          tauriSelf: typeof window.__TAURI_INTERNALS__,
          ipcSelf: typeof window.ipc,
        };
      })();
    </script>
    <style>
      body { margin: 0; padding: 16px; font: 15px/1.4 sans-serif; }
      details { border: 1px solid #888; margin: 12px 0; padding: 8px 12px; }
      summary { cursor: pointer; padding: 8px 0; font-weight: 600; }
      .spacer { height: 2000px; }
    </style>
  </head>
  <body>
    <h1>Dashboard ${version}</h1>
    ${imgTag}
    <details id="card-1"><summary id="sum-1">Card 1</summary><p>Card 1 (${version})</p></details>
    <details id="card-2"><summary id="sum-2">Card 2</summary><p>Card 2 (${version})</p></details>
    <button id="reply-btn" style="padding:10px 16px;margin:8px 0">Send Reply</button>
    <div class="spacer"></div>
    <script>
      (() => {
        const VERSION = ${JSON.stringify(version)};
        const openSet = new Set(window.__early.savedOpen);
        for (const d of document.querySelectorAll('details[id]')) d.open = openSet.has(d.id);
        let restoring = true;
        const savedScroll = Number(localStorage.getItem('scrollY') || '0');
        if (savedScroll > 0) window.scrollTo(0, savedScroll);
        requestAnimationFrame(() => { restoring = false; });

        const openIds = () =>
          [...document.querySelectorAll('details[id]')].filter((d) => d.open).map((d) => d.id);

        const saveState = () => {
          if (restoring) return;
          localStorage.setItem('open', JSON.stringify(openIds()));
          localStorage.setItem('scrollY', String(Math.round(window.scrollY)));
          localStorage.note = 'saved-by-' + VERSION;
        };

        const report = async (kind) => {
          let fetchDoc = 'allowed';
          try { await fetch('/__doc__/secret.png'); } catch (e) { fetchDoc = 'BLOCKED:' + e.name; }
          let quotaErr = 'none';
          try { localStorage.setItem('huge', 'x'.repeat(70000)); } catch (e) { quotaErr = e.name; }
          let canvasRead = 'no-img';
          const img = document.getElementById('local-img');
          if (img) {
            if (!img.complete) await new Promise((r) => { img.onload = r; img.onerror = r; });
            if (img.naturalWidth > 0) {
              try {
                const c = document.createElement('canvas');
                c.width = 4; c.height = 4;
                c.getContext('2d').drawImage(img, 0, 0);
                c.toDataURL();
                canvasRead = 'allowed';
              } catch (e) {
                canvasRead = 'ERR:' + e.name;
              }
            }
          }
          const btn = document.getElementById('reply-btn').getBoundingClientRect();
          parent.postMessage({
            __storageProbe: kind,
            version: VERSION,
            early: window.__early,
            openIds: openIds(),
            scrollY: Math.round(window.scrollY),
            note: localStorage.note ?? null,
            fetchDoc,
            quotaErr,
            canvasRead,
            replyBtn: { x: btn.left + btn.width / 2, y: btn.top + btn.height / 2 },
          }, '*');
        };

        document.addEventListener('toggle', () => { saveState(); void report('saved'); }, true);
        window.addEventListener('scroll', () => { saveState(); void report('saved'); }, { passive: true });
        document.getElementById('reply-btn').addEventListener('click', () => {
          parent.postMessage({ type: 'river-pilot.reply', text: 'Reply from ' + VERSION }, '*');
        });

        // Legacy postMessage state pings must be ignored harmlessly.
        parent.postMessage({ type: 'river-pilot.state.get' }, '*');
        parent.postMessage({ type: 'river-pilot.state', state: { legacy: true } }, '*');

        window.addEventListener('message', (event) => {
          if (event.source !== window.parent || !event.data) return;
          if (event.data.type === 'test-toggle-card2') {
            document.getElementById('sum-2').click();
          } else if (event.data.type === 'test-scroll') {
            window.scrollTo(0, event.data.y);
          } else if (event.data.type === 'test-dirty-burst') {
            localStorage.setItem('burst1', 'first');
            setTimeout(() => {
              localStorage.setItem('burstFinal', event.data.value);
              parent.postMessage({ __storageProbe: 'burst-dirty' }, '*');
            }, 5);
          }
        });

        requestAnimationFrame(() => void report('loaded'));
      })();
    </script>
  </body>
</html>`;
}

describe('Interactive HTML preview native localStorage persistence', () => {
  it('persists plain localStorage across file rewrites, thread switches, and reloads with strict isolation and opaque-origin security', async () => {
    await $('.sidebar').waitForExist();
    await installProbeListener();

    const workspace = process.env.RIVER_PILOT_TEST_WORKSPACE;
    const dataDir = process.env.RIVER_PILOT_DATA_DIR;
    const threadA = randomUUID();
    const threadB = randomUUID();
    await invoke('workflow', {
      threadId: threadA,
      operation: 'create',
      input: { title: 'Storage Thread A', cwd: workspace },
    });
    await invoke('workflow', {
      threadId: threadB,
      operation: 'create',
      input: { title: 'Storage Thread B', cwd: workspace },
    });

    await mkdir(join(workspace, 'plots'), { recursive: true });
    await writeFile(join(workspace, 'plots', 'dot.png'), solidPng(16, 16, [0, 128, 255]));
    const dashPath = join(workspace, 'dash.html');
    const otherPath = join(workspace, 'other.html');
    const aliasPath = join(workspace, 'alias.html');
    const retargetPath = join(workspace, 'retarget.html');
    await writeFile(dashPath, makeDashboard({ version: 'v1', imgSrc: 'plots/dot.png' }));
    await writeFile(otherPath, makeDashboard({ version: 'other' }));
    await symlink(dashPath, aliasPath);
    await symlink(dashPath, retargetPath);

    const openInThread = async (threadId, docPath) => {
      await clearProbes();
      await $(`[data-thread="${threadId}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${threadId}"]`).waitForExist();
      await invoke('workflow', {
        threadId,
        operation: 'ui',
        input: { action: 'open_document', document: docPath },
      });
      await browser.waitUntil(
        () =>
          browser.execute((selector) => {
            const el = document.querySelector(selector);
            if (!el) return false;
            const rect = el.getBoundingClientRect();
            return rect.width > 0 && rect.height > 0;
          }, FRAME),
        { timeoutMsg: `preview iframe did not appear for ${docPath}` },
      );
    };

    // 1. Load v1 in threadA: verify opaque origin, untouched sessionStorage, tainted canvas,
    //    blocked workspace fetch, unreachable parent/Tauri IPC, and QuotaExceededError.
    await openInThread(threadA, dashPath);
    const v1 = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'v1',
      'v1 dashboard did not load',
    );
    assert.equal(v1.origin, 'null');
    assert.equal(v1.data.early.origin, 'null');
    assert.equal(v1.data.early.sessionErr, 'SecurityError');
    assert.equal(v1.data.early.parentDocErr, 'SecurityError');
    assert.equal(v1.data.early.parentLsErr, 'SecurityError');
    assert.equal(v1.data.early.tauriSelf, 'undefined');
    assert.equal(v1.data.early.ipcSelf, 'undefined');
    assert.match(v1.data.fetchDoc, /^BLOCKED:/);
    assert.equal(v1.data.quotaErr, 'QuotaExceededError');
    assert.equal(v1.data.canvasRead, 'ERR:SecurityError');
    assert.equal(await frame().getAttribute('sandbox'), 'allow-scripts');

    // 2. Mutate plain localStorage (card-2 toggle + scrollY + direct property assignment).
    await browser.execute((selector) => {
      document
        .querySelector(selector)
        .contentWindow.postMessage({ type: 'test-toggle-card2' }, '*');
    }, FRAME);
    await waitForProbe(
      (p) => p.data.__storageProbe === 'saved' && p.data.openIds.includes('card-2'),
      'toggling card-2 did not write localStorage',
    );
    await browser.execute((selector) => {
      document
        .querySelector(selector)
        .contentWindow.postMessage({ type: 'test-scroll', y: 380 }, '*');
    }, FRAME);
    const afterScroll = await waitForProbe(
      (p) =>
        p.data.__storageProbe === 'saved' &&
        p.data.openIds.includes('card-2') &&
        p.data.scrollY >= 300,
      'scrolling did not write localStorage',
    );
    const savedScroll = afterScroll.data.scrollY;

    // Verify sync XHR POST committed straight to `<RIVER_PILOT_DATA_DIR>/page-storage.sqlite`.
    const storageDbPath = join(dataDir, 'page-storage.sqlite');
    const readThreadRows = (threadId) => {
      const db = new DatabaseSync(storageDbPath, { readOnly: true });
      try {
        return db
          .prepare('SELECT key, value FROM page_storage WHERE thread_id = ? ORDER BY key')
          .all(threadId);
      } finally {
        db.close();
      }
    };
    await browser.waitUntil(
      () => {
        try {
          const map = Object.fromEntries(readThreadRows(threadA).map((r) => [r.key, r.value]));
          return map.scrollY === String(savedScroll) && map.note === 'saved-by-v1';
        } catch {
          return false;
        }
      },
      { timeoutMsg: 'page-storage.sqlite rows with scrollY and note were not persisted' },
    );

    // 3. Rewrite HTML on disk: early <head><script> hydrates synchronously from SQLite!
    await clearProbes();
    await writeFile(dashPath, makeDashboard({ version: 'v2' }));
    const v2 = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'v2',
      'v2 rewrite did not load',
    );
    assert.deepEqual(v2.data.early.savedOpen, ['card-2']);
    assert.equal(v2.data.early.directNote, 'saved-by-v1');
    assert.deepEqual(v2.data.openIds, ['card-2']);
    assert.ok(Math.abs(v2.data.scrollY - savedScroll) <= 4);

    // 3b. Burst writes commit via microtask-coalesced sync XHR POST before immediate rewrite.
    await clearProbes();
    await browser.execute((selector) => {
      const win = document.querySelector(selector).contentWindow;
      win.postMessage({ type: 'test-dirty-burst', value: 'survived-rewrite' }, '*');
    }, FRAME);
    await waitForProbe((p) => p.data.__storageProbe === 'burst-dirty', 'burst-dirty did not fire');
    await clearProbes();
    await writeFile(dashPath, makeDashboard({ version: 'v3' }));
    const v3 = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'v3',
      'v3 rewrite did not load',
    );
    assert.equal(v3.data.early.savedOpen[0], 'card-2');
    assert.equal(v3.data.early.burstFinal, 'survived-rewrite');

    // 4. Cross-thread isolation: same file in threadB starts empty.
    await openInThread(threadB, dashPath);
    const bLoaded = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'v3',
      'threadB did not load dashboard',
    );
    assert.deepEqual(bLoaded.data.early.savedOpen, []);
    assert.equal(bLoaded.data.early.directNote, null);
    assert.equal(bLoaded.data.early.length, 0);

    // 5. Cross-file isolation: other.html in threadA starts empty.
    await openInThread(threadA, otherPath);
    const otherLoaded = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'other',
      'other.html did not load',
    );
    assert.deepEqual(otherLoaded.data.early.savedOpen, []);
    assert.equal(otherLoaded.data.early.length, 0);

    // 6. Symlink canonicalizes to dashPath, and symlink retargeting isolates properly.
    await openInThread(threadA, aliasPath);
    const aliasLoaded = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'v3',
      'symlink alias did not restore canonical state',
    );
    assert.deepEqual(aliasLoaded.data.early.savedOpen, ['card-2']);
    assert.equal(aliasLoaded.data.early.burstFinal, 'survived-rewrite');

    await unlink(retargetPath);
    await symlink(otherPath, retargetPath);
    await openInThread(threadA, retargetPath);
    const retargetLoaded = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'other',
      'retargeted symlink did not isolate from old target',
    );
    assert.deepEqual(retargetLoaded.data.early.savedOpen, []);

    // 7. Full window refresh (re-reads from Rust page-storage) preserves threadA's localStorage.
    await browser.refresh();
    await $('.sidebar').waitForExist();
    await installProbeListener();
    await openInThread(threadA, dashPath);
    const afterRefresh = await waitForProbe(
      (p) => p.data.__storageProbe === 'loaded' && p.data.version === 'v3',
      'dashboard did not restore after refresh',
    );
    assert.deepEqual(afterRefresh.data.early.savedOpen, ['card-2']);
    assert.equal(afterRefresh.data.early.directNote, 'saved-by-v1');
    assert.equal(afterRefresh.data.early.burstFinal, 'survived-rewrite');

    // 8. Verify river-pilot.reply still works cleanly under opaque origin === 'null'.
    if (process.platform === 'linux') {
      await invoke('act', { action: { action: 'set_config', patch: { pageReplies: true } } });
      await clearProbes();
      await browser.execute((selector) => {
        document
          .querySelector(selector)
          .contentWindow.postMessage({ type: 'test-scroll', y: 0 }, '*');
      }, FRAME);
      const topProbe = await waitForProbe(
        (p) => p.data.__storageProbe === 'saved' && p.data.scrollY === 0,
        'scrolling back to top for reply click did not complete',
      );
      const target = await browser.execute(
        (selector, pt) => {
          const box = document.querySelector(selector).getBoundingClientRect();
          return { x: box.left + pt.x, y: box.top + pt.y, width: window.innerWidth };
        },
        FRAME,
        topProbe.data.replyBtn,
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
      await $('.html-preview-permission').waitForDisplayed();
      await $('.html-preview-permission').$('button=Always').click();
      await browser.waitUntil(() =>
        browser.execute(() =>
          [...document.querySelectorAll('.message.user')].some((m) =>
            m.textContent.includes('Reply from v3'),
          ),
        ),
      );
    }

    // 9. Deleting the thread erases its stored keys from page-storage.sqlite.
    await invoke('page_preview_delete_thread', { threadId: threadA });
    assert.deepEqual(readThreadRows(threadA), []);
  });
});
