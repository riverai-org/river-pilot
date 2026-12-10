// @vitest-environment jsdom
import { describe, expect, it, vi, beforeEach, afterEach } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import {
  classifyLink,
  formatWebDestination,
  isRedundantWebDestination,
} from '../src/linkClassifier';
import { markdownUrl, parseMarkdownTree } from '../src/markdownTree';
import { openLink, openWebUrl, safeWebUrl } from '../src/openLink';
import {
  bareFileCandidate,
  inlineFileReference,
  resolveInlineFileReference,
} from '../src/fileReference';
import { buildBasenameIndex } from '../src/workspaceFiles';
import { rankHostsForPath, type HostsState } from '../src/hosts';

vi.mock('@tauri-apps/plugin-opener', () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
}));

describe('classifyLink', () => {
  it('classifies web, contact, file, in-app, anchor, and unsupported links strictly', () => {
    expect(classifyLink('https://docs.rs/tokio')).toEqual({
      kind: 'web',
      url: 'https://docs.rs/tokio',
      protocol: 'https:',
    });
    expect(classifyLink('http://[::1]:3000/status')).toEqual({
      kind: 'web',
      url: 'http://[::1]:3000/status',
      protocol: 'http:',
    });
    expect(classifyLink('http://go/pilot')).toEqual({
      kind: 'web',
      url: 'http://go/pilot',
      protocol: 'http:',
    });
    expect(classifyLink('mailto:ada@example.com')).toEqual({
      kind: 'contact',
      url: 'mailto:ada@example.com',
      protocol: 'mailto:',
    });
    expect(classifyLink('tel:+14155550199')).toEqual({
      kind: 'contact',
      url: 'tel:+14155550199',
      protocol: 'tel:',
    });
    expect(classifyLink('thread:abc-123')).toEqual({ kind: 'thread', id: 'abc-123' });
    expect(classifyLink('plan:FEF7E6A9')).toEqual({ kind: 'plan', reference: 'fef7e6a9' });
    expect(classifyLink('brief:fef7e6a9')).toEqual({ kind: 'plan', reference: 'fef7e6a9' });
    expect(classifyLink('artifact:fef7e6a9')).toEqual({ kind: 'plan', reference: 'fef7e6a9' });
    expect(classifyLink('river-pilot://thread/abc-123')).toEqual({
      kind: 'river-pilot',
      url: 'river-pilot://thread/abc-123',
    });
    expect(classifyLink('custom-pilot://thread/abc-123', 'custom-pilot')).toEqual({
      kind: 'river-pilot',
      url: 'custom-pilot://thread/abc-123',
    });
    expect(classifyLink('river-pilot://thread/abc-123', 'custom-pilot')).toEqual({
      kind: 'unsupported',
      href: 'river-pilot://thread/abc-123',
    });
    expect(classifyLink('warp:w-123')).toEqual({ kind: 'warp', id: 'w-123' });
    expect(classifyLink('README.md:1')).toEqual({
      kind: 'file',
      reference: { path: 'README.md', location: { line: 1, column: 1 } },
    });
    expect(classifyLink('#heading')).toEqual({ kind: 'anchor', hash: '#heading' });
    expect(classifyLink('javascript:alert(1)')).toEqual({
      kind: 'unsupported',
      href: 'javascript:alert(1)',
    });
    expect(classifyLink('ftp://example.com/file')).toEqual({
      kind: 'unsupported',
      href: 'ftp://example.com/file',
    });
  });

  it('formats compact domain-preserving web destinations', () => {
    expect(formatWebDestination('https://docs.rs/tokio')).toBe('docs.rs/tokio');
    expect(formatWebDestination('https://example.com/')).toBe('example.com');
    const longUrl = 'https://github.com/acme/pilot/blob/main/apps/desktop/src/Markdown.tsx';
    const formatted = formatWebDestination(longUrl, 36);
    expect(formatted.startsWith('github.com/')).toBe(true);
    expect(formatted.endsWith('…')).toBe(true);
    expect(formatted.length).toBeLessThanOrEqual(36);
  });

  it('detects redundant web destinations across scheme, host casing, and trailing slash differences', () => {
    expect(
      isRedundantWebDestination(
        'www.example.com/guide',
        'https://www.example.com/guide',
        'www.example.com/guide',
      ),
    ).toBe(true);
    expect(
      isRedundantWebDestination(
        'WWW.EXAMPLE.COM/Guide/',
        'https://www.example.com/Guide',
        'www.example.com/Guide',
      ),
    ).toBe(true);
    expect(
      isRedundantWebDestination(
        'https://example.com/path/',
        'https://example.com/path',
        'example.com/path',
      ),
    ).toBe(true);
    expect(
      isRedundantWebDestination(
        'ada@Example.COM',
        'mailto:ada@example.com',
        'mailto:ada@example.com',
      ),
    ).toBe(true);
    expect(isRedundantWebDestination('+14155550199', 'tel:+14155550199', 'tel:+14155550199')).toBe(
      true,
    );

    // Distinct labels, path/query case changes, scheme mismatches, and different paths stay visible.
    expect(isRedundantWebDestination('Docs', 'https://docs.rs/tokio', 'docs.rs/tokio')).toBe(false);
    expect(
      isRedundantWebDestination(
        'https://example.com/Case',
        'https://example.com/case',
        'example.com/case',
      ),
    ).toBe(false);
    expect(
      isRedundantWebDestination('https://example.com', 'http://example.com', 'example.com'),
    ).toBe(false);
    expect(isRedundantWebDestination('tel:12345', 'mailto:12345', 'mailto:12345')).toBe(false);
    expect(
      isRedundantWebDestination(
        'mailto:ada@example.com?body=YES',
        'mailto:ada@example.com?body=yes',
        'mailto:ada@example.com?body=yes',
      ),
    ).toBe(false);
    expect(
      isRedundantWebDestination('example.com', 'https://example.com/other', 'example.com/other'),
    ).toBe(false);
  });
});

describe('markdownUrl allowlist', () => {
  it('allows safe schemes and root file:line while blocking script/data/control URLs', () => {
    for (const allowed of [
      'https://example.com',
      'http://[::1]:3000',
      'mailto:a@b.com',
      'tel:+14155550199',
      'file:///tmp/a.rs#L3',
      'thread:t1',
      'plan:fef7e6a9',
      'brief:fef7e6a9',
      'artifact:fef7e6a9',
      'river-pilot://thread/t1',
      'warp:w1',
      'README.md:1',
      'Makefile:12:4',
      'src/main.rs#L10',
      '/home/ada/file.txt',
      '~/notes.md',
      '#section',
      'C:\\Users\\ada\\AppData\\Local\\Temp\\rp-win-real-menu.png',
      'C:%5CUsers%5Cada%5CAppData%5CLocal%5CTemp%5Crp-win-real-menu.png',
      'C:/Users/ada/AppData/Local/Temp/rp-win-real-menu.png',
    ]) {
      expect(markdownUrl(allowed, 'href')).toBe(allowed);
      expect(markdownUrl(allowed, 'src')).toBe(allowed);
    }
    expect(markdownUrl('data:image/png;base64,AAAA', 'src')).toBe('data:image/png;base64,AAAA');
    expect(markdownUrl('data:image/png;base64,AAAA', 'href')).toBe('');
    for (const blocked of [
      'javascript:alert(1)',
      'javascript:123',
      'vbscript:msgbox(1)',
      'data:text/html,<script>alert(1)</script>',
      'https://example.com/\u0000bad',
      'C:\\Users\\ada\\\u0000bad.png',
      'c:alert(1)',
      'c:relative.png',
      'custom:foo',
    ]) {
      expect(markdownUrl(blocked, 'href')).toBe('');
      expect(markdownUrl(blocked, 'src')).toBe('');
    }
  });
});

describe('remarkWebLinks & DocumentMarkdown tree parity', () => {
  it('upgrades www.* to https://, autolinks IPv6 & underscore URLs, and leaves bare domains plain', () => {
    const tree = parseMarkdownTree(
      'Visit www.example.com, [http explicit](http://www.example.com), [www.example.com](http://www.example.com), [www.example.org][ref], http://[::1]:3000/status, http://my_service:8080/health, plus bare rust.rs/bla and go/pilot.\n\n[ref]: http://www.example.org',
    );
    const links: Array<{ href: string; text: string }> = [];
    const walk = (node: unknown) => {
      if (!node || typeof node !== 'object') return;
      const el = node as {
        tagName?: string;
        properties?: { href?: string };
        children?: unknown[];
        value?: string;
      };
      if (el.tagName === 'a') {
        const text = (el.children ?? [])
          .map((child) => (child as { value?: string }).value ?? '')
          .join('');
        links.push({ href: String(el.properties?.href ?? ''), text });
      }
      for (const child of el.children ?? []) walk(child);
    };
    walk(tree);
    expect(links).toEqual([
      { href: 'https://www.example.com', text: 'www.example.com' },
      { href: 'http://www.example.com', text: 'http explicit' },
      { href: 'http://www.example.com', text: 'www.example.com' },
      { href: 'http://www.example.org', text: 'www.example.org' },
      { href: 'http://[::1]:3000/status', text: 'http://[::1]:3000/status' },
      { href: 'http://my_service:8080/health', text: 'http://my_service:8080/health' },
    ]);
  });
});

describe('workspace basename index & inline code resolution', () => {
  const index = buildBasenameIndex([
    'README.md',
    'docs/README.md',
    'apps/desktop/src/Markdown.tsx',
    'Makefile',
    'a/index.ts',
    'b/index.ts',
  ]);

  it('resolves unique basenames & exact root matches while keeping ambiguous & dotted code plain', () => {
    expect(resolveInlineFileReference('Markdown.tsx', index)).toEqual({
      href: 'apps/desktop/src/Markdown.tsx',
      resolved: true,
    });
    // Root README.md wins over docs/README.md.
    expect(resolveInlineFileReference('README.md', index)).toEqual({
      href: 'README.md',
      resolved: true,
    });
    expect(resolveInlineFileReference('Makefile', index)).toEqual({
      href: 'Makefile',
      resolved: true,
    });
    // Ambiguous basename stays plain.
    expect(resolveInlineFileReference('index.ts', index)).toBeUndefined();
    // Dotted code, versions, domains, host:port/path, and inline-code URLs stay plain.
    for (const plain of [
      'process.env',
      'React.memo',
      'item.id',
      '1.2.3',
      'v1.2.3',
      'example.com',
      'localhost:3000/index.html',
      'api.acme.ai:8080',
      'https://github.com/acme/pilot',
    ]) {
      expect(inlineFileReference(plain)).toBe(false);
      expect(resolveInlineFileReference(plain, index)).toBeUndefined();
    }
    expect(bareFileCandidate('value')).toBe(false);
    expect(bareFileCandidate('1.2.3')).toBe(false);
    expect(bareFileCandidate('Markdown.tsx')).toBe(true);
  });
});

describe('openLink routing (internal browser tab on macOS + external fallback)', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    delete document.documentElement.dataset.mac;
  });
  afterEach(() => {
    delete document.documentElement.dataset.mac;
  });

  it('opens http(s) in internal browser tab on macOS and falls back to openUrl elsewhere', async () => {
    const openBrowserTab = vi.fn();
    await openLink('https://docs.rs/tokio', { openBrowserTab });
    expect(openBrowserTab).not.toHaveBeenCalled();
    expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');

    vi.clearAllMocks();
    document.documentElement.dataset.mac = '';
    await openLink('https://docs.rs/tokio', { openBrowserTab });
    expect(openBrowserTab).toHaveBeenCalledExactlyOnceWith('https://docs.rs/tokio');
    expect(openUrl).not.toHaveBeenCalled();

    // `externalBrowser: true` and `tel:`/`mailto:` always use OS handler.
    await openLink('https://docs.rs/tokio', { openBrowserTab, externalBrowser: true });
    await openLink('tel:+14155550199', { openBrowserTab });
    expect(openUrl).toHaveBeenNthCalledWith(1, 'https://docs.rs/tokio');
    expect(openUrl).toHaveBeenNthCalledWith(2, 'tel:+14155550199');
  });

  it('routes river-pilot://, warp:, plan:, and thread: links to in-app openers', async () => {
    const openThread = vi.fn();
    const openPlan = vi.fn();
    const openWarp = vi.fn();
    const openRiverPilotLink = vi.fn();
    await openLink('thread:t-1', { openThread });
    await openLink('brief:fef7e6a9', { openPlan });
    await openLink('warp:w-1', { openWarp });
    await openLink('river-pilot://thread/t-1', { openRiverPilotLink });
    expect(openThread).toHaveBeenCalledWith('t-1');
    expect(openPlan).toHaveBeenCalledWith('fef7e6a9');
    expect(openWarp).toHaveBeenCalledWith('w-1');
    expect(openRiverPilotLink).toHaveBeenCalledWith('river-pilot://thread/t-1');
  });
});

describe('rankHostsForPath (bidirectional VM ↔ Mac)', () => {
  const macWithLinuxVm: HostsState = {
    self: { id: 'mac', name: 'Mac', os: 'macos', home: '/Users/ada' },
    hosts: [
      {
        id: 'vm-1',
        name: 'vm-ada',
        state: 'connected',
        daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
      },
      {
        id: 'vm-2',
        name: 'vm-build',
        state: 'connected',
        daemon: { os: 'linux', home: '/home/builder', capabilities: ['home_paths'] },
      },
    ],
    config: {
      defaultHost: '',
      hosts: [
        { name: 'vm-ada', workspace: '/home/ada/code/pilot', command: [] },
        { name: 'vm-build', workspace: '/home/builder/work', command: [] },
      ],
    },
  };

  it('routes relative paths to threadHost alone', () => {
    expect(rankHostsForPath('src/main.rs', 'vm-1', macWithLinuxVm)).toEqual({
      primary: 'vm-1',
      fallbacks: [],
      parallel: false,
    });
  });

  it('routes /Users/... from a VM thread to the local Mac first', () => {
    expect(rankHostsForPath('/Users/ada/Desktop/note.md', 'vm-1', macWithLinuxVm)).toEqual({
      primary: null,
      fallbacks: ['vm-1'],
      parallel: false,
    });
  });

  it('routes /home/... from a local Mac thread to the matching connected Linux VM first', () => {
    expect(rankHostsForPath('/home/ada/code/pilot/Cargo.toml', null, macWithLinuxVm)).toEqual({
      primary: 'vm-1',
      fallbacks: ['vm-2', null],
      parallel: false,
    });
    expect(rankHostsForPath('/home/builder/work/app.rs', null, macWithLinuxVm)).toEqual({
      primary: 'vm-2',
      fallbacks: ['vm-1', null],
      parallel: false,
    });
  });

  it('probes ~/... and generic POSIX paths in parallel on remote threads', () => {
    expect(rankHostsForPath('~/.gitconfig', 'vm-1', macWithLinuxVm)).toEqual({
      primary: 'vm-1',
      fallbacks: [null],
      parallel: true,
    });
    expect(rankHostsForPath('/etc/hosts', 'vm-1', macWithLinuxVm)).toEqual({
      primary: 'vm-1',
      fallbacks: [null],
      parallel: true,
    });
  });

  it('preserves local routing when an older local daemon omits os and home metadata', () => {
    const olderLocalWithPeers: HostsState = {
      self: { id: 'local', name: 'vm-local' },
      hosts: [
        {
          id: 'vm-1',
          name: 'vm-ada',
          state: 'connected',
          daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
        },
        {
          id: 'mac-1',
          name: 'mac-peer',
          state: 'connected',
          daemon: { os: 'macos', home: '/Users/ada', capabilities: ['home_paths'] },
        },
      ],
      config: { defaultHost: '', hosts: [] },
    };

    delete document.documentElement.dataset.mac;
    expect(rankHostsForPath('/home/ada/repo/file.rs', null, olderLocalWithPeers)).toEqual({
      primary: null,
      fallbacks: ['vm-1'],
      parallel: false,
    });
    expect(rankHostsForPath('/Users/ada/note.md', null, olderLocalWithPeers)).toEqual({
      primary: null,
      fallbacks: ['mac-1'],
      parallel: false,
    });
  });

  it('preserves the owning remote Mac for /Users/... links when two Macs share a path', () => {
    const twoMacs: HostsState = {
      self: { id: 'mac-local', name: 'MacBook', os: 'macos', home: '/Users/ada' },
      hosts: [
        {
          id: 'mac-remote',
          name: 'MacStudio',
          state: 'connected',
          daemon: { os: 'macos', home: '/Users/ada', capabilities: ['home_paths'] },
        },
      ],
      config: { defaultHost: '', hosts: [] },
    };

    expect(rankHostsForPath('/Users/ada/repo/src/main.rs', 'mac-remote', twoMacs)).toEqual({
      primary: 'mac-remote',
      fallbacks: [null],
      parallel: true,
    });
  });

  it('preserves remote ownership for /Users/... links when an older remote Mac omits os and home metadata', () => {
    const olderRemoteMac: HostsState = {
      self: { id: 'mac-local', name: 'MacBook', os: 'macos', home: '/Users/ada' },
      hosts: [
        {
          id: 'mac-older',
          name: 'MacMini',
          state: 'connected',
          daemon: { capabilities: ['home_paths'] },
        },
      ],
      config: { defaultHost: '', hosts: [] },
    };

    expect(rankHostsForPath('/Users/ada/repo/src/main.rs', 'mac-older', olderRemoteMac)).toEqual({
      primary: 'mac-older',
      fallbacks: [null],
      parallel: true,
    });
  });

  it('uses configured workspace specificity to disambiguate Linux peers sharing a home directory', () => {
    const sharedHomePeers: HostsState = {
      self: { id: 'mac', name: 'Mac', os: 'macos', home: '/Users/ada' },
      hosts: [
        {
          id: 'vm-alpha',
          name: 'vm-alpha',
          state: 'connected',
          daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
        },
        {
          id: 'vm-beta',
          name: 'vm-beta',
          state: 'connected',
          daemon: { os: 'linux', home: '/home/ada', capabilities: ['home_paths'] },
        },
      ],
      config: {
        defaultHost: '',
        hosts: [
          { name: 'vm-alpha', workspace: '/home/ada/alpha', command: [] },
          { name: 'vm-beta', workspace: '/home/ada/beta', command: [] },
        ],
      },
    };

    expect(rankHostsForPath('/home/ada/beta/src/main.rs', null, sharedHomePeers)).toEqual({
      primary: 'vm-beta',
      fallbacks: ['vm-alpha', null],
      parallel: false,
    });
  });
});

describe('safeWebUrl and openWebUrl', () => {
  beforeEach(() => {
    vi.mocked(openUrl).mockClear();
  });

  it('allows http and https URLs with a host and rejects unsafe schemes, credentials, and control chars', async () => {
    expect(safeWebUrl('https://github.com/acme/project/pull/42')).toBe(
      'https://github.com/acme/project/pull/42',
    );
    expect(safeWebUrl('http://localhost:8080/status')).toBe('http://localhost:8080/status');
    expect(safeWebUrl('http://localhost:8080/status', { httpsOnly: true })).toBeUndefined();
    expect(safeWebUrl('https://github.com/acme/project/pull/42', { httpsOnly: true })).toBe(
      'https://github.com/acme/project/pull/42',
    );
    for (const bad of [
      '',
      undefined,
      null,
      'javascript:alert(1)',
      'file:///etc/passwd',
      'data:text/html,<script>alert(1)</script>',
      'mailto:ada@example.com',
      'https://user:secretpass@github.com/org/repo/pull/1',
      'https://github.com/org/repo\n',
      'https://github.com/org/repo pull/1',
      'https://github.com/org/\u0000repo',
      'https://',
    ]) {
      expect(safeWebUrl(bad)).toBeUndefined();
      if (typeof bad === 'string') {
        await expect(openWebUrl(bad)).rejects.toThrow('Unsupported external URL');
      }
    }
    await expect(
      openWebUrl('https://user:secretpass@github.com/org/repo/pull/1'),
    ).rejects.not.toThrow('secretpass');
    await expect(
      openLink('https://user:secretpass@github.com/org/repo/pull/1', {}),
    ).rejects.toThrow('Unsupported or malformed link (credentials are not allowed)');
    await expect(
      openLink('https://user:secretpass@github.com/org/repo/pull/1', {}),
    ).rejects.not.toThrow('secretpass');
    expect(openUrl).not.toHaveBeenCalled();

    await openWebUrl('https://github.com/acme/project/pull/42');
    expect(openUrl).toHaveBeenCalledExactlyOnceWith('https://github.com/acme/project/pull/42');
  });
});
