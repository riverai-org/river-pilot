// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { LOW_DISK_NOTICE, NoticeCards } from '../src/NoticeCards';
import type { NeedsYouNotice } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));
vi.mock('../src/sharingOffers', async (original) => ({
  ...(await original<object>()),
  useProviderSharing: () => undefined,
}));

const disk: NeedsYouNotice = {
  id: 'disk',
  title: LOW_DISK_NOTICE,
  text: '/, which holds River Pilot’s threads, has 12.0 GiB free.',
};
const key: NeedsYouNotice = {
  id: 'key',
  title: 'OpenAI key refused',
  text: 'Add a working key in Settings.',
};

let container: HTMLElement;
let root: Root;
const titles = () =>
  [...container.querySelectorAll('.notice-card')].map((card) => card.getAttribute('aria-label'));

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('shows no disk-space card while setup is on screen, and shows it again after', async () => {
  const show = (settingUp: boolean, notices: NeedsYouNotice[]) =>
    act(async () =>
      root.render(<NoticeCards notices={notices} fail={vi.fn()} settingUp={settingUp} />),
    );
  await show(true, [disk, key]);
  expect(titles()).toEqual([key.title]);
  // Nothing else to say: no empty Needs you section over the wizard.
  await show(true, [disk]);
  expect(container.querySelector('.notice-cards')).toBeNull();
  await show(false, [disk, key]);
  expect(titles()).toEqual([disk.title, key.title]);
});

it('knows the disk-space card by the title the daemon gives it', () => {
  const daemon = readFileSync(
    `${import.meta.dirname}/../../../crates/core/src/low_disk.rs`,
    'utf8',
  );
  expect(daemon).toContain(`pub const NOTICE: &str = "${LOW_DISK_NOTICE}";`);
});

it('offers Open Providers on a sign-in readiness notice', async () => {
  const openProviders = vi.fn();
  const signInNotice: NeedsYouNotice = {
    id: 'chatgpt-reauth',
    title: 'Sign in to ChatGPT again',
    text: 'Your ChatGPT session expired. Sign in again under Settings → Providers, then send the thread a message to retry.',
    openProviders: true,
    account: 'chatgpt',
  };
  await act(async () =>
    root.render(
      <NoticeCards notices={[signInNotice]} fail={vi.fn()} openProviders={openProviders} />,
    ),
  );
  expect(titles()).toEqual(['Sign in to ChatGPT again']);
  const open = [...container.querySelectorAll('button')].find(
    (b) => b.textContent === 'Open Providers',
  );
  expect(open).toBeDefined();
  await act(async () => open!.click());
  expect(openProviders).toHaveBeenCalledOnce();
});

it('shows Check for updates on openUpdate notices only when the updater is available', async () => {
  const updateNotice: NeedsYouNotice = {
    id: 'update',
    title: 'Update River Pilot to use Example',
    text: "This River Pilot build isn't accepted by Example. Update River Pilot, then send the thread a message to retry.",
    openUpdate: true,
  };
  const checkUpdate = vi.fn();
  await act(async () =>
    root.render(<NoticeCards notices={[updateNotice]} fail={vi.fn()} checkUpdate={checkUpdate} />),
  );
  const button = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (entry) => entry.textContent === 'Check for updates',
  );
  expect(button).toBeDefined();
  await act(async () => {
    button!.click();
  });
  expect(checkUpdate).toHaveBeenCalledTimes(1);

  await act(async () => root.render(<NoticeCards notices={[updateNotice]} fail={vi.fn()} />));
  const hidden = [...container.querySelectorAll<HTMLButtonElement>('button')].find(
    (entry) => entry.textContent === 'Check for updates',
  );
  expect(hidden).toBeUndefined();
});
