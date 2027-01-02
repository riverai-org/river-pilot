import { describe, expect, it } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import {
  backendFor,
  DEFAULT_STATUS_BAR_LEFT,
  DEFAULT_STATUS_BAR_RIGHT,
  liveActivityCounts,
  resolveStatusBarWidgets,
  StatusBar,
} from '../src/StatusBar';
import { clearDebugErrors, dismissNotice, reportUnscoped, showNotice } from '../src/report';
import type { Updates } from '../src/UpdateControls';
import type { UpdateStatus } from '../src/updateInstall';
import { defaultConfig, type Thread, type ThreadDetails } from '../src/types';

describe('update channel badge', () => {
  it.each([
    {
      installedChannel: 'release',
      channel: 'main',
      development: false,
      label: 'Main',
      title:
        'Update channel: Main · Installed build: 261002-deadbeef (Release). Open update settings.',
    },
    {
      installedChannel: 'main',
      channel: 'main',
      development: false,
      label: 'Main',
      title: 'Update channel: Main · Installed build: 261002-deadbeef. Open update settings.',
    },
    {
      installedChannel: 'main',
      channel: 'release',
      development: false,
      label: 'Release',
      title:
        'Update channel: Release · Installed build: 261002-deadbeef (Main). Open update settings.',
    },
    {
      installedChannel: 'release',
      channel: 'release',
      development: false,
      label: 'Release',
      title: 'Update channel: Release · Installed build: 261002-deadbeef. Open update settings.',
    },
    {
      installedChannel: 'dev',
      channel: 'main',
      development: true,
      label: 'Dev build',
      title: 'Installed build: 261002-deadbeef · Update channel: Main. Open update settings.',
    },
    {
      installedChannel: 'dev',
      channel: 'release',
      development: false,
      label: 'Dev build',
      title: 'Installed build: 261002-deadbeef · Update channel: Release. Open update settings.',
    },
    {
      development: true,
      label: 'Dev build',
      title: 'Installed build: 261002-deadbeef. Open update settings.',
    },
    {
      installedChannel: 'main',
      development: false,
      label: 'Main',
      title: 'Update channel: Main · Installed build: 261002-deadbeef. Open update settings.',
    },
    {
      development: false,
      label: 'Release',
      title: 'Update channel: Release · Installed build: 261002-deadbeef. Open update settings.',
    },
  ] as const)(
    'shows $label matching the active update channel (or Dev build)',
    ({ label, title, ...status }) => {
      const updateStatus: UpdateStatus = {
        currentBuildId: '261002-deadbeef',
        available: null,
        phase: 'idle',
        received: 0,
        total: null,
        error: null,
        ...status,
      };
      const html = renderToStaticMarkup(
        createElement(StatusBar, {
          attach: { state: 'local' },
          refreshAll: () => {},
          openHosts: () => {},
          threads: [],
          config: defaultConfig,
          home: '',
          fail: () => {},
          openEndpoints: () => {},
          updates: {
            status: updateStatus,
            setOpen: () => {},
            failure: { shown: null, dismiss: () => {} },
            phase: 'idle',
            saving: false,
            restart: { sequence: null, failure: null },
          } as unknown as Updates,
        }),
      );
      expect(html).toContain(`>${label}</button>`);
      expect(html).toContain('aria-label="Update channel"');
      expect(html).toContain(`title="${title}"`);
    },
  );
});

describe('model route labels', () => {
  it('names the provider a reference names, without asking the host', () => {
    const route = backendFor(defaultConfig, 'google/gemini-4-argon');
    expect(route.known).toBe(true);
    expect(route.api).toBe('Interactions');
    expect(route.host).toBe('generativelanguage.googleapis.com');
    expect(route.label).toBe('Google');
    expect(route.baseUrl).toContain('generativelanguage.googleapis.com');
    expect(route.auth).toBe('env:GEMINI_API_KEY');
  });

  it('shows the route the host resolved for a model named without its provider', () => {
    const route = backendFor(defaultConfig, 'gpt-5.5', {
      provider: 'chatgpt',
      providerName: 'ChatGPT',
      model: 'gpt-5.5',
      baseUrl: 'https://relay.example/codex',
      api: 'Responses',
      auth: 'session:chatgpt',
      account: 'chatgpt',
    });
    expect(route.host).toBe('relay.example');
    expect(route.label).toBe('ChatGPT');
    expect(route.baseUrl).toBe('https://relay.example/codex');
    expect(route.auth).toBe('session:chatgpt');
    expect(backendFor(defaultConfig, 'gpt-5.5').known).toBe(false);
  });

  it('keeps routes visible without exposing a stored key', () => {
    const config = {
      ...defaultConfig,
      providers: [
        {
          id: 'mine',
          name: 'Mine',
          api: 'chat' as const,
          baseUrl: 'https://api.example/v1',
          credential: 'token:secret',
        },
      ],
    };
    const route = backendFor(config, 'mine/vendor/model-id');
    expect(route.label).toBe('Mine');
    expect(route.host).toBe('api.example');
    expect(route.api).toBe('Chat Completions');
    expect(route.auth).toBe('token');
    expect(JSON.stringify(route)).not.toContain('secret');
  });

  it('names one sign-in’s providers as their group, and says the wire API apart', () => {
    const hosted = (id: string, name: string, api: 'responses' | 'messages') => ({
      id,
      name,
      preset: 'hosted',
      api,
      baseUrl: 'https://hosted.example/v1',
      credential: 'session:hosted',
    });
    const config = {
      ...defaultConfig,
      providers: [
        hosted('hosted', 'Hosted', 'responses'),
        hosted('hosted-messages', 'Hosted · Messages', 'messages'),
      ],
    };
    const route = backendFor(config, 'hosted-messages/claude-fixture');
    expect(route.label).toBe('Hosted');
    expect(route.host).toBe('hosted.example');
    expect(route.api).toBe('Messages');
    // As the host resolves a model named without its provider.
    expect(
      backendFor(config, 'claude-fixture', {
        provider: 'hosted-messages',
        providerName: 'Hosted · Messages',
        model: 'claude-fixture',
        baseUrl: 'https://hosted.example/v1',
        api: 'Messages',
        auth: 'session:hosted',
        account: 'hosted',
      }).label,
    ).toBe('Hosted');
  });
  it('falls back to the host for a provider with no name', () => {
    const route = backendFor(defaultConfig, 'nameless-model', {
      provider: '',
      providerName: '',
      model: 'nameless-model',
      baseUrl: 'http://127.0.0.1:8080/v1',
      api: 'Chat Completions',
      auth: 'none',
    });
    expect(route.name).toBe('');
    expect(route.label).toBe('127.0.0.1:8080');
    const config = {
      ...defaultConfig,
      providers: [
        {
          id: 'custom',
          name: '',
          api: 'chat' as const,
          baseUrl: 'https://models.example.net/v1',
          credential: 'env:CUSTOM_KEY',
        },
      ],
    };
    expect(backendFor(config, 'custom/model-id').label).toBe('models.example.net');
  });
});

describe('a worktree cleanup removed', () => {
  it('shows a neutral note with Recreate now and Dismiss, not a setup failure', () => {
    const thread = {
      id: 'thread-1',
      title: 'Cleaned',
      cwd: '/work/repo-feature',
      branch: 'river-pilot/feature',
      model: '',
      status: 'idle',
      setup: { state: 'failed', detail: 'Worktree cleanup removed this worktree' },
      worktreeRemoved: {
        pullRequest: 'https://github.com/o/r/pull/7',
        number: 7,
        branch: 'river-pilot/feature-2',
        path: '/work/repo-feature',
        repository: '/work/repo',
      },
    } as unknown as Thread;
    const html = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [],
        config: defaultConfig,
        home: '',
        fail: () => {},
        openEndpoints: () => {},
        thread,
      }),
    );
    expect(html).toContain('Worktree removed after ');
    expect(html).toContain(
      '<a class="setup-pr-link" href="https://github.com/o/r/pull/7" rel="noopener noreferrer"',
    );
    expect(html).toContain('>PR #7</a> merged');
    expect(html).toContain('river-pilot/feature-2');
    expect(html).toContain('aria-label="Recreate the worktree now"');
    expect(html).toContain('aria-label="Dismiss the removed worktree note"');
    expect(html).not.toContain('role="alert"');

    // Unsafe PR URLs stay plain text rather than becoming links.
    const unsafe = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [],
        config: defaultConfig,
        home: '',
        fail: () => {},
        openEndpoints: () => {},
        thread: {
          ...thread,
          worktreeRemoved: { ...thread.worktreeRemoved!, pullRequest: 'javascript:alert(1)' },
        },
      }),
    );
    expect(unsafe).toContain('Worktree removed after PR #7 merged');
    expect(unsafe).not.toContain('setup-pr-link');
  });
});

describe('status bar widgets', () => {
  const sampleThread = {
    id: 'thread-1',
    title: 'Active',
    cwd: '/home/ada/code/webapp',
    model: 'gpt-5.5',
    status: 'running',
    placement: 'active',
    runningTools: ['call-1', 'call-2'],
  } as unknown as Thread;

  const sampleDetails = {
    workspaces: [{ branch: 'main' }],
    stats: { head: { oid: '1412304e37e80f06ae42da1c4087b561cbb306ba' } },
  } as unknown as ThreadDetails;

  it('resolves defaults, hides widgets, avoids cross-side duplication, and skips unknown IDs', () => {
    expect(resolveStatusBarWidgets()).toEqual({
      left: [...DEFAULT_STATUS_BAR_LEFT],
      right: [...DEFAULT_STATUS_BAR_RIGHT],
    });
    expect(resolveStatusBarWidgets({ hide: ['head', 'build'] })).toEqual({
      left: ['branch', 'workspace'],
      right: ['running_threads', 'active_tools', 'backend', 'usage_limits', 'host', 'update'],
    });
    expect(resolveStatusBarWidgets({ left: ['branch', 'running_threads', 'branch'] })).toEqual({
      left: ['branch', 'running_threads'],
      right: ['active_tools', 'backend', 'usage_limits', 'host', 'update', 'build'],
    });
    expect(resolveStatusBarWidgets({ right: ['branch', 'host'] })).toEqual({
      left: ['workspace', 'head'],
      right: ['branch', 'host'],
    });
    expect(resolveStatusBarWidgets({ left: [], right: ['unknown_future_widget', 'host'] })).toEqual(
      {
        left: [],
        right: ['host'],
      },
    );
  });

  it('counts live running threads and active tool calls while skipping retired, deleted, and moved copies', () => {
    const counts = liveActivityCounts([
      { id: '1', status: 'running', placement: 'active', runningTools: ['a', 'b'] },
      { id: '2', status: 'waiting', placement: 'active', runningTools: ['c'] },
      { id: '3', status: 'running', placement: 'backlog' },
      { id: '4', status: 'idle', placement: 'active' },
      { id: '5', status: 'running', placement: 'retired', runningTools: ['d'] },
      { id: '6', status: 'running', placement: 'active', deleted: true, runningTools: ['e'] },
      {
        id: '7',
        status: 'running',
        placement: 'active',
        movedTo: { host: 'vm', name: 'vm', at: '2026-01-01T00:00:00Z' },
        runningTools: ['f'],
      },
    ] as unknown as Thread[]);
    expect(counts).toEqual({ runningThreads: 2, activeTools: 3 });
  });

  it('renders running threads and active tools to the left of the model backend by default', () => {
    const threads = [
      sampleThread,
      { id: 'thread-2', status: 'running', placement: 'active', runningTools: ['call-3'] },
    ] as unknown as Thread[];
    const html = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads,
        thread: sampleThread,
        details: sampleDetails,
        config: defaultConfig,
        home: '/home/ada',
        fail: () => {},
        openEndpoints: () => {},
      }),
    );
    const runningAt = html.indexOf('Running: 2 threads');
    const toolsAt = html.indexOf('3 tools');
    const backendAt = html.indexOf('aria-label="Model backend"');
    expect(runningAt).toBeGreaterThan(-1);
    expect(toolsAt).toBeGreaterThan(runningAt);
    expect(backendAt).toBeGreaterThan(toolsAt);
  });

  it('uses singular wording and prefixes active tools when running threads is hidden', () => {
    const html = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [
          { id: 't1', status: 'running', placement: 'active', runningTools: ['call-1'] } as Thread,
        ],
        config: defaultConfig,
        home: '',
        fail: () => {},
        openEndpoints: () => {},
      }),
    );
    expect(html).toContain('>Running: 1 thread</span>');
    expect(html).toContain('class="status-metric joined"');
    expect(html).toContain('>·</span>1 tool</span>');

    const toolsOnly = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [
          {
            id: 't1',
            status: 'running',
            placement: 'active',
            runningTools: ['call-1', 'call-2'],
          } as Thread,
        ],
        config: { ...defaultConfig, statusBar: { hide: ['running_threads'] } },
        home: '',
        fail: () => {},
        openEndpoints: () => {},
      }),
    );
    expect(toolsOnly).toContain('>Running: 2 tools</span>');
  });

  it('applies hide and custom left/right widget layouts while keeping setup notices visible', () => {
    const html = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [sampleThread],
        thread: {
          ...sampleThread,
          setup: { state: 'failed', detail: 'Worktree missing' },
        },
        details: sampleDetails,
        config: {
          ...defaultConfig,
          statusBar: {
            left: [],
            right: ['host', 'running_threads'],
            hide: ['head', 'active_tools'],
          },
        },
        home: '/home/ada',
        fail: () => {},
        openEndpoints: () => {},
      }),
    );
    expect(html).not.toContain('1412304e');
    expect(html).not.toContain('aria-label="Model backend"');
    expect(html).not.toContain('2 tools');
    expect(html).toContain('Running: 1 thread');
    expect(html).toContain('Worktree missing');
    expect(html).not.toContain('status-bar-left');
    const connectionAt = html.indexOf('aria-label="Connection"');
    const runningAt = html.indexOf('Running: 1 thread');
    expect(connectionAt).toBeGreaterThan(-1);
    expect(connectionAt).toBeLessThan(runningAt);
  });

  it('starts the right section with a push that keeps it at the right end, and none without it', () => {
    const render = (statusBar: { left?: string[]; right?: string[]; hide?: string[] }) =>
      renderToStaticMarkup(
        createElement(StatusBar, {
          attach: { state: 'local' },
          refreshAll: () => {},
          openHosts: () => {},
          threads: [],
          config: { ...defaultConfig, statusBar },
          home: '',
          fail: () => {},
          openEndpoints: () => {},
        }),
      );
    expect(render({})).toContain(
      '<div class="status-bar-section status-bar-right"><span class="status-bar-push" aria-hidden="true"></span>',
    );
    expect(render({ right: ['update', 'host'] })).toContain(
      '<div class="status-bar-section status-bar-right"><span class="status-bar-push" aria-hidden="true"></span>',
    );
    expect(render({ right: [] })).not.toContain('status-bar-push');
  });

  it('gives the room of the usage limits to a failed setup, not to one under way', () => {
    const html = (state: 'preparing' | 'failed') =>
      renderToStaticMarkup(
        createElement(StatusBar, {
          attach: { state: 'local' },
          refreshAll: () => {},
          openHosts: () => {},
          threads: [sampleThread],
          thread: { ...sampleThread, setup: { state, detail: 'Branch already exists' } },
          details: sampleDetails,
          config: defaultConfig,
          home: '/home/ada',
          fail: () => {},
          openEndpoints: () => {},
        }),
      );
    expect(html('failed')).toContain('data-has-notice');
    expect(html('preparing')).toContain('class="setup preparing"');
    expect(html('preparing')).not.toContain('data-has-notice');
  });

  it('keeps setup notices as direct status-bar children outside the clipped left section', () => {
    const html = renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [sampleThread],
        thread: {
          ...sampleThread,
          setup: { state: 'failed', detail: 'Branch already exists' },
        },
        details: sampleDetails,
        config: defaultConfig,
        home: '/home/ada',
        fail: () => {},
        openEndpoints: () => {},
      }),
    );
    const leftClose = html.indexOf('</div><span class="setup failed"');
    const rightOpen = html.indexOf('<div class="status-bar-section status-bar-right">');
    expect(leftClose).toBeGreaterThan(-1);
    expect(rightOpen).toBeGreaterThan(leftClose);
  });

  const bar = () =>
    renderToStaticMarkup(
      createElement(StatusBar, {
        attach: { state: 'local' },
        refreshAll: () => {},
        openHosts: () => {},
        threads: [],
        config: defaultConfig,
        home: '',
        fail: () => {},
        openEndpoints: () => {},
      }),
    );

  it('never renders unscoped reported errors in the status bar', () => {
    reportUnscoped('gh api graphql failed: Could not resolve to a Repository');
    try {
      const html = bar();
      expect(html).not.toContain('Reported error');
      expect(html).not.toContain('gh api graphql');
    } finally {
      clearDebugErrors();
    }
  });

  it('shows a notice about what the user asked for on its line, until dismissed', () => {
    showNotice('That question was already answered.');
    try {
      const html = bar();
      expect(html).toContain('aria-label="Notice"');
      expect(html).toContain('That question was already answered.');
      expect(html).toContain('aria-label="Dismiss notice"');
      // The usage limits give up their reserved room for it, on either side (style.css).
      expect(html).toContain('data-has-notice');
    } finally {
      dismissNotice();
    }
    expect(bar()).not.toContain('aria-label="Notice"');
    expect(bar()).not.toContain('data-has-notice');
  });
});
