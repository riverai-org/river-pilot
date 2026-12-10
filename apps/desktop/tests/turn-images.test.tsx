// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { FileHost, Files, type FileAccess } from '../src/hooks';
import { TURN_IMAGES_SHOWN, TurnImages, turnImages } from '../src/TurnImages';
import type { Item } from '../src/types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => undefined) }));

afterEach(() => {
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

const picture = (n: number) => ({
  path: `/state/captures/t/made-${n}.png`,
  name: `frame-${n}.png`,
  mediaType: 'image/png',
});

function tool(id: string, attachments: Item['attachments'], name = 'bash'): Item {
  return {
    id,
    threadId: 't',
    kind: 'tool',
    text: '',
    state: 'complete',
    tool: { name, arguments: {}, output: '' },
    attachments,
  };
}

it('takes each picture a tool call kept, once, in order, and nothing else', () => {
  const items: Item[] = [
    tool('a', [picture(1)]),
    {
      id: 'u',
      threadId: 't',
      kind: 'user',
      text: 'look',
      state: 'complete',
      attachments: [picture(9)],
    },
    tool('b', [picture(2), { path: '/x.pdf', name: 'x.pdf', mediaType: 'application/pdf' }]),
    tool('c', [picture(1)], 'view_image'),
    tool('d', undefined),
  ];
  expect(turnImages(items).map((image) => image.name)).toEqual(['frame-1.png', 'frame-2.png']);
});

async function render(items: Item[], observer?: typeof IntersectionObserver) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  if (observer) vi.stubGlobal('IntersectionObserver', observer);
  const readImage = vi
    .fn<FileAccess['readImage']>()
    .mockResolvedValue({ url: 'data:image/png;base64,AAAA' });
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () =>
    root.render(
      <Files.Provider value={{ local: true, readImage }}>
        <FileHost value={null}>
          <TurnImages items={items} />
        </FileHost>
      </Files.Provider>,
    ),
  );
  return { container, readImage };
}

it('shows the latest pictures as thumbnails that enlarge, and counts the earlier ones', async () => {
  const count = TURN_IMAGES_SHOWN + 2;
  const items = Array.from({ length: count }, (_, n) => tool(`c${n}`, [picture(n)]));
  const { container, readImage } = await render(items);
  const thumbnails = [...container.querySelectorAll('.image-thumbnail')];
  expect(thumbnails).toHaveLength(TURN_IMAGES_SHOWN);
  expect(thumbnails[0].getAttribute('aria-label')).toBe('Enlarge frame-2.png');
  expect(readImage).toHaveBeenCalledWith(`/state/captures/t/made-${count - 1}.png`, '', null);
  expect(container.querySelector('[data-image-gallery]')).not.toBeNull();
  expect(container.textContent).toContain('2 earlier pictures in this work');
});

it('reads no picture until its place comes near the viewport', async () => {
  let near: ((records: { isIntersecting: boolean; target: Element }[]) => void) | undefined;
  const watched: Element[] = [];
  class Observer {
    constructor(callback: typeof near) {
      near = callback;
    }
    observe(element: Element) {
      watched.push(element);
    }
    unobserve() {}
    disconnect() {}
  }
  const { container, readImage } = await render(
    [tool('a', [picture(1)])],
    Observer as unknown as typeof IntersectionObserver,
  );
  expect(readImage).not.toHaveBeenCalled();
  expect(container.querySelector('.turn-image-place')).not.toBeNull();
  await act(async () => near?.([{ isIntersecting: true, target: watched[0] }]));
  expect(readImage).toHaveBeenCalledTimes(1);
  expect(container.querySelector('.image-thumbnail')).not.toBeNull();
});

it('shows nothing for work that kept no picture', async () => {
  const { container } = await render([tool('a', undefined)]);
  expect(container.innerHTML).toBe('');
});
