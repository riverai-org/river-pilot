// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Markdown } from '../src/Markdown';
import { copyText } from '../src/clipboard';
import { parseMarkdownTree } from '../src/markdownTree';

vi.mock('../src/clipboard', () => ({ copyText: vi.fn().mockResolvedValue(undefined) }));

let container: HTMLDivElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

type Surface = 'desktop' | 'document';
async function render(text: string, surface: Surface = 'desktop') {
  // Worker replies are structured clones, not the synchronous processor's objects.
  const tree = surface === 'document' ? structuredClone(parseMarkdownTree(text)) : undefined;
  await act(async () => root.render(<Markdown text={text} tree={tree} />));
  await act(async () => vi.dynamicImportSettled());
}

function visibleMath() {
  return [...container.querySelectorAll('math')].filter(
    (math) => !math.closest('[hidden]') && math.textContent,
  );
}

it('renders inline math as MathML inside the paragraph', async () => {
  await render('Energy is $E = mc^2$ here.');
  const [math] = visibleMath();
  expect(math.closest('p')).not.toBeNull();
  expect(math.getAttribute('display')).not.toBe('block');
  expect(math.querySelector('msup')).not.toBeNull();
  expect(container.querySelector('p')!.textContent).toContain('Energy is');
});

it.each([
  ['dollar block', '$$\n\\frac{a}{b}\n$$', '\\frac{a}{b}'],
  ['math fence', '```math\n\\frac{a}{b}\n```', '\\frac{a}{b}\n'],
])('renders a %s as display math and copies its source', async (_, text, source) => {
  await render(text);
  const [math] = visibleMath();
  expect(math.getAttribute('display')).toBe('block');
  expect(math.querySelector('mfrac')).not.toBeNull();
  expect(container.querySelector('pre')).toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('.copy-code')!.click());
  expect(copyText).toHaveBeenCalledWith(source);
});

it.each([
  ['prices', 'It costs $5 and $10 per run.'],
  ['shell variables', 'Set $HOME or $PATH first.'],
  ['spaced dollars', 'Between $ x $ and more.'],
  ['code spans', 'Run `echo $x$` now.'],
])('leaves %s as text', async (_, text) => {
  await render(text);
  expect(container.querySelector('math')).toBeNull();
  expect(container.textContent).toContain(text.replace(/`/g, ''));
});

it.each([
  ['formatting inside a rejected span', 'Pay $5 for **basic** and $10 for pro.', 'strong', 0],
  ['math after a literal dollar', 'A literal $ followed by $x$.', 'p', 1],
  ['math after a price', 'Pay $5 for $x$.', 'p', 1],
  ['an escaped dollar inside math', 'Escaped $a\\$b$ here.', 'p', 1],
])('keeps %s', async (_, text, selector, count) => {
  await render(text);
  expect(container.querySelector(selector)).not.toBeNull();
  expect(visibleMath()).toHaveLength(count);
});

it('shows malformed TeX as source instead of failing the message', async () => {
  await render('Broken $\\frac{a$ and fine $y$.');
  expect(container.textContent).toContain('\\frac{a');
  expect(visibleMath()).toHaveLength(1);
  expect(container.querySelector('[role="alert"]')).toBeNull();
});

describe.each<Surface>(['desktop', 'document'])('%s math', (surface) => {
  it.each([
    ['same-line dollars', '$$\\frac{a}{b}$$'],
    ['dollar block', '$$\n\\frac{a}{b}\n$$'],
    ['math fence', '```math\n\\frac{a}{b}\n```'],
    ['bracket display within prose', 'Before \\[\\frac{a}{b}\\] after.'],
  ])('renders %s in display mode', async (_, text) => {
    await render(text, surface);
    const [math] = visibleMath();
    expect(math?.getAttribute('display')).toBe('block');
    expect(math.querySelector('mfrac')).not.toBeNull();
  });

  it.each([
    ['unary negative', '- x + y', true],
    ['blockquote-like comparison', '> x + y', true],
    ['heading-like invalid TeX', '# x + y', false],
    ['blank lines', '\\begin{aligned}\n- x &= y \\\\\n\n> z &= w\n\\end{aligned}', true],
  ])('keeps %s inside a standalone display block', async (_, source, valid) => {
    await render(`Before.\n\\[\n${source}\n\\]\nAfter **math**.`, surface);
    expect(container.querySelector('ul, ol, blockquote, h1')).toBeNull();
    expect(container.querySelector('strong')?.textContent).toBe('math');
    if (valid) {
      const math = visibleMath();
      expect(math).toHaveLength(1);
      expect(math[0].getAttribute('display')).toBe('block');
      expect(math[0].querySelector('annotation')?.textContent).toBe(source);
    } else {
      expect(container.querySelector('.katex-error')?.textContent).toBe(source);
    }
  });

  it('recognizes TeX delimiters and retains their TeX contents', async () => {
    await render(
      String.raw`Inline \(\frac{a_1}{b^2}\) and $x$.

\[
\begin{aligned}
a &= b \\
c &= d
\end{aligned}
\]

Afterward.`,
      surface,
    );
    const math = visibleMath();
    expect(math.map((element) => element.getAttribute('display'))).toEqual([null, null, 'block']);
    expect(math[0].querySelector('mfrac msub')).not.toBeNull();
    expect(math[2].querySelectorAll('mtable mtr')).toHaveLength(2);
    expect(math[2].querySelector('annotation')?.textContent).toContain(String.raw`b \\`);
    expect(container.lastElementChild?.textContent).toBe('Afterward.');
  });

  it('keeps code, escaped delimiters, currency and shell variables literal', async () => {
    const code = String.raw`\(x\) \[y\] $z$`;
    await render(
      `\`${code}\`\n\n\`\`\`text\n${code}\n\`\`\`\n\n` +
        String.raw`Escaped \\(x\\) and \\[y\\]. Prices $5 and $10. Set $HOME or $PATH.`,
      surface,
    );
    expect(visibleMath()).toHaveLength(0);
    expect([...container.querySelectorAll('code')].map((element) => element.textContent)).toEqual([
      code,
      `${code}\n`,
    ]);
    expect(container.textContent).toContain('$5 and $10');
    expect(container.textContent).toContain('$HOME or $PATH');
  });

  it('renders a display block while its closing fence streams in', async () => {
    for (const ending of ['', '\n', '\n\\]', '\n\\]\nAfter **math**.']) {
      await render(`Before.\n\\[\n- x + y${ending}`, surface);
      const [math] = visibleMath();
      expect(visibleMath()).toHaveLength(1);
      expect(math.getAttribute('display')).toBe('block');
      expect(math.querySelector('annotation')?.textContent).toBe('- x + y');
      expect(container.querySelector('ul, ol')).toBeNull();
      expect(container.querySelector('strong')?.textContent).toBe(
        ending.endsWith('After **math**.') ? 'math' : undefined,
      );
    }
  });

  it('recovers from unmatched inline delimiters and malformed TeX without losing Markdown', async () => {
    await render(
      String.raw`Unclosed \(x and **bold**.

Mismatched \[y\) and *emphasis*.

Bad \(\frac{a\), good \(z^2\).`,
      surface,
    );
    expect(container.querySelector('strong')).not.toBeNull();
    expect(container.querySelector('em')).not.toBeNull();
    expect(container.textContent).toContain(String.raw`\frac{a`);
    expect(visibleMath()).toHaveLength(1);
    expect(visibleMath()[0].querySelector('msup')).not.toBeNull();
    expect(container.querySelector('[role="alert"]')).toBeNull();
  });

  it('does not trust TeX links, HTML attributes or external images', async () => {
    await render(
      String.raw`$\href{javascript:alert(1)}{click}$

$\includegraphics{https://example.com/tracker.png}$

$\htmlClass{injected}{x}$

$\text{<img src=x onerror=alert(1)>}$`,
      surface,
    );
    expect(
      container.querySelector('a, img, script, .injected, [onerror], [href], [src]'),
    ).toBeNull();
    expect(container.textContent).toContain('<img src=x onerror=alert(1)>');
  });

  it('bounds macro expansion and requested layout size per expression', async () => {
    await render(String.raw`$\def\a{\a}\a$ then $x$ and $\rule{1000em}{1000em}$`, surface);
    expect(container.querySelector('.katex-error')?.textContent).toContain(
      String.raw`\def\a{\a}\a`,
    );
    expect(visibleMath()).toHaveLength(2);
    const space = container.querySelector('mspace[mathbackground]');
    expect(space?.getAttribute('width')).toBe('20em');
    expect(space?.getAttribute('height')).toBe('20em');
  });
});
