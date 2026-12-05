// @vitest-environment jsdom
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it } from 'vitest';
import { Markdown } from '../src/Markdown';
import { parseMarkdownTree } from '../src/markdownTree';

it.each([
  '# Title\n\nA paragraph with **bold**, *emphasis*, ~~removed~~ and `inline` code.',
  '- [x] Done\n- [ ] Pending\n\n1. First\n   - Nested\n\n> Quoted\n\n---',
  '| Left | Right |\n| :--- | ---: |\n| One | Two |',
  '[Later definition][file]\n\n## Section\n\n[file]: src/main.rs#L3',
  'A footnote[^note].\n\n[^note]: Footnote **body**.',
  '[Local](file:///tmp/plan.md) [Web](https://example.com) <mail@example.com>\n\n`src/main.rs`',
  '```ts\nconst value = "hello";\n```\n\n```mermaid\ngraph TD; A-->B;\n```',
  '```\n```\n\n``multi\nline`` and `inline` code.\n\n    indented\n    block',
  '![Image](diagram.png) [![Linked](diagram.png)](diagram.png)',
  '<script>alert(1)</script>\n\n<strong>Literal HTML</strong>\n\n[Bad](javascript:alert%281%29)',
  '![Bad](data:image/svg+xml;base64,PHN2Zz4=) ![OK](data:image/png;base64,aGVsbG8=)',
  'Pay $5 for **basic** and $10 for pro. A literal $ then $x$.',
  'Ends at 18:53 UTC, after 2026-11-06T18:23:00Z, not `19:00 UTC` or [20:00Z](https://x.y).',
  'Inline $E = mc^2$, prices $5 and $10, `$x$`.\n\n$$\n\\frac{a}{b}\n$$\n\n```math\nx^2\n```',
  String.raw`Inline \(\frac{a}{b}\) and display \[x^2\] or $$y^2$$ inside a paragraph.`,
  '| Math | Code |\n| --- | --- |\n| \\[x_1\\] | `\\(x\\)` |',
  'Before.\n\\[\n- x + y\n\\]\nAfter **math**.',
  '\\[\n> x + y\n\\]\n\n\\[\n# x + y\n\\]',
  String.raw`\[
\begin{aligned}
a &= b \\
c &= d
\end{aligned}
\]

Escaped \\(x\\), unclosed \(y and **bold**.`,
])(
  'renders worker-parsed Markdown with the same semantics and safety as synchronous Markdown: %s',
  (text) => {
    const synchronous = renderToStaticMarkup(<Markdown text={text} cwd="/repo" />);
    const parsed = renderToStaticMarkup(
      <Markdown text={text} tree={parseMarkdownTree(text)} cwd="/repo" />,
    );
    expect(parsed).toBe(synchronous);
    const container = document.createElement('div');
    container.innerHTML = parsed;
    expect(container.querySelector('script')).toBeNull();
    expect(container.querySelector('[href^="javascript:"]')).toBeNull();
    expect(container.querySelector('[onerror]')).toBeNull();
  },
);
