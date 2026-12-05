// @vitest-environment jsdom
import { renderToStaticMarkup } from 'react-dom/server';
import type { Components } from 'react-markdown';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const rendered = vi.hoisted(() => [] as Components[]);
vi.mock('react-markdown', async (original) => {
  const actual = await original<typeof import('react-markdown')>();
  return {
    ...actual,
    default: (props: Parameters<typeof actual.default>[0]) => {
      rendered.push(props.components!);
      return actual.default(props);
    },
  };
});

const { Markdown } = await import('../src/Markdown');
const { markdownUrl } = await import('../src/markdownTree');

beforeEach(() => {
  rendered.length = 0;
});

it('leaves branch-shaped code alone while linking explicit paths and file references', () => {
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <Markdown
      text={
        'Implemented in the dedicated worktree on `fix/admin-rollout-replica-moves`.\n\n`src/main.rs` `./directory` [directory](relative/directory)'
      }
      cwd="/repo"
    />,
  );
  expect(container.querySelector('p code')?.parentElement?.tagName).toBe('P');
  expect(
    [...container.querySelectorAll('a.file-reference')].map((link) => link.getAttribute('href')),
  ).toEqual(['src/main.rs', './directory', 'relative/directory']);
});

describe('Markdown images', () => {
  it('lets every previewable image data URL through as a source and nothing else', () => {
    for (const kind of ['png', 'jpeg', 'gif', 'webp', 'svg+xml']) {
      const url = `data:image/${kind};base64,AAAA`;
      expect(markdownUrl(url, 'src')).toBe(url);
      expect(markdownUrl(url, 'href')).toBe('');
      const container = document.createElement('div');
      container.innerHTML = renderToStaticMarkup(<Markdown text={`![chart](${url})`} />);
      expect(container.querySelector('.image-preview')).not.toBeNull();
      expect(container.querySelector('.image-error')).toBeNull();
    }
    expect(markdownUrl('data:text/html;base64,AAAA', 'src')).toBe('');
  });

  it('keeps image and link renderer types stable while surrounding text streams', () => {
    const image = '![Chart](chart.png) [![Linked](chart.png)](chart.png)';
    renderToStaticMarkup(<Markdown text={`${image}\n\nWriting`} cwd="/repo" />);
    renderToStaticMarkup(<Markdown text={`${image}\n\nWriting more`} cwd="/repo" />);
    expect(rendered).toHaveLength(2);
    for (const tag of ['img', 'a', 'code'] as const)
      expect(rendered[1][tag]).toBe(rendered[0][tag]);
  });
});
