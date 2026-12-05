import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { Markdown } from '../src/Markdown';

describe('Markdown code blocks', () => {
  it('adds one copy control per fenced or indented block, not inline code', () => {
    const html = renderToStaticMarkup(
      createElement(Markdown, {
        text: 'Inline `value`.\n\n```python\nprint("<hello>")\n```\n\n    indented\n',
      }),
    );
    expect(html.match(/aria-label="Copy code"/g)).toHaveLength(2);
    expect(html).toContain('<p>Inline <code>value</code>.</p>');
    expect(html).toContain('<code class="language-python">');
    expect(html).toContain('&lt;hello&gt;');
    for (const pre of html.match(/<pre[^>]*>[\s\S]*?<\/pre>/g) ?? []) {
      expect(pre).not.toContain('<button');
    }
  });

  it('preserves local file links and makes inline paths clickable, not fenced paths', () => {
    const html = renderToStaticMarkup(
      createElement(Markdown, {
        text: '[source](file:///tmp/main.rs#L12) and `src/main.rs:12`.\n\n```\nsrc/main.rs\n```',
      }),
    );
    expect(html).toContain('href="file:///tmp/main.rs#L12"');
    expect(html).toContain('href="src/main.rs:12"');
    expect(html.match(/class="file-reference"/g)).toHaveLength(2);
    expect(html).toContain('<code>src/main.rs\n</code>');
  });

  it('leaves dotted numbers and URI-style identifiers in inline code as code', () => {
    const html = renderToStaticMarkup(
      createElement(Markdown, {
        text: 'GRACE (`2612.02058`, `arXiv:2510.13786v2`, `doi:10.1000/182`, `doi:10.48550/arXiv.2510.13786`, `papers/2510.13786v2`) beats `v1.2.3` on `docs/notes.md`.',
      }),
    );
    expect(html.match(/class="file-reference"/g)).toHaveLength(1);
    expect(html).toContain('<code>2612.02058</code>');
    expect(html).toContain('<code>arXiv:2510.13786v2</code>');
    expect(html).toContain('<code>doi:10.1000/182</code>');
    expect(html).toContain('<code>doi:10.48550/arXiv.2510.13786</code>');
    expect(html).toContain('<code>papers/2510.13786v2</code>');
  });

  it('uses chips for local links but not web links, and image links do not wrap preview controls', () => {
    const html = renderToStaticMarkup(
      createElement(Markdown, {
        text: '[Screenshot](screenshots/a%20b.jpeg) [Web](https://example.com) [![Preview](screenshots/a%20b.jpeg)](screenshots/a%20b.jpeg)',
        cwd: '/project',
      }),
    );
    expect(html.match(/class="file-reference"/g)).toHaveLength(1);
    expect(html).toContain('href="https://example.com"');
    expect(html.match(/<a /g)).toHaveLength(2);
    expect(html).toContain('class="image-preview image-preview-inline"');
    expect(html).not.toContain('[Image:');
  });

  it('renders an unfinished streamed fence as a copyable block', () => {
    const html = renderToStaticMarkup(createElement(Markdown, { text: '```sh\nprintf hello' }));
    expect(html).toContain('aria-label="Copy code"');
    expect(html).toContain('<code class="language-sh">printf hello\n</code>');
  });
});
