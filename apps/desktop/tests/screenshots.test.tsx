// @vitest-environment jsdom
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { act, useRef } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SCREENSHOT_EVENT, setAttachScreenshots, useScreenshots } from '../src/screenshots';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));

type Heard = (event: { payload: { token: string; name: string; mediaType: string } }) => void;

let container: HTMLDivElement;
let root: Root;
let heard: Heard | undefined;
const unlisten = vi.fn();
const attach = vi.fn();

function Composer({ active }: { active: boolean }) {
  const box = useRef<HTMLTextAreaElement>(null);
  useScreenshots(active, box, attach);
  return (
    <>
      <textarea aria-label="Message" ref={box} />
      <input aria-label="Other" />
    </>
  );
}

const focus = (label: string) =>
  container.querySelector<HTMLElement>(`[aria-label="${label}"]`)!.focus();

async function show(active: boolean) {
  await act(async () => root.render(<Composer active={active} />));
}

async function take() {
  await act(async () =>
    heard?.({ payload: { token: 'token-1', name: 'Screenshot.png', mediaType: 'image/png' } }),
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  heard = undefined;
  vi.mocked(listen).mockImplementation(async (event, handler) => {
    expect(event).toBe(SCREENSHOT_EVENT);
    heard = handler as unknown as Heard;
    return unlisten;
  });
  vi.mocked(invoke).mockResolvedValue(new Uint8Array([1, 2, 3]).buffer);
  vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  setAttachScreenshots(true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('reads a screenshot taken while its window has the focus and attaches it', async () => {
  await show(true);
  focus('Message');
  await take();
  expect(invoke).toHaveBeenCalledWith('read_screenshot', { token: 'token-1' });
  expect(attach).toHaveBeenCalledTimes(1);
  const [file] = attach.mock.calls[0][0] as File[];
  expect(file.name).toBe('Screenshot.png');
  expect(file.type).toBe('image/png');
  expect(file.size).toBe(3);
});

it('leaves a screenshot alone in a window without the focus', async () => {
  vi.mocked(document.hasFocus).mockReturnValue(false);
  await show(true);
  focus('Message');
  await take();
  expect(invoke).not.toHaveBeenCalled();
  expect(attach).not.toHaveBeenCalled();
});

it('leaves a screenshot alone while another field has the focus', async () => {
  await show(true);
  focus('Other');
  await take();
  expect(invoke).not.toHaveBeenCalled();
  expect(attach).not.toHaveBeenCalled();
});

it('leaves a screenshot alone once turned off in Settings', async () => {
  setAttachScreenshots(false);
  await show(true);
  focus('Message');
  await take();
  expect(invoke).not.toHaveBeenCalled();
  expect(attach).not.toHaveBeenCalled();
});

it('listens only while its message box is active, and stops when it is not', async () => {
  await show(false);
  expect(listen).not.toHaveBeenCalled();
  await show(true);
  expect(listen).toHaveBeenCalledTimes(1);
  await show(false);
  expect(unlisten).toHaveBeenCalledTimes(1);
});

it('sends a failed read to the debug log, not the user', async () => {
  const debug = vi.spyOn(console, 'debug').mockImplementation(() => {});
  vi.mocked(invoke).mockRejectedValue(new Error('gone'));
  await show(true);
  focus('Message');
  await take();
  expect(attach).not.toHaveBeenCalled();
  expect(debug).toHaveBeenCalled();
});
