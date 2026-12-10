import type { Element as HastElement, Root as HastRoot, RootContent as HastContent } from 'hast';
import type { ClipboardEvent as ReactClipboardEvent } from 'react';
import remarkBreaks from 'remark-breaks';
import remarkGfm from 'remark-gfm';
import remarkParse from 'remark-parse';
import remarkRehype from 'remark-rehype';
import { unified } from 'unified';

export interface RichClipboardData {
  plain: string;
  html?: string;
}

const EDITABLE_SELECTOR = 'textarea, input, [contenteditable]:not([contenteditable="false"])';

const ALLOWED_TAGS = new Set([
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'p',
  'br',
  'hr',
  'strong',
  'b',
  'em',
  'i',
  'del',
  's',
  'ul',
  'ol',
  'li',
  'blockquote',
  'code',
  'pre',
  'table',
  'thead',
  'tbody',
  'tfoot',
  'tr',
  'th',
  'td',
  'a',
  'sub',
  'sup',
]);

const NORMALIZED_TAG: Record<string, string> = {
  b: 'strong',
  i: 'em',
  s: 'del',
};

const VOID_TAGS = new Set(['br', 'hr']);

const INLINE_SEMANTIC_TAGS = new Set([
  'strong',
  'b',
  'em',
  'i',
  'del',
  's',
  'code',
  'sub',
  'sup',
  'a',
]);

const HEADING_TAGS = new Set(['h1', 'h2', 'h3', 'h4', 'h5', 'h6']);

const CONTAINER_NO_TEXT_TAGS = new Set([
  'ul',
  'ol',
  'blockquote',
  'table',
  'thead',
  'tbody',
  'tfoot',
  'tr',
]);

const BLOCK_PRUNABLE_TAGS = new Set([
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'p',
  'li',
  'ul',
  'ol',
  'blockquote',
]);

const DROPPED_TAGS = new Set([
  'script',
  'style',
  'noscript',
  'template',
  'iframe',
  'object',
  'embed',
  'form',
  'input',
  'select',
  'textarea',
  'svg',
  'canvas',
  'audio',
  'video',
  'img',
  'annotation',
  'annotation-xml',
]);

const DROPPED_ROLES = new Set(['alert', 'status', 'menu', 'tooltip', 'dialog']);

const DROPPED_CLASSES = new Set([
  'message-meta',
  'message-label',
  'message-from',
  'markdown-table-tools',
  'copy-code',
  'expand-diagram',
  'copy-diagram',
  'save-diagram',
  'image-actions',
  'show-more',
  'dismiss-alert',
  'turn-totals',
  'answered-link',
  'question-reference',
  'page-reply-reference',
  'pr-reference-dot',
  'plan-state',
  'mermaid-diagram',
  'image-preview',
  'notification-needs',
  'peer-reply-header',
  'open-reader-button',
  'document-outline',
  'reader-header',
]);

const CHROME_OR_SPECIAL_SELECTOR = [
  'annotation',
  'annotation-xml',
  'math',
  'table',
  'button',
  'svg',
  'details:not([open])',
  '[hidden]',
  '[aria-hidden="true"]',
  '[data-find-skip]',
  '.task-mark',
  '.plan-tasks',
  '.plan-task-heading',
  '.plan-task',
  ...[...DROPPED_CLASSES].map((name) => `.${name}`),
].join(',');

/**
 * Validates an external link destination for clipboard HTML. Only explicit
 * `http:`, `https:`, and `mailto:` URLs without control characters are kept as
 * clickable `<a href>` links; everything else (including `javascript:`,
 * `data:`, `file:`, `thread:`, `plan:`, `river-pilot-page:`, and relative paths)
 * returns `undefined` so the link unwraps to clean text.
 */
export function safeExternalHref(raw: string | null | undefined): string | undefined {
  if (!raw) return undefined;
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  for (let i = 0; i < trimmed.length; i++) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return undefined;
  }
  if (!/^(?:https?:\/\/|mailto:)/i.test(trimmed)) return undefined;
  try {
    const parsed = new URL(trimmed);
    if (
      parsed.protocol !== 'http:' &&
      parsed.protocol !== 'https:' &&
      parsed.protocol !== 'mailto:'
    ) {
      return undefined;
    }
    return parsed.href;
  } catch {
    return undefined;
  }
}

function positiveIntGreaterThanOne(value: string | null | undefined): string | undefined {
  if (!value) return undefined;
  const trimmed = value.trim();
  if (!/^[1-9]\d*$/.test(trimmed)) return undefined;
  return Number(trimmed) > 1 ? trimmed : undefined;
}

function orderedListStart(value: string | null | undefined): number | undefined {
  if (!value) return undefined;
  const trimmed = value.trim();
  if (!/^-?\d+$/.test(trimmed)) return undefined;
  const parsed = Number.parseInt(trimmed, 10);
  return Number.isSafeInteger(parsed) ? parsed : undefined;
}

function isStrippedElement(el: Element): boolean {
  const tag = el.tagName.toLowerCase();
  if (el.classList.contains('task-mark')) return false;
  if (DROPPED_TAGS.has(tag)) return true;
  if (el.hasAttribute('hidden')) return true;
  if (el.getAttribute('aria-hidden') === 'true') return true;
  if (el.hasAttribute('data-find-skip')) return true;
  const role = el.getAttribute('role')?.toLowerCase();
  if (role && DROPPED_ROLES.has(role)) return true;
  for (const name of el.classList) {
    if (DROPPED_CLASSES.has(name)) return true;
  }
  if (tag === 'button') {
    // Thread/Plan reference chips are inline prose labels; all other buttons are UI chrome.
    return !el.classList.contains('message-reference');
  }
  return false;
}

function closedDetailsSummary(el: Element): Element | undefined {
  for (const child of el.children) {
    if (child.tagName.toLowerCase() === 'summary') return child;
  }
  return undefined;
}

function visibleChildNodes(el: Element): Node[] {
  if (el.tagName.toLowerCase() === 'details' && !el.hasAttribute('open')) {
    const summary = closedDetailsSummary(el);
    return summary ? [summary] : [];
  }
  return [...el.childNodes];
}

function isInsideClosedDetailsHidden(node: Node, scope: Element): boolean {
  let current: Node | null = node;
  while (current && current !== scope) {
    const parent: Element | null = current.parentElement;
    if (!parent || !scope.contains(parent)) break;
    if (parent.tagName.toLowerCase() === 'details' && !parent.hasAttribute('open')) {
      if (current !== closedDetailsSummary(parent)) return true;
    }
    current = parent;
  }
  return false;
}

function hasClippedContent(node: ParentNode): boolean {
  const walker = document.createTreeWalker(node, NodeFilter.SHOW_TEXT);
  let text = walker.nextNode() as Text | null;
  while (text) {
    if ((text.nodeValue ?? '').length > 0) return true;
    text = walker.nextNode() as Text | null;
  }
  return node.querySelector('br, hr, .task-mark') !== null;
}

function clipRangeToElement(range: Range, element: Element): Range | undefined {
  const full = document.createRange();
  full.selectNodeContents(element);
  const part = full.cloneRange();
  if (range.compareBoundaryPoints(Range.START_TO_START, part) > 0) {
    part.setStart(range.startContainer, range.startOffset);
  }
  if (range.compareBoundaryPoints(Range.END_TO_END, part) < 0) {
    part.setEnd(range.endContainer, range.endOffset);
  }
  // Keep genuinely empty cells/elements selected inside the range, but reject a
  // nonempty element touched solely at a text-node or element boundary.
  if (!full.collapsed) {
    if (part.collapsed) return undefined;
    if (hasClippedContent(element) && !hasClippedContent(part.cloneContents())) {
      return undefined;
    }
  }
  return part;
}

const MATHML_NS = 'http://www.w3.org/1998/Math/MathML';

const MATH_BRACKETS: Record<string, string> = {
  '(': ')',
  '[': ']',
  '{': '}',
};

function isMathElement(el: Element): boolean {
  return el.namespaceURI === MATHML_NS || el.tagName.toLowerCase() === 'math';
}

function unwrapMathRow(el: Element): Element {
  let current = el;
  while (current.tagName.toLowerCase() === 'mrow' && current.children.length === 1) {
    current = current.children[0];
  }
  return current;
}

function isBracketedMath(el: Element): boolean {
  const core = unwrapMathRow(el);
  const tag = core.tagName.toLowerCase();
  if (tag === 'mfenced') return true;
  if (tag !== 'mrow' || core.children.length < 2) return false;
  const first = core.children[0];
  const last = core.children[core.children.length - 1];
  if (first.tagName.toLowerCase() !== 'mo' || last.tagName.toLowerCase() !== 'mo') return false;
  const open = (first.textContent ?? '').trim();
  const close = MATH_BRACKETS[open];
  if (!close || (last.textContent ?? '').trim() !== close) return false;
  let depth = 0;
  for (let i = 0; i < core.children.length; i++) {
    const child = core.children[i];
    if (child.tagName.toLowerCase() === 'mo') {
      const text = (child.textContent ?? '').trim();
      if (text === open) depth++;
      else if (text === close) depth--;
    }
    if (depth === 0 && i < core.children.length - 1) return false;
  }
  return depth === 0;
}

function isAtomicMathToken(el: Element): boolean {
  const core = unwrapMathRow(el);
  const tag = core.tagName.toLowerCase();
  if (tag === 'mi' || tag === 'mn') return true;
  if (tag === 'mtext') {
    const text = (core.textContent ?? '').trim();
    return text.length > 0 && !/[\s+\-\u2212*/=,]/.test(text);
  }
  return false;
}

function needsFractionParens(el: Element): boolean {
  const core = unwrapMathRow(el);
  if (isAtomicMathToken(core) || isBracketedMath(core)) return false;
  const tag = core.tagName.toLowerCase();
  if ((tag === 'msup' || tag === 'msub' || tag === 'msubsup') && core.children.length >= 2) {
    return !isAtomicMathToken(core.children[0]) && !isBracketedMath(core.children[0]);
  }
  return true;
}

function needsRadicalParens(children: Element[]): boolean {
  if (children.length !== 1) return true;
  const core = unwrapMathRow(children[0]);
  return !isAtomicMathToken(core) && !isBracketedMath(core);
}

function needsScriptBaseParens(el: Element): boolean {
  const core = unwrapMathRow(el);
  if (isAtomicMathToken(core) || isBracketedMath(core)) return false;
  const tag = core.tagName.toLowerCase();
  return tag === 'mfrac' || tag === 'msqrt' || tag === 'mroot';
}

function sanitizeScriptBase(base: Element, doc: Document): Node[] {
  const inner = sanitizeNode(base, doc);
  return needsScriptBaseParens(base)
    ? [doc.createTextNode('('), ...inner, doc.createTextNode(')')]
    : inner;
}

function sanitizeMathElement(el: Element, doc: Document): Node[] {
  const tag = el.tagName.toLowerCase();
  if (tag === 'annotation' || tag === 'annotation-xml') return [];
  const children = [...el.children];
  if (tag === 'msup' && children.length === 2) {
    const sup = doc.createElement('sup');
    sup.append(...sanitizeNode(children[1], doc));
    return [...sanitizeScriptBase(children[0], doc), ...(sup.childNodes.length ? [sup] : [])];
  }
  if (tag === 'msub' && children.length === 2) {
    const sub = doc.createElement('sub');
    sub.append(...sanitizeNode(children[1], doc));
    return [...sanitizeScriptBase(children[0], doc), ...(sub.childNodes.length ? [sub] : [])];
  }
  if (tag === 'msubsup' && children.length === 3) {
    const sub = doc.createElement('sub');
    sub.append(...sanitizeNode(children[1], doc));
    const sup = doc.createElement('sup');
    sup.append(...sanitizeNode(children[2], doc));
    return [
      ...sanitizeScriptBase(children[0], doc),
      ...(sub.childNodes.length ? [sub] : []),
      ...(sup.childNodes.length ? [sup] : []),
    ];
  }
  if (tag === 'mfrac' && children.length === 2) {
    const wrapOperand = (operand: Element): Node[] => {
      const inner = sanitizeNode(operand, doc);
      if (!inner.length) return [];
      return needsFractionParens(operand)
        ? [doc.createTextNode('('), ...inner, doc.createTextNode(')')]
        : inner;
    };
    const left = wrapOperand(children[0]);
    const right = wrapOperand(children[1]);
    if (!left.length) return right;
    if (!right.length) return left;
    return [...left, doc.createTextNode('/'), ...right];
  }
  if (tag === 'msqrt') {
    const inner = sanitizeChildren(el, doc);
    if (!inner.length) return [];
    return needsRadicalParens(children)
      ? [doc.createTextNode('√('), ...inner, doc.createTextNode(')')]
      : [doc.createTextNode('√'), ...inner];
  }
  if (tag === 'mroot' && children.length === 2) {
    const index = doc.createElement('sup');
    index.append(...sanitizeNode(children[1], doc));
    const base = sanitizeNode(children[0], doc);
    if (!base.length) return [];
    const radicand = needsRadicalParens([children[0]])
      ? [doc.createTextNode('√('), ...base, doc.createTextNode(')')]
      : [doc.createTextNode('√'), ...base];
    return [...(index.childNodes.length ? [index] : []), ...radicand];
  }
  if (tag === 'mfenced') {
    const open = el.getAttribute('open') ?? '(';
    const close = el.getAttribute('close') ?? ')';
    const sep = el.getAttribute('separators') ?? ',';
    const out: Node[] = [];
    if (open) out.push(doc.createTextNode(open));
    children.forEach((child, index) => {
      if (index > 0 && sep) out.push(doc.createTextNode(sep[Math.min(index - 1, sep.length - 1)]));
      out.push(...sanitizeNode(child, doc));
    });
    if (close) out.push(doc.createTextNode(close));
    return out;
  }
  return sanitizeChildren(el, doc);
}

function mathPlainText(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) return node.nodeValue ?? '';
  if (node.nodeType !== Node.ELEMENT_NODE) return '';
  const el = node as Element;
  if (isStrippedElement(el)) return '';
  const tag = el.tagName.toLowerCase();
  if (tag === 'annotation' || tag === 'annotation-xml') return '';
  const children = [...el.children];
  if ((tag === 'msup' || tag === 'msub') && children.length === 2) {
    const base = mathPlainText(children[0]);
    const script = mathPlainText(children[1]);
    return `${needsScriptBaseParens(children[0]) ? `(${base})` : base}${script}`;
  }
  if (tag === 'msubsup' && children.length === 3) {
    const base = mathPlainText(children[0]);
    const sub = mathPlainText(children[1]);
    const sup = mathPlainText(children[2]);
    return `${needsScriptBaseParens(children[0]) ? `(${base})` : base}${sub}${sup}`;
  }
  if (tag === 'mfrac' && children.length === 2) {
    const num = mathPlainText(children[0]);
    const den = mathPlainText(children[1]);
    if (!num) return den;
    if (!den) return num;
    return `${needsFractionParens(children[0]) ? `(${num})` : num}/${needsFractionParens(children[1]) ? `(${den})` : den}`;
  }
  if (tag === 'msqrt') {
    const inner = [...el.childNodes].map(mathPlainText).join('');
    if (!inner) return '';
    return needsRadicalParens(children) ? `√(${inner})` : `√${inner}`;
  }
  if (tag === 'mroot' && children.length === 2) {
    const base = mathPlainText(children[0]);
    const index = mathPlainText(children[1]);
    if (!base) return '';
    return index ? `root(${index}, ${base})` : `√(${base})`;
  }
  if (tag === 'mfenced') {
    const open = el.getAttribute('open') ?? '(';
    const close = el.getAttribute('close') ?? ')';
    const sep = el.getAttribute('separators') ?? ',';
    let out = open;
    children.forEach((child, index) => {
      if (index > 0 && sep) out += sep[Math.min(index - 1, sep.length - 1)];
      out += mathPlainText(child);
    });
    return `${out}${close}`;
  }
  return [...el.childNodes].map(mathPlainText).join('');
}

function wrapMathSlot(nodes: Node[], doc: Document): Node {
  if (nodes.length === 1) return nodes[0];
  const row = doc.createElementNS(MATHML_NS, 'mrow');
  row.append(...nodes);
  return row;
}

/**
 * Reconstructs the selected slice of a source `<math>` subtree using the
 * original DOM Range so enclosing MathML elements (`<mfrac>`, `<msup>`,
 * `<msub>`, `<msubsup>`, `<msqrt>`, `<mroot>`, `<mfenced>`) stay intact even
 * when `range.commonAncestorContainer` lies inside them.
 */
function cloneMathSubtreeClipped(node: Node, range: Range, doc: Document): Node[] {
  if (!range.intersectsNode(node)) return [];
  if (node.nodeType === Node.TEXT_NODE) {
    const value = node.nodeValue ?? '';
    if (!value) return [];
    const start = node === range.startContainer ? range.startOffset : 0;
    const end = node === range.endContainer ? range.endOffset : value.length;
    const slice = value.slice(start, end);
    return slice ? [doc.createTextNode(slice)] : [];
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return [];

  const el = node as Element;
  const tag = el.tagName.toLowerCase();
  if (tag === 'annotation' || tag === 'annotation-xml' || isStrippedElement(el)) return [];

  const childGroups: { source: Element; nodes: Node[] }[] = [];
  const outChildren: Node[] = [];
  for (const child of el.childNodes) {
    const cloned = cloneMathSubtreeClipped(child, range, doc);
    if (!cloned.length) continue;
    outChildren.push(...cloned);
    if (child.nodeType === Node.ELEMENT_NODE) {
      childGroups.push({ source: child as Element, nodes: cloned });
    }
  }
  if (!outChildren.length) return [];

  const selectedInnerText = () => {
    const probe = doc.createElementNS(MATHML_NS, 'mrow');
    for (const child of outChildren) probe.append(child.cloneNode(true));
    return mathPlainText(probe);
  };

  if (tag === 'msqrt') {
    const fullInner = [...el.childNodes].map(mathPlainText).join('');
    if (fullInner && selectedInnerText() !== fullInner) return outChildren;
  }

  if (tag === 'mfenced') {
    const fullInner = [...el.children].map(mathPlainText).join('');
    if (fullInner && selectedInnerText() !== fullInner) return outChildren;
  }

  if (tag === 'mfrac' && el.children.length === 2) {
    if (childGroups.length < 2) return outChildren;
    const clone = doc.createElementNS(MATHML_NS, 'mfrac');
    clone.append(wrapMathSlot(childGroups[0].nodes, doc), wrapMathSlot(childGroups[1].nodes, doc));
    return [clone];
  }

  if ((tag === 'msup' || tag === 'msub') && el.children.length === 2) {
    if (childGroups.length === 1) {
      if (childGroups[0].source === el.children[0]) return outChildren;
      const wrapper = doc.createElement(tag === 'msup' ? 'sup' : 'sub');
      wrapper.append(...outChildren);
      return [wrapper];
    }
    const clone = doc.createElementNS(MATHML_NS, tag);
    clone.append(wrapMathSlot(childGroups[0].nodes, doc), wrapMathSlot(childGroups[1].nodes, doc));
    return [clone];
  }

  if (tag === 'msubsup' && el.children.length === 3) {
    const baseGroup = childGroups.find((g) => g.source === el.children[0]);
    const subGroup = childGroups.find((g) => g.source === el.children[1]);
    const supGroup = childGroups.find((g) => g.source === el.children[2]);
    if (!baseGroup) {
      const out: Node[] = [];
      if (subGroup) {
        const sub = doc.createElement('sub');
        sub.append(...subGroup.nodes);
        out.push(sub);
      }
      if (supGroup) {
        const sup = doc.createElement('sup');
        sup.append(...supGroup.nodes);
        out.push(sup);
      }
      return out;
    }
    if (!subGroup && !supGroup) return baseGroup.nodes;
    if (subGroup && !supGroup) {
      const clone = doc.createElementNS(MATHML_NS, 'msub');
      clone.append(wrapMathSlot(baseGroup.nodes, doc), wrapMathSlot(subGroup.nodes, doc));
      return [clone];
    }
    if (!subGroup && supGroup) {
      const clone = doc.createElementNS(MATHML_NS, 'msup');
      clone.append(wrapMathSlot(baseGroup.nodes, doc), wrapMathSlot(supGroup.nodes, doc));
      return [clone];
    }
    const clone = doc.createElementNS(MATHML_NS, 'msubsup');
    clone.append(
      wrapMathSlot(baseGroup.nodes, doc),
      wrapMathSlot(subGroup!.nodes, doc),
      wrapMathSlot(supGroup!.nodes, doc),
    );
    return [clone];
  }

  if (tag === 'mroot' && el.children.length === 2) {
    if (childGroups.length === 1) {
      if (childGroups[0].source === el.children[0]) return outChildren;
      const sup = doc.createElement('sup');
      sup.append(...outChildren);
      return [sup];
    }
    const clone = doc.createElementNS(MATHML_NS, 'mroot');
    clone.append(wrapMathSlot(childGroups[0].nodes, doc), wrapMathSlot(childGroups[1].nodes, doc));
    return [clone];
  }

  const clone = doc.createElementNS(el.namespaceURI ?? MATHML_NS, tag);
  for (const attr of el.attributes) {
    clone.setAttribute(attr.name, attr.value);
  }
  clone.append(...outChildren);
  return [clone];
}

function closestMathInside(node: Node, within: Element): Element | null {
  const start = node instanceof Element ? node : node.parentElement;
  const math = start?.closest('math') ?? null;
  return math && math !== within && within.contains(math) ? math : null;
}

function replaceMathNode(target: Element, replacement: Node[]): void {
  if (replacement.length) target.replaceWith(...replacement);
  else target.remove();
}

/**
 * Clones `range` while preserving MathML structure both when the selection sits
 * wholly inside a `<math>` element and when either range endpoint falls inside
 * a boundary `<math>` element outside any already-clipped boundary tables.
 */
function cloneRangePreservingMath(
  range: Range,
  within: Element,
  scope: Element,
  doc: Document,
  skipTables?: readonly (HTMLTableElement | null)[],
): DocumentFragment {
  const enclosingMath = within.closest('math');
  if (enclosingMath && scope.contains(enclosingMath)) {
    const fragment = doc.createDocumentFragment();
    fragment.append(...cloneMathSubtreeClipped(enclosingMath, range, doc));
    return fragment;
  }

  const raw = range.cloneContents();
  const inSkippedTable = (math: Element | null) =>
    math !== null && (skipTables?.some((table) => table?.contains(math)) ?? false);

  const rawStartMath = closestMathInside(range.startContainer, within);
  const rawEndMath = closestMathInside(range.endContainer, within);
  const startMath = inSkippedTable(rawStartMath) ? null : rawStartMath;
  const endMath = inSkippedTable(rawEndMath) ? null : rawEndMath;

  if (startMath) {
    const clonedStart = raw.querySelector('math');
    if (clonedStart) {
      replaceMathNode(clonedStart, cloneMathSubtreeClipped(startMath, range, doc));
    }
  }
  if (endMath && endMath !== startMath) {
    const maths = raw.querySelectorAll('math');
    const clonedEnd = maths[maths.length - 1];
    if (clonedEnd) {
      replaceMathNode(clonedEnd, cloneMathSubtreeClipped(endMath, range, doc));
    }
  }
  return raw;
}

function planTaskHeadingText(el: Element): string {
  const parts = [...el.children].map((child) => (child.textContent ?? '').trim()).filter(Boolean);
  return parts.length ? parts.join(' ') : (el.textContent ?? '').trim();
}

function planTaskParts(el: Element): {
  status: 'pending' | 'in_progress' | 'completed' | 'cancelled';
  content: string;
} {
  const status = el.classList.contains('completed')
    ? 'completed'
    : el.classList.contains('in_progress')
      ? 'in_progress'
      : el.classList.contains('cancelled')
        ? 'cancelled'
        : 'pending';
  const label = el.querySelector(':scope > span');
  const content = (label ? label.textContent : el.textContent) ?? '';
  return { status, content: content.trim() };
}

function planTaskItemNode(el: Element, doc: Document): HTMLLIElement | null {
  const { status, content } = planTaskParts(el);
  if (!content) return null;
  const li = doc.createElement('li');
  li.append(doc.createTextNode(status === 'completed' ? '☑ ' : '☐ '));
  if (status === 'completed' || status === 'cancelled') {
    const del = doc.createElement('del');
    del.append(doc.createTextNode(content));
    li.append(del);
    if (status === 'cancelled') li.append(doc.createTextNode(' (cancelled)'));
  } else {
    li.append(doc.createTextNode(content));
    if (status === 'in_progress') li.append(doc.createTextNode(' (In progress)'));
  }
  return li;
}

function sanitizePlanTasks(el: Element, doc: Document): Node[] {
  const out: Node[] = [];
  let list: HTMLUListElement | undefined;
  for (const child of [...el.children]) {
    if (child.classList.contains('plan-task-heading')) {
      list = undefined;
      const heading = planTaskHeadingText(child);
      if (heading) {
        const h3 = doc.createElement('h3');
        h3.append(doc.createTextNode(heading));
        out.push(h3);
      }
      continue;
    }
    if (child.classList.contains('plan-task')) {
      const li = planTaskItemNode(child, doc);
      if (!li) continue;
      if (!list) {
        list = doc.createElement('ul');
        out.push(list);
      }
      list.append(li);
    }
  }
  return out;
}

function sanitizeChildren(parent: Node, doc: Document): Node[] {
  const out: Node[] = [];
  for (const child of [...parent.childNodes]) {
    out.push(...sanitizeNode(child, doc));
  }
  return out;
}

function sanitizeNode(node: Node, doc: Document): Node[] {
  if (node.nodeType === Node.TEXT_NODE) {
    const value = node.nodeValue ?? '';
    return value ? [doc.createTextNode(value)] : [];
  }
  if (node.nodeType === Node.DOCUMENT_FRAGMENT_NODE) {
    return sanitizeChildren(node, doc);
  }
  if (node.nodeType !== Node.ELEMENT_NODE) return [];

  const el = node as Element;
  if (el.classList.contains('task-mark')) {
    return [doc.createTextNode(el.hasAttribute('data-checked') ? '☑' : '☐')];
  }
  if (isStrippedElement(el)) return [];

  const tag = el.tagName.toLowerCase();
  if (tag === 'div' && el.classList.contains('plan-tasks')) {
    return sanitizePlanTasks(el, doc);
  }
  if (el.classList.contains('plan-task-heading')) {
    const heading = planTaskHeadingText(el);
    if (!heading) return [];
    const h3 = doc.createElement('h3');
    h3.append(doc.createTextNode(heading));
    return [h3];
  }
  if (el.classList.contains('plan-task')) {
    const li = planTaskItemNode(el, doc);
    if (!li) return [];
    const ul = doc.createElement('ul');
    ul.append(li);
    return [ul];
  }
  if (isMathElement(el)) {
    return sanitizeMathElement(el, doc);
  }

  // Block math (`$$...$$`) renders inside `.markdown-code-block > .markdown-math-block`;
  // wrap it in `<p>` so display formulas keep block separation.
  if (el.classList.contains('markdown-math-block')) {
    const inner = sanitizeChildren(el, doc);
    if (!inner.length) return [];
    const p = doc.createElement('p');
    p.append(...inner);
    return (p.textContent ?? '').trim() ? [p] : [];
  }

  if (tag === 'details') {
    const out: Node[] = [];
    for (const child of visibleChildNodes(el)) out.push(...sanitizeNode(child, doc));
    return out;
  }

  if (tag === 'summary') {
    const inner = sanitizeChildren(el, doc);
    if (!inner.length) return [];
    if (
      inner.some(
        (child) =>
          child.nodeType === Node.ELEMENT_NODE &&
          HEADING_TAGS.has((child as Element).tagName.toLowerCase()),
      )
    ) {
      return inner;
    }
    const p = doc.createElement('p');
    p.append(...inner);
    return (p.textContent ?? '').trim() ? [p] : [];
  }

  if (!ALLOWED_TAGS.has(tag)) {
    return sanitizeChildren(el, doc);
  }

  if (VOID_TAGS.has(tag)) {
    return [doc.createElement(tag)];
  }

  if (tag === 'a') {
    const inner = sanitizeChildren(el, doc);
    const href = safeExternalHref(el.getAttribute('href'));
    if (!href) return inner;
    const anchor = doc.createElement('a');
    anchor.setAttribute('href', href);
    anchor.append(...inner);
    return (anchor.textContent ?? '').trim() ? [anchor] : [];
  }

  const outTag = NORMALIZED_TAG[tag] ?? tag;
  const out = doc.createElement(outTag);

  if (outTag === 'ol') {
    const start = orderedListStart(el.getAttribute('start'));
    if (start !== undefined && start !== 1) out.setAttribute('start', String(start));
  } else if (outTag === 'td' || outTag === 'th') {
    const colspan = positiveIntGreaterThanOne(el.getAttribute('colspan'));
    const rowspan = positiveIntGreaterThanOne(el.getAttribute('rowspan'));
    if (colspan) out.setAttribute('colspan', colspan);
    if (rowspan) out.setAttribute('rowspan', rowspan);
  }

  const children = sanitizeChildren(el, doc);
  if (CONTAINER_NO_TEXT_TAGS.has(outTag)) {
    for (const child of children) {
      if (child.nodeType === Node.TEXT_NODE && !(child.nodeValue ?? '').trim()) continue;
      out.append(child);
    }
  } else {
    out.append(...children);
  }

  if (outTag === 'td' || outTag === 'th') {
    return [out];
  }
  if (outTag === 'tr') {
    return out.querySelector('td, th') ? [out] : [];
  }
  if (outTag === 'thead' || outTag === 'tbody' || outTag === 'tfoot') {
    return out.querySelector('tr') ? [out] : [];
  }
  if (outTag === 'table') {
    return out.querySelector('tr') ? [out] : [];
  }
  if (out.childNodes.length === 0) return [];
  if (BLOCK_PRUNABLE_TAGS.has(outTag) && !out.querySelector('br, hr')) {
    if ((out.textContent ?? '').trim() === '') return [];
  }
  return [out];
}

function serializeFragment(fragment: DocumentFragment, doc: Document): string {
  const wrapper = doc.createElement('div');
  wrapper.append(fragment.cloneNode(true));
  return wrapper.innerHTML;
}

/**
 * Whether `fragment` contains meaningful semantic HTML worth putting on the
 * clipboard as `text/html`. Pure unformatted text (or a single plain `<p>` with
 * no nested markup) returns `false` so pasting a plain phrase mid-sentence
 * never inserts an unwanted paragraph break.
 */
function hasRichMarkup(fragment: DocumentFragment): boolean {
  const elements: Element[] = [];
  for (const child of fragment.childNodes) {
    if (child.nodeType === Node.ELEMENT_NODE) {
      elements.push(child as Element);
    } else if (child.nodeType === Node.TEXT_NODE && (child.nodeValue ?? '').trim() !== '') {
      // Loose text beside an element means any element in this fragment is formatting.
      if (fragment.firstElementChild) return true;
    }
  }
  if (elements.length === 0) return false;
  if (elements.length === 1 && elements[0].tagName.toLowerCase() === 'p') {
    return elements[0].firstElementChild !== null;
  }
  return true;
}

function firstIntersectedItemStart(ol: Element, range: Range): number {
  const base = orderedListStart(ol.getAttribute('start')) ?? 1;
  const doc = ol.ownerDocument;
  const items = [...ol.children].filter((child) => child.tagName.toLowerCase() === 'li');
  for (let index = 0; index < items.length; index++) {
    const item = items[index];
    if (!range.intersectsNode(item)) continue;
    const clipped = clipRangeToElement(range, item);
    if (!clipped) continue;
    // Match the list-item sanitizer so whitespace-only fragments (such as
    // Markdown-generated newlines around a grazed `<p>`) do not shift numbering.
    const probe = doc.createElement('li');
    probe.append(...sanitizeNode(clipped.cloneContents(), doc));
    if (probe.querySelector('br, hr') !== null || (probe.textContent ?? '').trim() !== '') {
      return base + index;
    }
  }
  return base;
}

/**
 * Updates `start` on every `<ol>` cloned along the range's start boundary inside
 * `within`, matching each cloned list to its own source `<ol>` so cross-block
 * and nested ordered-list selections preserve original numbering.
 */
function repairStartOrderedLists(raw: DocumentFragment, within: Element, range: Range): void {
  const startOls: Element[] = [];
  let cursor: Element | null =
    range.startContainer instanceof Element
      ? range.startContainer
      : range.startContainer.parentElement;
  while (cursor && cursor !== within && within.contains(cursor)) {
    if (cursor.tagName.toLowerCase() === 'ol') startOls.unshift(cursor);
    cursor = cursor.parentElement;
  }
  let searchRoot: ParentNode = raw;
  for (const sourceOl of startOls) {
    const clonedOl = searchRoot.querySelector('ol');
    if (!clonedOl) break;
    const effectiveStart = firstIntersectedItemStart(sourceOl, range);
    if (effectiveStart === 1) clonedOl.removeAttribute('start');
    else clonedOl.setAttribute('start', String(effectiveStart));
    searchRoot = clonedOl;
  }
}

function wrapFragmentWithTag(
  fragment: DocumentFragment,
  tag: string,
  doc: Document,
  attrs?: Record<string, string>,
): DocumentFragment {
  const wrapper = doc.createElement(tag);
  if (attrs) {
    for (const [key, value] of Object.entries(attrs)) wrapper.setAttribute(key, value);
  }
  if (CONTAINER_NO_TEXT_TAGS.has(tag)) {
    for (const child of [...fragment.childNodes]) {
      if (child.nodeType === Node.TEXT_NODE && !(child.nodeValue ?? '').trim()) continue;
      wrapper.append(child);
    }
  } else {
    wrapper.append(fragment);
  }
  const next = doc.createDocumentFragment();
  next.append(wrapper);
  return next;
}

function wrapInlineAncestors(
  fragment: DocumentFragment,
  within: Element,
  stopAt: Element,
  doc: Document,
): DocumentFragment {
  let current = fragment;
  let cursor: Element | null = within;
  while (cursor && cursor !== stopAt && stopAt.contains(cursor)) {
    const tag = cursor.tagName.toLowerCase();
    if (tag === 'a') {
      const href = safeExternalHref(cursor.getAttribute('href'));
      if (href) current = wrapFragmentWithTag(current, 'a', doc, { href });
    } else if (INLINE_SEMANTIC_TAGS.has(tag)) {
      current = wrapFragmentWithTag(current, NORMALIZED_TAG[tag] ?? tag, doc);
    }
    cursor = cursor.parentElement;
  }
  return current;
}

function wrapSemanticAncestors(
  fragment: DocumentFragment,
  within: Element,
  container: HTMLElement,
  range: Range,
  doc: Document,
): DocumentFragment {
  let current = fragment;
  let cursor: Element | null = within;
  let wrappedList = false;

  while (cursor && cursor !== container && container.contains(cursor)) {
    const tag = cursor.tagName.toLowerCase();
    // Never wrap across table cell or top-level message/markdown boundaries.
    if (
      tag === 'td' ||
      tag === 'th' ||
      tag === 'article' ||
      cursor.classList.contains('markdown')
    ) {
      break;
    }

    if (tag === 'a') {
      const href = safeExternalHref(cursor.getAttribute('href'));
      if (href) current = wrapFragmentWithTag(current, 'a', doc, { href });
    } else if (INLINE_SEMANTIC_TAGS.has(tag)) {
      current = wrapFragmentWithTag(current, NORMALIZED_TAG[tag] ?? tag, doc);
    } else if (HEADING_TAGS.has(tag)) {
      current = wrapFragmentWithTag(current, tag, doc);
    } else if (tag === 'p') {
      // Preserve `<p>` inside `<blockquote>`, but avoid adding an outer `<p>` for
      // a partial selection inside a standalone paragraph.
      if (cursor.parentElement?.tagName.toLowerCase() === 'blockquote') {
        current = wrapFragmentWithTag(current, 'p', doc);
      }
    } else if (tag === 'li') {
      if (!wrappedList) {
        const alreadyItems =
          current.childNodes.length > 0 &&
          [...current.childNodes].every(
            (n) =>
              (n.nodeType === Node.ELEMENT_NODE && (n as Element).tagName.toLowerCase() === 'li') ||
              (n.nodeType === Node.TEXT_NODE && !(n.nodeValue ?? '').trim()),
          );
        if (!alreadyItems) current = wrapFragmentWithTag(current, 'li', doc);
      }
    } else if (tag === 'ul' || tag === 'ol') {
      if (!wrappedList) {
        if (tag === 'ol') {
          const start = firstIntersectedItemStart(cursor, range);
          current = wrapFragmentWithTag(
            current,
            'ol',
            doc,
            start !== 1 ? { start: String(start) } : undefined,
          );
        } else {
          current = wrapFragmentWithTag(current, 'ul', doc);
        }
        wrappedList = true;
      }
    } else if (tag === 'blockquote') {
      current = wrapFragmentWithTag(current, 'blockquote', doc);
    }

    cursor = cursor.parentElement;
  }

  return current;
}

function cellPlainText(fragment: DocumentFragment): string {
  const parts: string[] = [];
  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      parts.push(node.nodeValue ?? '');
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    if (el.classList.contains('task-mark')) {
      parts.push(el.hasAttribute('data-checked') ? '☑' : '☐');
      return;
    }
    if (isStrippedElement(el)) return;
    if (isMathElement(el)) {
      parts.push(mathPlainText(el));
      return;
    }
    for (const child of visibleChildNodes(el)) walk(child);
  };
  for (const child of fragment.childNodes) walk(child);
  return parts.join('').replace(/\s+/g, ' ').trim();
}

function buildClippedTable(
  range: Range,
  table: HTMLTableElement,
): { plainRows: string[]; table: HTMLTableElement } | undefined {
  const doc = table.ownerDocument;
  const plainRows: string[] = [];
  const headRows: HTMLTableRowElement[] = [];
  const bodyRows: HTMLTableRowElement[] = [];

  for (const row of [...table.rows]) {
    if (!range.intersectsNode(row)) continue;
    const inHead = row.parentElement?.tagName.toLowerCase() === 'thead';
    const plainCells: string[] = [];
    const tr = doc.createElement('tr');

    for (const cell of [...row.cells]) {
      if (!range.intersectsNode(cell)) continue;
      const clipped = clipRangeToElement(range, cell);
      if (!clipped) continue;

      const clipCommon = clipped.commonAncestorContainer;
      const clipWithin = clipCommon instanceof Element ? clipCommon : clipCommon.parentElement;
      const raw = clipWithin
        ? cloneRangePreservingMath(clipped, clipWithin, cell, doc)
        : clipped.cloneContents();
      plainCells.push(cellPlainText(raw));

      const cellTag = cell.tagName.toLowerCase() === 'th' ? 'th' : 'td';
      const outCell = doc.createElement(cellTag);
      let sanitized = doc.createDocumentFragment();
      sanitized.append(...sanitizeNode(raw, doc));
      if (clipWithin && clipWithin !== cell && cell.contains(clipWithin)) {
        sanitized = wrapInlineAncestors(sanitized, clipWithin, cell, doc);
      }
      outCell.append(sanitized);
      tr.append(outCell);
    }

    if (plainCells.length === 0) continue;
    plainRows.push(plainCells.join('\t'));
    if (inHead) headRows.push(tr);
    else bodyRows.push(tr);
  }

  if (plainRows.length === 0) return undefined;

  const outTable = doc.createElement('table');
  if (headRows.length) {
    const thead = doc.createElement('thead');
    thead.append(...headRows);
    outTable.append(thead);
  }
  if (bodyRows.length) {
    const tbody = doc.createElement('tbody');
    tbody.append(...bodyRows);
    outTable.append(tbody);
  }
  return { plainRows, table: outTable };
}

function tableSelectionClipboard(
  range: Range,
  table: HTMLTableElement,
): RichClipboardData | undefined {
  const built = buildClippedTable(range, table);
  if (!built) return undefined;
  const wrapper = table.ownerDocument.createElement('div');
  wrapper.append(built.table);
  return {
    plain: built.plainRows.join('\n'),
    html: wrapper.innerHTML,
  };
}

function closestTableInside(node: Node, within: Element): HTMLTableElement | null {
  const start = node instanceof Element ? node : node.parentElement;
  const table = start?.closest('table') ?? null;
  return table && table !== within && within.contains(table) ? table : null;
}

/**
 * Replaces partially selected boundary tables in `raw` with source-range-clipped
 * tables before either plain-text or HTML generation, so mixed prose/table
 * selections never emit phantom empty columns at text-node endpoints.
 */
function repairBoundaryTables(raw: DocumentFragment, within: Element, range: Range): void {
  const startTable = closestTableInside(range.startContainer, within);
  const endTable = closestTableInside(range.endContainer, within);
  if (startTable) {
    const clonedStart = raw.querySelector('table');
    if (clonedStart) {
      const built = buildClippedTable(range, startTable);
      if (built) clonedStart.replaceWith(built.table);
      else clonedStart.remove();
    }
  }
  if (endTable && endTable !== startTable) {
    const tables = raw.querySelectorAll('table');
    const clonedEnd = tables[tables.length - 1];
    if (clonedEnd) {
      const built = buildClippedTable(range, endTable);
      if (built) clonedEnd.replaceWith(built.table);
      else clonedEnd.remove();
    }
  }
}

function tableElementToTsv(table: Element): string {
  const rows: string[] = [];
  for (const tr of table.querySelectorAll('tr')) {
    const cells: string[] = [];
    for (const cell of tr.children) {
      const tag = cell.tagName.toLowerCase();
      if (tag !== 'td' && tag !== 'th') continue;
      const frag = cell.ownerDocument.createDocumentFragment();
      for (const child of cell.childNodes) frag.append(child.cloneNode(true));
      cells.push(cellPlainText(frag));
    }
    if (cells.length) rows.push(cells.join('\t'));
  }
  return rows.join('\n');
}

const PLAIN_BLOCK_TAGS = new Set([
  'p',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'blockquote',
  'pre',
  'ul',
  'ol',
  'hr',
  'table',
  'article',
  'section',
  'summary',
]);

interface PlainChunk {
  text: string;
  pre: boolean;
}

function fragmentToPlainText(fragment: DocumentFragment): string {
  const chunks: PlainChunk[] = [];

  const trailingNewlines = (): number => {
    let count = 0;
    for (let i = chunks.length - 1; i >= 0; i--) {
      const text = chunks[i].text;
      for (let j = text.length - 1; j >= 0; j--) {
        if (text[j] === '\n') count++;
        else return count;
      }
    }
    return count;
  };

  const pushSeparator = (needed: 1 | 2) => {
    if (!chunks.length) return;
    const have = trailingNewlines();
    if (have >= needed) return;
    chunks.push({ text: '\n'.repeat(needed - have), pre: false });
  };

  const pushPlain = (text: string) => {
    if (!text) return;
    chunks.push({ text, pre: false });
  };

  const collectPreText = (node: Node, out: string[]) => {
    if (node.nodeType === Node.TEXT_NODE) {
      out.push(node.nodeValue ?? '');
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    if (isStrippedElement(el)) return;
    if (el.tagName.toLowerCase() === 'br') {
      out.push('\n');
      return;
    }
    for (const child of visibleChildNodes(el)) collectPreText(child, out);
  };

  const walk = (node: Node) => {
    if (node.nodeType === Node.TEXT_NODE) {
      const value = node.nodeValue ?? '';
      if (!value) return;
      if (!value.trim() && trailingNewlines() > 0) return;
      pushPlain(value);
      return;
    }
    if (node.nodeType !== Node.ELEMENT_NODE) return;
    const el = node as Element;
    if (el.classList.contains('task-mark')) {
      pushPlain(el.hasAttribute('data-checked') ? '☑' : '☐');
      return;
    }
    if (isStrippedElement(el)) return;
    if (isMathElement(el)) {
      pushPlain(mathPlainText(el));
      return;
    }
    if (el.classList.contains('markdown-math-block')) {
      pushSeparator(2);
      for (const child of el.childNodes) walk(child);
      pushSeparator(2);
      return;
    }
    const tag = el.tagName.toLowerCase();
    if (tag === 'div' && el.classList.contains('plan-tasks')) {
      pushSeparator(2);
      for (const child of el.childNodes) walk(child);
      pushSeparator(2);
      return;
    }
    if (el.classList.contains('plan-task-heading')) {
      const heading = planTaskHeadingText(el);
      if (heading) {
        pushSeparator(2);
        pushPlain(heading);
        pushSeparator(1);
      }
      return;
    }
    if (el.classList.contains('plan-task')) {
      const { status, content } = planTaskParts(el);
      if (content) {
        pushSeparator(1);
        const mark = status === 'completed' ? '☑ ' : '☐ ';
        const suffix =
          status === 'in_progress'
            ? ' (In progress)'
            : status === 'cancelled'
              ? ' (cancelled)'
              : '';
        pushPlain(`${mark}${content}${suffix}`);
        pushSeparator(1);
      }
      return;
    }
    if (tag === 'details') {
      const children = visibleChildNodes(el);
      if (!children.length) return;
      pushSeparator(2);
      for (const child of children) walk(child);
      pushSeparator(2);
      return;
    }
    if (tag === 'br') {
      pushPlain('\n');
      return;
    }
    if (tag === 'hr') {
      pushSeparator(2);
      pushPlain('---');
      pushSeparator(2);
      return;
    }
    if (tag === 'table') {
      const tsv = tableElementToTsv(el);
      if (tsv) {
        pushSeparator(2);
        pushPlain(tsv);
        pushSeparator(2);
      }
      return;
    }
    if (tag === 'li') {
      pushSeparator(1);
      for (const child of el.childNodes) walk(child);
      pushSeparator(1);
      return;
    }
    if (tag === 'pre') {
      const preParts: string[] = [];
      for (const child of el.childNodes) collectPreText(child, preParts);
      const preText = preParts.join('');
      if (preText) {
        pushSeparator(2);
        chunks.push({ text: preText, pre: true });
        pushSeparator(2);
      }
      return;
    }
    if (PLAIN_BLOCK_TAGS.has(tag)) {
      pushSeparator(2);
      for (const child of el.childNodes) walk(child);
      pushSeparator(2);
      return;
    }
    for (const child of el.childNodes) walk(child);
  };

  for (const child of fragment.childNodes) walk(child);

  // Merge adjacent non-pre chunks and normalize only prose/separator newlines,
  // preserving every blank line and trailing newline inside `<pre>` verbatim.
  const merged: PlainChunk[] = [];
  for (const chunk of chunks) {
    const prev = merged.at(-1);
    if (prev && !prev.pre && !chunk.pre) {
      prev.text += chunk.text;
    } else {
      merged.push({ ...chunk });
    }
  }
  for (const chunk of merged) {
    if (!chunk.pre) chunk.text = chunk.text.replace(/\n{3,}/g, '\n\n');
  }
  while (merged.length && !merged[0].pre) {
    merged[0].text = merged[0].text.replace(/^\n+/, '');
    if (merged[0].text) break;
    merged.shift();
  }
  while (merged.length && !merged[merged.length - 1].pre) {
    merged[merged.length - 1].text = merged[merged.length - 1].text.replace(/\n+$/, '');
    if (merged[merged.length - 1].text) break;
    merged.pop();
  }
  return merged.map((chunk) => chunk.text).join('');
}

/**
 * Computes clean `text/plain` and semantic `text/html` (when rich markup is
 * present) for the active DOM selection inside `container`.
 *
 * Returns `undefined` when there is no selection inside `container` or when
 * the selection is inside an editable control (`input`, `textarea`,
 * `contenteditable`, CodeMirror).
 */
export function selectionClipboard(container: HTMLElement): RichClipboardData | undefined {
  const selection = document.getSelection();
  if (!selection || selection.isCollapsed || !selection.rangeCount) return;
  let range = selection.getRangeAt(0);
  const common = range.commonAncestorContainer;
  let within = common instanceof Element ? common : common.parentElement;
  if (!within || !container.contains(within)) return;
  if (within.closest(EDITABLE_SELECTOR)) return;

  const hiddenAncestor = within.closest('[hidden]');
  if (hiddenAncestor && container.contains(hiddenAncestor)) return;
  if (isInsideClosedDetailsHidden(within, container)) return;
  if (within.tagName.toLowerCase() === 'details' && !within.hasAttribute('open')) {
    const summary = closedDetailsSummary(within);
    if (!summary || !range.intersectsNode(summary)) return;
    const clipped = clipRangeToElement(range, summary);
    if (!clipped) return;
    range = clipped;
    within = summary;
  }

  // Fenced code blocks, tool `<pre>` blocks, diffs, and read-only CodeMirror views stay pure plain text.
  if (within.closest('pre, .changes-diff, .inline-diff, .cm-content')) {
    return { plain: selection.toString() };
  }

  // Multi-cell table selection produces both TSV `text/plain` and clean `<table>` `text/html`.
  if (!within.closest('td, th')) {
    const table = within.closest('table');
    if (table) {
      return tableSelectionClipboard(range, table);
    }
  }

  const doc = container.ownerDocument;
  const startTable = closestTableInside(range.startContainer, within);
  const endTable = closestTableInside(range.endContainer, within);
  const hasBoundaryTables = startTable !== null || endTable !== null;
  const hasBoundaryMath =
    within.closest('math') !== null ||
    closestMathInside(range.startContainer, within) !== null ||
    closestMathInside(range.endContainer, within) !== null;
  const raw = cloneRangePreservingMath(range, within, container, doc, [startTable, endTable]);
  if (hasBoundaryTables) repairBoundaryTables(raw, within, range);

  const needsCleanPlain =
    hasBoundaryTables ||
    hasBoundaryMath ||
    raw.querySelector(CHROME_OR_SPECIAL_SELECTOR) !== null ||
    within.closest(
      'math, .markdown-math, .markdown-math-block, .task-mark, .plan-tasks, .plan-task-heading, .plan-task, details:not([open]), [hidden]',
    ) !== null;
  const plain = needsCleanPlain ? fragmentToPlainText(raw) : selection.toString();

  repairStartOrderedLists(raw, within, range);
  let sanitized = doc.createDocumentFragment();
  sanitized.append(...sanitizeNode(raw, doc));
  sanitized = wrapSemanticAncestors(sanitized, within, container, range, doc);

  if (!hasRichMarkup(sanitized)) {
    return { plain };
  }
  return {
    plain,
    html: serializeFragment(sanitized, doc),
  };
}

/**
 * `onCopy` handler for rendered reading surfaces (chat transcript, plans,
 * briefs, Markdown previews, expanded table lightboxes). Writes clean semantic
 * `text/html` alongside clean `text/plain` while keeping code blocks and
 * editable controls clean plain text.
 */
export function copyRichSelection(event: ReactClipboardEvent<HTMLElement>) {
  if (event.defaultPrevented) return;
  if (event.target instanceof Element && event.target.closest(EDITABLE_SELECTOR)) return;
  const data = selectionClipboard(event.currentTarget);
  if (!data) return;
  event.preventDefault();
  event.clipboardData.setData('text/plain', data.plain);
  if (data.html) {
    event.clipboardData.setData('text/html', data.html);
  }
}

/**
 * Serializes a rendered Markdown element (e.g. a message's `.markdown` body)
 * into clean semantic HTML with zero inline styles, classes, UI chrome, or
 * unsafe/internal links. Returns `undefined` when the element has no rich
 * markup (plain unformatted single paragraph).
 */
export function elementRichHtml(root: Element): string | undefined {
  const doc = root.ownerDocument;
  const sanitized = doc.createDocumentFragment();
  sanitized.append(...sanitizeChildren(root, doc));
  if (!hasRichMarkup(sanitized)) return undefined;
  return serializeFragment(sanitized, doc);
}

function preformattedRoot(root: Element): Element | null {
  if (root.matches('pre, .changes-diff, .inline-diff, .cm-content')) return root;
  if (root.children.length === 1 && root.firstElementChild?.matches('pre')) {
    const hasOutsideText = Array.from(root.childNodes).some(
      (node) => node.nodeType === Node.TEXT_NODE && (node.textContent ?? '').trim().length > 0,
    );
    if (!hasOutsideText) return root.firstElementChild;
  }
  return null;
}

/**
 * Serializes a rendered reading container into clean `text/plain` (stripping
 * UI chrome, hidden TeX annotations, and closed details bodies) alongside
 * clean semantic `text/html` when rich markup is present.
 */
export function elementClipboard(root: Element): RichClipboardData | undefined {
  const pre = preformattedRoot(root);
  if (pre) {
    const plain = pre.textContent ?? '';
    return plain.trim() ? { plain } : undefined;
  }
  const doc = root.ownerDocument;
  const clone = doc.createDocumentFragment();
  for (const child of root.childNodes) clone.append(child.cloneNode(true));
  const plain = fragmentToPlainText(clone);
  if (!plain.trim()) return undefined;
  const html = elementRichHtml(root);
  return html ? { plain, html } : { plain };
}

/**
 * Finds the rendered Markdown body element belonging directly to a chat
 * message `<article>`, excluding nested question/answer chips or sub-trees.
 */
export function messageMarkdownBody(article: Element): Element | null {
  return (
    article.querySelector(':scope > .markdown') ??
    article.querySelector(':scope > .bubble > .user-text.markdown') ??
    article.querySelector(':scope > details > .bubble > .user-text.markdown') ??
    article.querySelector(':scope > details > .markdown')
  );
}

const markdownProcessor = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkRehype, { allowDangerousHtml: true });

const breaksMarkdownProcessor = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkBreaks)
  .use(remarkRehype, { allowDangerousHtml: true });

function escapeHtml(text: string): string {
  return text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function escapeAttr(text: string): string {
  return escapeHtml(text).replace(/"/g, '&quot;');
}

interface HastResult {
  html: string;
  hasElement: boolean;
  text: string;
}

function serializeHastChildren(
  children: readonly HastContent[],
  stripWhitespaceText = false,
): HastResult {
  let html = '';
  let text = '';
  let hasElement = false;
  for (const child of children) {
    if (stripWhitespaceText && child.type === 'text' && !child.value.trim()) continue;
    const piece = serializeHastNode(child);
    html += piece.html;
    text += piece.text;
    if (piece.hasElement) hasElement = true;
  }
  return { html, hasElement, text };
}

function serializeHastNode(node: HastContent): HastResult {
  if (node.type === 'text') {
    const value = node.value;
    return { html: escapeHtml(value), hasElement: false, text: value };
  }
  if ((node.type as string) === 'raw' && 'value' in node && typeof node.value === 'string') {
    const value = node.value;
    return { html: escapeHtml(value), hasElement: false, text: value };
  }
  if (node.type !== 'element') return { html: '', hasElement: false, text: '' };

  const el: HastElement = node;
  const tag = el.tagName.toLowerCase();

  if (tag === 'input' && el.properties.type === 'checkbox') {
    const mark = el.properties.checked ? '☑' : '☐';
    return { html: mark, hasElement: false, text: mark };
  }
  if (DROPPED_TAGS.has(tag)) return { html: '', hasElement: false, text: '' };
  if (VOID_TAGS.has(tag)) return { html: `<${tag}>`, hasElement: true, text: '' };

  const outTag = NORMALIZED_TAG[tag] ?? tag;
  const inner = serializeHastChildren(el.children, CONTAINER_NO_TEXT_TAGS.has(outTag));

  if (tag === 'a') {
    const rawHref = el.properties.href;
    const href = safeExternalHref(typeof rawHref === 'string' ? rawHref : undefined);
    if (!href) return inner;
    if (!inner.text.trim()) return { html: '', hasElement: false, text: '' };
    return {
      html: `<a href="${escapeAttr(href)}">${inner.html}</a>`,
      hasElement: true,
      text: inner.text,
    };
  }

  if (!ALLOWED_TAGS.has(tag)) return inner;

  let attrs = '';
  if (outTag === 'ol') {
    const start = orderedListStart(
      el.properties.start !== undefined ? String(el.properties.start) : undefined,
    );
    if (start !== undefined && start !== 1) attrs = ` start="${start}"`;
  }

  if (outTag === 'td' || outTag === 'th') {
    return { html: `<${outTag}>${inner.html}</${outTag}>`, hasElement: true, text: inner.text };
  }
  if (!inner.html) return { html: '', hasElement: false, text: '' };
  if (BLOCK_PRUNABLE_TAGS.has(outTag) && !inner.text.trim() && !inner.html.includes('<br>')) {
    return { html: '', hasElement: false, text: '' };
  }
  return {
    html: `<${outTag}${attrs}>${inner.html}</${outTag}>`,
    hasElement: true,
    text: inner.text,
  };
}

/**
 * Converts raw Markdown source into clean semantic HTML (for Message Copy when
 * a rendered `.markdown` container is not mounted in the DOM). Returns
 * `undefined` for plain single-paragraph text with no formatting markup.
 */
export function markdownToRichHtml(
  markdown: string,
  options?: { breaks?: boolean },
): string | undefined {
  if (!markdown.trim()) return undefined;
  const processor = options?.breaks ? breaksMarkdownProcessor : markdownProcessor;
  const root = processor.runSync(processor.parse(markdown), markdown) as HastRoot;
  const blocks = root.children.filter((child) => !(child.type === 'text' && !child.value.trim()));
  if (blocks.length === 0) return undefined;
  if (blocks.length === 1 && blocks[0].type === 'element' && blocks[0].tagName === 'p') {
    const inner = serializeHastChildren(blocks[0].children);
    if (!inner.hasElement) return undefined;
  }
  const result = serializeHastChildren(blocks);
  return result.hasElement && result.html ? result.html : undefined;
}
