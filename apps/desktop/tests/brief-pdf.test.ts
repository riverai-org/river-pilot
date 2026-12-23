// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { invoke } from '@tauri-apps/api/core';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { briefPdfPage, type PdfBrief } from '../src/briefPdf';
import { renderDiagram } from '../src/mermaidRenderer';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('../src/mermaidRenderer', () => ({ renderDiagram: vi.fn() }));
// The parser itself, without the worker jsdom does not have.
vi.mock('../src/markdownParser', async () => {
  const { parseMarkdownTree } = await import('../src/markdownTree');
  return { parseDocumentMarkdown: async (text: string) => parseMarkdownTree(text) };
});

const FIXTURES = join(import.meta.dirname, '../src-tauri/tests/fixtures');
const png = (name: string) =>
  `data:image/png;base64,${readFileSync(join(FIXTURES, `brief-pdf-${name}.png`), 'base64')}`;
const PNG = png('small');
const IMAGES: Record<string, string> = {
  '/home/sam/report/chart.png': PNG,
  'wide.png': png('wide'),
  'tall.png': png('tall'),
  'other.png': png('other'),
};
const readImage = vi.fn(async (src: string) => {
  if (src.startsWith('data:')) return src;
  const image = IMAGES[src];
  if (!image) throw new Error(`Reading ${src}: No such file or directory`);
  return image;
});

const brief = (text: string, more: Partial<PdfBrief> = {}): PdfBrief => ({
  kind: 'brief',
  title: 'Quarterly report',
  at: '2026-12-17T12:00:00',
  text,
  ...more,
});
const page = async (of: PdfBrief) =>
  new DOMParser().parseFromString(await briefPdfPage(of, readImage), 'text/html');

beforeEach(() => {
  readImage.mockClear();
  vi.mocked(invoke).mockImplementation(async (_command, args) => (args as { url: string }).url);
  // The runner's own language would change the date's words.
  vi.spyOn(Date.prototype, 'toLocaleDateString').mockReturnValue('December 17, 2026');
});
afterEach(() => vi.restoreAllMocks());

it('opens with the title and the date, and does not say the title twice', async () => {
  const titled = await page(brief('First words.'));
  expect(titled.title).toBe('Quarterly report');
  expect(titled.querySelector('header')!.textContent).toBe('Quarterly reportDecember 17, 2026');
  const own = await page(brief('# Quarterly report\n\nFirst words.'));
  expect([...own.querySelectorAll('h1')].map((h) => h.textContent)).toEqual(['Quarterly report']);
});

it('keeps links that work anywhere, and only the text of links into River Pilot or this computer', async () => {
  const doc = await page(
    brief(
      [
        '[web](https://example.com/a?b=c) [mail](mailto:a@example.com) [below](#next-steps)',
        '[file](/home/sam/secret.rs#L3) [thread](thread:0a5f2c1e-0000-4000-8000-000000000001)',
        '[plan](plan:0a5f2c1e-0000-4000-8000-000000000002) [nowhere](#missing) [odd](#%)',
        '',
        '## Next steps',
      ].join('\n'),
    ),
  );
  expect([...doc.querySelectorAll('a[href]')].map((a) => a.getAttribute('href'))).toEqual([
    'https://example.com/a?b=c',
    'mailto:a@example.com',
    '#next-steps',
  ]);
  expect(doc.querySelector('h2')!.id).toBe('next-steps');
  expect(doc.body.textContent).toContain('file thread');
  const html = doc.documentElement.outerHTML;
  expect(html).not.toContain('/home/sam');
  expect(html).not.toContain('0a5f2c1e');
});

it('puts each image in the page without its hidden data, and a note where one cannot be read', async () => {
  vi.mocked(invoke).mockResolvedValue('data:image/png;base64,Y2xlYW4=');
  const doc = await page(
    brief(
      '![Sales](/home/sam/report/chart.png)\n\n![Costs by month](/home/sam/gone.png)\n\n![](gone.png)\n\n![Demo](demo.mp4)',
    ),
  );
  expect(invoke).toHaveBeenCalledExactlyOnceWith('clean_image', { url: PNG });
  expect([...doc.querySelectorAll('img')].map((image) => image.src)).toEqual([
    'data:image/png;base64,Y2xlYW4=',
  ]);
  expect([...doc.querySelectorAll('.pdf-note')].map((note) => note.textContent)).toEqual([
    '[Image not included: Costs by month]',
    '[Image not included]',
    '[Video not included: Demo]',
  ]);
  expect(doc.documentElement.outerHTML).not.toContain('/home/sam');
});

it('leaves out an image whose hidden data cannot be removed', async () => {
  vi.mocked(invoke).mockRejectedValue('Preparing an image for the PDF: truncated');
  const doc = await page(brief('![Sales](/home/sam/report/chart.png)'));
  expect(doc.querySelector('img')).toBeNull();
  expect(doc.body.textContent).toContain('[Image not included: Sales]');
});

it('cleans every photo an HTML brief shows, and leaves its drawings as they are', async () => {
  vi.mocked(invoke).mockResolvedValue('data:image/jpeg;base64,Y2xlYW4=');
  const drawing = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='100%'/%3E";
  const photo = 'data:image/jpeg;base64,cGhvdG8=';
  const doc = await page(
    brief('', {
      html: `<!DOCTYPE html><html><body><img class="diagram" src="${photo}"><img src="${drawing}"></body></html>`,
    }),
  );
  expect([...doc.querySelectorAll('img')].map((image) => image.getAttribute('src'))).toEqual([
    'data:image/jpeg;base64,Y2xlYW4=',
    drawing,
  ]);
});

it('says a title once when a picture follows it, and keeps a diagram with its heading', async () => {
  const doc = await page(brief('# Quarterly report\n\n![a](wide.png)'));
  expect(doc.querySelectorAll('h1')).toHaveLength(1);
  vi.mocked(renderDiagram).mockResolvedValueOnce('<svg xmlns="http://www.w3.org/2000/svg"/>');
  const drawn = await page(brief('## Flow\n\n```mermaid\ngraph LR; a-->b\n```'));
  expect([...drawn.querySelector('.keep')!.children].map((child) => child.localName)).toEqual([
    'h2',
    'p',
  ]);
});

it('keeps a heading on the page of the image under it', async () => {
  const doc = await page(
    brief('## Charts\n\n### Sales\n\n![a](wide.png)\n\n![b](tall.png)\n\nText'),
  );
  const keep = doc.querySelector('.keep')!;
  expect([...keep.children].map((child) => child.localName)).toEqual(['h2', 'h3', 'p']);
  expect(keep.querySelectorAll('img')).toHaveLength(1);
  expect(doc.querySelectorAll('img')).toHaveLength(2);
});

it('reads right-to-left text from the right', async () => {
  const doc = await page(brief('هذه فقرة\n\n- بند\n\n| أ | ب |\n|---|---|\n| ١ | ٢ |'));
  expect(
    ['p:not(header p)', 'ul', 'table'].map((name) => doc.querySelector(name)!.getAttribute('dir')),
  ).toEqual(['auto', 'auto', 'auto']);
  expect(doc.querySelector('li')!.hasAttribute('dir')).toBe(false);
});

it('colors code, draws math, and marks tasks', async () => {
  const doc = await page(
    brief(
      '```ts\nconst answer = 42;\n```\n\nSum: \\(x^2\\)\n\n$$\ny^2\n$$\n\n- [x] done\n- [ ] open',
    ),
  );
  expect(doc.querySelector('pre .tok-keyword')!.textContent).toBe('const');
  expect(doc.querySelector('pre')!.textContent).toBe('const answer = 42;\n');
  expect(doc.querySelectorAll('math')).toHaveLength(2);
  expect(doc.querySelector('pre math')).toBeNull();
  expect([...doc.querySelectorAll('.task-mark')].map((mark) => mark.textContent!.trim())).toEqual([
    '✓',
    '',
  ]);
});

it('draws a diagram, and shows the source of one it cannot draw', async () => {
  vi.mocked(renderDiagram).mockResolvedValueOnce('<svg xmlns="http://www.w3.org/2000/svg"/>');
  vi.mocked(renderDiagram).mockRejectedValueOnce(new Error('Parse error'));
  const doc = await page(
    brief('```mermaid\ngraph LR; a-->b\n```\n\n```mermaid\nnot a diagram\n```'),
  );
  expect(renderDiagram).toHaveBeenCalledWith('graph LR; a-->b\n', false, expect.anything());
  expect(doc.querySelector('img')!.src).toMatch(/^data:image\/svg\+xml/);
  expect([...doc.querySelectorAll('pre')].map((pre) => pre.textContent)).toEqual([
    'not a diagram\n',
  ]);
});

it('keeps an HTML brief’s own look, and nothing it could run or load', async () => {
  const doc = await page(
    brief('', {
      html: `<!DOCTYPE html><html><head><style>main { color: teal; }</style>
        <link rel="stylesheet" href="https://cdn.example.com/site.css"></head><body><main>
        <h1>Prefill</h1><img src="https://example.com/chart.png" alt="Latency">
        <img src="/home/sam/report/chart.png" alt="Local file">
        <img src="${PNG}" srcset="https://example.com/2x.png 2x" alt="Inside">
        <a href="https://example.com/">out</a> <a href="notes.html">beside</a>
        <map><area href="/home/sam/secret.rs" alt="area"></map><video poster="${PNG}"></video>
        <details><summary>More</summary>Folded</details>
        <script>document.body.textContent = 'ran';</script></main></body></html>`,
    }),
  );
  expect(doc.documentElement.dataset.theme).toBe('light');
  expect(doc.head.textContent).toContain('main { color: teal; }');
  expect(doc.querySelector('script, link, [srcset]')).toBeNull();
  expect([...doc.querySelectorAll('.pdf-note')].map((note) => note.textContent)).toEqual([
    '[Image not included: Latency]',
    '[Image not included: Local file]',
    '[Video not included]',
  ]);
  expect(doc.documentElement.outerHTML).not.toContain('/home/sam');
  // The reader shows no local file in an HTML brief, so neither does its PDF.
  expect(readImage).not.toHaveBeenCalled();
  expect([...doc.querySelectorAll('img')].map((image) => image.alt)).toEqual(['Inside']);
  expect([...doc.querySelectorAll('a[href]')].map((a) => a.textContent)).toEqual(['out']);
  expect(doc.querySelector('details')!.open).toBe(true);
  // The document's own heading is its title: River Pilot adds none.
  expect(doc.querySelectorAll('h1')).toHaveLength(1);
});

const PROSE =
  'The quick brown fox jumps over the lazy dog while the committee reads the report and writes a careful answer. ';

/** One brief with everything a page break or a print engine could get wrong. */
const EVERYTHING = [
  'See [the far section](#section-12), [the source](https://example.com/report?a=b) and [the code](/home/sam/src/main.rs).',
  'Кириллица, Ελληνικά, 中文文本, 日本語, 한국어, 😀 🚀.',
  'هذه فقرة باللغة العربية مع أرقام 123.',
  ...Array.from({ length: 14 }, (_, i) => `## Section ${i + 1}\n\n${PROSE.repeat(3 + (i % 4))}`),
  '## Wide table',
  [
    `| ${Array.from({ length: 12 }, (_, i) => `Column ${i + 1}`).join(' | ')} |`,
    `|${'---|'.repeat(12)}`,
    ...Array.from(
      { length: 40 },
      (_, row) => `| ${Array.from({ length: 12 }, (_, i) => `r${row}c${i + 1}`).join(' | ')} |`,
    ),
  ].join('\n'),
  '## Long code',
  `\`\`\`ts\n${Array.from({ length: 80 }, (_, i) => `const line${i} = compute(${'argument, '.repeat(i % 7 ? 2 : 24)}end${i});`).join('\n')}\n\`\`\``,
  '## Pictures',
  '![Wide](wide.png)\n\n![Tall](tall.png)\n\n![Other](other.png)\n\n![Small](/home/sam/report/chart.png)\n\n![Lost chart](/home/sam/gone.png)',
  'The end.',
].join('\n\n');

/** An HTML brief whose own styles could cost it a link or a picture. */
const STYLED = `<!DOCTYPE html><html><head><style>
  .button { background: teal; color: white; padding: 4px 10px; border-radius: 6px; }
  .faded { opacity: 0.5; } .faded p { background: gold; }
  @media (prefers-color-scheme: dark) { h1::before { content: "Dark colors "; } }
  .blended { mix-blend-mode: multiply; } .shadow { filter: drop-shadow(2px 2px 2px gray); }
  .scroller { overflow-x: auto; width: 300px; } .scroller th { white-space: nowrap; }
</style></head><body><main>
  <h1>Styled brief</h1>
  <p><a href="https://example.com/plain">plain</a> <a class="button" href="https://example.com/button">button</a></p>
  <div class="faded"><p>Under</p><a href="https://example.com/faded">faded</a></div>
  <div class="blended"><a href="https://example.com/blended">blended</a></div>
  <div class="shadow"><a href="https://example.com/shadow">shadow</a></div>
  <a href="https://example.com/picture"><svg width="80" height="40"><rect width="80" height="40"/></svg></a>
  <div class="scroller"><table><tr>${Array.from({ length: 9 }, (_, i) => `<th>Heading ${i + 1}</th>`).join('')}</tr></table></div>
  <details><summary>More</summary><p>Folded away</p></details>
</main></body></html>`;

// `src-tauri/tests/brief_pdf.rs` prints these pages on every system and reads the PDFs.
it.each([
  ['brief-pdf.html', brief(EVERYTHING)],
  ['brief-pdf-styled.html', brief('', { html: STYLED })],
])('builds %s, which the native tests print', async (name, of) => {
  await expect(await briefPdfPage(of, readImage)).toMatchFileSnapshot(join(FIXTURES, name));
});
