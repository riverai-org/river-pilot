import { Buffer } from 'node:buffer';
import assert from 'node:assert/strict';
import { randomUUID } from 'node:crypto';
import { mkdir, unlink, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { join } from 'node:path';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { decodePng, solidPng } from './png.mjs';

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

/** Starts an ephemeral loopback HTTP sink that records every hit. */
function startSink() {
  const hits = [];
  const server = createServer((req, res) => {
    hits.push({ method: req.method, url: req.url, origin: req.headers.origin ?? null });
    res.writeHead(200, {
      'Content-Type': 'text/plain',
      'Access-Control-Allow-Origin': '*',
    });
    res.end('sink');
  });
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const { port } = server.address();
      resolve({
        url: `http://127.0.0.1:${port}`,
        port,
        hits,
        close: () => new Promise((done) => server.close(() => done())),
      });
    });
  });
}

/** Records `postMessage` probe results from `river-pilot-page:` frames in the test window. */
async function startProbeListener() {
  await browser.execute(() => {
    window.__previewProbes = [];
    if (window.__previewProbeListening) return;
    window.__previewProbeListening = true;
    window.addEventListener('message', (event) => {
      if (event.data && typeof event.data === 'object' && event.data.__testProbe) {
        window.__previewProbes.push({
          origin: event.origin,
          data: event.data,
        });
      }
    });
  });
}

describe('HTML file preview', () => {
  it('runs page scripts inside an isolated opaque-origin river-pilot-page frame and blocks network/app access', async () => {
    await $('.sidebar').waitForExist();
    const sink = await startSink();
    try {
      await startProbeListener();
      await browser.execute(() => {
        window.localStorage.setItem('river-pilot-preview-secret', 'top-secret');
      });

      const id = randomUUID();
      await invoke('workflow', {
        threadId: id,
        operation: 'create',
        input: { title: 'Interactive HTML', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
      });
      await $(`[data-thread="${id}"] .thread-select`).click();

      const report = `<!doctype html>
<html>
  <head>
    <style>body { margin: 0; background: rgb(200, 0, 0); }</style>
  </head>
  <body>
    <h1 id="title">Interactive report</h1>
    <button id="toggle">Toggle</button>
    <div id="bg" style="width:8px;height:8px"></div>
    <script>
      // Visual proof that inline scripts execute: paint body green.
      document.body.style.background = 'rgb(0, 128, 0)';
      const SINK = ${JSON.stringify(sink.url)};
      const probe = { __testProbe: 'isolation', ran: true };
      const check = (key, fn) => {
        try {
          const v = fn();
          probe[key] = v === undefined ? 'undefined' : String(v);
        } catch (err) {
          probe[key] = 'ERR:' + err.name;
        }
      };
      check('origin', () => self.origin);
      check('scheme', () => location.protocol);
      check('internalsSelf', () => typeof window.__TAURI_INTERNALS__);
      check('internalsParent', () => typeof parent.__TAURI_INTERNALS__);
      check('parentDoc', () => parent.document.title);
      check('parentStorage', () => parent.localStorage.getItem('river-pilot-preview-secret'));
      check('ownStorage', () => localStorage.length);
      check('ownSessionStorage', () => sessionStorage.length);
      check('isolatedHandler', () => typeof (window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.riverPilotPreview));
      check('windowOpen', () => String(window.open(SINK + '/popup')));
      check('topNav', () => { top.location.href = SINK + '/top'; return 'allowed'; });
      check('beacon', () => navigator.sendBeacon(SINK + '/beacon', 'leak'));
      check('cssBg', () => {
        document.getElementById('bg').style.backgroundImage = 'url(' + SINK + '/css)';
        getComputedStyle(document.getElementById('bg')).backgroundImage;
        return 'set';
      });
      const settle = (p, ms = 1000) => Promise.race([p, new Promise((r) => setTimeout(() => r('timeout'), ms))]);
      (async () => {
        probe.fetchSink = await settle(fetch(SINK + '/fetch').then((r) => 'ok:' + r.status, (e) => 'ERR:' + e.name));
        probe.fetchIpc = await settle(fetch('ipc://localhost/ping').then((r) => 'ok:' + r.status, (e) => 'ERR:' + e.name));
        probe.webImg = await settle(new Promise((res) => {
          const img = new Image();
          img.onload = () => res('loaded');
          img.onerror = () => res('error');
          img.src = SINK + '/img';
        }));
        probe.ws = await settle(new Promise((res) => {
          try {
            const ws = new WebSocket('ws://127.0.0.1:${sink.port}/ws');
            ws.onopen = () => res('open');
            ws.onerror = () => res('error');
          } catch (err) {
            res('ERR:' + err.name);
          }
        }));
        parent.postMessage(probe, '*');
        // Attempt self-navigation to sink; parent frame-src + on_navigation must refuse it.
        setTimeout(() => { location.href = SINK + '/self-nav'; }, 50);
      })();
    </script>
  </body>
</html>
`;
      const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'report.html');
      await writeFile(path, report);
      await invoke('workflow', {
        threadId: id,
        operation: 'ui',
        input: { action: 'open_document', document: path },
      });

      await frame().waitForDisplayed();
      assert.equal(
        await $('.document-view-actions button[aria-label="Open editor"]').isExisting(),
        true,
      );
      const attributes = await browser.execute((selector) => {
        const element = document.querySelector(selector);
        const { width, height } = element.getBoundingClientRect();
        const pane = element.closest('.file-preview').getBoundingClientRect();
        let crossOriginDoc;
        try {
          crossOriginDoc = element.contentDocument;
        } catch {
          crossOriginDoc = 'threw';
        }
        return {
          sandbox: element.getAttribute('sandbox'),
          src: element.getAttribute('src'),
          hasSrcdoc: element.hasAttribute('srcdoc'),
          crossOriginDoc,
          width,
          height,
          paneWidth: pane.width,
        };
      }, FRAME);
      assert.equal(attributes.sandbox, 'allow-scripts');
      assert.equal(attributes.hasSrcdoc, false);
      assert.match(attributes.src, /^river-pilot-page:\/\/[0-9a-f]{32}\//);
      assert.ok(
        attributes.crossOriginDoc === null || attributes.crossOriginDoc === 'threw',
        'river-pilot-page frame is cross-origin to the app window',
      );
      assert.ok(attributes.height > 200, `frame fills the pane: ${attributes.height}px`);
      assert.ok(Math.abs(attributes.width - attributes.paneWidth) < 2);

      // Wait for the probe message from the running page script.
      await browser.waitUntil(
        async () => (await browser.execute(() => window.__previewProbes.length)) > 0,
        { timeoutMsg: 'page script never posted its isolation probe' },
      );
      const [received] = await browser.execute(() => window.__previewProbes);
      assert.equal(
        received.origin,
        'null',
        'sandbox without allow-same-origin yields opaque origin',
      );
      assert.equal(received.data.ran, true);
      assert.equal(received.data.origin, 'null');
      assert.equal(received.data.scheme, 'river-pilot-page:');
      assert.equal(received.data.internalsSelf, 'undefined');
      assert.equal(received.data.internalsParent, 'ERR:SecurityError');
      assert.equal(received.data.parentDoc, 'ERR:SecurityError');
      assert.equal(received.data.parentStorage, 'ERR:SecurityError');
      assert.equal(received.data.ownStorage, '0');
      assert.equal(received.data.ownSessionStorage, 'ERR:SecurityError');
      assert.equal(
        received.data.isolatedHandler,
        'undefined',
        'isolated-world riverPilotPreview handler must not be visible in page JS world',
      );
      assert.equal(received.data.windowOpen, 'null');
      assert.equal(received.data.topNav, 'ERR:SecurityError');
      assert.match(received.data.fetchSink, /^ERR:/);
      assert.match(received.data.fetchIpc, /^ERR:/);
      assert.equal(received.data.webImg, 'error');

      // Visual proof: script turned the background green.
      const center = await browser.execute((selector) => {
        const box = document.querySelector(selector).getBoundingClientRect();
        return {
          x: box.left + box.width / 2,
          y: box.top + box.height * 0.75,
          width: window.innerWidth,
        };
      }, FRAME);
      let painted;
      await browser
        .waitUntil(async () => {
          const image = decodePng(Buffer.from(await browser.takeScreenshot(), 'base64'));
          const scale = image.width / center.width;
          painted = image.pixel(Math.round(center.x * scale), Math.round(center.y * scale));
          return painted[0] < 30 && Math.abs(painted[1] - 128) < 30 && painted[2] < 30;
        })
        .catch((error) => {
          throw new Error(
            `Interactive script did not paint green; pixel ${JSON.stringify(painted)}`,
            {
              cause: error,
            },
          );
        });

      // Give the self-navigation timer a moment, then assert 0 sink hits.
      await new Promise((r) => setTimeout(r, 250));
      assert.deepEqual(sink.hits, [], 'CSP and navigation guard must block every outbound request');

      await $('button=Editor').click();
      await frame().waitForExist({ reverse: true });
      await browser.waitUntil(async () =>
        (await $('.workspace-panel:not([hidden]) .cm-content').getText()).includes(
          'Interactive report',
        ),
      );
      await $('button=Preview').click();
      await frame().waitForDisplayed();
    } finally {
      await sink.close();
    }
  });

  it('serves local workspace images via river-pilot-page without letting page scripts read image bytes', async () => {
    await startProbeListener();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'HTML images', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();
    const dir = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'report-images');
    await mkdir(join(dir, 'plots'), { recursive: true });
    await writeFile(join(dir, 'plots', 'blue.png'), solidPng(400, 300, [0, 0, 255]));
    const path = join(dir, 'images.html');
    await writeFile(
      path,
      `<!doctype html><html><body style="margin:0;background:rgb(255,255,255)">
        <img id="local" src="plots/blue.png" style="display:block;width:100%;height:80vh">
        <img id="missing" src="missing.png" alt="missing">
        <script>
          const img = document.getElementById('local');
          const finish = async () => {
            let canvasRead = 'ok';
            try {
              const c = document.createElement('canvas');
              c.width = 10; c.height = 10;
              const ctx = c.getContext('2d');
              ctx.drawImage(img, 0, 0);
              c.toDataURL();
            } catch (err) {
              canvasRead = 'ERR:' + err.name;
            }
            let fetchLocal = 'ok';
            try {
              await fetch('plots/blue.png');
            } catch (err) {
              fetchLocal = 'ERR:' + err.name;
            }
            parent.postMessage({
              __testProbe: 'image',
              naturalWidth: img.naturalWidth,
              canvasRead,
              fetchLocal,
            }, '*');
          };
          if (img.complete && img.naturalWidth > 0) finish();
          else img.addEventListener('load', finish);
        </script>
      </body></html>`,
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await frame().waitForDisplayed();

    await browser.waitUntil(
      async () =>
        await browser.execute(() =>
          window.__previewProbes.some((entry) => entry.data.__testProbe === 'image'),
        ),
      { timeoutMsg: 'local image probe never completed' },
    );
    const probe = await browser.execute(() =>
      window.__previewProbes.find((entry) => entry.data.__testProbe === 'image'),
    );
    assert.equal(probe.data.naturalWidth, 400);
    assert.equal(probe.data.canvasRead, 'ERR:SecurityError', 'opaque origin taints canvas');
    assert.match(probe.data.fetchLocal, /^ERR:/, 'connect-src none blocks fetch of local images');

    const box = await browser.execute((selector) => {
      const rect = document.querySelector(selector).getBoundingClientRect();
      return { x: rect.left + rect.width / 2, y: rect.top + 40, width: window.innerWidth };
    }, FRAME);
    let painted;
    await browser
      .waitUntil(async () => {
        const image = decodePng(Buffer.from(await browser.takeScreenshot(), 'base64'));
        const scale = image.width / box.width;
        painted = image.pixel(Math.round(box.x * scale), Math.round(box.y * scale));
        return painted[0] < 40 && painted[1] < 40 && painted[2] > 200;
      })
      .catch((error) => {
        throw new Error(`The workspace image is not drawn; pixel ${JSON.stringify(painted)}`, {
          cause: error,
        });
      });
  });

  it('opens trusted link clicks via the isolated world, ignores synthetic JS clicks, and never navigates', async function () {
    if (process.platform !== 'linux') this.skip();
    await startProbeListener();
    await browser.execute(() => {
      window.openedUrls = [];
      const fetch = window.fetch;
      const endpoint = window.__TAURI_INTERNALS__.convertFileSrc('plugin:opener|open_url', 'ipc');
      window.fetch = (input, options) => {
        if (input !== endpoint) return fetch(input, options);
        window.openedUrls.push(JSON.parse(options.body).url);
        return Promise.resolve(
          new window.Response('null', {
            headers: { 'Content-Type': 'application/json', 'Tauri-Response': 'ok' },
          }),
        );
      };
    });

    const id = randomUUID();
    const worker = randomUUID();
    await invoke('workflow', {
      threadId: worker,
      operation: 'create',
      input: { title: 'Dashboard worker', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'HTML dashboard', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${id}"] .thread-select`).click();

    const pull = 'https://github.com/river-pilot/repo/pull/41';
    const repo = 'https://github.com/river-pilot/repo';
    const path = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'dashboard.html');
    await writeFile(
      path,
      `<!doctype html><html><body style="margin:0;padding:12px;font:16px sans-serif">
        <p><a id="pr" href="${pull}" target="_blank">PR 41</a></p>
        <p><a id="worker" href="thread:${worker}">Dashboard worker</a></p>
        <p><a id="script" href="javascript:document.body.dataset.ran='1'">Script</a></p>
        <details id="det"><summary><a id="summary-link" href="${repo}">Repo</a> Section</summary>Body</details>
        <script>
          // Synthetic click on load must NOT open external URLs (isTrusted === false).
          document.getElementById('pr').click();
          const rect = (id) => {
            const r = document.getElementById(id).getBoundingClientRect();
            return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
          };
          const sendLayout = () => parent.postMessage({
            __testProbe: 'links',
            points: {
              pr: rect('pr'),
              worker: rect('worker'),
              script: rect('script'),
              summary: rect('summary-link'),
            },
            detailsOpen: document.getElementById('det').open,
            scriptRan: document.body.dataset.ran || null,
          }, '*');
          requestAnimationFrame(sendLayout);
          window.addEventListener('message', (e) => {
            if (e.data === 'query') sendLayout();
          });
        </script>
      </body></html>`,
    );
    await invoke('workflow', {
      threadId: id,
      operation: 'ui',
      input: { action: 'open_document', document: path },
    });
    await frame().waitForDisplayed();
    await browser.waitUntil(() =>
      browser.execute(() => window.__previewProbes.some((p) => p.data.__testProbe === 'links')),
    );

    const historyBefore = await browser.execute(() => window.history.length);
    assert.deepEqual(
      await browser.execute(() => window.openedUrls),
      [],
      'untrusted programmatic link.click() must not open URLs',
    );

    const clickInFrame = async (key) => {
      const target = await browser.execute(
        (selector, key) => {
          const box = document.querySelector(selector).getBoundingClientRect();
          const probe = [...window.__previewProbes]
            .reverse()
            .find((p) => p.data.__testProbe === 'links');
          const pt = probe.data.points[key];
          return { x: box.left + pt.x, y: box.top + pt.y, width: window.innerWidth };
        },
        FRAME,
        key,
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
    };

    await clickInFrame('pr');
    await browser.waitUntil(
      async () => (await browser.execute(() => window.openedUrls.length)) === 1,
      { timeoutMsg: 'PR link did not open' },
    );
    await clickInFrame('summary');
    await browser.waitUntil(
      async () => (await browser.execute(() => window.openedUrls.length)) === 2,
      { timeoutMsg: 'summary link did not open' },
    );
    await clickInFrame('script');
    assert.deepEqual(await browser.execute(() => window.openedUrls), [pull, repo]);

    const probesBefore = await browser.execute(() => window.__previewProbes.length);
    await browser.execute((selector) => {
      document.querySelector(selector).contentWindow.postMessage('query', '*');
    }, FRAME);
    await browser.waitUntil(
      async () => (await browser.execute(() => window.__previewProbes.length)) > probesBefore,
    );
    const latest = await browser.execute(() =>
      [...window.__previewProbes].reverse().find((p) => p.data.__testProbe === 'links'),
    );
    assert.equal(latest.data.detailsOpen, false, 'clicking link in summary did not toggle details');
    assert.equal(latest.data.scriptRan, null, 'javascript: link was prevented');
    assert.equal(await browser.execute(() => window.history.length), historyBefore);

    await clickInFrame('worker');
    await $(`.thread-row.selected[data-thread="${worker}"]`).waitForExist();
  });

  it('opens plan, brief, and artifact links owned by another thread from a real river-pilot-page preview', async function () {
    if (process.platform !== 'linux') this.skip();
    await startProbeListener();

    const dashboardThread = randomUUID();
    const workerThread = randomUUID();
    await invoke('workflow', {
      threadId: workerThread,
      operation: 'create',
      input: { title: 'Plan owner worker', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('workflow', {
      threadId: dashboardThread,
      operation: 'create',
      input: { title: 'CoS HTML dashboard', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });

    const createdPlan = await invoke('workflow', {
      threadId: workerThread,
      operation: 'create_plan',
      input: {
        name: 'Cross-thread plan',
        overview: 'Plan opened from an HTML preview',
        plan: '# Cross-thread plan\n\nUNIQUE_HTML_PLAN_BODY_TOKEN.\n',
      },
    });
    const createdBrief = await invoke('workflow', {
      threadId: workerThread,
      operation: 'create_brief',
      input: {
        title: 'Cross-thread brief',
        summary: 'Brief opened from an HTML preview',
        text: '# Cross-thread brief\n\nUNIQUE_HTML_BRIEF_BODY_TOKEN.\n',
      },
    });

    await $(`[data-thread="${dashboardThread}"] .thread-select`).click();
    await $(`.thread-row.selected[data-thread="${dashboardThread}"]`).waitForExist();

    const dashboardPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'cos-plan-links.html');
    await writeFile(
      dashboardPath,
      `<!doctype html><html><body style="margin:0;padding:12px;font:16px sans-serif">
        <p><a id="plan" href="plan:${createdPlan.id}">Open worker plan</a></p>
        <p><a id="brief" href="brief:${createdBrief.id}">Open worker brief</a></p>
        <p><a id="artifact" href="artifact:${createdPlan.id.slice(0, 8)}">Open plan by prefix</a></p>
        <p><a id="unsafe-data" href="data:text/html,hi">Unsafe data</a></p>
        <script>
          const rect = (id) => {
            const r = document.getElementById(id).getBoundingClientRect();
            return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
          };
          requestAnimationFrame(() => parent.postMessage({
            __testProbe: 'plan-links',
            points: {
              plan: rect('plan'),
              brief: rect('brief'),
              artifact: rect('artifact'),
              unsafeData: rect('unsafe-data'),
            },
          }, '*'));
        </script>
      </body></html>`,
    );

    const openDashboard = async () => {
      await browser.execute(() => {
        window.__previewProbes = [];
      });
      await $(`[data-thread="${dashboardThread}"] .thread-select`).click();
      await $(`.thread-row.selected[data-thread="${dashboardThread}"]`).waitForExist();
      await invoke('workflow', {
        threadId: dashboardThread,
        operation: 'ui',
        input: { action: 'open_document', document: dashboardPath },
      });
      await frame().waitForDisplayed();
      await browser.waitUntil(() =>
        browser.execute(() =>
          window.__previewProbes.some((p) => p.data.__testProbe === 'plan-links'),
        ),
      );
    };

    const clickInFrame = async (key) => {
      const target = await browser.execute(
        (selector, key) => {
          const box = document.querySelector(selector).getBoundingClientRect();
          const probe = [...window.__previewProbes]
            .reverse()
            .find((p) => p.data.__testProbe === 'plan-links');
          const pt = probe.data.points[key];
          return { x: box.left + pt.x, y: box.top + pt.y, width: window.innerWidth };
        },
        FRAME,
        key,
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
    };

    await openDashboard();

    // 1. Unsafe data: link must not navigate away from the dashboard thread/frame.
    await clickInFrame('unsafeData');
    assert.equal(
      await $(`.thread-row.selected[data-thread="${dashboardThread}"]`).isExisting(),
      true,
    );
    assert.equal(await frame().isDisplayed(), true);

    // 2. Clicking plan:<id> on a cold plan index switches to the owner thread and opens its plan.
    await clickInFrame('plan');
    await $(`.thread-row.selected[data-thread="${workerThread}"]`).waitForExist();
    await browser.waitUntil(
      async () =>
        (await $('.workspace-panel:not([hidden])').getText()).includes(
          'UNIQUE_HTML_PLAN_BODY_TOKEN',
        ),
      { timeoutMsg: 'clicking plan:<id> inside HTML preview did not open the plan' },
    );

    // 3. Clicking brief:<id> opens the worker's brief in the side pane without jumping threads.
    await openDashboard();
    await clickInFrame('brief');
    await browser.waitUntil(
      async () =>
        (await $('.workspace-panel:not([hidden])').getText()).includes(
          'UNIQUE_HTML_BRIEF_BODY_TOKEN',
        ),
      { timeoutMsg: 'clicking brief:<id> inside HTML preview did not open the brief' },
    );
    assert.equal(
      await $(`.thread-row.selected[data-thread="${dashboardThread}"]`).isExisting(),
      true,
    );

    // 4. Clicking artifact:<8-char-prefix> resolves and opens the plan too.
    await openDashboard();
    await clickInFrame('artifact');
    await $(`.thread-row.selected[data-thread="${workerThread}"]`).waitForExist();
    await browser.waitUntil(
      async () =>
        (await $('.workspace-panel:not([hidden])').getText()).includes(
          'UNIQUE_HTML_PLAN_BODY_TOKEN',
        ),
      { timeoutMsg: 'clicking artifact:<prefix> inside HTML preview did not open the plan' },
    );
  });

  it('unmounts hidden HTML preview tabs and skips post-load iframe hash entries on both button and native Back', async () => {
    await startProbeListener();
    const firstThread = randomUUID();
    const secondThread = randomUUID();
    await invoke('workflow', {
      threadId: firstThread,
      operation: 'create',
      input: { title: 'History origin', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('workflow', {
      threadId: secondThread,
      operation: 'create',
      input: { title: 'History preview', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${firstThread}"] .thread-select`).click();
    await $(`[data-thread="${secondThread}"] .thread-select`).click();

    const hashPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'hash-nav.html');
    const secondPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'other.md');
    await writeFile(
      hashPath,
      `<!doctype html><html><body>
        <p id="status">hash page</p>
        <script>
          parent.postMessage({ __testProbe: 'hash-ready' }, '*');
          window.addEventListener('message', (event) => {
            if (event.data && event.data.__pushHash) {
              location.hash = event.data.__pushHash;
              parent.postMessage({ __testProbe: 'hash-pushed', hash: location.hash }, '*');
            }
          });
        </script>
      </body></html>`,
    );
    await writeFile(secondPath, '# Other document\n');

    const openAndPushHashes = async () => {
      await browser.execute(() => {
        window.__previewProbes = [];
      });
      await invoke('workflow', {
        threadId: secondThread,
        operation: 'ui',
        input: { action: 'open_document', document: hashPath },
      });
      await frame().waitForDisplayed();
      await browser.waitUntil(
        () =>
          browser.execute(() =>
            window.__previewProbes.some((p) => p.data.__testProbe === 'hash-ready'),
          ),
        { timeoutMsg: 'hash preview did not finish loading' },
      );
      for (const next of ['one', 'two']) {
        await browser.execute(
          (selector, next) => {
            document.querySelector(selector).contentWindow.postMessage({ __pushHash: next }, '*');
          },
          FRAME,
          next,
        );
        await browser.waitUntil(
          () =>
            browser.execute(
              (expected) =>
                window.__previewProbes.some(
                  (p) => p.data.__testProbe === 'hash-pushed' && p.data.hash === expected,
                ),
              `#${next}`,
            ),
          { timeoutMsg: `hash #${next} was not applied` },
        );
      }
    };

    // 1. Title-bar Back skips both post-load iframe fragment entries in one action.
    await openAndPushHashes();
    await $('button[aria-label="Back"]').click();
    await frame().waitForExist({ reverse: true });

    // 2. Native browser Back (`window.history.back()`) skips both post-load fragment entries too.
    await openAndPushHashes();
    await browser.execute(() => window.history.back());
    await frame().waitForExist({ reverse: true });

    // 3. Switching to another document tab unmounts the hidden HTML preview iframe completely.
    await invoke('workflow', {
      threadId: secondThread,
      operation: 'ui',
      input: { action: 'open_document', document: hashPath },
    });
    await frame().waitForDisplayed();
    await invoke('workflow', {
      threadId: secondThread,
      operation: 'ui',
      input: { action: 'open_document', document: secondPath },
    });
    await browser.waitUntil(
      async () =>
        (await browser.execute(
          () => document.querySelectorAll('.workspace-panel iframe.html-preview').length,
        )) === 0,
      { timeoutMsg: 'hidden HTML preview tab retained a live iframe' },
    );
  });

  it('paints cached HTML immediately on thread switch-back without Opening file flash, updates on change, and shows error on delete', async () => {
    await startProbeListener();
    const dashThread = randomUUID();
    const otherThread = randomUUID();
    await invoke('workflow', {
      threadId: dashThread,
      operation: 'create',
      input: { title: 'Dashboard thread', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await invoke('workflow', {
      threadId: otherThread,
      operation: 'create',
      input: { title: 'Other thread', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    await $(`[data-thread="${dashThread}"] .thread-select`).click();

    const makePage = (version) =>
      `<!doctype html><html><body style="margin:0;padding:12px">
        <h1>Dashboard ${version}</h1>
        <p>${'row '.repeat(1800)}</p>
        <script>
          parent.postMessage({ __testProbe: 'switch-ready', version: ${JSON.stringify(version)} }, '*');
        </script>
      </body></html>`;
    const dashPath = join(process.env.RIVER_PILOT_TEST_WORKSPACE, 'switch-dashboard.html');
    await writeFile(dashPath, makePage('v1'));

    await browser.execute(() => {
      window.__previewProbes = [];
    });
    await invoke('workflow', {
      threadId: dashThread,
      operation: 'ui',
      input: { action: 'open_document', document: dashPath },
    });
    await frame().waitForDisplayed();
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          window.__previewProbes.some(
            (p) => p.data.__testProbe === 'switch-ready' && p.data.version === 'v1',
          ),
        ),
      { timeoutMsg: 'initial dashboard preview did not finish loading' },
    );

    // Switch A -> B.
    await $(`[data-thread="${otherThread}"] .thread-select`).click();
    await $(`.thread-row.selected[data-thread="${otherThread}"]`).waitForExist();
    await frame().waitForExist({ reverse: true });

    // Watch the workspace pane for any "Opening file…" flash while switching B -> A.
    await browser.execute(() => {
      window.__previewProbes = [];
      window.__sawOpeningFileFlash = false;
      window.__switchStartedAt = window.performance.now();
      window.__switchObserver = new window.MutationObserver(() => {
        const pane = document.querySelector('.document-pane');
        if (pane && pane.textContent.includes('Opening file…')) {
          window.__sawOpeningFileFlash = true;
        }
      });
      window.__switchObserver.observe(document.body, {
        childList: true,
        subtree: true,
        characterData: true,
      });
    });

    await $(`[data-thread="${dashThread}"] .thread-select`).click();
    await $(`.thread-row.selected[data-thread="${dashThread}"]`).waitForExist();
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          window.__previewProbes.some(
            (p) => p.data.__testProbe === 'switch-ready' && p.data.version === 'v1',
          ),
        ),
      { timeoutMsg: 'cached dashboard preview did not load on switch-back' },
    );

    const switchStats = await browser.execute(() => {
      window.__switchObserver?.disconnect();
      return {
        sawOpeningFlash: window.__sawOpeningFileFlash,
        elapsedMs: window.performance.now() - window.__switchStartedAt,
        probes: window.__previewProbes.filter((p) => p.data.__testProbe === 'switch-ready').length,
        hasCodeEditor: document.querySelector('.workspace-panel:not([hidden]) .cm-editor') !== null,
      };
    });
    process.stdout.write(
      `[native WebKitGTK] cached HTML switch-back script-ready in ${switchStats.elapsedMs.toFixed(1)} ms (probes=${switchStats.probes}, openingFlash=${switchStats.sawOpeningFlash}, codeEditor=${switchStats.hasCodeEditor})\n`,
    );
    assert.equal(switchStats.sawOpeningFlash, false, 'switch-back flashed Opening file…');
    assert.equal(switchStats.probes, 1, 'unchanged revalidation reloaded the iframe');
    assert.equal(switchStats.hasCodeEditor, false, 'Preview mode needlessly mounted CodeEditor');

    // Switch A -> B, modify file on disk while away, switch B -> A -> must update to v2.
    await $(`[data-thread="${otherThread}"] .thread-select`).click();
    await $(`.thread-row.selected[data-thread="${otherThread}"]`).waitForExist();
    await writeFile(dashPath, makePage('v2'));
    await browser.execute(() => {
      window.__previewProbes = [];
    });
    await $(`[data-thread="${dashThread}"] .thread-select`).click();
    await browser.waitUntil(
      () =>
        browser.execute(() =>
          window.__previewProbes.some(
            (p) => p.data.__testProbe === 'switch-ready' && p.data.version === 'v2',
          ),
        ),
      { timeoutMsg: 'updated v2 dashboard did not replace cached v1 preview' },
    );

    // Switch A -> B, delete file on disk while away, switch B -> A -> must show error & unmount stale iframe.
    await $(`[data-thread="${otherThread}"] .thread-select`).click();
    await $(`.thread-row.selected[data-thread="${otherThread}"]`).waitForExist();
    await unlink(dashPath);
    await $(`[data-thread="${dashThread}"] .thread-select`).click();
    await $('.workspace-panel:not([hidden]) [role="alert"]').waitForDisplayed();
    await frame().waitForExist({ reverse: true });
  });
});
