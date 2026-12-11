// @vitest-environment jsdom
import { act, useLayoutEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { report } from '../src/report';
import { Settings } from '../src/Settings';
import {
  BLOCK_LINES,
  ThirdPartyLicenses,
  forgetNotices,
  loadNotices,
  noticeBlocks,
} from '../src/ThirdPartyLicenses';
import { defaultConfig } from '../src/types';
import type { Updates } from '../src/UpdateControls';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('../src/report', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../src/report')>()),
  report: vi.fn(() => Promise.resolve()),
}));
vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/WorkingFolder', () => ({ WorkingFolder: () => null }));
vi.mock('../src/EditorFontSetting', () => ({ EditorFontSetting: () => null }));
vi.mock('../src/WorktreeSettings', () => ({ WorktreeSettings: () => null }));
vi.mock('../src/PhoneSettings', () => ({ PhoneSettings: () => null }));
vi.mock('../src/HostsSettings', () => ({ HostsSettings: () => null }));

const updates: Updates = {
  status: null,
  open: false,
  setOpen: vi.fn(),
  dismiss: vi.fn(),
  saving: false,
  phase: 'idle',
  progress: null,
  busy: false,
  changingChannel: false,
  checking: false,
  checked: false,
  error: '',
  check: vi.fn(),
  setChannel: vi.fn(),
  install: vi.fn(),
  checksEnded: 0,
  failure: { shown: null, dismiss: vi.fn() },
  goingBack: null,
  goBack: vi.fn(),
  cancelGoBack: vi.fn(),
  restart: {
    sequence: null,
    failure: null,
    start: vi.fn(),
    cancel: vi.fn(),
    clearFailure: vi.fn(),
  },
};

/** A notices file of `lines` numbered lines, as a bundle carries it. */
const file = (lines: number) =>
  `${Array.from({ length: lines }, (_, index) => `line ${index + 1}`).join('\n')}\n`;

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.spyOn(navigator, 'platform', 'get').mockReturnValue('MacIntel');
  vi.mocked(backend).mockResolvedValue({ models: [], errors: [], sounds: [] });
  vi.mocked(action).mockResolvedValue(undefined);
  Element.prototype.scrollIntoView = () => {};
  forgetNotices();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

const status = () => container.querySelector('[role="status"]')?.textContent;
const box = () => container.querySelector<HTMLElement>('.third-party-notices');
const shown = () => [...(box()?.querySelectorAll('pre') ?? [])].map((pre) => pre.textContent);

async function mount() {
  await act(async () => root.render(<ThirdPartyLicenses />));
}

async function unmount() {
  await act(async () => root.unmount());
  root = createRoot(container);
}

it('cuts the file into blocks of whole lines and loses none', () => {
  const text = file(BLOCK_LINES * 2 + 5);
  const blocks = noticeBlocks(text);
  expect(blocks.map((block) => block.split('\n').length)).toEqual([BLOCK_LINES, BLOCK_LINES, 5]);
  expect(`${blocks.join('\n')}\n`).toBe(text);
  expect(noticeBlocks('one\ntwo', 1)).toEqual(['one', 'two']);
});

it('shows the bundled notices, and shows them again at once without reading them again', async () => {
  let resolve!: (notices: string) => void;
  vi.mocked(invoke).mockReturnValue(new Promise((done) => (resolve = done)));
  await mount();
  expect(invoke).toHaveBeenCalledWith('third_party_notices');
  // A cold read may show that it is reading; nothing else stands in.
  expect(status()).toBe('Reading the licenses…');
  expect(box()).toBeNull();

  await act(async () => resolve(file(BLOCK_LINES + 1)));
  expect(status()).toBeUndefined();
  expect(shown()).toHaveLength(2);
  expect(shown()[1]).toBe(`line ${BLOCK_LINES + 1}`);
  expect(box()?.getAttribute('aria-label')).toBe('Third-party licenses');

  await unmount();
  await act(async () => root.render(<ThirdPartyLicenses />));
  // The first commit already holds the text: no loading line flashes.
  expect(status()).toBeUndefined();
  expect(shown()).toHaveLength(2);
  expect(invoke).toHaveBeenCalledTimes(1);
});

it('shows a read an earlier mount started that finishes before this mount subscribes', async () => {
  // Outside act, as in the window: passive effects run a task after the
  // commit, and a read that settles in between must still show.
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', false);
  let resolve!: (notices: string) => void;
  vi.mocked(invoke).mockReturnValue(new Promise((done) => (resolve = done)));
  void loadNotices();
  function Settle() {
    useLayoutEffect(() => resolve(file(3)), []);
    return null;
  }
  root.render(
    <>
      <ThirdPartyLicenses />
      <Settle />
    </>,
  );
  await vi.waitFor(() => expect(shown()).toEqual(['line 1\nline 2\nline 3']));
  expect(status()).toBeUndefined();
  expect(invoke).toHaveBeenCalledTimes(1);
});

it('says when a build carries no notices', async () => {
  vi.mocked(invoke).mockResolvedValue(null);
  await mount();
  expect(container.textContent).toBe(
    'This development build carries no THIRD-PARTY-NOTICES.txt; release builds bundle it.',
  );
  expect(report).not.toHaveBeenCalled();
});

it('reports a failed read and reads again next time', async () => {
  const error = new Error('Reading the third-party notices at /x: permission denied');
  vi.mocked(invoke).mockRejectedValueOnce(error);
  await mount();
  expect(report).toHaveBeenCalledWith(error);
  expect(box()).toBeNull();
  expect(container.textContent).toContain('THIRD-PARTY-NOTICES.txt');

  vi.mocked(invoke).mockResolvedValue(file(3));
  await unmount();
  await mount();
  expect(invoke).toHaveBeenCalledTimes(2);
  expect(shown()).toEqual(['line 1\nline 2\nline 3']);
});

it('is the About page of Settings, which search finds without reading the file', async () => {
  vi.mocked(invoke).mockResolvedValue(file(3));
  const settings = () => (
    <Settings
      config={defaultConfig}
      configPath="/fixture/config.toml"
      updates={updates}
      chatgpt={{ status: null, phase: null, error: '', act: vi.fn() }}
      section={{ page: 'about', group: 'Third-party licenses' }}
      close={vi.fn()}
      fail={vi.fn()}
    />
  );
  await act(async () => root.render(settings()));
  expect(container.querySelector('.settings-head h3')?.textContent).toBe('About');
  expect(shown()).toEqual(['line 1\nline 2\nline 3']);

  const search = container.querySelector<HTMLInputElement>('.settings-search input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
      search,
      'third-party licenses',
    );
    search.dispatchEvent(new Event('input', { bubbles: true }));
  });
  // The group's heading and description match; the file's own text is not searched.
  expect(box()).toBeNull();
  const about = container.querySelector('.settings-page[data-page="about"]')!;
  expect(about.hasAttribute('data-search-hidden')).toBe(false);
  expect(
    about
      .querySelector('.settings-group[data-group="Third-party licenses"]')!
      .hasAttribute('data-search-hidden'),
  ).toBe(false);
  expect(
    vi.mocked(invoke).mock.calls.filter(([command]) => command === 'third_party_notices'),
  ).toHaveLength(1);
});
