// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import type { Components } from 'react-markdown';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { Files, type FileAccess } from '../src/hooks';

const rendered = vi.hoisted(() => [] as Components[]);
vi.mock('hast-util-to-jsx-runtime', async (original) => {
  const actual = await original<typeof import('hast-util-to-jsx-runtime')>();
  return {
    ...actual,
    toJsxRuntime: (
      tree: Parameters<typeof actual.toJsxRuntime>[0],
      options: Parameters<typeof actual.toJsxRuntime>[1],
    ) => {
      if (options.components) rendered.push(options.components as Components);
      return actual.toJsxRuntime(tree, options);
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
        markdown: '![Own temporary folder]($env:TMPDIR/shot.png)',
        expectedPath: '$env:TMPDIR/shot.png',
        cwd: String.raw`C:\repo`,
      },
      {
        markdown: String.raw`![Own folder, punctuation]($env:TMPDIR\_out\.plots\shot.png)`,
        expectedPath: String.raw`$env:TMPDIR\_out\.plots\shot.png`,
        cwd: String.raw`C:\repo`,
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

  it('wraps multiple standalone images in one paragraph into a side-by-side gallery', () => {
    const cases = [
      '![iOS](ios.png) ![Android](android.png)',
      '![iOS](ios.png)\n![Android](android.png)',
      '![iOS](ios.png)  \n![Android](android.png)',
      '![iOS](ios.png)\n![Android](android.png)\n![Web](web.png)',
      '[![iOS](ios.png)](https://example.com/ios) [![Android](android.png)](https://example.com/android)',
    ];
    for (const breaks of [false, true]) {
      for (const markdown of cases) {
        const container = document.createElement('div');
        container.innerHTML = renderToStaticMarkup(<Markdown text={markdown} breaks={breaks} />);
        const galleries = container.querySelectorAll('.markdown-image-gallery');
        expect(galleries, `${markdown} (breaks=${breaks})`).toHaveLength(1);
        const expectedCount = markdown.includes('web.png') ? 3 : 2;
        expect(galleries[0].querySelectorAll(':scope > .image-preview')).toHaveLength(
          expectedCount,
        );
        // Separating whitespace and <br> elements are stripped so only image previews are flex items.
        expect(galleries[0].querySelector('br')).toBeNull();
        expect(galleries[0].children).toHaveLength(expectedCount);
      }
    }
  });

  it('groups consecutive image-only paragraphs in Markdown, DocumentMarkdown trees, and streaming', () => {
    const cases = [
      {
        name: 'two paragraphs separated by blank line',
        markdown: '![iOS](ios.png)\n\n![Android](android.png)',
        count: 2,
      },
      {
        name: 'three paragraphs including a multi-image paragraph',
        markdown: '![iOS](ios.png)\n\n![Android](android.png) ![Web](web.png)\n\n![macOS](mac.png)',
        count: 4,
      },
      {
        name: 'reference-style images across consecutive paragraphs',
        markdown: '![iOS][ios]\n\n![Android][android]\n\n[ios]: ios.png\n[android]: android.png',
        count: 2,
      },
      {
        name: 'consecutive image paragraphs inside a blockquote',
        markdown: '> ![iOS](ios.png)\n>\n> ![Android](android.png)',
        count: 2,
      },
      {
        name: 'consecutive image paragraphs inside a list item',
        markdown: '- Screenshots:\n\n  ![iOS](ios.png)\n\n  ![Android](android.png)',
        count: 2,
      },
      {
        name: 'multiple images inside a tight list item',
        markdown: '- ![iOS](ios.png) ![Android](android.png)',
        count: 2,
      },
      {
        name: 'multiple images inside a task list item',
        markdown: '- [x] ![iOS](ios.png) ![Android](android.png)',
        count: 2,
      },
    ];
    for (const entry of cases) {
      const staticEl = document.createElement('div');
      staticEl.innerHTML = renderToStaticMarkup(<Markdown text={entry.markdown} />);
      const treeEl = document.createElement('div');
      treeEl.innerHTML = renderToStaticMarkup(
        <Markdown text={entry.markdown} tree={parseMarkdownTree(entry.markdown)} />,
      );
      const streamEl = document.createElement('div');
      streamEl.innerHTML = renderToStaticMarkup(<Markdown text={entry.markdown} streaming />);

      for (const [label, el] of [
        ['Markdown', staticEl],
        ['DocumentMarkdown tree', treeEl],
        ['StreamingMarkdown', streamEl],
      ] as const) {
        const galleries = el.querySelectorAll('.markdown-image-gallery');
        expect(galleries, `${entry.name} (${label})`).toHaveLength(1);
        expect(galleries[0].querySelectorAll(':scope > .image-preview')).toHaveLength(entry.count);
      }
    }
  });

  it('leaves single standalone images and prose-mixed paragraphs unchanged', () => {
    const cases = [
      '![Solo](solo.png)',
      '[![Linked solo](solo.png)](https://example.com)',
      'See ![iOS](ios.png) and ![Android](android.png) together.',
      '![iOS](ios.png)\nCaption underneath.',
      'Lead text\n![iOS](ios.png)\n![Android](android.png)',
      '![Unresolved][missing1]\n\n![Unresolved][missing2]',
    ];
    for (const markdown of cases) {
      const container = document.createElement('div');
      container.innerHTML = renderToStaticMarkup(<Markdown text={markdown} />);
      expect(container.querySelector('.markdown-image-gallery'), markdown).toBeNull();
      expect(container.querySelector('p'), markdown).not.toBeNull();
    }
  });

  it('keeps images separated when non-image blocks sit between them', () => {
    const separators = [
      '### Next platform',
      'Some explanatory prose.',
      '- A bullet item',
      '```ts\nconst x = 1;\n```',
      '---',
    ];
    for (const separator of separators) {
      const markdown = `![iOS](ios.png)\n\n${separator}\n\n![Android](android.png)`;
      const container = document.createElement('div');
      container.innerHTML = renderToStaticMarkup(<Markdown text={markdown} />);
      expect(container.querySelector('.markdown-image-gallery'), separator).toBeNull();
      expect(container.querySelectorAll('.image-preview')).toHaveLength(2);
    }
  });

  it('applies flex-wrap layout rules and preserves lightbox navigation across gallery images', async () => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    vi.stubGlobal(
      'ResizeObserver',
      class {
        observe() {}
        disconnect() {}
      },
    );
    HTMLDialogElement.prototype.showModal = function (this: HTMLDialogElement) {
      this.setAttribute('open', '');
    };
    HTMLDialogElement.prototype.close = function (this: HTMLDialogElement) {
      this.removeAttribute('open');
    };
    const style = document.createElement('style');
    style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
    document.head.append(style);

    const readImage = vi.fn<FileAccess['readImage']>(async (path) => ({
      path,
      url: `data:image/png;base64,${btoa(path)}`,
    }));
    const container = document.createElement('div');
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () =>
        root.render(
          <Files.Provider value={{ local: true, readImage }}>
            <div data-image-gallery="">
              <Markdown text={'![iOS](/tmp/ios.png)\n\n![Android](/tmp/android.png)'} host={null} />
            </div>
          </Files.Provider>,
        ),
      );
      const gallery = container.querySelector<HTMLElement>('.markdown-image-gallery')!;
      expect(gallery).not.toBeNull();
      const galleryStyle = getComputedStyle(gallery);
      expect(galleryStyle.display).toBe('flex');
      expect(galleryStyle.flexWrap).toBe('wrap');
      expect(galleryStyle.alignItems).toBe('flex-start');

      const previews = [...gallery.querySelectorAll<HTMLElement>(':scope > .image-preview')];
      expect(previews).toHaveLength(2);
      expect(getComputedStyle(previews[0]).maxWidth).toBe('100%');
      expect(getComputedStyle(previews[0]).minWidth).toBe('0px');

      // Clicking the first image opens the lightbox and ArrowRight steps to its side-by-side sibling.
      await act(async () => previews[0].querySelector<HTMLElement>('.image-thumbnail')!.click());
      const dialog = document.querySelector<HTMLDialogElement>('dialog.image-lightbox[open]')!;
      expect(dialog).not.toBeNull();
      expect(dialog.getAttribute('aria-label')).toBe('iOS');
      await act(async () => {
        dialog.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
      });
      expect(dialog.getAttribute('aria-label')).toBe('Android');
    } finally {
      await act(async () => root.unmount());
      container.remove();
      style.remove();
    }
  });
});
