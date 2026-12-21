import {
  useContext,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  type ClipboardEvent,
  type ComponentProps,
  type KeyboardEvent,
  type Ref,
} from 'react';
import {
  CHIP_PAD,
  THUMBNAIL_ROOM,
  applyShownEdit,
  composerText,
  shownOffset,
  snapSelection,
  writtenOffset,
  type WrittenEdit,
} from './threadMentions';
import { isUploading, withSettledUploads } from './attachmentReferences';
import { PictureThumbnail } from './PictureThumbnail';

import { ChatFontSize, ChatTextDirection, chatDir } from './chatTypography';

type Props = Omit<
  ComponentProps<'textarea'>,
  'value' | 'onChange' | 'onCopy' | 'onCut' | 'onKeyDown' | 'ref'
> & {
  value: string;
  onChange(text: string, caret: number): void;
  onKeyDown?(event: KeyboardEvent<HTMLTextAreaElement>): void;
  ref?: Ref<HTMLTextAreaElement | null>;
  /** Append an offered suggestion as one undoable edit, preserving attachment chips. */
  appendSuggestion?: Ref<(text: string) => boolean>;
  /** Insert written text (e.g. a completion or brief reference) as one undoable edit. */
  insertWritten?: Ref<
    (
      text: string,
      range?: { start: number; end: number },
      options?: { append?: boolean },
    ) => boolean
  >;
};

const MIRRORED = [
  'boxSizing',
  'paddingTop',
  'paddingRight',
  'paddingBottom',
  'paddingLeft',
  'borderTopWidth',
  'borderRightWidth',
  'borderBottomWidth',
  'borderLeftWidth',
  'fontFamily',
  'fontSize',
  'fontWeight',
  'letterSpacing',
  'lineHeight',
  'tabSize',
] as const;

/** A written text and caret the composer can return to. */
interface Snapshot {
  text: string;
  caret: number;
}

/** Undo and redo over written text. The textarea's own history holds only
 * the shown labels, so restoring from it would turn a chip into plain text. */
interface History {
  undo: Snapshot[];
  redo: Snapshot[];
  value: string;
  typing?: { kind: 'insert' | 'delete'; at: number };
}

/** `edit` with any link it brought back to an upload that has since landed
 * or failed settled, as when a chip cut while its file uploaded is pasted. */
function settledEdit(edit: WrittenEdit): WrittenEdit {
  const { text, caret } = withSettledUploads(edit.text, edit.caret);
  if (text === edit.text) return edit;
  const view = composerText(text);
  return { ...edit, text, caret, shown: view.shown, shownCaret: shownOffset(view, caret) };
}

const THUMBNAIL_PREFIX = `${CHIP_PAD}${THUMBNAIL_ROOM}`;

/** A textarea whose `value` is the written message and whose thread links
 * show as `@Title` chips. Edits, selection, copy, cut, undo and redo work on
 * whole chips; `onChange` reports the written text and caret. */
export function MentionTextarea({
  value,
  onChange,
  ref,
  appendSuggestion,
  insertWritten,
  onSelect,
  onScroll,
  onKeyDown,
  ...props
}: Props) {
  const fontSize = useContext(ChatFontSize);
  const direction = useContext(ChatTextDirection);
  const dir = chatDir(direction);
  const view = useMemo(() => composerText(value), [value]);
  const input = useRef<HTMLTextAreaElement>(null);
  const overlay = useRef<HTMLDivElement>(null);
  const pendingCaret = useRef<number | undefined>(undefined);
  const lastSelection = useRef<[number, number]>([0, 0]);
  const lastDirection = useRef<'forward' | 'backward' | 'none'>('none');
  const beforeEdit = useRef<[number, number] | undefined>(undefined);
  const history = useRef<History>({ undo: [], redo: [], value });
  useImperativeHandle(ref, () => input.current!, []);

  const lastGutter = useRef<[number, number]>([-1, -1]);
  const syncGutter = (
    element: HTMLTextAreaElement,
    mirror: HTMLDivElement,
    style?: CSSStyleDeclaration,
  ) => {
    const computed = style ?? getComputedStyle(element);
    const borderLeft = parseFloat(computed.borderLeftWidth) || 0;
    const borderRight = parseFloat(computed.borderRightWidth) || 0;
    const left = Math.max(0, element.clientLeft - borderLeft);
    const right = Math.max(
      0,
      element.offsetWidth - element.clientWidth - element.clientLeft - borderRight,
    );
    if (left !== lastGutter.current[0] || right !== lastGutter.current[1]) {
      lastGutter.current = [left, right];
      mirror.style.marginLeft = `${left}px`;
      mirror.style.marginRight = `${right}px`;
    }
  };
  useLayoutEffect(() => {
    const element = input.current;
    const mirror = overlay.current;
    if (!element || !mirror) return;
    const sync = () => {
      const style = getComputedStyle(element);
      for (const property of MIRRORED) mirror.style[property] = style[property];
      mirror.style.borderStyle = 'solid';
      mirror.style.borderColor = 'transparent';
      syncGutter(element, mirror, style);
      mirror.scrollTop = element.scrollTop;
    };
    sync();
    const observer = new ResizeObserver(sync);
    observer.observe(element);
    return () => observer.disconnect();
  }, [fontSize, direction]);

  // The written text the box last showed. When an upload that landed
  // renames chips outside the box, the browser puts the caret at the end of
  // the new text; the selection keeps its place in the text instead.
  const shownValue = useRef(value);
  useLayoutEffect(() => {
    const before = shownValue.current;
    shownValue.current = value;
    const element = input.current;
    // An edit made here places its own caret.
    if (!element || before === value || history.current.value === value) return;
    const old = composerText(before);
    if (old.shown === view.shown) return;
    const place = (shown: number, side: 'start' | 'end') => {
      const settled = withSettledUploads(before, writtenOffset(old, shown, side));
      return settled.text === value ? shownOffset(view, settled.caret) : undefined;
    };
    const start = place(lastSelection.current[0], 'start');
    const end = place(lastSelection.current[1], 'end');
    if (start === undefined || end === undefined) return;
    element.setSelectionRange(start, end, lastDirection.current);
    lastSelection.current = [start, end];
  }, [value, view]);

  useLayoutEffect(() => {
    const element = input.current;
    if (!element) return;
    if (pendingCaret.current !== undefined) {
      element.setSelectionRange(pendingCaret.current, pendingCaret.current);
      lastSelection.current = [pendingCaret.current, pendingCaret.current];
      pendingCaret.current = undefined;
    }
    const mirror = overlay.current;
    if (!mirror || view.mentions.length === 0) return;
    syncGutter(element, mirror);
    if (mirror.scrollTop !== element.scrollTop) mirror.scrollTop = element.scrollTop;
  }, [value, view]);

  const latest = useRef({ value, onChange, travel });
  useLayoutEffect(() => {
    latest.current = { value, onChange, travel };
  });
  useLayoutEffect(() => {
    const element = input.current;
    if (!element) return;
    const record = (event: Event) => {
      const { inputType } = event as InputEvent;
      if (inputType === 'historyUndo' || inputType === 'historyRedo') {
        if (!event.cancelable) return;
        event.preventDefault();
        latest.current.travel(inputType === 'historyUndo' ? 'undo' : 'redo');
        return;
      }
      beforeEdit.current = [element.selectionStart, element.selectionEnd];
    };
    element.addEventListener('beforeinput', record);
    return () => element.removeEventListener('beforeinput', record);
  }, []);

  function currentHistory() {
    const { value: current } = latest.current;
    const state = history.current;
    if (state.value === current) return state;
    // An upload that landed rewrote its link outside the box, which keeps
    // the earlier states: each takes the same rewrite when it is restored.
    // Any other outside change starts afresh.
    history.current =
      withSettledUploads(state.value, 0).text === current
        ? { undo: state.undo, redo: state.redo, value: current }
        : { undo: [], redo: [], value: current };
    return history.current;
  }

  function emit(text: string, caret: number, shownCaret?: number) {
    history.current.value = text;
    if (shownCaret !== undefined) {
      pendingCaret.current = shownCaret;
      lastSelection.current = [shownCaret, shownCaret];
    }
    latest.current.onChange(text, caret);
  }

  function commit(edit: WrittenEdit, inputType: string | undefined, shownCaret?: number) {
    const state = currentHistory();
    // Typing never inserts a line break (Enter has its own input type) or a
    // chip, so an insert holding one, such as a quote or a pasted file's
    // link, is an undo step of its own.
    const kind =
      inputType === 'insertText' && !edit.inserted.includes('\n') && shownCaret === undefined
        ? 'insert'
        : inputType === 'deleteContentBackward' || inputType === 'deleteContentForward'
          ? 'delete'
          : undefined;
    const continues =
      kind !== undefined &&
      state.typing?.kind === kind &&
      (edit.from === state.typing.at || (kind === 'delete' && edit.to === state.typing.at));
    if (!continues) {
      state.undo.push({ text: state.value, caret: edit.to });
      state.redo = [];
    }
    state.typing = kind && { kind, at: kind === 'insert' ? edit.caret : edit.from };
    emit(edit.text, edit.caret, shownCaret);
  }

  useImperativeHandle(appendSuggestion, () => (text: string) => {
    const element = input.current;
    if (!element || element.value !== view.shown || element.readOnly || element.disabled)
      return false;
    element.focus({ preventScroll: true });
    // A chip-only draft keeps the image on its own line after Tab, as in the preview.
    const chipEnd = view.mentions.at(-1)?.shownEnd;
    const prefix =
      chipEnd !== undefined && !view.shown.slice(chipEnd).includes('\n')
        ? view.shown.slice(0, chipEnd) + '\n'
        : view.shown;
    const next = prefix + text;
    const edit = applyShownEdit(value, next, next.length);
    commit(edit, 'insertReplacementText', edit.shownCaret);
    return true;
  });

  useImperativeHandle(
    insertWritten,
    () =>
      (snippet: string, range?: { start: number; end: number }, options?: { append?: boolean }) => {
        const element = input.current;
        if (!element || element.readOnly || element.disabled) return false;
        let from: number;
        let to: number;
        let inserted = snippet;
        if (range) {
          from = range.start;
          to = range.end;
        } else {
          const focused = !options?.append && document.activeElement === element;
          const selStart = focused ? element.selectionStart : view.shown.length;
          const selEnd = focused ? element.selectionEnd : view.shown.length;
          from = writtenOffset(view, selStart, selStart === selEnd ? 'end' : 'start');
          to = writtenOffset(view, selEnd, 'end');
          const before = value.slice(0, from);
          const after = value.slice(to);
          const lead = before && !/\s$/.test(before) ? ' ' : '';
          const trail = /^\s/.test(after) ? '' : ' ';
          inserted = `${lead}${snippet}${trail}`;
        }
        const next = value.slice(0, from) + inserted + value.slice(to);
        const nextView = composerText(next);
        const caret = from + inserted.length;
        const shownCaret = shownOffset(nextView, caret);
        if (!options?.append) element.focus({ preventScroll: true });
        commit(
          { text: next, caret, shown: nextView.shown, shownCaret, from, to, inserted },
          'insertReplacementText',
          shownCaret,
        );
        return true;
      },
  );

  function travel(direction: 'undo' | 'redo') {
    const element = input.current;
    if (element?.readOnly || element?.disabled) return;
    const state = currentHistory();
    const popped = state[direction].pop();
    if (!popped) return;
    // Its upload may have landed or failed since, even while no link to it showed.
    const target = withSettledUploads(popped.text, popped.caret);
    const caret = element
      ? writtenOffset(composerText(state.value), element.selectionEnd, 'end')
      : state.value.length;
    state[direction === 'undo' ? 'redo' : 'undo'].push({ text: state.value, caret });
    state.typing = undefined;
    emit(target.text, target.caret, shownOffset(composerText(target.text), target.caret));
  }

  function copy(event: ClipboardEvent<HTMLTextAreaElement>, cut: boolean) {
    const element = event.currentTarget;
    const { selectionStart: start, selectionEnd: end } = element;
    if (start === end || !view.mentions.length) return;
    const from = writtenOffset(view, start, 'start');
    const to = writtenOffset(view, end, 'end');
    event.preventDefault();
    event.clipboardData.setData('text/plain', value.slice(from, to));
    if (!cut || element.readOnly || element.disabled) return;
    const text = value.slice(0, from) + value.slice(to);
    const shown = composerText(text).shown;
    commit({ text, caret: from, shown, shownCaret: start, from, to, inserted: '' }, 'cut', start);
  }

  const parts = [];
  let last = 0;
  // A file's chip is keyed by the file and which link to it it is, not where it stands, so
  // typing ahead of it keeps it, and its picture's thumbnail, as they are.
  const links = new Map<string, number>();
  for (const mention of view.mentions) {
    parts.push(view.shown.slice(last, mention.shownStart));
    const nth = mention.attachment ? (links.get(mention.id) ?? 0) : 0;
    if (mention.attachment) links.set(mention.id, nth + 1);
    parts.push(
      mention.attachment ? (
        <mark key={`${mention.id}#${nth}`} className="composer-mention composer-attachment">
          {mention.picture &&
          !isUploading(mention.id) &&
          mention.text.startsWith(THUMBNAIL_PREFIX) ? (
            <>
              {CHIP_PAD}
              <span className="composer-chip-thumbnail-slot">
                <PictureThumbnail path={mention.id} className="composer-chip-thumbnail" />
                {THUMBNAIL_ROOM}
              </span>
              {mention.text.slice(THUMBNAIL_PREFIX.length)}
            </>
          ) : (
            mention.text
          )}
        </mark>
      ) : mention.brief ? (
        <mark
          key={mention.start}
          className="composer-mention composer-brief"
          data-brief-id={mention.id}
        >
          {mention.label}
        </mark>
      ) : (
        <mark key={mention.start} className="composer-mention" data-thread-id={mention.id}>
          {mention.label}
        </mark>
      ),
    );
    last = mention.shownEnd;
  }
  parts.push(view.shown.slice(last));

  return (
    <div className="mention-input">
      <textarea
        {...props}
        dir={dir}
        ref={input}
        value={view.shown}
        onChange={(event) => {
          const { inputType } = event.nativeEvent as InputEvent;
          if (inputType === 'historyUndo' || inputType === 'historyRedo') {
            travel(inputType === 'historyUndo' ? 'undo' : 'redo');
            return;
          }
          const shown = event.target.value;
          const selection = beforeEdit.current;
          beforeEdit.current = undefined;
          const edit = settledEdit(
            applyShownEdit(value, shown, event.target.selectionStart, selection),
          );
          commit(edit, inputType, edit.shown === shown ? undefined : edit.shownCaret);
          if (edit.shown === shown)
            lastSelection.current = [event.target.selectionStart, event.target.selectionEnd];
        }}
        onKeyDown={(event) => {
          onKeyDown?.(event);
          if (event.defaultPrevented || event.nativeEvent.isComposing) return;
          const key = event.key.toLowerCase();
          if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
          if (key !== 'z' && key !== 'y') return;
          event.preventDefault();
          travel(key === 'z' && !event.shiftKey ? 'undo' : 'redo');
        }}
        onSelect={(event) => {
          const element = event.currentTarget;
          const { selectionStart: start, selectionEnd: end } = element;
          const [snappedStart, snappedEnd] = snapSelection(view, start, end, lastSelection.current);
          if (snappedStart !== start || snappedEnd !== end)
            element.setSelectionRange(
              snappedStart,
              snappedEnd,
              element.selectionDirection ?? undefined,
            );
          lastSelection.current = [snappedStart, snappedEnd];
          lastDirection.current = element.selectionDirection ?? 'none';
          onSelect?.(event);
        }}
        onDragStart={(event) => {
          const { selectionStart: start, selectionEnd: end } = event.currentTarget;
          // A drag carries only the shown labels, so a chip would lose its thread.
          if (view.mentions.some((mention) => mention.shownStart < end && mention.shownEnd > start))
            event.preventDefault();
        }}
        onCopy={(event) => copy(event, false)}
        onCut={(event) => copy(event, true)}
        onScroll={(event) => {
          if (overlay.current) overlay.current.scrollTop = event.currentTarget.scrollTop;
          onScroll?.(event);
        }}
      />
      <div className="mention-overlay" dir={dir} ref={overlay} aria-hidden="true">
        {parts}
        {'\n'}
      </div>
    </div>
  );
}
