import {
  memo,
  useContext,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
} from 'react';
import { formNoteToSend, settleFormNote } from './formNotes';
import { answerRefused } from './outbox';
import { withoutCitationMarkers } from './citationMarkers';
import { ChatTextDirection, chatDir } from './chatTypography';
import { ThreadRepositories } from './githubRepositories';
import { Actions, Recommendation, recommendedOptions } from './hooks';
import type { DockDecision } from './dockDecisions';
import { Markdown } from './Markdown';
import { copyRichSelection } from './richCopy';
import { MarkdownLabel } from './MarkdownLabel';
import { QuestionCard, answerControl, ignoreDecisionClicked } from './QuestionCard';
import { warpAccent } from './warpStyle';

const ROWS_BEFORE_SCROLL = 4;
const FOLDED_KEPT = 256;

/** The decisions the reader folded the dock over, so one alone stays folded across thread switches. */
const foldedByReader = new Set<string>();

function readerFolded(decisions: readonly DockDecision[], folded: boolean) {
  for (const { item } of decisions) {
    foldedByReader.delete(item.id);
    if (folded) foldedByReader.add(item.id);
  }
  for (const id of foldedByReader) {
    if (foldedByReader.size <= FOLDED_KEPT) break;
    foldedByReader.delete(id);
  }
}

/**
 * A thread's open decisions, over the message box. Several start as the
 * heading alone; opened, it lists one row a decision, and a row opens to the
 * decision's context and its form. A lone decision shows open, heading and
 * row, without taking the keyboard, unless the reader folded it. Only the
 * reader closes an open row: it stays open whatever arrives.
 */
export const DecisionDock = memo(function DecisionDock({
  threadId,
  decisions,
  reveal,
  cwd,
  openDocument,
  fail,
}: {
  threadId: string;
  /** The thread's open decisions, most urgent first, then oldest first (`openDecisions`). */
  decisions: readonly DockDecision[];
  /** A decision a link asked for: the dock and its row open. */
  reveal?: string;
  cwd?: string;
  openDocument?(path: string): void;
  fail(error: unknown): void;
}) {
  const actions = useContext(Actions);
  const direction = useContext(ChatTextDirection);
  const dir = chatDir(direction);
  const lone = decisions.length === 1 ? decisions[0].item.id : undefined;
  const [folded, setFolded] = useState(() => !lone || foldedByReader.has(lone));
  const [loneSeen, setLoneSeen] = useState(lone);
  if (lone !== loneSeen) {
    setLoneSeen(lone);
    if (lone && folded && !foldedByReader.has(lone)) setFolded(false);
  }
  const [chosen, setChosen] = useState<string>();
  const bodyId = useId();
  const [revealed, setRevealed] = useState<string>();
  if (!reveal && revealed) setRevealed(undefined);
  const single = !!lone;
  if (reveal && reveal !== revealed && decisions.some((each) => each.item.id === reveal)) {
    setRevealed(reveal);
    setFolded(false);
    setChosen(reveal);
  } else if (single && chosen !== decisions[0].item.id) {
    // A lone decision is open as a row the reader opened is, so it stays open when more arrive.
    setChosen(decisions[0].item.id);
  }
  if (!decisions.length && !folded) setFolded(true);
  const opened = decisions.find((each) => each.item.id === chosen)?.item.id;
  // The rows in order: a reordered list fits again, since another row may now end the first four.
  const rowOrder = JSON.stringify(decisions.map(({ item }) => item.id));
  const list = useRef<HTMLUListElement>(null);
  const [overflow, setOverflow] = useState({ moreBelow: false, answerBelow: false });
  useLayoutEffect(() => {
    const element = list.current;
    if (!element) {
      setOverflow((prev) =>
        prev.moreBelow || prev.answerBelow ? { moreBelow: false, answerBelow: false } : prev,
      );
      return;
    }
    const row = rowOf(element, opened);
    const updateOverflow = () => {
      const next = dockOverflow(element, opened);
      setOverflow((prev) =>
        prev.moreBelow === next.moreBelow && prev.answerBelow === next.answerBelow ? prev : next,
      );
    };
    const fit = () => {
      const next = element.children[ROWS_BEFORE_SCROLL];
      const rows = offsetTop(next) - offsetTop(element.children[0]);
      const maxHeight = next ? `${Math.max(rows, row?.offsetHeight ?? 0)}px` : '';
      if (element.style.maxHeight !== maxHeight) element.style.maxHeight = maxHeight;
      updateOverflow();
    };
    fit();
    element.addEventListener('scroll', updateOverflow, { passive: true });
    const observer = new ResizeObserver(fit);
    observer.observe(element);
    if (row) observer.observe(row);
    return () => {
      element.removeEventListener('scroll', updateOverflow);
      observer.disconnect();
    };
  }, [folded, opened, rowOrder]);
  useLayoutEffect(() => {
    const row = list.current && rowOf(list.current, revealed);
    answerControl(row)?.focus({ preventScroll: true });
  }, [revealed]);
  // A row the reader opens shows from its top. Nothing else moves the list.
  useLayoutEffect(() => {
    const element = list.current;
    const row = element && rowOf(element, opened);
    if (row) {
      element.scrollTop = offsetTop(row) - offsetTop(element.children[0]);
      const next = dockOverflow(element, opened);
      setOverflow((prev) =>
        prev.moreBelow === next.moreBelow && prev.answerBelow === next.answerBelow ? prev : next,
      );
    }
  }, [folded, opened]);
  if (!decisions.length) return null;

  function ignore(decision: DockDecision) {
    const questions = decision.item.request?.questions ?? [];
    // The form's note as it stands now goes with the skip, as the card's own Ignore sends it.
    const note = formNoteToSend(decision.item);
    actions
      .answer(
        threadId,
        decision.item.id,
        Object.fromEntries(
          questions.map((question) => [question.id, { selected: [], text: '', skipped: true }]),
        ),
        ...(note === undefined ? [] : [note]),
      )
      .then((id) => {
        // A refusal that arrived first keeps the note, as one typed or cleared since does.
        if (typeof id !== 'string' || !answerRefused(id)) settleFormNote(decision.item, note);
      })
      .catch(fail);
  }
  return (
    <section className="decision-dock" aria-label="Open decisions">
      <div className="dock-header" data-has-hint={(!folded && overflow.moreBelow) || undefined}>
        <button
          type="button"
          className="dock-heading"
          aria-expanded={!folded}
          aria-controls={bodyId}
          onClick={() => {
            readerFolded(decisions, !folded);
            setFolded(!folded);
          }}
        >
          <span className="dock-count">{decisions.length}</span>
          <span>{single ? 'decision' : 'decisions'}</span>
          <Chevron up={folded} />
        </button>
        {!folded && overflow.moreBelow && (
          <button
            type="button"
            className="dock-scroll-hint"
            onClick={() => {
              if (list.current) scrollDockDown(list.current, opened);
            }}
          >
            <ScrollDownArrow />
            <span>{overflow.answerBelow ? 'Scroll down to answer' : 'More decisions below'}</span>
          </button>
        )}
      </div>
      {!folded && (
        <ul
          className="dock-body"
          id={bodyId}
          ref={list}
          data-more-below={overflow.moreBelow || undefined}
        >
          {decisions.map((decision) => {
            const { item, need, warp } = decision;
            const id = item.id;
            const questions = item.request?.questions ?? [];
            const expanded = chosen === id;
            const text = (
              <span className="dock-question-text" dir={dir}>
                <MarkdownLabel
                  text={withoutCitationMarkers(
                    item.request?.form?.title ?? questions[0]?.question ?? item.text,
                  )}
                />
                {questions.length > 1 && (
                  <em dir={dir ? 'ltr' : undefined}> · {questions.length} questions</em>
                )}
              </span>
            );
            return (
              <li
                key={id}
                className="dock-row"
                data-decision={id}
                data-open={expanded || undefined}
              >
                <div className="dock-line">
                  {need?.priority && (
                    <span className="decision-priority" data-priority={need.priority}>
                      {need.priority.toUpperCase()}
                    </span>
                  )}
                  {single ? (
                    <div className="dock-question">{text}</div>
                  ) : (
                    <button
                      type="button"
                      className="dock-question"
                      aria-expanded={expanded}
                      onClick={() => {
                        setChosen(expanded ? undefined : id);
                      }}
                    >
                      {text}
                    </button>
                  )}
                  {warp && (
                    <span
                      className="warp-tag"
                      style={{ '--warp': warpAccent(warp) } as CSSProperties}
                    >
                      {warp.name}
                    </span>
                  )}
                  {!expanded && (
                    <button
                      type="button"
                      className="dock-ignore"
                      aria-label="Ignore"
                      title="Ignore: tell the thread you are skipping this"
                      onClick={() => ignoreDecisionClicked(() => ignore(decision))}
                    >
                      <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
                        <path
                          d="m4 4 8 8m0-8-8 8"
                          fill="none"
                          stroke="currentColor"
                          strokeWidth="1.4"
                          strokeLinecap="round"
                        />
                      </svg>
                    </button>
                  )}
                  {!single && <Chevron up={expanded} />}
                </div>
                {expanded && (
                  <div className="dock-detail">
                    {need?.context && (
                      <DockContext
                        text={need.context}
                        dir={dir}
                        cwd={cwd}
                        openDocument={openDocument}
                      />
                    )}
                    <div
                      className="dock-form"
                      data-single={(questions.length === 1 && !item.request?.form) || undefined}
                    >
                      <Recommendation value={need ? recommendedOptions(need) : undefined}>
                        <QuestionCard
                          item={item}
                          cwd={cwd}
                          openDocument={openDocument}
                          fail={fail}
                          alwaysOpen
                        />
                      </Recommendation>
                    </div>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
});

function dockOverflow(element: HTMLUListElement, opened: string | undefined) {
  const moreBelow = element.scrollHeight - element.clientHeight - element.scrollTop > 2;
  let answerBelow = false;
  if (moreBelow && opened) {
    const form = rowOf(element, opened)?.querySelector<HTMLElement>('.dock-form');
    if (form) {
      const listRect = element.getBoundingClientRect();
      const formRect = form.getBoundingClientRect();
      answerBelow =
        listRect.height > 0 && formRect.height > 0
          ? formRect.bottom > listRect.bottom + 2
          : element.children.length === 1;
    }
  }
  return { moreBelow, answerBelow };
}

function scrollDockDown(element: HTMLUListElement, opened: string | undefined) {
  const maxScroll = Math.max(0, element.scrollHeight - element.clientHeight);
  const { answerBelow } = dockOverflow(element, opened);
  let target: number;
  if (answerBelow && opened) {
    const form = rowOf(element, opened)?.querySelector<HTMLElement>('.dock-form');
    const listRect = element.getBoundingClientRect();
    const formRect = form?.getBoundingClientRect();
    if (formRect && listRect.height > 0 && formRect.height > 0) {
      const formTop = element.scrollTop + (formRect.top - listRect.top);
      const revealBottom = element.scrollTop + (formRect.bottom - listRect.bottom) + 24;
      target =
        formRect.height > listRect.height && formRect.top > listRect.top + 2
          ? Math.min(maxScroll, Math.max(0, formTop))
          : Math.min(maxScroll, Math.max(0, revealBottom));
    } else {
      target = maxScroll;
    }
  } else {
    target = Math.min(maxScroll, element.scrollTop + Math.max(120, element.clientHeight - 40));
  }
  if (typeof element.scrollTo === 'function') element.scrollTo({ top: target, behavior: 'smooth' });
  else element.scrollTop = target;
}

const DockContext = memo(function DockContext({
  text,
  dir,
  cwd,
  openDocument,
}: {
  text: string;
  dir: 'ltr' | 'rtl' | 'auto' | undefined;
  cwd?: string;
  openDocument?(path: string): void;
}) {
  const references = useContext(ThreadRepositories);
  const box = useRef<HTMLDivElement>(null);
  const [state, setState] = useState({ scrollable: false, more: false });
  useLayoutEffect(() => {
    const element = box.current;
    if (!element) return;
    const update = () => {
      const scrollable = element.scrollHeight - element.clientHeight > 2;
      const more = element.scrollHeight - element.clientHeight - element.scrollTop > 2;
      setState((prev) =>
        prev.scrollable === scrollable && prev.more === more ? prev : { scrollable, more },
      );
    };
    update();
    element.addEventListener('scroll', update, { passive: true });
    const observer = new ResizeObserver(update);
    observer.observe(element);
    return () => {
      element.removeEventListener('scroll', update);
      observer.disconnect();
    };
  }, [text]);
  return (
    <div
      ref={box}
      className="dock-context markdown"
      dir={dir}
      tabIndex={state.scrollable ? 0 : undefined}
      role={state.scrollable ? 'region' : undefined}
      aria-label={state.scrollable ? 'Decision context' : undefined}
      data-more-below={state.more || undefined}
      onCopy={copyRichSelection}
    >
      <Markdown text={text} cwd={cwd} {...references} openDocument={openDocument} />
    </div>
  );
});

function rowOf(list: Element, decision: string | undefined): HTMLElement | null {
  if (!decision) return null;
  for (const row of list.children)
    if (row instanceof HTMLElement && row.dataset.decision === decision) return row;
  return null;
}

function offsetTop(child: Element | null | undefined): number {
  return child instanceof HTMLElement ? child.offsetTop : 0;
}

function Chevron({ up }: { up: boolean }) {
  return (
    <svg className="chevron" viewBox="0 0 12 12" width="12" height="12" aria-hidden="true">
      <path
        d={up ? 'm3 7.5 3-3 3 3' : 'm3 4.5 3 3 3-3'}
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
      />
    </svg>
  );
}

function ScrollDownArrow() {
  return (
    <svg viewBox="0 0 12 12" width="11" height="11" aria-hidden="true">
      <path
        d="M6 2.2v7.3m-3-2.8L6 9.7l3-3"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}
