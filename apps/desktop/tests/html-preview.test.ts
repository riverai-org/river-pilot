// @vitest-environment jsdom
import { expect, it, vi } from 'vitest';
import { deliverPagePreview, onPagePreview, type PagePreviewEvent } from '../src/pagePreview';

it('routes isolated preview events to the matching session only', () => {
  const first = vi.fn();
  const second = vi.fn();
  const stopFirst = onPagePreview('s1', first);
  const stopSecond = onPagePreview('s2', second);

  const link: PagePreviewEvent = {
    kind: 'link',
    session: 's1',
    href: 'https://github.com/river-pilot/repo/pull/7',
  };
  const selection: PagePreviewEvent = {
    kind: 'selection',
    session: 's2',
    text: 'Selected text',
  };

  expect(deliverPagePreview(link)).toBe(true);
  expect(deliverPagePreview(selection)).toBe(true);
  expect(deliverPagePreview({ kind: 'link', session: 'unknown', href: 'https://example.com' })).toBe(
    false,
  );
  expect(first).toHaveBeenCalledExactlyOnceWith(link);
  expect(second).toHaveBeenCalledExactlyOnceWith(selection);

  stopFirst();
  expect(deliverPagePreview(link)).toBe(false);
  stopSecond();
});

it('preserves full Windows document directories and literal Unix backslashes for previews', async () => {
  const { documentBasename, documentDirectory, onMachineOf } = await import('../src/workspace');
  const { previewDocumentPath } = await import('../src/pageBridge');

  const winDir = documentDirectory('C:\\work\\page.html', 'C:\\work');
  expect(winDir).toBe('C:\\work\\');
  expect(onMachineOf('C:\\work', winDir)).toBe('C:\\work\\');
  expect(documentBasename('C:\\work\\page.html', 'C:\\work')).toBe('page.html');
  expect(previewDocumentPath('C:\\work\\page.html', winDir)).toBe('C:\\work\\page.html');

  const unixBackslashDir = documentDirectory('/ws/report\\images/page.html', '/ws');
  expect(unixBackslashDir).toBe('/ws/report\\images/');
  expect(onMachineOf('/ws', unixBackslashDir)).toBe('/ws/report\\images/');
  expect(onMachineOf('devbox:/ws', unixBackslashDir)).toBe('devbox:/ws/report\\images/');
  expect(documentBasename('/ws/report\\images/page.html', '/ws')).toBe('page.html');
});
