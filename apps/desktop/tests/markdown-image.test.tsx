// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import type { Components } from 'react-markdown';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { Files, type FileAccess } from '../src/hooks';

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
const { markdownUrl, parseMarkdownTree } = await import('../src/markdownTree');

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

  it('loads inline Markdown images from local Windows drive paths, file URLs, and punctuation-prefixed directories', async () => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      path,
      url: 'data:image/png;base64,AAAA',
    }));
    const cases: Array<{
      markdown: string;
      expectedPath: string;
      cwd?: string;
      host?: string | null;
    }> = [
      {
        markdown: String.raw`![Normal unmaximized window with File menu open](C:\Users\ada\AppData\Local\Temp\rp-win-real-menu.png)`,
        expectedPath: String.raw`C:\Users\ada\AppData\Local\Temp\rp-win-real-menu.png`,
        cwd: String.raw`C:\Users\ada\Documents\GitHub\repo`,
      },
      {
        markdown: String.raw`![No cwd](C:\Users\ada\AppData\Local\Temp\rp-win-live-edit-menu.png)`,
        expectedPath: String.raw`C:\Users\ada\AppData\Local\Temp\rp-win-live-edit-menu.png`,
      },
      {
        markdown: String.raw`![Punctuation dirs](C:\Users\ada\.river-pilot\_tmp\-out\shot.png)`,
        expectedPath: String.raw`C:\Users\ada\.river-pilot\_tmp\-out\shot.png`,
      },
      {
        markdown: String.raw`![Spaced](<C:\Users\My User\.config\shot.png>)`,
        expectedPath: String.raw`C:\Users\My User\.config\shot.png`,
      },
      {
        markdown: String.raw`![Double escaped](C:\\Users\\ada\\.config\\shot.png)`,
        expectedPath: String.raw`C:\Users\ada\.config\shot.png`,
      },
      {
        markdown: '![Forward slashes](C:/Users/ada/AppData/Local/Temp/shot.png)',
        expectedPath: 'C:/Users/ada/AppData/Local/Temp/shot.png',
      },
      {
        markdown: '![File URL](file:///C:/Users/ada/AppData/Local/Temp/shot.png)',
        expectedPath: 'C:/Users/ada/AppData/Local/Temp/shot.png',
      },
      {
        markdown: String.raw`![Relative Windows](.\_out\chart.png)`,
        expectedPath: String.raw`.\_out\chart.png`,
        cwd: String.raw`C:\repo`,
      },
      {
        markdown: String.raw`![Paren escaped](C:\Users\ada\dir\file\(1\).png)`,
        expectedPath: String.raw`C:\Users\ada\dir\file(1).png`,
      },
      {
        markdown:
          '![Reference image][winshot]\n\n' +
          String.raw`[winshot]: C:\Users\ada\.config\ref-shot.png`,
        expectedPath: String.raw`C:\Users\ada\.config\ref-shot.png`,
      },
      {
        markdown: String.raw`![Remote Windows peer](C:\Users\ada\shot.png)`,
        expectedPath: String.raw`C:\Users\ada\shot.png`,
        cwd: String.raw`C:\repo`,
        host: 'win-peer',
      },
      {
        markdown: String.raw`![Unix escaped](/tmp/a\_b.png)`,
        expectedPath: '/tmp/a_b.png',
      },
      {
        markdown: '![Home POSIX](~/Desktop/shot.png)',
        expectedPath: '~/Desktop/shot.png',
      },
      {
        markdown: String.raw`![Home Windows](~\.config\shot.png)`,
        expectedPath: String.raw`~\.config\shot.png`,
      },
      {
        markdown: '![macOS spaces](</Users/ada/Desktop/Screenshot 2026-04-12 at 10.30.45.png>)',
        expectedPath: '/Users/ada/Desktop/Screenshot 2026-04-12 at 10.30.45.png',
      },
      {
        markdown: '![POSIX file URL](file:///Users/ada/Desktop/Screenshot%201.png)',
        expectedPath: '/Users/ada/Desktop/Screenshot 1.png',
      },
    ];

    for (const entry of cases) {
      readImage.mockClear();
      const container = document.createElement('div');
      document.body.append(container);
      const root = createRoot(container);
      await act(async () =>
        root.render(
          <Files.Provider value={{ local: true, readImage }}>
            <Markdown text={entry.markdown} cwd={entry.cwd} host={entry.host ?? null} />
          </Files.Provider>,
        ),
      );
      expect(readImage).toHaveBeenCalledWith(
        entry.expectedPath,
        entry.cwd ?? '',
        entry.host ?? null,
      );
      expect(container.querySelector('.image-error')).toBeNull();
      expect(container.querySelector('img')?.getAttribute('src')).toBe(
        'data:image/png;base64,AAAA',
      );
      await act(async () => root.unmount());
      container.remove();
    }
  });

  it('keeps DocumentMarkdown parsed trees in parity for Windows image paths', async () => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const markdown = String.raw`![Shot](C:\Users\ada\.config\_tmp\rp-win-real-menu.png)`;
    const tree = parseMarkdownTree(markdown);
    const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      path,
      url: 'data:image/png;base64,AAAA',
    }));
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    await act(async () =>
      root.render(
        <Files.Provider value={{ local: true, readImage }}>
          <Markdown text={markdown} tree={tree} host={null} />
        </Files.Provider>,
      ),
    );
    expect(readImage).toHaveBeenCalledWith(
      String.raw`C:\Users\ada\.config\_tmp\rp-win-real-menu.png`,
      '',
      null,
    );
    expect(container.querySelector('.image-error')).toBeNull();
    expect(container.querySelector('img')?.getAttribute('src')).toBe('data:image/png;base64,AAAA');
    await act(async () => root.unmount());
    container.remove();
  });
});
