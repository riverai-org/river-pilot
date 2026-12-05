/**
 * Find in a conversation, as a browser finds in a page: the rendered text of
 * the transcript, matched as typed or as a regular expression, marked with
 * the CSS Custom Highlight API so the DOM React owns is never touched.
 */

export interface FindOptions {
  regex: boolean;
  matchCase: boolean;
}

/** The most matches one search marks; the count shows a `+` past it. */
export const MATCH_LIMIT = 2000;

/**
 * What `query` matches: its text, or the regular expression it spells.
 * Throws a `SyntaxError` for an invalid expression.
 */
export function findPattern(query: string, { regex, matchCase }: FindOptions): RegExp {
  const source = regex ? query : query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  return new RegExp(source, matchCase ? 'g' : 'gi');
}

/**
 * Where `pattern` matches in `text`, as `[start, end, start, end, …]`, up to
 * `limit` matches. Each line is searched on its own, so a match never spans
 * two lines and `^` and `$` match at a line's start and end. Empty matches
 * are skipped.
 */
export function findOffsets(
  text: string,
  pattern: RegExp,
  limit = MATCH_LIMIT,
): { offsets: number[]; more: boolean } {
  const search = new RegExp(
    pattern.source,
    pattern.flags.includes('g') ? pattern.flags : `${pattern.flags}g`,
  );
  const offsets: number[] = [];
  let start = 0;
  for (const line of text.split('\n')) {
    search.lastIndex = 0;
    for (let match = search.exec(line); match; match = search.exec(line)) {
      if (!match[0]) {
        search.lastIndex++;
        continue;
      }
      if (offsets.length === limit * 2) return { offsets, more: true };
      offsets.push(start + match.index, start + match.index + match[0].length);
    }
    start += line.length + 1;
  }
  return { offsets, more: false };
}

/** The text a search reads, and the nodes it came from. */
export interface TextIndex {
  /** The text as the page shows it, its collapsible whitespace collapsed. */
  text: string;
  nodes: Text[];
  /** Where each of `nodes` starts in `text`. */
  starts: number[];
  /** How long each node is in `text`. */
  lengths: number[];
  /** Each node's text when it was read: a match in a node changed since is dropped. */
  data: string[];
  /**
   * Where each position of a node in `text` is in its `data`, for a node
   * whose whitespace collapsed to fewer characters; otherwise the same.
   */
  maps: (number[] | undefined)[];
}

/** Elements whose text reads as its own block, apart from the text around it. */
const BLOCKS = new Set([
  'address',
  'article',
  'aside',
  'blockquote',
  'button',
  'dd',
  'details',
  'div',
  'dl',
  'dt',
  'figcaption',
  'figure',
  'footer',
  'h1',
  'h2',
  'h3',
  'h4',
  'h5',
  'h6',
  'header',
  'li',
  'nav',
  'ol',
  'p',
  'pre',
  'section',
  'summary',
  'table',
  'td',
  'th',
  'tr',
  'ul',
]);

/** Elements whose text is not text on the page. */
const UNREAD = new Set([
  'input',
  'noscript',
  'script',
  'select',
  'style',
  'svg',
  'template',
  'textarea',
]);

/** Whether `node` lies in a closed `<details>`, outside its summary. */
function folded(node: Node): boolean {
  const parent = node.parentElement;
  return (
    parent instanceof HTMLDetailsElement &&
    !parent.open &&
    !(node instanceof Element && node.localName === 'summary')
  );
}

/** Whether the text in `element` is left out of searches. */
function unread(element: Element): boolean {
  return (
    UNREAD.has(element.localName) ||
    element.hasAttribute('hidden') ||
    element.hasAttribute('data-find-skip')
  );
}

/**
 * The nearest element from `element` out to `root` laid out as a block:
 * one of BLOCKS, or one whose display is not inline, as a flex or grid
 * item is whatever its tag.
 */
function blockOf(
  element: Element,
  root: Element,
  blocks: Map<Element, Element>,
  layout: (element: Element) => Layout,
): Element {
  const known = blocks.get(element);
  if (known) return known;
  const parent = element.parentElement;
  const block =
    element === root || !parent || BLOCKS.has(element.localName) || layout(element).block
      ? element
      : blockOf(parent, root, blocks, layout);
  blocks.set(element, block);
  return block;
}

interface TextBuilder {
  parts: string[];
  nodes: Text[];
  starts: number[];
  lengths: number[];
  data: string[];
  maps: (number[] | undefined)[];
  length: number;
  /** The last character appended. */
  last: string;
  /** The last character is a collapsed space, which the page does not show at a line's end. */
  trailing: boolean;
}

const textBuilder = (): TextBuilder => ({
  parts: [],
  nodes: [],
  starts: [],
  lengths: [],
  data: [],
  maps: [],
  length: 0,
  last: '',
  trailing: false,
});

/**
 * Drops a collapsed space `into` ends with, as the page does at the end of
 * a line, and the node it was all of.
 */
function endLine(into: TextBuilder) {
  if (!into.trailing) return;
  into.trailing = false;
  const last = into.nodes.length - 1;
  const text = into.parts[into.parts.length - 1].slice(0, -1);
  into.length--;
  into.lengths[last]--;
  into.maps[last]?.pop();
  if (text) into.parts[into.parts.length - 1] = text;
  else {
    into.parts.pop();
    into.nodes.pop();
    into.starts.pop();
    into.lengths.pop();
    into.data.pop();
    into.maps.pop();
  }
  const tail = into.parts[into.parts.length - 1] ?? '';
  into.last = tail[tail.length - 1] ?? '';
}

const built = (text: TextBuilder): TextIndex => ({
  text: text.parts.join(''),
  nodes: text.nodes,
  starts: text.starts,
  lengths: text.lengths,
  data: text.data,
  maps: text.maps,
});

/** How an element lays out the whitespace in its text. */
type Spacing = 'collapse' | 'breaks' | 'preserve';

interface Layout {
  spacing: Spacing;
  /** Its display is not inline. */
  block: boolean;
}

/** How `element` lays out its text: its whitespace, and whether it is a block. */
function layoutOf(element: Element): Layout {
  const { whiteSpace, display } = getComputedStyle(element);
  const block = !!display && !display.startsWith('inline') && display !== 'contents';
  switch (whiteSpace) {
    case 'pre':
    case 'pre-wrap':
    case 'break-spaces':
      return { spacing: 'preserve', block };
    case 'pre-line':
      return { spacing: 'breaks', block };
    default:
      return { spacing: 'collapse', block };
  }
}

const COLLAPSIBLE = /[\t\n\r\f]| {2}/;
const SPACE = /[ \t\n\r\f]/;

/**
 * `data` as the page shows it under `spacing`: each run of collapsible
 * whitespace one space, with none at all after a space or at a line's
 * start (`spaced`); `pre-line` keeps its line breaks. Returns the text and,
 * when it is shorter than `data`, where each of its positions (and its
 * end) is in `data`.
 */
function shown(data: string, spacing: Spacing, spaced: boolean) {
  if (spacing === 'preserve' || (!COLLAPSIBLE.test(data) && !(spaced && SPACE.test(data[0]))))
    return { text: data, map: undefined };
  let text = '';
  const map: number[] = [];
  let space = spaced;
  for (let at = 0; at < data.length; at++) {
    const char = data[at];
    if (spacing === 'breaks' && char === '\n') {
      // The page drops a collapsed space before a kept line break.
      if (text.endsWith(' ')) {
        text = text.slice(0, -1);
        map.pop();
      }
      text += char;
      map.push(at);
      space = true;
    } else if (SPACE.test(char)) {
      if (space) continue;
      text += ' ';
      map.push(at);
      space = true;
    } else {
      text += char;
      map.push(at);
      space = false;
    }
  }
  map.push(data.length);
  return { text, map: text.length < data.length ? map : undefined };
}

/** How many nodes a reader walks between chances to pause. */
const NODES_PER_CHECK = 32;

/**
 * Appends the text under `root` to `into`, as the page reads it: text in
 * different blocks, or either side of a line break, is a line apart.
 * Hidden and folded content, form fields, and anything marked
 * `data-find-skip` are left out. Yields every NODES_PER_CHECK nodes, so a
 * caller can pause between them.
 */
function* appendText(root: Element, into: TextBuilder): Generator<void, void, void> {
  if (unread(root) || folded(root)) return;
  const blocks = new Map<Element, Element>();
  const layouts = new Map<Element, Layout>();
  const layout = (element: Element) => {
    let found = layouts.get(element);
    if (!found) {
      found = layoutOf(element);
      layouts.set(element, found);
    }
    return found;
  };
  let lastBlock: Element | undefined;
  let lineBreak = false;
  let walked = 0;
  const append = (node: Text) => {
    if (!node.data) return;
    const parent = node.parentElement ?? root;
    const { spacing } = layout(parent);
    const block = blockOf(parent, root, blocks, layout);
    const newLine = !!into.length && (lineBreak || block !== lastBlock);
    const spaced = newLine || !into.length || into.last === ' ' || into.last === '\n';
    const { text, map } = shown(node.data, spacing, spaced);
    if (!text) return;
    if (newLine) {
      endLine(into);
      into.parts.push('\n');
      into.length++;
    }
    lineBreak = false;
    lastBlock = block;
    into.nodes.push(node);
    into.starts.push(into.length);
    into.lengths.push(text.length);
    into.data.push(node.data);
    into.maps.push(map);
    into.parts.push(text);
    into.length += text.length;
    into.last = text[text.length - 1];
    into.trailing = spacing !== 'preserve' && into.last === ' ';
  };
  // The nodes under `root` in page order, never entering an element left
  // out: walked here rather than by a TreeWalker's filter, which calls back
  // into script for every node and took most of a long message's reading.
  let node: Node | null = root.firstChild;
  while (node) {
    if (++walked % NODES_PER_CHECK === 0) yield;
    let enter = false;
    if (node.nodeType === Node.TEXT_NODE) {
      if (!folded(node)) append(node as Text);
    } else if (node instanceof Element && !folded(node) && !unread(node)) {
      if (node.localName === 'br') lineBreak = true;
      else enter = true;
    }
    if (enter && node.firstChild) {
      node = node.firstChild;
      continue;
    }
    // On to the next node after this one and what it holds. A node taken
    // off the page while the reader paused ends the walk, as its row changed.
    while (node && node !== root && !node.nextSibling) node = node.parentNode;
    node = node && node !== root ? node.nextSibling : null;
  }
  endLine(into);
}

/** The text under `root`, as `appendText` reads it, at once. */
export function collectText(root: Element): TextIndex {
  const into = textBuilder();
  const steps = appendText(root, into);
  while (!steps.next().done);
  return built(into);
}

/** How long one slice of reading or measuring the transcript may hold the main thread. */
const SLICE_MS = 8;

/** The continuations `nextTask` holds, in order, and the channel that runs them. */
const continuations: (() => void)[] = [];
let tasks: MessageChannel | undefined;

/**
 * Resolves on a later task: a message posted to the window's own channel,
 * which runs after the messages posted before it, React's scheduled work
 * among them. A timer did not: WebKit ran a due timer ahead of messages
 * posted before it, so slices chained by timers held them back for several
 * slices in a row.
 */
function nextTask(): Promise<void> {
  if (typeof MessageChannel === 'undefined')
    return new Promise((resolve) => setTimeout(resolve, 0));
  if (!tasks) {
    tasks = new MessageChannel();
    tasks.port1.onmessage = () => continuations.shift()?.();
    // Under Node (the unit tests), a port with a listener keeps the process alive.
    (tasks.port1 as { unref?: () => void }).unref?.();
  }
  const channel = tasks;
  return new Promise((resolve) => {
    continuations.push(resolve);
    channel.port2.postMessage(null);
  });
}

/** The child of `root` that holds `node`. */
function rowOf(root: Element, node: Node): Element | undefined {
  for (let current: Node | null = node; current; current = current.parentNode) {
    if (current.parentNode === root) return current instanceof Element ? current : undefined;
  }
  return undefined;
}

/**
 * Where `pattern` matches in one row, as `findOffsets` finds them, cut
 * where a search cut at MATCH_LIMIT stopped reading: `more` when the row
 * has more matches than `offsets` holds.
 */
export interface RowMatches {
  offsets: number[];
  more: boolean;
}

/** A row's text, the key that names it to the find worker, and what the last search found in it. */
export interface RowText {
  key: number;
  index: TextIndex;
  found?: RowMatches & { pattern: RegExp };
}

/**
 * How many matches a search cut at MATCH_LIMIT has read after a row with
 * `count` matches found, or `more` than those: past the limit, then.
 */
const readPast = (total: number, count: number, more: boolean) =>
  more ? MATCH_LIMIT + 1 : total + count;

/**
 * Whether a row's `count` matches found, cut where `more` says, serve a
 * search that read `total` matches before it.
 */
const serves = (total: number, count: number, more: boolean) =>
  !more || total + count >= MATCH_LIMIT;

/** A row (child) of the transcript, and what the last search found and measured in it. */
interface Row extends RowText {
  element: Element;
  measured?: Measured;
  /** How often the row scrolled inside or was restyled, which moves its matches. */
  moves: number;
}

/** Where the row was, as `boxIn` reads it. */
interface Box {
  top: number;
  bottom: number;
  left: number;
  right: number;
}

/** Where a search placed a row's matches within MATCH_LIMIT. */
interface Measured {
  /** How many of the row's first matches were within MATCH_LIMIT. */
  take: number;
  /** When measured: the chat's `clientWidth` and `clientHeight`, the row's `moves`, `restyles`. */
  width: number;
  height: number;
  moves: number;
  restyles: number;
  box: Box;
  /** Which of the row's matches show: their positions in `found`. */
  kept: number[];
  ranges: Range[];
  places: MatchPlace[];
}

/**
 * The rows of `root`. A row read before and unchanged since comes from
 * `rows`; another is read anew, under a new `key()`. Reading yields the
 * main thread every SLICE_MS, inside a long row too, and stops with `null`
 * once `live()` is false. A row is kept in `rows` only when `version()`
 * did not move while it was read.
 */
async function readRows(
  root: Element,
  rows: WeakMap<Element, Row>,
  live: () => boolean,
  version: () => number,
  key: () => number,
): Promise<Row[] | null> {
  const read: Row[] = [];
  let deadline = performance.now() + SLICE_MS;
  const pause = async () => {
    await nextTask();
    deadline = performance.now() + SLICE_MS;
    return live();
  };
  for (const element of [...root.children]) {
    let row = rows.get(element);
    if (!row) {
      const seen = version();
      const own = textBuilder();
      const steps = appendText(element, own);
      while (!steps.next().done) if (performance.now() > deadline && !(await pause())) return null;
      row = { element, key: key(), index: built(own), moves: 0 };
      if (version() === seen) rows.set(element, row);
    }
    read.push(row);
    if (performance.now() > deadline && !(await pause())) return null;
  }
  return read;
}

/** Where the chat's scrolled content starts, in the window. */
const contentTop = (viewport: HTMLElement) =>
  viewport.getBoundingClientRect().top - viewport.scrollTop;

/** Where `element` is: top and bottom in the chat's scrolled content, sides in the window. */
function boxIn(element: Element, origin: number): Box {
  const { top, bottom, left, right } = element.getBoundingClientRect();
  return { top: top - origin, bottom: bottom - origin, left, right };
}

const sameBox = (a: Box, b: Box) =>
  a.top === b.top && a.bottom === b.bottom && a.left === b.left && a.right === b.right;

/** The position in `index.nodes` of the node holding `offset`: the last starting at (a start) or before (an end) it. */
function nodeAt(index: TextIndex, offset: number, end: boolean): number {
  let low = 0;
  let high = index.starts.length - 1;
  while (low < high) {
    const middle = (low + high + 1) >> 1;
    const start = index.starts[middle];
    if (start < offset || (!end && start === offset)) low = middle;
    else high = middle - 1;
  }
  return low;
}

/** Position `position` of `index.text` as an offset in the text of the node at `at`. */
function offsetIn(index: TextIndex, at: number, position: number): number {
  const local = Math.min(Math.max(position - index.starts[at], 0), index.lengths[at]);
  return index.maps[at]?.[local] ?? local;
}

/**
 * Whether `range`, which `textRange(index, start, end)` made, still has
 * the boundaries it was made with. A live range follows text added or
 * removed around it, and text written over its node, as a reply streams
 * in, collapses or cuts it. A change that leaves its boundaries where they
 * were (text as long rewritten inside it, text arriving between its nodes)
 * is not seen here: the row it changed is read again (`changed`).
 */
function rangeHolds(range: Range, index: TextIndex, start: number, end: number): boolean {
  const first = nodeAt(index, start, false);
  const last = nodeAt(index, end, true);
  return (
    range.startContainer === index.nodes[first] &&
    range.startOffset === offsetIn(index, first, start) &&
    range.endContainer === index.nodes[last] &&
    range.endOffset === offsetIn(index, last, end)
  );
}

/** Collapses each whitespace run to one space, to compare text as the page shows it. */
const collapsed = (text: string) => text.replace(/[ \t\n\r\f]+/g, ' ');

/**
 * The range of the page `index.text` spans from `start` to `end`, or
 * `null` when it no longer holds that text: a node it spans left the page
 * or changed where the match lies, or text arrived between its nodes.
 * Text added after the match, as a reply streams into its node, keeps it.
 */
export function textRange(index: TextIndex, start: number, end: number): Range | null {
  const first = nodeAt(index, start, false);
  const last = nodeAt(index, end, true);
  const offset = (at: number, position: number) => offsetIn(index, at, position);
  for (let at = first; at <= last; at++) {
    const node = index.nodes[at];
    const from = offset(at, start);
    const to = offset(at, end);
    if (!node.isConnected || node.data.slice(from, to) !== index.data[at].slice(from, to))
      return null;
  }
  const range = document.createRange();
  range.setStart(index.nodes[first], offset(first, start));
  range.setEnd(index.nodes[last], offset(last, end));
  if (first !== last && collapsed(range.toString()) !== collapsed(index.text.slice(start, end)))
    return null;
  return range;
}

/**
 * Marks an element that clips text it can show in full, such as a long
 * message folded to a few lines. Find keeps the matches it hides and, to
 * show one, sends it `FIND_REVEAL`, which it handles by unfolding before
 * the event returns.
 */
export const REVEAL_ATTRIBUTE = 'data-find-reveal';
export const FIND_REVEAL = 'river-pilot-find-reveal';

const clipping = (overflow: string) => overflow === 'hidden' || overflow === 'clip';
const scrolling = (overflow: string) => overflow === 'auto' || overflow === 'scroll';

interface Overflow {
  box: DOMRect;
  /** It cuts off what overflows it on this axis. */
  clipX: boolean;
  clipY: boolean;
  /** What overflows it on this axis can be brought into its box: it scrolls, or unfolds. */
  reachX: boolean;
  reachY: boolean;
}

/** Where a match shows, or would once scrolled or unfolded into view: its top and bottom in the chat's scrolled content. */
export interface MatchPlace {
  top: number;
  bottom: number;
  /** It is scrolled or folded out of the box of an element around it, so it does not show now. */
  out: boolean;
}

/**
 * Where a match under `root` shows in `viewport`'s content, or `null` when
 * it cannot show: it is not rendered, or an element around it that cuts
 * off its overflow cuts it off. A scroller or a folded element between the
 * match and such an element can bring the match anywhere in its own box,
 * so that box is what the outer element is checked against. A match out
 * of a scroller's or folded element's box is placed at the box's nearer
 * edge, so places stay in page order. Each element is measured once, so
 * one measure serves one search; a scroll inside the chat moves places.
 */
export function matchPlaces(
  root: Element,
  viewport: HTMLElement,
): (range: Range) => MatchPlace | null {
  const origin = contentTop(viewport);
  const rendered = new Map<Element, boolean>();
  const overflows = new Map<Element, Overflow | null>();
  const overflow = (element: Element) => {
    let found = overflows.get(element);
    if (found === undefined) {
      const style = getComputedStyle(element);
      const reveal = element.hasAttribute(REVEAL_ATTRIBUTE);
      const clipX = !reveal && clipping(style.overflowX);
      const clipY = !reveal && clipping(style.overflowY);
      const reachX = reveal || scrolling(style.overflowX);
      const reachY = reveal || scrolling(style.overflowY);
      found =
        clipX || clipY || reachX || reachY
          ? { box: element.getBoundingClientRect(), clipX, clipY, reachX, reachY }
          : null;
      overflows.set(element, found);
    }
    return found;
  };
  return (range) => {
    const element = range.startContainer.parentElement;
    if (!element) return null;
    let shown = rendered.get(element);
    if (shown === undefined) {
      shown =
        typeof element.checkVisibility === 'function'
          ? element.checkVisibility({ visibilityProperty: true })
          : element.getClientRects().length > 0;
      rendered.set(element, shown);
    }
    if (!shown) return null;
    const { left, right, top, bottom } = range.getBoundingClientRect();
    // Where the match can be brought, checked against each clipping
    // element; and where it shows now, held inside each scroller or folded
    // element it is out of, which keeps places in page order.
    const reach = { left, right, top, bottom };
    let [placeTop, placeBottom] = [top, bottom];
    let [nowLeft, nowRight] = [left, right];
    let out = false;
    for (let ancestor: Element | null = element; ancestor && ancestor !== root;) {
      const box = overflow(ancestor);
      if (box) {
        const { left, right, top, bottom } = box.box;
        if (box.clipX && (reach.right <= left || reach.left >= right)) return null;
        if (box.clipY && (reach.bottom <= top || reach.top >= bottom)) return null;
        if (box.reachX) {
          [reach.left, reach.right] = [left, right];
          out ||= nowRight <= left || nowLeft >= right;
          nowLeft = Math.min(Math.max(nowLeft, left), right);
          nowRight = Math.min(Math.max(nowRight, left), right);
        }
        if (box.reachY) {
          [reach.top, reach.bottom] = [top, bottom];
          out ||= placeBottom <= top || placeTop >= bottom;
          placeTop = Math.min(Math.max(placeTop, top), bottom);
          placeBottom = Math.min(Math.max(placeBottom, top), bottom);
        }
      }
      ancestor = ancestor.parentElement;
    }
    return { top: placeTop - origin, bottom: placeBottom - origin, out };
  };
}

/**
 * The match to start at, where the chat shows its scrolled content from
 * `top` to `bottom`: the first, in page order, that shows whole there, so
 * starting on it needs no scroll; else the first whose place ends below
 * `top`; else the last, when all are above it.
 */
export function nearestMatch(places: readonly MatchPlace[], top: number, bottom: number): number {
  // A place with no height shows nothing.
  const whole = places.findIndex(
    (place) => !place.out && place.bottom > place.top && place.top >= top && place.bottom <= bottom,
  );
  if (whole !== -1) return whole;
  const below = places.findIndex((place) => place.bottom > top);
  return below === -1 ? places.length - 1 : below;
}

/** Where a match starts, fixed when it was selected. */
export interface MatchAnchor {
  node: Node;
  offset: number;
}

/**
 * Where `anchor`, on the page still, falls among `ranges`: the first match
 * starting at or after it, or the last.
 */
export function sameMatch(ranges: readonly Range[], anchor: MatchAnchor): number {
  const point = document.createRange();
  const length =
    anchor.node instanceof CharacterData ? anchor.node.length : anchor.node.childNodes.length;
  point.setStart(anchor.node, Math.min(anchor.offset, length));
  let low = 0;
  let high = ranges.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if (ranges[middle].compareBoundaryPoints(Range.START_TO_START, point) >= 0) high = middle;
    else low = middle + 1;
  }
  return Math.min(low, ranges.length - 1);
}

/** How far to scroll so `[start, end]` shows within `[low, high]`, with a margin. */
function distance(start: number, end: number, low: number, high: number): number {
  const margin = Math.min(32, (high - low) / 4);
  if (start < low) return start - low - margin;
  if (end > high) return end - high + margin;
  return 0;
}

/**
 * Brings `range` into view. Going out from the match, an element folding
 * it away unfolds (`FIND_REVEAL`), and each element scrolling it out of
 * sight scrolls just far enough, sideways or down. Last, `viewport`
 * centers it when it is outside the viewport or under the `cover` pixels
 * its top edge hides.
 */
export function revealRange(range: Range, viewport: HTMLElement, cover: number) {
  for (let element = range.startContainer.parentElement; element; element = element.parentElement) {
    const outer = element === viewport;
    if (element.hasAttribute(REVEAL_ATTRIBUTE)) {
      const box = element.getBoundingClientRect();
      const { top, bottom } = range.getBoundingClientRect();
      if (top < box.top || bottom > box.bottom) element.dispatchEvent(new Event(FIND_REVEAL));
    }
    const wide = element.scrollWidth > element.clientWidth;
    const tall = !outer && element.scrollHeight > element.clientHeight;
    if (wide || tall) {
      const style = getComputedStyle(element);
      const box = element.getBoundingClientRect();
      const match = range.getBoundingClientRect();
      if (wide && scrolling(style.overflowX))
        element.scrollLeft += distance(match.left, match.right, box.left, box.right);
      if (tall && scrolling(style.overflowY))
        element.scrollTop += distance(match.top, match.bottom, box.top, box.bottom);
    }
    if (outer) break;
  }
  const view = viewport.getBoundingClientRect();
  const { top, bottom } = range.getBoundingClientRect();
  const visibleTop = view.top + cover;
  if (top < visibleTop || bottom > view.bottom)
    viewport.scrollTop += (top + bottom) / 2 - (visibleTop + view.bottom) / 2;
}

const MATCHES = 'chat-find';
const CURRENT = 'chat-find-current';

function highlight(name: string, priority: number): Highlight | undefined {
  if (typeof Highlight === 'undefined' || !CSS.highlights) return undefined;
  let marks = CSS.highlights.get(name);
  if (!marks) {
    marks = new Highlight();
    marks.priority = priority;
    CSS.highlights.set(name, marks);
  }
  return marks;
}

/** The most matches marked at once. */
const MARKED_LIMIT = 500;

/**
 * One find bar's marks in the window's highlights, which every chat on
 * screen shares. WebKit repaints every registered range on every frame
 * (2,000 ranges cost a quarter second a frame), so only the matches placed
 * where `viewport` shows, and then the nearest within half a screen of it,
 * are registered, and `scrolled` moves them. Without the Highlight API
 * (WebKit before Safari 17.2) nothing is marked, and moving between
 * matches still scrolls to them.
 */
export function findMarks() {
  let matches: readonly Range[] = [];
  let places: readonly MatchPlace[] = [];
  let current: Range | undefined;
  let viewport: HTMLElement | undefined;
  let marked = new Set<Range>();
  const mark = () => {
    const all = highlight(MATCHES, 0);
    if (!all) return;
    const shown: number[] = [];
    const near: { at: number; distance: number }[] = [];
    if (viewport) {
      const top = viewport.scrollTop;
      const bottom = top + viewport.clientHeight;
      const margin = viewport.clientHeight / 2;
      places.forEach((place, at) => {
        // A match scrolled out of an output shows, and is marked, once that
        // output scrolls it back, which places the matches again.
        if (place.out) return;
        const distance = place.top > bottom ? place.top - bottom : top - place.bottom;
        if (distance <= 0) shown.push(at);
        else if (distance <= margin) near.push({ at, distance });
      });
      near.sort((a, b) => a.distance - b.distance);
    }
    const next = new Set(
      [...shown, ...near.map(({ at }) => at)].slice(0, MARKED_LIMIT).map((at) => matches[at]),
    );
    for (const range of marked) if (!next.has(range)) all.delete(range);
    for (const range of next) if (!marked.has(range)) all.add(range);
    marked = next;
  };
  return {
    show(
      next: readonly Range[],
      nextPlaces: readonly MatchPlace[],
      focus: Range | undefined,
      scroller?: HTMLElement,
    ) {
      matches = next;
      places = nextPlaces;
      viewport = scroller ?? viewport;
      const selected = highlight(CURRENT, 1);
      if (selected && focus !== current) {
        if (current) selected.delete(current);
        if (focus) selected.add(focus);
      }
      current = focus;
      mark();
    },
    scrolled: mark,
  };
}

/** A search the find worker runs. */
export interface FindRequest {
  id: number;
  source: string;
  flags: string;
  /** The rows of the transcript, in order; the worker keeps their text for later searches. */
  keys: number[];
  /** The text of each row the worker does not hold yet. */
  texts: [number, string][];
  /** For each of `keys`, the matches found in it before and whether it has more, if any. */
  known: ([number, boolean] | null)[];
}

/** The find worker's answer to the request with its `id`: `answerFind`'s `found`. */
export interface FindReply {
  id: number;
  found: (RowMatches | null)[];
}

/**
 * The find worker's answer to `request`, with `held` the text it kept from
 * the request before: what it found in each row it searched, and the text
 * to keep. It reads the rows in order and stops once it is past
 * MATCH_LIMIT, as a search of the whole transcript would; a row it did not
 * search is `null`. Throws for a row whose text it neither holds nor was
 * sent.
 */
export function answerFind(request: FindRequest, held: ReadonlyMap<number, string>) {
  const sent = new Map(request.texts);
  const text = (key: number) => {
    const found = sent.get(key) ?? held.get(key);
    if (found === undefined) throw new Error(`the find worker holds no text for row ${key}`);
    return found;
  };
  const pattern = new RegExp(request.source, request.flags);
  let total = 0;
  const found = request.keys.map((key, at): RowMatches | null => {
    if (total > MATCH_LIMIT) return null;
    const known = request.known[at];
    if (known && serves(total, ...known)) {
      total = readPast(total, ...known);
      return null;
    }
    const matches = findOffsets(text(key), pattern, MATCH_LIMIT - total);
    total = readPast(total, matches.offsets.length / 2, matches.more);
    return matches;
  });
  return { found, held: new Map(request.keys.map((key): [number, string] => [key, text(key)])) };
}

/** How long a search may run before it stops as too slow. */
export const SEARCH_TIMEOUT_MS = 2000;

type Outcome = (RowMatches | null)[] | { error: string } | Error | null;

/**
 * Runs searches in a worker, so a pattern that backtracks for seconds never
 * stalls the window. A new search stops the one still running, which
 * resolves `null`; one running past `SEARCH_TIMEOUT_MS` stops and resolves
 * an error to show; a failed worker rejects. The worker keeps the text of
 * the rows it was last given, so it is sent only the text of rows it has
 * not seen.
 */
export function textMatcher() {
  let worker: Worker | undefined;
  let held = new Set<number>();
  let running: { timer: number; done(outcome: Outcome): void } | undefined;
  let next = 0;
  const settle = (outcome: Outcome) => {
    const search = running;
    running = undefined;
    if (!search) return;
    window.clearTimeout(search.timer);
    search.done(outcome);
  };
  const stop = (outcome: Outcome) => {
    worker?.terminate();
    worker = undefined;
    held = new Set();
    settle(outcome);
  };
  return {
    /**
     * What `pattern` matches in each of `rows`, the transcript's rows in
     * order, that `answerFind` searched; the worker keeps their text for
     * the searches after.
     */
    find(
      pattern: RegExp,
      rows: readonly RowText[],
    ): Promise<(RowMatches | null)[] | { error: string } | null> {
      if (running) stop(null);
      const active = (worker ??= new Worker(new URL('./findInChat.worker.ts', import.meta.url), {
        type: 'module',
        name: 'chat-find',
      }));
      const id = ++next;
      return new Promise((resolve, reject) => {
        running = {
          timer: window.setTimeout(() => stop({ error: 'Too slow to match' }), SEARCH_TIMEOUT_MS),
          done: (outcome) => (outcome instanceof Error ? reject(outcome) : resolve(outcome)),
        };
        active.onmessage = ({ data }: MessageEvent<FindReply>) => {
          if (data.id === id) settle(data.found);
        };
        active.onerror = (event) =>
          stop(new Error(`Find in conversation failed: ${event.message}`));
        active.onmessageerror = () =>
          stop(new Error('Find in conversation failed: the worker sent an unreadable result'));
        active.postMessage({
          id,
          source: pattern.source,
          flags: pattern.flags,
          keys: rows.map((row) => row.key),
          texts: rows.filter((row) => !held.has(row.key)).map((row) => [row.key, row.index.text]),
          known: rows.map((row): [number, boolean] | null => {
            const found = row.found;
            return found?.pattern === pattern ? [found.offsets.length / 2, found.more] : null;
          }),
        } satisfies FindRequest);
        held = new Set(rows.map((row) => row.key));
      });
    },
    dispose() {
      stop(null);
    },
  };
}

export type FindStatus = { count: number; current: number; more: boolean } | { error: string };

/** The chat a search scrolls, and how much of its top the find bar covers. */
export interface FindView {
  viewport: HTMLElement;
  cover(): number;
}

/**
 * One find bar's search: the rows it read, what it found and measured in
 * each, and the match it is on. Searching again after the transcript
 * changed searches only the rows that changed, and measures only the rows
 * that changed or moved, keeping the ranges of the rest. A new pattern
 * starts at the match nearest the reading position and scrolls to it,
 * unless the reader is past every match a search cut at the limit kept;
 * searching the same pattern again stays on the match it was on and does
 * not scroll.
 */
export function findSession() {
  const marks = findMarks();
  const matcher = textMatcher();
  // Each row of the transcript, kept until a mutation in it.
  let rows = new WeakMap<Element, Row>();
  let keys = 0;
  let changes = 0;
  // How often the transcript was restyled around its rows, which moves every match.
  let restyles = 0;
  let ranges: Range[] = [];
  let places: MatchPlace[] = [];
  let current = -1;
  // Where the current match starts. Its live range collapses when React
  // rewrites a streaming text node in place; this stays where it was.
  let anchor: MatchAnchor | undefined;
  let searched: RegExp | undefined;
  let generation = 0;
  // A new pattern's first finished search starts at the nearest match.
  let fresh = false;
  const focus = (next: number, view?: FindView, reveal = false) => {
    current = next;
    const range = ranges[next];
    anchor = range ? { node: range.startContainer, offset: range.startOffset } : undefined;
    if (view && range && reveal) revealRange(range, view.viewport, view.cover());
    marks.show(ranges, places, range, view?.viewport);
  };
  return {
    /** Forgets the rows `records` changed under `root`. */
    changed(root: Element, records: readonly MutationRecord[]) {
      changes++;
      for (const record of records) {
        const row = rowOf(root, record.target);
        if (row) rows.delete(row);
      }
    },
    /** Notes that the row holding `node` scrolled inside or was restyled: its matches moved. */
    moved(root: Element, node: Node) {
      const element = rowOf(root, node);
      const row = element && rows.get(element);
      if (row) row.moves++;
    },
    /** Notes that the transcript was restyled around its rows, which moves every match. */
    restyled() {
      restyles++;
    },
    /** Forgets all rows read, when the transcript stops being watched. */
    forget() {
      changes++;
      rows = new WeakMap();
    },
    /** Unmarks every match and drops any search still running. */
    clear() {
      ranges = [];
      places = [];
      searched = undefined;
      generation++;
      focus(-1);
    },
    /** Marks `pattern` in `root`; `null` when a newer search or `clear` replaced it. */
    async search(root: Element, pattern: RegExp, view: FindView): Promise<FindStatus | null> {
      if (pattern !== searched) fresh = true;
      searched = pattern;
      const run = ++generation;
      const live = () => run === generation;
      const read = await readRows(
        root,
        rows,
        live,
        () => changes,
        () => ++keys,
      );
      if (!read) return null;
      // The rows within the limit, as a search cut there keeps them;
      // `undefined` while one of them is still to be searched.
      const prefix = () => {
        const kept: { row: Row; found: RowMatches; take: number }[] = [];
        let total = 0;
        for (const row of read) {
          if (total > MATCH_LIMIT) break;
          const found = row.found?.pattern === pattern ? row.found : undefined;
          if (!found) return undefined;
          const count = found.offsets.length / 2;
          if (!serves(total, count, found.more)) return undefined;
          const take = Math.min(count, MATCH_LIMIT - total);
          if (take) kept.push({ row, found, take });
          total = readPast(total, count, found.more);
        }
        return { kept, more: total > MATCH_LIMIT };
      };
      let within = prefix();
      if (!within) {
        const result = await matcher.find(pattern, read);
        if (!result || !live()) return null;
        if ('error' in result) {
          ranges = [];
          places = [];
          focus(-1);
          return result;
        }
        read.forEach((row, at) => {
          const found = result[at];
          if (!found) return;
          row.found = { pattern, ...found };
          row.measured = undefined;
        });
        within = prefix();
        if (!within)
          throw new Error(
            'Find in conversation failed: the worker left a row within the limit unsearched',
          );
      }
      const { kept, more } = within;
      // A row unchanged, where it was, in a chat of the same size, keeps
      // its places and ranges. Measuring a match can be slow in a long code
      // block: measure in slices, each with fresh measurements in case the
      // chat moved.
      const { viewport } = view;
      const width = viewport.clientWidth;
      const height = viewport.clientHeight;
      let place = matchPlaces(root, viewport);
      let origin = contentTop(viewport);
      let deadline = performance.now() + SLICE_MS;
      let pauses = 0;
      const pause = async () => {
        await nextTask();
        if (!live()) return false;
        pauses++;
        place = matchPlaces(root, viewport);
        origin = contentTop(viewport);
        deadline = performance.now() + SLICE_MS;
        return true;
      };
      // Each row's measurements, and how many pauses the search had made
      // when it measured them anew.
      const measures = new Map<Row, { measured: Measured; at?: number }>();
      for (const { row, found, take } of kept) {
        if (performance.now() > deadline && !(await pause())) return null;
        const box = boxIn(row.element, origin);
        const known = row.measured;
        if (
          known &&
          known.take === take &&
          known.width === width &&
          known.height === height &&
          known.moves === row.moves &&
          known.restyles === restyles &&
          sameBox(known.box, box)
        ) {
          measures.set(row, { measured: known });
          continue;
        }
        const measured: Measured = {
          take,
          width,
          height,
          moves: row.moves,
          restyles,
          box,
          kept: [],
          ranges: [],
          places: [],
        };
        measures.set(row, { measured, at: pauses });
        for (let at = 0; at < take; at++) {
          if (performance.now() > deadline && !(await pause())) return null;
          const range = textRange(row.index, found.offsets[at * 2], found.offsets[at * 2 + 1]);
          const where = range && place(range);
          if (!where) continue;
          measured.kept.push(at);
          measured.ranges.push(range);
          measured.places.push(where);
        }
        row.measured = measured;
      }
      // A live range measured before a pause collapses when a reply streams
      // into its node meanwhile, as does one in a row changed since it was
      // read: build those ranges again now, with no pause before they are
      // marked. The rest hold, and are kept: building every range again
      // held the window up to 20 ms after a search of 2,000 matches.
      ranges = [];
      places = [];
      for (const { row, found } of kept) {
        const { measured: known, at: measuredAt = pauses } = measures.get(row)!;
        let measured = known;
        if (
          rows.get(row.element) !== row ||
          row.element.parentNode !== root ||
          (measuredAt < pauses &&
            !known.kept.every((at, position) =>
              rangeHolds(
                known.ranges[position],
                row.index,
                found.offsets[at * 2],
                found.offsets[at * 2 + 1],
              ),
            ))
        ) {
          measured = { ...known, kept: [], ranges: [], places: [] };
          for (const [position, at] of known.kept.entries()) {
            const range = textRange(row.index, found.offsets[at * 2], found.offsets[at * 2 + 1]);
            if (!range) continue;
            measured.kept.push(at);
            measured.ranges.push(range);
            measured.places.push(known.places[position]);
          }
          row.measured = measured;
        }
        ranges.push(...measured.ranges);
        places.push(...measured.places);
      }
      const top = viewport.scrollTop + view.cover();
      let next = -1;
      if (ranges.length && fresh)
        next = nearestMatch(places, top, viewport.scrollTop + viewport.clientHeight);
      else if (ranges.length)
        next = anchor?.node.isConnected
          ? sameMatch(ranges, anchor)
          : Math.min(Math.max(current, 0), ranges.length - 1);
      // A search cut at the limit keeps the first matches in the text. When
      // the reader is past them all, the nearest match is not among those
      // kept: it starts on the last kept, and stays where the reader is.
      const past = more && next >= 0 && places[next].bottom <= top;
      focus(next, view, fresh && !past);
      fresh = false;
      return { count: ranges.length, current: next, more };
    },
    /** Moves `delta` matches on, wrapping around, and scrolls to it; the match's position. */
    step(delta: number, view: FindView): number | undefined {
      if (!ranges.length) return undefined;
      focus((current + delta + ranges.length) % ranges.length, view, true);
      return current;
    },
    /** Moves the marks with the chat's own scrolling. */
    scrolled() {
      marks.scrolled();
    },
    dispose() {
      generation++;
      matcher.dispose();
      marks.show([], [], undefined);
    },
  };
}
