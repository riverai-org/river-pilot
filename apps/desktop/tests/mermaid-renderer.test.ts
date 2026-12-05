// @vitest-environment jsdom
import { beforeEach, expect, it, vi } from 'vitest';
import mermaid from 'mermaid';
import { renderDiagram } from '../src/mermaidRenderer';

vi.mock('mermaid', () => ({ default: { initialize: vi.fn(), render: vi.fn() } }));
beforeEach(() => vi.resetAllMocks());

it('sanitizes renderer output and locks security settings', async () => {
  vi.mocked(mermaid.render).mockResolvedValue({
    svg: '<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><script>alert(1)</script><foreignObject><div>HTML</div></foreignObject><a href="https://example.com">link</a><image href="https://example.com/image"/><text>Safe</text></svg>',
    diagramType: 'flowchart',
  });
  const svg = await renderDiagram('graph TD; A --> B', true, () => true);
  const container = document.createElement('div');
  container.innerHTML = svg!;
  expect(container.querySelector('script, foreignObject, a, image, [onload]')).toBeNull();
  expect(container.querySelector('text')?.textContent).toBe('Safe');
  expect(mermaid.initialize).toHaveBeenCalledWith(
    expect.objectContaining({
      theme: 'dark',
      look: 'classic',
      securityLevel: 'strict',
      htmlLabels: false,
      suppressErrorRendering: true,
      secure: expect.arrayContaining(['securityLevel', 'htmlLabels', 'theme']),
    }),
  );
});

it('uses the SVG viewBox as the image intrinsic size instead of a percentage', async () => {
  vi.mocked(mermaid.render).mockResolvedValue({
    svg: '<svg width="100%" viewBox="-10 -20 640 480"><text>Diagram</text></svg>',
    diagramType: 'flowchart',
  });
  const container = document.createElement('div');
  container.innerHTML = (await renderDiagram('graph TD; A --> B', false, () => true))!;
  expect(container.querySelector('svg')?.getAttribute('width')).toBe('640');
  expect(container.querySelector('svg')?.getAttribute('height')).toBe('480');
});

it('rejects oversized source before invoking the renderer', async () => {
  await expect(renderDiagram('x'.repeat(50_001), false, () => true)).rejects.toThrow(
    '50,000 characters',
  );
  expect(mermaid.render).not.toHaveBeenCalled();
});

it('serializes configuration and rendering, survives errors, and skips stale work', async () => {
  let reject: (error: Error) => void = () => {};
  vi.mocked(mermaid.render)
    .mockReturnValueOnce(
      new Promise((_resolve, fail) => {
        reject = fail;
      }),
    )
    .mockResolvedValue({ svg: '<svg><text>Second</text></svg>', diagramType: 'flowchart' });
  const first = renderDiagram('invalid', false, () => true);
  const failed = expect(first).rejects.toThrow('Parse failed');
  const second = renderDiagram('valid', true, () => true);
  const cancelled = renderDiagram('cancelled', false, () => false);
  await Promise.resolve();
  expect(mermaid.initialize).toHaveBeenCalledTimes(1);
  reject(new Error('Parse failed'));
  await failed;
  expect(await second).toContain('Second');
  expect(await cancelled).toBeUndefined();
  expect(mermaid.initialize).toHaveBeenCalledTimes(2);
  expect(mermaid.render).toHaveBeenCalledTimes(2);
});
