import { randomUUID } from 'node:crypto';
import { recordDesktopTest } from './scripts/desktop-results.mjs';

export const config = {
  runner: 'local',
  specs: process.env.RIVER_PILOT_TEST_SPEC
    ? [process.env.RIVER_PILOT_TEST_SPEC]
    : [
        './tests/desktop.e2e.mjs',
        './tests/questions.e2e.mjs',
        './tests/question-stack.e2e.mjs',
        './tests/question-panel.e2e.mjs',
        './tests/question-panel-timing.e2e.mjs',
        './tests/delegated-questions.e2e.mjs',
        './tests/peer-messages.e2e.mjs',
        './tests/reference-links.e2e.mjs',
        './tests/startup-history.e2e.mjs',
        './tests/startup-failure-config-watcher.e2e.mjs',
        './tests/startup-failure-webview-id.e2e.mjs',
        './tests/startup-failure-resume-setups.e2e.mjs',
        './tests/plan-lifecycle.e2e.mjs',
        './tests/plan-cold-render.e2e.mjs',
        './tests/plan-delegation.e2e.mjs',
        './tests/plan-review-list.e2e.mjs',
        './tests/document-column.e2e.mjs',
        './tests/document-outline-hover.e2e.mjs',
        './tests/parent-review.e2e.mjs',
        './tests/retry.e2e.mjs',
        './tests/reply-attention.e2e.mjs',
        './tests/updates.e2e.mjs',
        './tests/images.e2e.mjs',
        './tests/binary-file.e2e.mjs',
        './tests/pr-ownership.e2e.mjs',
        './tests/status-board.e2e.mjs',
        './tests/analytics.e2e.mjs',
        './tests/simulator.e2e.mjs',
        './tests/link-budget.e2e.mjs',
        './tests/navigation.e2e.mjs',
        './tests/navigation-history.e2e.mjs',
        './tests/sidebar-prs.e2e.mjs',
        './tests/sidebar-density.e2e.mjs',
        './tests/sidebar-intents.e2e.mjs',
        './tests/thread-tooltip.e2e.mjs',
        './tests/send-feedback.e2e.mjs',
        './tests/compact.e2e.mjs',
        './tests/failed-setup-send.e2e.mjs',
        './tests/session-restore.e2e.mjs',
        './tests/thread-search.e2e.mjs',
        './tests/new-thread-defaults.e2e.mjs',
        './tests/new-thread-latency.e2e.mjs',
        './tests/startup-latency.e2e.mjs',
        './tests/close-thread.e2e.mjs',
        './tests/thread-reference.e2e.mjs',
        './tests/context-reference.e2e.mjs',
        './tests/thread-waits.e2e.mjs',
        './tests/thread-fork.e2e.mjs',
        './tests/thread-instructions.e2e.mjs',
        './tests/welcome.e2e.mjs',
        './tests/setup-prompt.e2e.mjs',
        './tests/workspace-setup.e2e.mjs',
        './tests/chatgpt.e2e.mjs',
        './tests/document-requests.e2e.mjs',
        './tests/thread-sleep.e2e.mjs',
        './tests/persistent-thread.e2e.mjs',
        './tests/sleep-resume.e2e.mjs',
        './tests/persistent-restart.e2e.mjs',
        './tests/answer-chip.e2e.mjs',
        './tests/gateway-outage.e2e.mjs',
        './tests/service-outage.e2e.mjs',
        './tests/open-task-nudge.e2e.mjs',
        './tests/peer-rows.e2e.mjs',
        './tests/pr-lineage.e2e.mjs',
        './tests/reviewer-lifecycle.e2e.mjs',
        './tests/scratchpad.e2e.mjs',
        './tests/thread-waits-strip.e2e.mjs',
        './tests/updates-view.e2e.mjs',
        './tests/warp-blocks.e2e.mjs',
        './tests/watch-and-delegate.e2e.mjs',
        './tests/warp-activity.e2e.mjs',
        './tests/warp-dialog.e2e.mjs',
        './tests/warp-budget.e2e.mjs',
        './tests/retired-sidebar.e2e.mjs',
        './tests/file-drop.e2e.mjs',
        './tests/theme-colors.e2e.mjs',
        './tests/status-bar-pin.e2e.mjs',
        './tests/ui-zoom.e2e.mjs',
        './tests/custom-header.e2e.mjs',
        './tests/dialog-overlays.e2e.mjs',
        './tests/mermaid.e2e.mjs',
        './tests/markdown-math.e2e.mjs',
        './tests/message-line-breaks.e2e.mjs',
        './tests/quote-selection.e2e.mjs',
        './tests/chat-context-menu.e2e.mjs',
        './tests/file-link-loading.e2e.mjs',
        './tests/rich-copy.e2e.mjs',
        './tests/chat-find.e2e.mjs',
        './tests/markdown-table.e2e.mjs',
        './tests/html-preview.e2e.mjs',
        './tests/html-preview-quote.e2e.mjs',
        './tests/html-preview-storage.e2e.mjs',
        './tests/transcript-responsiveness.e2e.mjs',
        './tests/transcript-transitions.e2e.mjs',
        './tests/transcript-scroll-stability.e2e.mjs',
        './tests/status-slot.e2e.mjs',
        './tests/transcript-tail.e2e.mjs',
        './tests/transcript-fill.e2e.mjs',
        './tests/trace-activity.e2e.mjs',
        './tests/composer-position.e2e.mjs',
        './tests/composer-scroll-stability.e2e.mjs',
        './tests/composer-toolbar-overflow.e2e.mjs',
        './tests/palette.e2e.mjs',
        './tests/settings.e2e.mjs',
        './tests/settings-narrow.e2e.mjs',
        './tests/billing.e2e.mjs',
        './tests/third-party-licenses.e2e.mjs',
        './tests/web-search.e2e.mjs',
        './tests/hosted-search.e2e.mjs',
        './tests/warp-orphan.e2e.mjs',
        './tests/warp-style.e2e.mjs',
        './tests/phone-calls.e2e.mjs',
        './tests/attach.e2e.mjs',
        './tests/turns-first.e2e.mjs',
        './tests/stall-paused.e2e.mjs',
        './tests/stall-frozen.e2e.mjs',
        './tests/stall-slow.e2e.mjs',
        './tests/mixed-version.e2e.mjs',
        './tests/restart-mid-tool.e2e.mjs',
        './tests/hosts.e2e.mjs',
        './tests/shared-host.e2e.mjs',
        './tests/focus-ring.e2e.mjs',
        './tests/hosts-look.e2e.mjs',
        './tests/host-glyph-column.e2e.mjs',
        './tests/peer-history.e2e.mjs',
        './tests/finished-tool-output.e2e.mjs',
        './tests/peer-prs.e2e.mjs',
        './tests/peer-image.e2e.mjs',
        './tests/quiet-turn.e2e.mjs',
        './tests/retire-flicker.e2e.mjs',
        './tests/sidebar-order.e2e.mjs',
        './tests/lost-create.e2e.mjs',
        './tests/split-view.e2e.mjs',
        './tests/multi-window.e2e.mjs',
        './tests/workspace-pane.e2e.mjs',
        './tests/toggle-pane-full-tabs.e2e.mjs',
        './tests/workspace-view-menu.e2e.mjs',
        './tests/tab-strip-alignment.e2e.mjs',
        './tests/header-lines.e2e.mjs',
        './tests/stop-kill.e2e.mjs',
        './tests/thread-mentions.e2e.mjs',
        './tests/thread-prs.e2e.mjs',
        './tests/new-thread-slash.e2e.mjs',
        './tests/debug-thread.e2e.mjs',
        './tests/legacy-move.e2e.mjs',
        './tests/notification-click.e2e.mjs',
        './tests/artifact-share.e2e.mjs',
        './tests/brief-pdf.e2e.mjs',
      ],
  maxInstances: 1,
  services: [
    [
      '@wdio/tauri-service',
      {
        driverProvider: 'embedded',
        embeddedPort: Number(process.env.RIVER_PILOT_TEST_PORT),
        appBinaryPath: process.env.RIVER_PILOT_TEST_BINARY,
        captureBackendLogs: true,
      },
    ],
  ],
  capabilities: [
    {
      browserName: 'tauri',
      'tauri:options': { application: process.env.RIVER_PILOT_TEST_BINARY },
      // Pin the initial WebDriver session to `main`; without it, Tauri's
      // HashMap-backed window list hands multi-window launches a random window.
      'wdio:tauriServiceOptions': { windowLabel: 'main' },
    },
  ],
  logLevel: 'warn',
  outputDir: process.env.RIVER_PILOT_TEST_RESULTS ?? './test-results',
  waitforTimeout: 10_000,
  connectionRetryTimeout: 30_000,
  connectionRetryCount: 0,
  framework: 'mocha',
  reporters: ['spec'],
  mochaOpts: {
    ui: 'bdd',
    timeout: Number(process.env.RIVER_PILOT_TEST_TIMEOUT_MS ?? 60_000),
    bail: true,
    retries: 0,
  },
  before: async function () {
    if (
      !process.env.RIVER_PILOT_STARTUP_FAILURE &&
      !process.env.RIVER_PILOT_TEST_STARTUP_GATE &&
      !process.env.RIVER_PILOT_STARTUP_SCENARIO &&
      !process.env.RIVER_PILOT_TEST_LEGACY_STORE
    ) {
      await browser.waitUntil(
        () =>
          browser.execute(
            () => window.performance.getEntriesByName('river-pilot-startup-committed').length > 0,
          ),
        { timeout: 30_000, timeoutMsg: 'River Pilot did not commit its startup snapshot' },
      );
      // Specs are written for three columns, which need 1,100 px, and zoom in
      // from there. A display smaller than the app's default window starts it
      // narrower; a spec about a narrow window sizes it itself. A relaunch
      // inspects the bounds the app restored, so leave its windows as opened.
      if (!process.env.RIVER_PILOT_TEST_RELAUNCH) {
        const size = await browser.getWindowSize();
        if (size.width < 1440) await browser.setWindowSize(1440, size.height);
      }
    }
    browser.overwriteCommand('refresh', async function (refresh) {
      const marker = `reload-${randomUUID()}`;
      await browser.execute((marker) => {
        document.title = marker;
      }, marker);
      await refresh();
      // getTitle reads in one native evaluation; execute loses its result slot during navigation.
      await browser.waitUntil(async () => (await browser.getTitle()) !== marker, {
        timeout: 10000,
        timeoutMsg: 'River Pilot did not replace the document during refresh',
      });
      await browser.waitUntil(
        () =>
          browser.execute(
            () => window.performance.getEntriesByName('river-pilot-startup-committed').length > 0,
          ),
        { timeoutMsg: 'River Pilot did not commit its startup snapshot after refresh' },
      );
    });
    // Specs are written for the workspace pane as a sidebar beside the chat. It starts as
    // tabs in the chat's place; a spec about those chooses them itself.
    if (
      !process.env.RIVER_PILOT_STARTUP_FAILURE &&
      !process.env.RIVER_PILOT_TEST_STARTUP_GATE &&
      !process.env.RIVER_PILOT_STARTUP_SCENARIO &&
      !process.env.RIVER_PILOT_TEST_LEGACY_STORE &&
      // A relaunch keeps what the first launch left without refreshing.
      !process.env.RIVER_PILOT_TEST_RELAUNCH &&
      // Reloading after automatic workspace creation skips the initial Appearance screen.
      !process.env.RIVER_PILOT_TEST_SPEC?.endsWith('/workspace-setup.e2e.mjs')
    ) {
      // These specs start in the workspace, where the status bar is available.
      // The first-launch scenario above keeps the actual welcome state.
      await browser.execute(async () => {
        window.localStorage.setItem('river-pilot-pane-start', 'beside');
        const invoke = window.__TAURI_INTERNALS__.invoke;
        if (!(await invoke('snapshot')).welcome.dismissed)
          await invoke('backend', { method: 'dismiss_welcome', params: {} });
      });
      await browser.refresh();
    }
    browser.overwriteCommand(
      'click',
      async function (click, ...args) {
        await this.waitForEnabled({
          timeoutMsg: `${this.selector} stayed disabled; clicking it would be dropped`,
        });
        return click(...args);
      },
      true,
    );
  },
  afterTest: async function (_test, _context, { passed }) {
    if (!passed) {
      await browser.saveScreenshot(
        `${process.env.RIVER_PILOT_TEST_RESULTS ?? 'test-results'}/failure-${Date.now()}.png`,
      );
      // The window's link to its daemon, and the window's own errors, so a
      // failure on a machine without a shell at hand still says whether
      // the daemon was reachable and what the interface was told.
      const context = await browser.execute(async () => {
        const invoke = window.__TAURI_INTERNALS__?.invoke;
        const ask = async (method) => {
          try {
            return await invoke('backend', { method, params: {} });
          } catch (error) {
            return `unavailable: ${String(error)}`;
          }
        };
        const snapshot = invoke
          ? await invoke('snapshot').catch((error) => `unavailable: ${String(error)}`)
          : 'no tauri';
        return {
          document: {
            readyState: document.readyState,
            location: location.href,
            visibility: document.visibilityState,
            focused: document.hasFocus(),
          },
          window: {
            supplied: window.__RIVER_PILOT_WINDOW__ ?? null,
            tauri: window.__TAURI_INTERNALS__?.metadata ?? null,
          },
          performanceMarks: performance.getEntriesByType('mark').map((entry) => ({
            name: entry.name,
            startTime: entry.startTime,
            duration: entry.duration,
          })),
          attach: invoke ? await ask('attach') : 'no tauri',
          hosts: invoke ? await ask('hosts') : 'no tauri',
          errors: window.__riverPilotErrors ?? [],
          rows: [...document.querySelectorAll('[data-thread]')].map((row) => ({
            thread: row.getAttribute('data-thread'),
            status: row.getAttribute('data-status'),
            indicator: row.querySelector('.thread-indicator')?.getAttribute('aria-label') ?? null,
            actions: [...row.querySelectorAll('.thread-actions button')].map((button) => ({
              label: button.getAttribute('aria-label'),
              disabled: button.disabled,
            })),
          })),
          threads:
            typeof snapshot === 'string'
              ? snapshot
              : snapshot.threads.map((thread) => ({
                  id: thread.id,
                  title: thread.title,
                  status: thread.status,
                  unread: thread.unread,
                  placement: thread.placement,
                  openTask: thread.openTask ?? null,
                  sleep: thread.sleep ?? null,
                  persistent: thread.persistent ?? null,
                  parent: thread.parent ?? null,
                  draft: thread.draft ?? null,
                  closable: thread.closable ?? false,
                  setup: thread.setup ?? null,
                  activeTurn: thread.activeTurn ?? false,
                  document: thread.document ?? null,
                })),
          outstanding: typeof snapshot === 'string' ? null : snapshot.outstandingRequests,
          alerts: typeof snapshot === 'string' ? null : snapshot.alerts,
          composer: [
            ...document.querySelectorAll('.composer textarea, .composer [contenteditable]'),
          ]
            .map((element) => ({
              disabled: element.disabled ?? null,
              text: element.value ?? element.textContent,
            }))
            .slice(0, 2),
        };
      });
      console.log(`Failure context: ${JSON.stringify(context)}`);
    }
    const violations = await browser.execute(() => {
      const seen = window.__riverPilotClipboardViolations ?? [];
      window.__riverPilotClipboardViolations = [];
      return seen;
    });
    if (violations.length > 0) {
      throw new Error(
        `The app under test reached for the system clipboard:\n${violations.join('\n')}`,
      );
    }
    // Under Xvfb the only window always has focus; the guard is for a Mac
    // with the developer's own windows beside the one under test.
    if (process.platform === 'darwin' && (await browser.execute(() => document.hasFocus()))) {
      throw new Error('The app under test took keyboard focus (document.hasFocus() is true)');
    }
    if (passed && process.env.RIVER_PILOT_TEST_RECEIPT) {
      recordDesktopTest(process.env.RIVER_PILOT_TEST_RECEIPT, process.env.RIVER_PILOT_TEST_SPEC);
    }
  },
};
