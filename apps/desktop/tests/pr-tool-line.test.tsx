import type { MouseEvent, ReactElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { ToolLine } from '../src/Trace';
import { WorkContent } from '../src/WorkBlock';
import type { Item } from '../src/types';

const rendered = vi.hoisted(() => [] as ReactElement<Record<string, unknown>>[]);
vi.mock('react/jsx-dev-runtime', async (original) => {
  const actual = await original<typeof import('react/jsx-dev-runtime')>();
  return {
    ...actual,
    jsxDEV: (...args: Parameters<typeof actual.jsxDEV>) => {
      const element = actual.jsxDEV(...args);
      rendered.push(element as ReactElement<Record<string, unknown>>);
      return element;
    },
  };
});
vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));

const url = 'https://github.com/source/project/pull/138';
const item = (name: string, argumentsValue: unknown = { url }, output?: string): Item => ({
  id: 'call',
  threadId: 'fork',
  originThreadId: 'source',
  kind: 'tool',
  state: 'complete',
  text: '',
  tool: { name, arguments: argumentsValue, output },
});

beforeEach(() => {
  rendered.length = 0;
  vi.clearAllMocks();
});

describe('PR tool links', () => {
  it.each(['attach_pr', 'detach_pr', 'pr_status', 'watch_pr', 'pr_check_log', 'merge_pr'])(
    'keeps %s navigation separate from its collapsed disclosure',
    (name) => {
      const html = renderToStaticMarkup(<ToolLine item={item(name)} />);
      expect(html).toContain(`href="${url}"`);
      expect(html).toContain('>PR #138</a>');
      expect(html).toMatch(/<button[^>]*aria-expanded="false"/);
      const bodyId = html.match(/aria-controls="([^"]+)"/)![1];
      expect(html).toContain(`id="${bodyId}" hidden=""`);
      expect(html).toMatch(/<\/button><span class="tool-subject"><a /);
      const link = rendered.find((element) => element.type === 'a')!;
      expect(String(link.props.className).split(' ')).not.toContain('tool-subject');
      for (const button of html.matchAll(/<button\b[^>]*>(.*?)<\/button>/g))
        expect(button[1]).not.toMatch(/<(?:a|button)\b/);
      expect(html).not.toContain('<summary');
    },
  );

  it.each(['pending', 'running', 'complete', 'resolved'] as const)(
    'opens the exact source URL without propagating a disclosure click while %s',
    async (state) => {
      renderToStaticMarkup(<ToolLine item={{ ...item('watch_pr'), state }} />);
      const link = rendered.find((element) => element.type === 'a')!;
      const event = {
        preventDefault: vi.fn(),
        stopPropagation: vi.fn(),
      };
      const onClick = link.props.onClick as (event: MouseEvent<HTMLAnchorElement>) => void;
      onClick(event as unknown as MouseEvent<HTMLAnchorElement>);
      await Promise.resolve();
      expect(event.preventDefault).toHaveBeenCalledOnce();
      expect(event.stopPropagation).toHaveBeenCalledOnce();
      expect(openUrl).toHaveBeenCalledExactlyOnceWith(url);
    },
  );

  it('preserves inherited PR references inside opened work', () => {
    const html = renderToStaticMarkup(
      <WorkContent
        run={{
          kind: 'work',
          id: 'work',
          items: [item('pr_status')],
          continuing: false,
          compactionsBefore: 0,
        }}
      />,
    );
    expect(html).toContain(`href="${url}"`);
    expect(html).toContain('aria-expanded="false"');
  });

  it.each([
    [{ url }, undefined],
    [JSON.stringify({ url }), undefined],
    [`{"url":"${url}`, undefined],
    [{}, JSON.stringify({ pr: { url } })],
    [{ url: null }, JSON.stringify({ url })],
  ])(
    'uses structured arguments or the resolved result, not current PR ownership',
    (args, output) => {
      const html = renderToStaticMarkup(<ToolLine item={item('pr_status', args, output)} />);
      expect(html).toContain(`href="${url}"`);
    },
  );

  it('prefers the requested PR and retains check names beside the PR link', () => {
    const html = renderToStaticMarkup(
      <ToolLine
        item={item('pr_check_log', { url, check: 'lint' }, JSON.stringify({ url: `${url}0` }))}
      />,
    );
    expect(html).toContain(`href="${url}"`);
    expect(html).toContain('>lint</span>');
    expect(html).not.toContain(`href="${url}0"`);
  });

  it.each([
    [{}, undefined],
    [{}, 'PR result failed'],
    [{}, 'null'],
    [{ url: 'javascript:alert(1)' }, undefined],
    [{ url: 'file:///source/project/pull/138' }, undefined],
    [{ url: 'https://github.com/source/project/pull/' }, undefined],
    [{ url: 'https://github.com/source/project/issues/138' }, undefined],
  ])('does not invent links from missing or malformed PR data', (args, output) => {
    const html = renderToStaticMarkup(<ToolLine item={item('watch_pr', args, output)} />);
    expect(html).not.toContain('<a ');
    expect(html).toContain('<summary');
  });

  it('does not treat arbitrary tool URL fields as PR operations', () => {
    const html = renderToStaticMarkup(<ToolLine item={item('future_tool')} />);
    expect(html).not.toContain('<a ');
  });
});
