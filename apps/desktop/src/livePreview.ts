import { syntaxTree } from '@codemirror/language';
import { decodeNamedCharacterReference } from 'decode-named-character-reference';
import {
  StateEffect,
  StateField,
  type EditorState,
  type Extension,
  type Line,
  type Range,
  type Transaction,
} from '@codemirror/state';
import {
  Decoration,
  EditorView,
  ViewPlugin,
  WidgetType,
  type DecorationSet,
  type ViewUpdate,
} from '@codemirror/view';
import { externalBrowserClickLabel, isExternalBrowserClick, isMac } from './keys';

type SyntaxNode = ReturnType<ReturnType<typeof syntaxTree>['resolveInner']>;

/** Renders the blocks a live preview shows as their Markdown output, and opens links. */
export interface LivePreviewHost {
  /** Renders Markdown into a widget element until `release` is called for it. */
  render(element: HTMLElement, source: string): void;
  release(element: HTMLElement): void;
  /** Opens a link the user Command/Ctrl-clicked; `anchor` places any error. */
  open(href: string, anchor: HTMLElement, options?: { externalBrowser?: boolean }): void;
}

const LIVE_LINK_DRAG_THRESHOLD_PX = 4;

interface SelectionSnapshot {
  anchorNode: Node | null;
  anchorOffset: number;
  focusNode: Node | null;
  focusOffset: number;
  text: string;
}

interface PendingExternalLink {
  href: string;
  link: HTMLElement;
  downX: number;
  downY: number;
  moved: boolean;
  released: boolean;
  selectionBefore: SelectionSnapshot | null;
}

function snapshotLiveSelection(doc: Document): SelectionSnapshot | null {
  const selection = doc.getSelection();
  if (!selection || selection.isCollapsed || selection.rangeCount === 0) return null;
  const text = selection.toString();
  if (text.length === 0) return null;
  return {
    anchorNode: selection.anchorNode,
    anchorOffset: selection.anchorOffset,
    focusNode: selection.focusNode,
    focusOffset: selection.focusOffset,
    text,
  };
}

function sameLiveSelection(a: SelectionSnapshot | null, b: SelectionSnapshot | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.anchorNode === b.anchorNode &&
    a.anchorOffset === b.anchorOffset &&
    a.focusNode === b.focusNode &&
    a.focusOffset === b.focusOffset &&
    a.text === b.text
  );
}

function isWebHref(href: string): boolean {
  return /^https?:\/\//i.test(href);
}

/**
 * Obsidian-style live preview for a Markdown editor: the document renders as
 * formatted text, and the Markdown syntax of the element under the cursor —
 * the line for headings, quotes, and rules; the span for emphasis, code, and
 * links; the whole block for tables, diagrams, math, and images — shows as
 * source to edit. Source shows only while the editor holds the page's focus:
 * it stays while the window is in the background and hides when focus moves
 * elsewhere in the app.
 */
export function livePreview(host: LivePreviewHost): Extension {
  const blocks = StateField.define<DecorationSet>({
    create: (state) => blockDecorations(state, host),
    update: (value, transaction) =>
      changesPreview(transaction) ? blockDecorations(transaction.state, host) : value,
    provide: (field) => EditorView.decorations.from(field),
  });
  let pendingExternal: PendingExternalLink | null = null;
  let pendingResetTimer: ReturnType<typeof setTimeout> | undefined;
  let pendingListenersAttached = false;

  const onPendingMove = (event: MouseEvent) => {
    if (!pendingExternal || pendingExternal.released) return;
    if (typeof event.buttons === 'number' && (event.buttons & 1) === 0) {
      clearPendingExternal();
      return;
    }
    if (
      !pendingExternal.moved &&
      Math.hypot(event.clientX - pendingExternal.downX, event.clientY - pendingExternal.downY) >=
        LIVE_LINK_DRAG_THRESHOLD_PX
    ) {
      pendingExternal.moved = true;
    }
  };

  const onPendingUp = (event: MouseEvent) => {
    if (!pendingExternal) return;
    if (
      !pendingExternal.moved &&
      Math.hypot(event.clientX - pendingExternal.downX, event.clientY - pendingExternal.downY) >=
        LIVE_LINK_DRAG_THRESHOLD_PX
    ) {
      pendingExternal.moved = true;
    }
    pendingExternal.released = true;
    clearTimeout(pendingResetTimer);
    pendingResetTimer = setTimeout(clearPendingExternal, 0);
  };

  const clearPendingExternal = () => {
    clearTimeout(pendingResetTimer);
    pendingResetTimer = undefined;
    pendingExternal = null;
    if (pendingListenersAttached && typeof window !== 'undefined') {
      pendingListenersAttached = false;
      window.removeEventListener('pointermove', onPendingMove, true);
      window.removeEventListener('mousemove', onPendingMove, true);
      window.removeEventListener('pointerup', onPendingUp, true);
      window.removeEventListener('mouseup', onPendingUp, true);
      window.removeEventListener('pointercancel', clearPendingExternal, true);
      window.removeEventListener('contextmenu', clearPendingExternal, true);
      window.removeEventListener('blur', clearPendingExternal);
    }
  };

  const trackPendingExternal = (candidate: PendingExternalLink) => {
    clearPendingExternal();
    pendingExternal = candidate;
    if (typeof window !== 'undefined' && !pendingListenersAttached) {
      pendingListenersAttached = true;
      window.addEventListener('pointermove', onPendingMove, true);
      window.addEventListener('mousemove', onPendingMove, true);
      window.addEventListener('pointerup', onPendingUp, true);
      window.addEventListener('mouseup', onPendingUp, true);
      window.addEventListener('pointercancel', clearPendingExternal, true);
      window.addEventListener('contextmenu', clearPendingExternal, true);
      window.addEventListener('blur', clearPendingExternal);
    }
  };

  const pendingCleanup = ViewPlugin.fromClass(
    class {
      destroy() {
        clearPendingExternal();
      }
    },
  );

  return [
    focused,
    blocks,
    inlinePreview,
    pendingCleanup,
    EditorView.domEventHandlers({
      focus: (_event, view) => syncFocus(view),
      blur: (_event, view) => {
        clearPendingExternal();
        syncFocus(view);
      },
      mousedown(event, view) {
        const link =
          event.button === 0 && !event.shiftKey && !event.altKey && event.target instanceof Element
            ? event.target.closest<HTMLElement>('[data-href]')
            : null;
        const href = link?.dataset.href;
        if (href && link) {
          if (isWebHref(href)) {
            if (isExternalBrowserClick(event)) {
              event.preventDefault();
              trackPendingExternal({
                href,
                link,
                downX: event.clientX,
                downY: event.clientY,
                moved: false,
                released: false,
                selectionBefore: snapshotLiveSelection(view.contentDOM.ownerDocument),
              });
              return true;
            }
          } else {
            const activateNonWeb = isMac()
              ? event.metaKey && !event.ctrlKey
              : event.ctrlKey || event.metaKey;
            if (activateNonWeb) {
              event.preventDefault();
              host.open(href, link);
              return true;
            }
          }
        }
        clearPendingExternal();
        // The editor takes focus while it handles the press.
        queueMicrotask(() => syncFocus(view));
        return false;
      },
      click(event, view) {
        const candidate = pendingExternal;
        if (!candidate) return false;
        clearPendingExternal();
        if (event.button !== 0 || event.shiftKey || !isExternalBrowserClick(event)) return false;
        const movedAtClick =
          candidate.moved ||
          ((event.clientX !== 0 || event.clientY !== 0) &&
            Math.hypot(event.clientX - candidate.downX, event.clientY - candidate.downY) >=
              LIVE_LINK_DRAG_THRESHOLD_PX);
        if (movedAtClick) return false;
        if (!(event.target instanceof Node) || !candidate.link.contains(event.target)) return false;
        const currentSelection = snapshotLiveSelection(view.contentDOM.ownerDocument);
        if (currentSelection && !sameLiveSelection(currentSelection, candidate.selectionBefore)) {
          return false;
        }
        event.preventDefault();
        host.open(candidate.href, candidate.link, { externalBrowser: true });
        return true;
      },
    }),
    EditorView.editorAttributes.of({ class: 'cm-live-preview' }),
  ];
}

const setFocused = StateEffect.define<boolean>();
const focused = StateField.define<boolean>({
  create: () => false,
  update: (value, transaction) =>
    transaction.effects.reduce(
      (current, effect) => (effect.is(setFocused) ? effect.value : current),
      value,
    ),
});

function syncFocus(view: EditorView) {
  const active = view.root.activeElement === view.contentDOM;
  if (view.state.field(focused, false) === !active)
    view.dispatch({ effects: setFocused.of(active) });
}

function changesPreview(transaction: Transaction) {
  return (
    transaction.docChanged ||
    !!transaction.selection ||
    transaction.effects.some((effect) => effect.is(setFocused)) ||
    syntaxTree(transaction.state) !== syntaxTree(transaction.startState)
  );
}

/** Whether the focused editor's selection touches `from`–`to`, ends included. */
function touches(state: EditorState, from: number, to: number) {
  return (
    state.field(focused, false) === true &&
    state.selection.ranges.some((range) => range.from <= to && range.to >= from)
  );
}

function touchesLine(state: EditorState, position: number) {
  const line = state.doc.lineAt(position);
  return touches(state, line.from, line.to);
}

/**
 * The Markdown of a top-level block that renders as a widget: a table, a
 * Mermaid or math fence, a `$$` math block, or a paragraph that is one image.
 * Undefined while the cursor is in it, so its source shows instead.
 */
function renderedBlock(state: EditorState, node: SyntaxNode) {
  if (!node.parent?.type.isTop) return;
  let rendered = false;
  if (node.name === 'Table') rendered = true;
  else if (node.name === 'FencedCode') {
    const info = node.getChild('CodeInfo');
    const language = info && state.sliceDoc(info.from, info.to).toLowerCase();
    rendered = language === 'mermaid' || language === 'math';
  } else if (node.name === 'Paragraph') {
    const image = node.firstChild;
    rendered =
      (image?.name === 'Image' &&
        !image.nextSibling &&
        image.from === node.from &&
        image.to === node.to) ||
      (state.sliceDoc(node.from, node.from + 2) === '$$' &&
        /^\$\$[ \t]*\n[\s\S]*\n[ \t]*\$\$$/.test(state.sliceDoc(node.from, node.to)));
  }
  if (!rendered) return;
  const from = state.doc.lineAt(node.from).from;
  const to = state.doc.lineAt(node.to).to;
  if (touches(state, from, to)) return;
  return { from, to, source: state.sliceDoc(from, to) };
}

function blockDecorations(state: EditorState, host: LivePreviewHost): DecorationSet {
  const ranges: Range<Decoration>[] = [];
  let references: string | undefined;
  for (let node = syntaxTree(state).topNode.firstChild; node; node = node.nextSibling) {
    const block = renderedBlock(state, node);
    if (!block) continue;
    // A block renders on its own, so it carries the document's link
    // reference definitions, which render as nothing.
    references ??= definitions(state)
      .map((definition) => `\n\n${state.sliceDoc(definition.from, definition.to)}`)
      .join('');
    ranges.push(
      Decoration.replace({
        widget: new BlockWidget(block.source + references, host),
        block: true,
      }).range(block.from, block.to),
    );
  }
  return Decoration.set(ranges);
}

/** The document's link reference definitions, in document order. */
function definitions(state: EditorState) {
  const found: SyntaxNode[] = [];
  syntaxTree(state).iterate({
    enter(ref) {
      if (ref.name === 'LinkReference') {
        found.push(ref.node);
        return false;
      }
      if (!ref.type.isTop && !containers.has(ref.name)) return false;
    },
  });
  return found;
}

const inlinePreview = ViewPlugin.fromClass(
  class {
    decorations: DecorationSet;
    destroyed = false;
    constructor(view: EditorView) {
      this.decorations = inlineDecorations(view);
      // Live preview can start in an editor that already has focus.
      if (view.root.activeElement === view.contentDOM)
        queueMicrotask(() => {
          if (!this.destroyed) syncFocus(view);
        });
    }
    update(update: ViewUpdate) {
      if (
        update.docChanged ||
        update.viewportChanged ||
        update.selectionSet ||
        update.state.field(focused, false) !== update.startState.field(focused, false) ||
        syntaxTree(update.state) !== syntaxTree(update.startState)
      )
        this.decorations = inlineDecorations(update.view);
    }
    destroy() {
      this.destroyed = true;
    }
  },
  { decorations: (plugin) => plugin.decorations },
);

const hidden = Decoration.replace({});
const syntax = Decoration.mark({ class: 'cm-lp-syntax' });
const listSource = Decoration.mark({ class: 'cm-lp-list-source' });
const inlineCode = Decoration.mark({ class: 'cm-lp-inline-code' });
const fenceLine = Decoration.line({ class: 'cm-lp-fence' });
const blankLine = Decoration.line({ class: 'cm-lp-blank' });
const ruleLine = Decoration.line({ class: 'cm-lp-rule' });
function openHint(href: string): string {
  const click = externalBrowserClickLabel();
  return isWebHref(href) ? `${click} to open in browser` : `${click} to open`;
}
/** Width of one list level, in px: the preview's list indent. */
const listIndent = 40;
/** The preview's bullet for each list depth, which repeats from the fourth. */
const bullets = ['disc', 'circle', 'square'];
/** Blocks the preview spaces by 1em, and lists, which it spaces so unless nested in another. */
const spaced = new Set(['Blockquote', 'FencedCode', 'CodeBlock', 'Table']);
const lists = new Set(['BulletList', 'OrderedList']);
/** Blocks that can hold other blocks, such as link reference definitions. */
const containers = new Set(['Blockquote', 'BulletList', 'OrderedList', 'ListItem']);
const previewed = new Set([
  ...[1, 2, 3, 4, 5, 6].map((level) => `ATXHeading${level}`),
  'SetextHeading1',
  'SetextHeading2',
  'Emphasis',
  'StrongEmphasis',
  'Strikethrough',
  'InlineCode',
  'Link',
  'Autolink',
  'URL',
  'Escape',
  'Blockquote',
  'QuoteMark',
  'ListItem',
  'TaskMarker',
  'HorizontalRule',
  'FencedCode',
  'CodeBlock',
  'Table',
  'Paragraph',
  'Image',
  'HTMLBlock',
  'CommentBlock',
  'ProcessingInstructionBlock',
  'LinkReference',
]);

function inlineDecorations(view: EditorView): DecorationSet {
  const { state } = view;
  const { from, to } = view.viewport;
  const out: Range<Decoration>[] = [];
  /** Code blocks, whose blank lines keep their height. */
  const code: { from: number; to: number }[] = [];
  const show = (decoration: Decoration, start: number, end: number) => {
    if (end <= start) return;
    if (decoration !== hidden) {
      out.push(decoration.range(start, end));
      return;
    }
    // A plugin may not replace a line break, so each line's part hides alone.
    for (let line = state.doc.lineAt(start); ; line = state.doc.line(line.number + 1)) {
      const piece = { from: Math.max(start, line.from), to: Math.min(end, line.to) };
      if (piece.to > piece.from) out.push(hidden.range(piece.from, piece.to));
      if (line.to >= end) break;
    }
  };
  let references: Map<string, string> | undefined;
  /** The destination a link reference definition gives `label`, as the preview resolves it. */
  const reference = (label: string) => {
    if (!references) {
      references = new Map();
      for (const definition of definitions(state)) {
        const name = definition.getChild('LinkLabel');
        const url = definition.getChild('URL');
        const key = name && referenceKey(state.sliceDoc(name.from, name.to));
        if (key && url && !references.has(key)) references.set(key, destination(state, url));
      }
    }
    return references.get(referenceKey(label));
  };
  const lines = (start: number, end: number, decorate: (line: number, from: number) => void) => {
    const first = state.doc.lineAt(Math.max(start, from)).number;
    const last = state.doc.lineAt(Math.min(end, to)).number;
    for (let number = first; number <= last; number++)
      decorate(number, state.doc.line(number).from);
  };
  syntaxTree(state).iterate({
    from,
    to,
    enter(ref) {
      if (!previewed.has(ref.name)) return;
      const node = ref.node;
      switch (ref.name) {
        case 'ATXHeading1':
        case 'ATXHeading2':
        case 'ATXHeading3':
        case 'ATXHeading4':
        case 'ATXHeading5':
        case 'ATXHeading6': {
          const line = state.doc.lineAt(node.from);
          out.push(
            Decoration.line({ class: `cm-lp-heading cm-lp-h${ref.name.slice(-1)}` }).range(
              line.from,
            ),
          );
          const revealed = touches(state, line.from, line.to);
          let shown = line.from;
          for (const mark of node.getChildren('HeaderMark')) {
            if (revealed) show(syntax, mark.from, mark.to);
            else if (mark.from === node.from) {
              shown = skipSpaces(state, mark.to, line.to);
              show(hidden, mark.from, shown);
            } else show(hidden, Math.max(shown, trimEnd(state, mark.from, line.from)), mark.to);
          }
          return;
        }
        case 'SetextHeading1':
        case 'SetextHeading2': {
          const mark = node.getChild('HeaderMark');
          if (!mark) return;
          const underline = state.doc.lineAt(mark.from);
          lines(node.from, underline.from - 1, (_number, start) =>
            out.push(
              Decoration.line({ class: `cm-lp-heading cm-lp-h${ref.name.slice(-1)}` }).range(start),
            ),
          );
          show(touches(state, node.from, node.to) ? syntax : hidden, mark.from, mark.to);
          return;
        }
        case 'Emphasis':
        case 'StrongEmphasis':
          hideMarks(node, 'EmphasisMark');
          return;
        case 'Strikethrough':
          hideMarks(node, 'StrikethroughMark');
          return;
        case 'InlineCode': {
          const marks = node.getChildren('CodeMark');
          if (marks.length === 2) show(inlineCode, marks[0].to, marks[1].from);
          hideMarks(node, 'CodeMark');
          return false;
        }
        case 'Link': {
          const marks = node.getChildren('LinkMark');
          if (marks.length < 2 || marks[1].from <= marks[0].to) return;
          const text = { from: marks[0].to, to: marks[1].from };
          const url = node.getChild('URL');
          const label = node.getChild('LinkLabel');
          // A reference link names its definition; a collapsed or shortcut one, by its text.
          const href = url
            ? destination(state, url)
            : reference(
                label && label.to - label.from > 2
                  ? state.sliceDoc(label.from, label.to)
                  : state.sliceDoc(marks[0].from, marks[1].to),
              );
          // The preview shows a reference with no definition as plain text.
          if (href === undefined) return;
          const marker = touches(state, node.from, node.to) ? syntax : hidden;
          show(linkMark(href), text.from, text.to);
          show(marker, node.from, text.from);
          show(marker, text.to, node.to);
          return;
        }
        case 'Autolink': {
          const url = node.getChild('URL');
          hideMarks(node, 'LinkMark');
          if (url) show(linkMark(linkTarget(state.sliceDoc(url.from, url.to))), url.from, url.to);
          return false;
        }
        case 'URL':
          if (!['Link', 'Image', 'LinkReference'].includes(node.parent?.name ?? ''))
            show(linkMark(linkTarget(state.sliceDoc(node.from, node.to))), node.from, node.to);
          return;
        case 'Escape':
          if (!touches(state, node.from, node.to)) show(hidden, node.from, node.from + 1);
          return;
        case 'Blockquote':
          lines(node.from, node.to, (_number, start) =>
            out.push(Decoration.line({ class: 'cm-lp-quote' }).range(start)),
          );
          return;
        case 'QuoteMark': {
          const space = state.sliceDoc(node.to, node.to + 1) === ' ' ? 1 : 0;
          if (touchesLine(state, node.from)) show(syntax, node.from, node.to);
          else show(hidden, node.from, node.to + space);
          return;
        }
        case 'ListItem':
          listItem(node);
          return;
        case 'TaskMarker':
          if (touches(state, node.from, node.to)) show(syntax, node.from, node.to);
          else
            out.push(
              Decoration.replace({
                widget: new TaskBox(state.sliceDoc(node.from + 1, node.to - 1) !== ' '),
              }).range(node.from, node.to),
            );
          return;
        case 'HorizontalRule':
          if (touchesLine(state, node.from)) show(syntax, node.from, node.to);
          else
            out.push(
              ruleLine.range(state.doc.lineAt(node.from).from),
              Decoration.replace({ widget: new HorizontalRule() }).range(node.from, node.to),
            );
          return;
        case 'FencedCode': {
          if (renderedBlock(state, node)) return false;
          codeLines(node);
          const marks = node.getChildren('CodeMark');
          if (!marks.length) return false;
          // Hidden fences shrink to the block's padding, as the preview has no fence lines.
          const revealed = touches(state, node.from, node.to);
          const opening = state.doc.lineAt(marks[0].from);
          const closing = marks.at(-1)!;
          const fences = [{ from: marks[0].from, to: opening.to, line: opening.from }];
          if (marks.length > 1 && closing.from > opening.to)
            fences.push({
              from: closing.from,
              to: closing.to,
              line: state.doc.lineAt(closing.from).from,
            });
          for (const fence of fences) {
            show(revealed ? syntax : hidden, fence.from, fence.to);
            if (!revealed && fence.line >= from && fence.line <= to)
              out.push(fenceLine.range(fence.line));
          }
          return false;
        }
        case 'CodeBlock':
          codeLines(node);
          return false;
        case 'Table':
        case 'Paragraph':
          if (renderedBlock(state, node)) return false;
          if (ref.name === 'Table') {
            lines(node.from, node.to, (_number, start) =>
              out.push(Decoration.line({ class: 'cm-lp-table-source' }).range(start)),
            );
            return false;
          }
          return;
        case 'Image':
        case 'HTMLBlock':
        case 'CommentBlock':
        case 'ProcessingInstructionBlock':
        case 'LinkReference':
          return false;
      }
    },
  });
  // The first line sits below the preview's top margin for its block.
  if (from === 0 && !separator(state, state.doc.line(1)))
    out.push(margins('cm-lp-start', undefined, edgeBlock(state, state.doc.line(1), 1)).range(0));
  // A blank line after a block is the preview's collapsed margin between it
  // and the next block; any further blank lines keep paragraph spacing. A
  // block that follows another with no blank line takes that margin above it.
  lines(from, to, (number, start) => {
    const line = state.doc.line(number);
    const above = number > 1 ? state.doc.line(number - 1) : undefined;
    if (!above || separator(state, above)) {
      if (
        separator(state, line) &&
        !code.some((block) => block.from <= start && block.to >= start) &&
        !touches(state, line.from, line.to)
      )
        out.push(blankLine.range(start));
      return;
    }
    let below: Line | undefined = line;
    while (below && separator(state, below))
      below = below.number < state.doc.lines ? state.doc.line(below.number + 1) : undefined;
    const ending = edgeBlock(state, above, -1);
    const starting = below && edgeBlock(state, below, 1);
    if (!separator(state, line)) {
      if (ending || starting) out.push(margins('cm-lp-gap', ending, starting).range(start));
    } else if (
      !code.some((block) => block.from <= start && block.to >= start) &&
      !touches(state, line.from, line.to)
    )
      out.push(margins('cm-lp-blank', ending, starting).range(start));
  });
  return Decoration.set(out, true);

  function hideMarks(node: SyntaxNode, name: string) {
    const marker = touches(state, node.from, node.to) ? syntax : hidden;
    for (const mark of node.getChildren(name)) show(marker, mark.from, mark.to);
  }

  function codeLines(node: SyntaxNode) {
    code.push({ from: node.from, to: node.to });
    const first = state.doc.lineAt(node.from).number;
    const last = state.doc.lineAt(node.to).number;
    lines(node.from, node.to, (number, start) =>
      out.push(
        Decoration.line({
          class: `cm-lp-code${number === first ? ' cm-lp-code-first' : ''}${number === last ? ' cm-lp-code-last' : ''}`,
        }).range(start),
      ),
    );
  }

  /**
   * Draws the list marker in a fixed-width gutter and hangs wrapped and
   * continuation lines under the item's text, as the preview's lists do.
   */
  function listItem(node: SyntaxNode) {
    const mark = node.getChild('ListMark');
    if (!mark) return;
    const line = state.doc.lineAt(mark.from);
    if (state.sliceDoc(line.from, mark.from).trim()) {
      // A list in a quote keeps its source marker after the quote mark.
      if (touchesLine(state, mark.from)) show(syntax, mark.from, mark.to);
      return;
    }
    const content = skipSpaces(state, mark.to, line.to);
    let depth = 0;
    for (let parent = node.parent; parent; parent = parent.parent)
      if (parent.name === 'ListItem') depth++;
    const indent = Decoration.line({
      class: 'cm-lp-list',
      attributes: { style: `--lp-indent: ${(depth + 1) * listIndent}px` },
    });
    if (line.from >= from) {
      out.push(indent.range(line.from));
      if (touches(state, line.from, content)) {
        show(listSource, line.from, content);
        out.push(
          Decoration.widget({ widget: new Indent(content - line.from), side: -1 }).range(content),
        );
      } else {
        const ordered = node.parent?.name === 'OrderedList';
        out.push(
          Decoration.replace({
            widget: ordered
              ? new ListMarker(state.sliceDoc(mark.from, mark.to))
              : new ListMarker(undefined, bullets[depth % bullets.length]),
          }).range(line.from, content),
        );
      }
    }
    const column = content - line.from;
    const lists = [...node.getChildren('BulletList'), ...node.getChildren('OrderedList')];
    const end = Math.min(node.to, to);
    for (let position = Math.max(line.to + 1, from); position <= end;) {
      const next = state.doc.lineAt(position);
      position = next.to + 1;
      if (!next.text.trim() || lists.some((list) => list.from <= next.to && list.to >= next.from))
        continue;
      const container = Math.min(next.text.length - next.text.trimStart().length, column);
      out.push(indent.range(next.from));
      if (touches(state, next.from, next.from + container)) {
        show(listSource, next.from, next.from + container);
        out.push(
          Decoration.widget({ widget: new Indent(container), side: -1 }).range(
            next.from + container,
          ),
        );
      } else if (container)
        out.push(
          Decoration.replace({ widget: new Indent(0) }).range(next.from, next.from + container),
        );
      else out.push(Decoration.widget({ widget: new Indent(0), side: -1 }).range(next.from));
    }
  }
}

function skipSpaces(state: EditorState, position: number, end: number) {
  while (position < end && /[ \t]/.test(state.sliceDoc(position, position + 1))) position++;
  return position;
}

function trimEnd(state: EditorState, position: number, start: number) {
  while (position > start && /[ \t]/.test(state.sliceDoc(position - 1, position))) position--;
  return position;
}

/**
 * The preview's margin kind for the blocks that start (`side` 1) or end
 * (`side` -1) on `line`: `h1`–`h6` for a heading, `block` for a list, quote,
 * code block, or table, `rule` for a horizontal rule, and undefined for paragraphs and list items, whose
 * margins are the paragraph spacing. A heading's margin collapses through
 * the containers around it and outweighs theirs.
 */
function edgeBlock(state: EditorState, line: Line, side: 1 | -1) {
  let kind: string | undefined;
  for (
    let node: SyntaxNode | null = syntaxTree(state).resolveInner(
      line.from + line.text.trimEnd().length,
      -1,
    );
    node?.parent && state.doc.lineAt(side > 0 ? node.from : node.to).number === line.number;
    node = node.parent
  ) {
    const heading = /^(?:ATX|Setext)Heading(\d)$/.exec(node.name);
    if (heading) kind = `h${heading[1]}`;
    else if (node.name === 'HorizontalRule') kind = 'rule';
    else if (
      (!kind || kind === 'rule') &&
      (spaced.has(node.name) || (lists.has(node.name) && node.parent.name !== 'ListItem'))
    )
      kind = 'block';
  }
  return kind;
}

/** A line that separates blocks: blank, or only the marks of the quotes it is in. */
function separator(state: EditorState, line: Line) {
  const mark = line.text.indexOf('>');
  return (
    /^[\s>]*$/.test(line.text) &&
    (mark < 0 || syntaxTree(state).resolveInner(line.from + mark, 1).name === 'QuoteMark')
  );
}

/** A line spaced by the margins the preview gives the blocks around it. */
function margins(className: string, above: string | undefined, below: string | undefined) {
  const style = [
    above && `--lp-above: var(--lp-${above}-bottom)`,
    below && `--lp-below: var(--lp-${below}-top)`,
  ].filter(Boolean);
  return Decoration.line({
    class: className,
    attributes: style.length ? { style: style.join('; ') } : {},
  });
}

/** A link destination without the angle brackets Markdown allows around it. */
function destination(state: EditorState, url: SyntaxNode) {
  const text = state.sliceDoc(url.from, url.to);
  const bare = text.startsWith('<') && text.endsWith('>') ? text.slice(1, -1) : text;
  // Markdown decodes backslash escapes and character references in a destination.
  return bare.replace(
    /\\([!-/:-@[-`{-~])|&(?:#[xX]([0-9a-fA-F]{1,6})|#(\d{1,7})|([a-zA-Z][a-zA-Z\d]{0,31}));/g,
    (match, escaped?: string, hex?: string, decimal?: string, name?: string) => {
      if (escaped) return escaped;
      if (name) return decodeNamedCharacterReference(name) || match;
      const code = parseInt(hex ?? decimal ?? '', hex ? 16 : 10);
      return code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : '\uFFFD';
    },
  );
}

/** A reference label as Markdown matches it: case-folded, with whitespace collapsed. */
function referenceKey(label: string) {
  return label.slice(1, -1).trim().replace(/\s+/g, ' ').toLowerCase();
}

/** The address a bare or angle-bracket link opens. */
function linkTarget(text: string) {
  if (/^www\./i.test(text)) return `https://${text}`;
  if (!/^[a-z][a-z\d+.-]*:/i.test(text) && /^[^\s/]+@[^\s/]+$/.test(text)) return `mailto:${text}`;
  return text;
}

function linkMark(href: string | undefined) {
  return Decoration.mark({
    class: 'cm-lp-link',
    attributes: href ? { 'data-href': href, title: `${href}\n${openHint(href)}` } : {},
  });
}

const resizeObservers = new WeakMap<HTMLElement, ResizeObserver>();

/** A table, diagram, math block, or image rendered by the host. */
class BlockWidget extends WidgetType {
  constructor(
    readonly source: string,
    readonly host: LivePreviewHost,
  ) {
    super();
  }
  eq(other: BlockWidget) {
    return other.source === this.source && other.host === this.host;
  }
  toDOM(view: EditorView) {
    const element = document.createElement('div');
    element.className = 'cm-lp-block markdown';
    element.addEventListener('click', (event) => {
      if (
        event.button !== 0 ||
        (event.target instanceof Element &&
          event.target.closest('a, button, input, select, textarea, summary'))
      )
        return;
      const selection = element.ownerDocument.getSelection();
      if (selection && !selection.isCollapsed && element.contains(selection.anchorNode)) return;
      // Read the position first: once focused, the source replaces this widget.
      view.dispatch({
        selection: { anchor: view.posAtDOM(element) },
        effects: setFocused.of(true),
        scrollIntoView: true,
      });
      view.focus();
    });
    const observer = new ResizeObserver(() => view.requestMeasure());
    observer.observe(element);
    resizeObservers.set(element, observer);
    this.host.render(element, this.source);
    return element;
  }
  destroy(element: HTMLElement) {
    resizeObservers.get(element)?.disconnect();
    this.host.release(element);
  }
  ignoreEvent() {
    return true;
  }
}

/**
 * An item number, or a bullet drawn as the preview draws it: a list marker
 * outside a list item at the gutter's edge.
 */
class ListMarker extends WidgetType {
  constructor(
    readonly label?: string,
    readonly bullet?: string,
  ) {
    super();
  }
  eq(other: ListMarker) {
    return other.label === this.label && other.bullet === this.bullet;
  }
  toDOM() {
    const element = document.createElement('span');
    element.className = 'cm-lp-list-marker';
    if (this.bullet) {
      const item = document.createElement('span');
      item.className = 'cm-lp-bullet';
      item.style.listStyleType = this.bullet;
      item.textContent = '\u200b';
      element.append(item);
    } else element.textContent = this.label ?? '';
    return element;
  }
  ignoreEvent() {
    return false;
  }
}

/** A task's checkbox, which toggles the `[ ]` or `[x]` it stands for. */
class TaskBox extends WidgetType {
  constructor(readonly checked: boolean) {
    super();
  }
  eq(other: TaskBox) {
    return other.checked === this.checked;
  }
  toDOM(view: EditorView) {
    const box = document.createElement('input');
    box.type = 'checkbox';
    box.className = 'cm-lp-task';
    box.checked = this.checked;
    box.setAttribute('aria-label', this.checked ? 'Mark task not done' : 'Mark task done');
    box.addEventListener('mousedown', (event) => event.preventDefault());
    box.addEventListener('click', (event) => {
      event.preventDefault();
      const at = view.posAtDOM(box) + 1;
      const marker = view.state.sliceDoc(at - 1, at + 2);
      if (!/^\[[ xX]\]$/.test(marker)) return;
      view.dispatch({
        changes: { from: at, to: at + 1, insert: marker[1] === ' ' ? 'x' : ' ' },
        userEvent: 'input',
      });
    });
    return box;
  }
  ignoreEvent() {
    return true;
  }
}

/**
 * Pads a list line's source prefix out to the item's text column, so the
 * text keeps its place when the prefix shows as source.
 */
class Indent extends WidgetType {
  constructor(readonly characters: number) {
    super();
  }
  eq(other: Indent) {
    return other.characters === this.characters;
  }
  toDOM() {
    const element = document.createElement('span');
    element.className = 'cm-lp-indent';
    element.style.width = `max(0px, calc(var(--lp-indent) - ${this.characters}ch))`;
    return element;
  }
  ignoreEvent() {
    return false;
  }
}

class HorizontalRule extends WidgetType {
  eq() {
    return true;
  }
  toDOM() {
    const element = document.createElement('span');
    element.className = 'cm-lp-hr';
    return element;
  }
  ignoreEvent() {
    return false;
  }
}
