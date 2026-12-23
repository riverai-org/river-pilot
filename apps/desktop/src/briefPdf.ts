import type { Element as HastElement, ElementContent, Root } from 'hast';
import { invoke } from '@tauri-apps/api/core';
import { isVideoSource } from './attachmentPreviews';
import { briefFileHtml, briefHtmlSource } from './briefHtml';
import { highlightedCode } from './highlightedCode';
import { isImageOnlyHastParagraph } from './imageGallery';
import { renderTex } from './MarkdownMath';
import { parseDocumentMarkdown } from './markdownParser';
import { safeExternalHref } from './richCopy';
import type { Artifact } from './types';

/**
 * A brief as one self-contained page for the host to print (`brief_pdf.rs`).
 * Everything the PDF shows is in the page: it loads nothing, runs nothing,
 * and names no local file, thread or person the brief's own text does not.
 */

export type PdfBrief = Pick<Artifact, 'kind' | 'title' | 'at' | 'text' | 'html'>;

/** Reads the image a brief names, as its reader does; the result is a `data:` URL. */
export type ReadBriefImage = (src: string) => Promise<string>;

/**
 * Where pages may break, for both kinds of brief. WebKit keeps a block whole
 * (`break-inside`) but does not keep a heading with what follows it, so a
 * heading holds room for the next few lines, which they then fill. It also
 * paints anything filtered or blended as a black box in print, and leaves out
 * the links in anything see-through.
 */
const BREAK_STYLES = `
* { filter: none !important; backdrop-filter: none !important; mix-blend-mode: normal !important; }
a[href], :has(a[href]) { opacity: 1 !important; }
html { -webkit-print-color-adjust: exact; print-color-adjust: exact; }
h1, h2, h3, h4, h5, h6 { break-inside: avoid; break-after: avoid; }
h1::after, h2::after, h3::after, h4::after, h5::after, h6::after {
  content: ""; display: block; height: 80px; margin-bottom: -80px;
}
p, li { orphans: 3; widows: 3; }
img, svg, figure { break-inside: avoid; max-width: 100%; }
img { max-height: 740px; object-fit: contain; }
pre, pre code { white-space: pre-wrap !important; overflow-wrap: anywhere; }
pre, :has(> table), :has(> pre) { overflow: visible !important; max-height: none !important; }
td, th { overflow-wrap: anywhere; }
tr { break-inside: avoid; }
.pdf-note { color: #6b6b6b; font-style: italic; }
`;

/** An HTML brief keeps its own look; only River Pilot's own page colors turn white. */
const HTML_STYLES = `:root { --bg: #fff !important; --sheet: #fff !important; }`;

const MARKDOWN_STYLES = `
:root { color-scheme: light; }
body {
  margin: 0; background: #fff; color: #1c1c1c;
  font: 13.5px/1.55 "Helvetica Neue", "Segoe UI", "Noto Sans", "Liberation Sans", Arial, sans-serif;
  overflow-wrap: break-word;
}
header { margin-bottom: 24px; padding-bottom: 12px; border-bottom: 1px solid #d9d9d6; }
header h1 { margin: 0; font-size: 27px; }
header p { margin: 6px 0 0; color: #6b6b6b; font-size: 12px; }
h1, h2, h3, h4, h5, h6 { margin: 1.5em 0 0.5em; line-height: 1.25; }
h1 { font-size: 23px; } h2 { font-size: 19px; } h3 { font-size: 16px; }
h4, h5, h6 { font-size: 13.5px; }
p, ul, ol, blockquote, pre, table { margin: 0 0 0.85em; }
ul, ol { padding-inline-start: 1.7em; }
li > ul, li > ol, li > p:last-child { margin-bottom: 0; }
li + li { margin-top: 0.25em; }
a[href] { color: #14609c; }
hr { margin: 1.6em 0; border: 0; border-top: 1px solid #d9d9d6; }
blockquote { margin-inline: 0; padding-inline-start: 14px; border-inline-start: 3px solid #d0d0cc; color: #4a4a4a; }
code { font: 0.88em/1.5 ui-monospace, Menlo, Consolas, "DejaVu Sans Mono", monospace; unicode-bidi: isolate; }
:not(pre) > code { padding: 0.1em 0.3em; border-radius: 3px; background: #f1f1ee; }
pre { padding: 10px 12px; border-radius: 5px; background: #f6f6f3; -webkit-box-decoration-break: clone; box-decoration-break: clone; }
table { width: 100%; border-collapse: collapse; }
th, td { padding: 6px 10px 6px 0; border-bottom: 1px solid #d9d9d6; vertical-align: top; text-align: start; }
th { border-bottom-color: #8a8a86; }
td > div, th > div, .keep { break-inside: avoid; }
table[data-columns="many"] { font-size: 11px; }
table[data-columns="most"] { font-size: 8.5px; }
table[data-columns] :is(th, td) { padding-inline-end: 5px; }
.figure, .diagram { display: block; box-sizing: border-box; margin: 0 auto 14px; }
.figure { border: 1px solid #e0e0dc; border-radius: 5px; }
.task { list-style: none; }
.task-mark { display: inline-block; width: 11px; height: 11px; margin-inline: -1.45em 0.5em; border: 1px solid #8a8a86; border-radius: 3px; font: 700 10px/11px sans-serif; text-align: center; vertical-align: -1px; }
.math-display { display: block; margin: 0.9em 0; text-align: center; }
.tok-keyword, .tok-tagName { color: #8f2f8a; } .tok-string { color: #1d6b3c; }
.tok-number, .tok-propertyName { color: #8a4b08; } .tok-function, .tok-link { color: #14609c; }
.tok-comment { color: #6b6b6b; } .tok-invalid { color: #b3261e; }
.tok-strong { font-weight: 700; } .tok-emphasis { font-style: italic; } .tok-strikethrough { text-decoration: line-through; }
`;

/** The page to print for `brief`. */
export async function briefPdfPage(brief: PdfBrief, readImage: ReadBriefImage): Promise<string> {
  const html = briefHtmlSource(brief);
  const page =
    html === undefined
      ? await markdownPage(brief)
      : new DOMParser().parseFromString(
          (await briefFileHtml(html, brief.title, 'light')).replace(/^\uFEFF/, ''),
          'text/html',
        );
  const style = page.createElement('style');
  style.textContent = BREAK_STYLES + (html === undefined ? MARKDOWN_STYLES : HTML_STYLES);
  page.head.append(style);
  // Paper has nothing to click: what is folded away shows.
  for (const details of page.querySelectorAll('details')) details.open = true;
  resolveLinks(page);
  // As in the reader, an HTML brief shows only the images it holds, never a file it names.
  const read = html === undefined ? readImage : heldImage;
  await Promise.all([...page.querySelectorAll('img')].map((image) => fillImage(image, read)));
  for (const video of page.querySelectorAll('video')) video.replaceWith(note(page, 'Video'));
  if (html === undefined) {
    // After the images: a diagram becomes one that is not read from anywhere.
    await Promise.all([...page.querySelectorAll('pre')].map(drawCode));
    keepImagesWithHeadings(page);
  }
  return `<!DOCTYPE html>\n${page.documentElement.outerHTML}`;
}

/** Keeps the links that work outside River Pilot, and the text of every other. */
function resolveLinks(page: Document) {
  for (const link of page.querySelectorAll('a, area')) {
    const href = link.getAttribute('href') ?? link.getAttribute('xlink:href') ?? '';
    const place = href.startsWith('#') ? placeNamed(page, href.slice(1)) : undefined;
    const kept = place ? `#${encodeURIComponent(place.id)}` : safeExternalHref(href);
    link.removeAttribute('xlink:href');
    if (kept) link.setAttribute('href', kept);
    else link.removeAttribute('href');
  }
}

function placeNamed(page: Document, name: string): Element | undefined {
  try {
    return page.getElementById(decodeURIComponent(name)) ?? undefined;
  } catch {
    return undefined; // A stray % names no place.
  }
}

async function heldImage(src: string): Promise<string> {
  if (/^data:image\//i.test(src)) return src;
  throw new Error('An HTML brief shows only the images it holds');
}

/** Puts the image itself in the page, or a note in its place that says what is missing. */
async function fillImage(image: HTMLImageElement, readImage: ReadBriefImage) {
  const src = image.getAttribute('src') ?? '';
  image.removeAttribute('srcset');
  image
    .closest('picture')
    ?.querySelectorAll('source')
    .forEach((source) => source.remove());
  const video = isVideoSource(src);
  try {
    if (video) throw new Error('A PDF shows no video');
    const url = await readImage(src);
    // The host takes the hidden data out of a photo in a drawing or a style once it is in the PDF.
    image.src = /^data:image\/svg/i.test(url) ? url : await invoke<string>('clean_image', { url });
  } catch {
    image.replaceWith(note(image.ownerDocument, video ? 'Video' : 'Image', image.alt.trim()));
  }
}

/** What stands where `what`, described by `alt`, is missing. */
function note(page: Document, what: 'Image' | 'Video', alt = ''): HTMLElement {
  const note = page.createElement('span');
  note.className = 'pdf-note';
  note.textContent = alt ? `[${what} not included: ${alt}]` : `[${what} not included]`;
  return note;
}

async function markdownPage({ title, at, text }: PdfBrief): Promise<Document> {
  const tree = await parseDocumentMarkdown(text, () => true);
  const page = document.implementation.createHTMLDocument(title);
  const charset = page.createElement('meta');
  charset.setAttribute('charset', 'utf-8');
  page.head.prepend(charset);
  page.body.append(...nodes((tree as Root).children as ElementContent[], page));
  nameHeadings(page);
  page.body.prepend(titleBlock(page, title, at));
  return page;
}

/** The brief's title and date, unless its text opens with that title itself. */
function titleBlock(page: Document, title: string, at: string): HTMLElement {
  const header = page.createElement('header');
  const first = page.body.firstElementChild;
  const heading =
    first?.localName === 'h1' && first.textContent.trim() === title.trim()
      ? first
      : page.createElement('h1');
  if (heading !== first) {
    heading.setAttribute('dir', 'auto');
    heading.textContent = title;
  }
  header.append(heading);
  const date = new Date(at);
  if (!Number.isNaN(date.getTime())) {
    const line = page.createElement('p');
    line.textContent = date.toLocaleDateString(undefined, { dateStyle: 'long' });
    header.append(line);
  }
  return header;
}

const ATTRIBUTES = ['id', 'href', 'src', 'alt', 'align', 'start'];
/** The blocks that take their direction from their own text. */
const DIRECTED = /^(?:p|h[1-6]|ul|ol|blockquote|table)$/;

function nodes(children: readonly ElementContent[], page: Document, directed = false): Node[] {
  return children.flatMap((child): Node[] => {
    if (child.type === 'text') return [page.createTextNode(child.value)];
    return child.type === 'element' ? [elementNode(child, page, directed)] : [];
  });
}

function elementNode(node: HastElement, page: Document, directed: boolean): Element {
  const { tagName, properties } = node;
  if (tagName === 'input') {
    const mark = page.createElement('span');
    mark.className = 'task-mark';
    mark.textContent = properties.checked ? '✓' : '\u00a0';
    return mark;
  }
  const element = page.createElement(tagName);
  for (const name of ATTRIBUTES) {
    const value = properties[name];
    if (value !== undefined && value !== null) element.setAttribute(name, String(value));
  }
  const classes = Array.isArray(properties.className) ? properties.className.map(String) : [];
  if (tagName === 'code' && classes.includes('language-math')) {
    const math = page.createElement('span');
    const display = classes.includes('math-display');
    if (display) math.className = 'math-display';
    math.dir = 'ltr';
    renderTex(
      math,
      nodes(node.children, page)
        .map((child) => child.textContent)
        .join(''),
      display,
    );
    return math;
  }
  if (tagName === 'code' && classes.length) element.className = classes.join(' ');
  if (classes.includes('task-list-item')) element.className = 'task';
  const directs = !directed && DIRECTED.test(tagName);
  if (directs) element.setAttribute('dir', 'auto');
  if (tagName === 'pre') element.setAttribute('dir', 'ltr');
  const inside = nodes(node.children, page, directed || directs);
  // A block of math is written as code, but is none.
  if (tagName === 'pre' && inside[0] instanceof Element && inside[0].className === 'math-display')
    return inside[0];
  if (tagName === 'td' || tagName === 'th') {
    // WebKit splits a row between pages, but not a block inside its cells.
    const cell = page.createElement('div');
    cell.append(...inside);
    element.append(cell);
  } else {
    element.append(...inside);
  }
  if (tagName === 'table') {
    const columns = element.querySelector('tr')?.children.length ?? 0;
    if (columns > 6) element.setAttribute('data-columns', columns > 10 ? 'most' : 'many');
  }
  if (isImageOnlyHastParagraph(node) || classes.includes('markdown-image-gallery')) {
    for (const image of element.querySelectorAll('img')) image.className = 'figure';
  }
  return element;
}

/** Names each heading as GitHub does, so a link such as `#next-steps` finds it. */
function nameHeadings(page: Document) {
  for (const heading of page.body.querySelectorAll('h1, h2, h3, h4, h5, h6')) {
    if (heading.id) continue;
    const name = heading.textContent
      .trim()
      .toLowerCase()
      .replace(/[^\p{L}\p{M}\p{N}\s_-]/gu, '')
      .replace(/\s/g, '-');
    let id = name;
    for (let copy = 1; page.getElementById(id); copy += 1) id = `${name}-${copy}`;
    if (id) heading.id = id;
  }
}

/** An image too tall for the rest of its page takes the headings above it along. */
function keepImagesWithHeadings(page: Document) {
  for (const figure of page.body.querySelectorAll(':is(.figure, .diagram):first-child')) {
    const block = figure.closest('body > *');
    if (!block?.contains(figure) || figure.closest('p, div') !== block) continue;
    const kept: Element[] = [];
    let above = block.previousElementSibling;
    while (above && /^h[1-6]$/.test(above.localName)) {
      kept.unshift(above);
      above = above.previousElementSibling;
    }
    if (!kept.length) continue;
    const keep = page.createElement('div');
    keep.className = 'keep';
    block.before(keep);
    // Only the first image of a run: the rest may go to the next page.
    const lead = block.cloneNode() as Element;
    lead.append(block.firstChild!);
    keep.append(...kept, lead);
    if (!block.childNodes.length) block.remove();
  }
}

/** Draws a diagram, or colors code, in the block `pre`; it stays as written when that fails. */
async function drawCode(pre: HTMLPreElement) {
  const code = pre.querySelector('code');
  const language = /\blanguage-(\S+)/.exec(code?.className ?? '')?.[1];
  if (!code || !language) return;
  const text = code.textContent;
  try {
    if (language === 'mermaid') {
      const { renderDiagram } = await import('./mermaidRenderer');
      const svg = await renderDiagram(text, false, () => true);
      if (!svg) return;
      const diagram = pre.ownerDocument.createElement('img');
      diagram.className = 'diagram';
      diagram.alt = '';
      diagram.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
      const block = pre.ownerDocument.createElement('p');
      block.append(diagram);
      pre.replaceWith(block);
      return;
    }
    const runs = await highlightedCode(text, language);
    if (!runs) return;
    code.replaceChildren(
      ...runs.map(({ text, className }) => {
        if (!className) return pre.ownerDocument.createTextNode(text);
        const run = pre.ownerDocument.createElement('span');
        run.className = className;
        run.textContent = text;
        return run;
      }),
    );
  } catch {
    // The text of the diagram or the code is still there to read.
  }
}
