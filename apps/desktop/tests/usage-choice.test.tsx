// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { invoke } from '@tauri-apps/api/core';
import { UsagePrompt } from '../src/UsagePrompt';
import {
  answerUsagePrompt,
  chooseUsage,
  promptUsage,
  resetUsageStateForTest,
  useUsageState,
  type UsageState,
} from '../src/usage';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));

/** The host's record, as `usage.rs` keeps it. */
let host: UsageState;
/** Whether the host can save a choice. */
let writable: boolean;
let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  resetUsageStateForTest();
  host = { available: true, on: true, asked: false };
  writable = true;
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'usage_state') return host;
    if (command === 'usage_set') {
      if (!writable) {
        host = { ...host, on: false };
        throw new Error('usage.json could not be saved');
      }
      host = { available: true, on: (args as { on: boolean }).on, asked: true };
      return host;
    }
    return undefined;
  });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
});

/** The card as the app draws it, beside a switch like the one in Settings → Privacy. */
function Both() {
  const usage = useUsageState();
  return (
    <>
      <button type="button" className="switch-off" onClick={() => void chooseUsage(false)} />
      <span className="switch">{usage ? String(usage.on) : ''}</span>
      <UsagePrompt usage={promptUsage(usage)} answer={answerUsagePrompt} />
    </>
  );
}

const card = () => container.querySelector('.usage-prompt');
const sets = () => vi.mocked(invoke).mock.calls.filter(([command]) => command === 'usage_set');

it('hides the card once the choice is made in Settings, and leaves that choice alone', async () => {
  await act(async () => root.render(<Both />));
  expect(card()).not.toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('.switch-off')!.click());
  expect(card()).toBeNull();
  expect(sets()).toEqual([['usage_set', { on: false, prompt: false }]]);
  expect(host).toEqual({ available: true, on: false, asked: true });
});

it('asks the host before the card answers, and writes nothing over a choice made elsewhere', async () => {
  await act(async () => root.render(<Both />));
  // Another window turned usage analytics off while this card waited.
  host = { available: true, on: false, asked: true };
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.usage-prompt button')!.click(),
  );
  expect(sets()).toEqual([]);
  expect(card()).toBeNull();
  expect(container.querySelector('.switch')!.textContent).toBe('false');
});

it('shows the switch what the card answered', async () => {
  await act(async () => root.render(<Both />));
  await act(async () => container.querySelector<HTMLInputElement>('input')!.click());
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.usage-prompt button')!.click(),
  );
  expect(sets()).toEqual([['usage_set', { on: false, prompt: true }]]);
  expect(container.querySelector('.switch')!.textContent).toBe('false');
});

it('rejects a choice the host could not save and shows what stands instead', async () => {
  await act(async () => root.render(<Both />));
  writable = false;
  let failed: unknown;
  await act(async () => {
    failed = await chooseUsage(true).catch((error: unknown) => error);
  });
  expect(failed).toBeInstanceOf(Error);
  expect(container.querySelector('.switch')!.textContent).toBe('false');
});
