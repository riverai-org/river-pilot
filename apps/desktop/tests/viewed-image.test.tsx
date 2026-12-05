// @vitest-environment jsdom
import { act, createElement } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { fileReference } from '../src/fileReference';
import { ToolLine } from '../src/Trace';
import type { Item } from '../src/types';

vi.mock('../src/ImagePreview', () => ({
  ImagePreview: (props: { src: string; alt: string }) =>
    createElement('span', { className: 'image-preview', 'data-src': props.src }, props.alt),
}));

const viewed: Item = {
  id: 'view',
  threadId: 'thread',
  kind: 'tool',
  state: 'complete',
  text: '',
  tool: {
    name: 'view_image',
    arguments: { path: 'out/chart.png' },
    output: 'Image /repo/out/chart.png attached to the next message.',
  },
  attachments: [
    { path: '/data/captures/thread/view.png', name: 'view.png', mediaType: 'image/png' },
  ],
};

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

const expand = () =>
  act(() => {
    const details = container.querySelector('details')!;
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
  });

const render = (item: Item) => act(() => root.render(createElement(ToolLine, { item })));
const preview = () => container.querySelector('details .tool-image .image-preview');

it('keeps the copy the model saw inside a folded view, shown once it is expanded', () => {
  render(viewed);
  expect(container.querySelector('.tool-image')).toBeNull();
  expand();
  expect(preview()?.getAttribute('data-src')).toBe('/data/captures/thread/view.png');
  expect(container.querySelectorAll('.tool-image')).toHaveLength(1);
});

it('passes the kept copy to the preview as a URI reference, labelled with the name asked for', () => {
  // The record holds a raw path; characters that mean something in a URI
  // must survive the round trip.
  render({
    ...viewed,
    tool: { ...viewed.tool!, arguments: { path: 'out/run #2 100%.png' } },
    attachments: [
      { path: '/data/captures/t/view #1.png', name: 'view #1.png', mediaType: 'image/png' },
    ],
  });
  expand();
  expect(fileReference(preview()!.getAttribute('data-src')!)?.path).toBe(
    '/data/captures/t/view #1.png',
  );
  expect(preview()!.textContent).toBe('run #2 100%.png');
});

it('says when no copy was kept', () => {
  // A record from before River Pilot kept copies: the source may hold anything by now.
  render({ ...viewed, attachments: undefined });
  expand();
  expect(preview()).toBeNull();
  expect(container.querySelector('.tool-image .image-unavailable')?.textContent).toContain(
    'No copy of chart.png',
  );
});

it('shows no image for a view that failed', () => {
  render({
    ...viewed,
    attachments: undefined,
    tool: { ...viewed.tool!, output: 'unsupported image type Some("svg")' },
  });
  expand();
  expect(container.querySelector('.tool-image')).toBeNull();
});
