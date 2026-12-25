import {
  memo,
  useCallback,
  useContext,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import { DestinationHeader } from './DestinationHeader';
import { inboxSummary } from './destinations';
import { Actions, Recommendation, recommendedOptions } from './hooks';
import { useSelfHost } from './HostChip';
import { fileHost } from './hosts';
import { imeKey } from './keys';
import { ThreadFiles } from './Markdown';
import { workspacePath } from './workspace';
import {
  NeedCard,
  cachedShownNeed,
  needContext,
  needKey,
  useDismissAll,
  useNeedsShown,
  usePlacedNeeds,
  useProposedMemories,
  type HumanNeed,
  DeclarerRepositories,
} from './NeedsYou';
import { withoutCitationMarkers } from './citationMarkers';
import { TitleWarp } from './ThreadLabel';
import { QuestionCard } from './QuestionCard';
import { SectionHeading } from './SectionHeading';
import { isRunning } from './threadStatus';
import { markdownText } from './markdownTree';
import { Timestamp } from './Timestamp';
import type { Item, NeedsHuman, Thread, Warp } from './types';

const KINDS = [
  { id: 'question', one: 'Question', many: 'Questions' },
  { id: 'approval', one: 'Approval', many: 'Approvals' },
  { id: 'pr', one: 'Pull request', many: 'Pull requests' },
  { id: 'action', one: 'Action', many: 'Actions' },
  { id: 'decision', one: 'Decision', many: 'Decisions' },
] as const;
type Kind = (typeof KINDS)[number]['id'];

/** What a thread declared this need as. */
function kindOf(need: HumanNeed): Kind {
  if (need.declaredKind === 'action') return 'action';
  if (need.kind === 'pr_approval') return 'pr';
  return need.kind;
}

/** The list's groups, in order. Each holds only what a thread declared. */
const GROUPS: { label: string; legacy?: true; kinds: readonly Kind[] }[] = [
  { label: 'Waiting on you', kinds: ['question', 'approval'] },
  { label: 'Pull requests', kinds: ['pr'] },
  { label: 'Actions', kinds: ['action'] },
  { label: 'Decisions', kinds: ['decision'] },
  { label: 'Legacy decisions', legacy: true, kinds: KINDS.map(({ id }) => id) },
];

const LETTERS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ';

/** The row shown, by key, and the rows by key in the order it was last shown among. */
type Shown = { key: string; order: readonly string[] };

/**
 * Where the shown row is among `keys`: the picked one, wherever it sorted to. One that left, or
 * that a filter or the folded Dismissed list hides, gives way to the next row of the order it was
 * last shown in that is still listed, else the nearest one before it; with none of them left, or
 * none picked, the first row. -1 when there is no row.
 */
function shownIndex(keys: readonly string[], picked: Shown | undefined): number {
  if (picked) {
    const at = picked.order.indexOf(picked.key);
    const after = picked.order.slice(at + 1);
    const before = picked.order.slice(0, Math.max(at, 0)).reverse();
    for (const key of [picked.key, ...after, ...before]) {
      const index = keys.indexOf(key);
      if (index >= 0) return index;
    }
  }
  return keys.length ? 0 : -1;
}

const sameKeys = (a: readonly string[], b: readonly string[]) =>
  a.length === b.length && a.every((key, index) => key === b[index]);

/**
 * The Inbox: what threads declared they need from the user, as a list, with
 * the selected row beside it where it can be answered without opening its
 * thread. `items` are the open items this window holds; a question or an
 * approval among them is answered in place.
 */
export const Inbox = memo(function Inbox({
  needs,
  items,
  threads,
  warps,
  openThread,
  fail,
  children,
}: {
  needs: NeedsHuman[];
  items: readonly Item[];
  threads: Thread[];
  warps: Warp[];
  openThread(threadId: string, itemId?: string, needId?: string): void;
  fail(error: unknown): void;
  /** Shown between the header and the list. */
  children?: ReactNode;
}) {
  const placed = usePlacedNeeds(needs);
  const [chosenFilter, setFilter] = useState<Kind>();
  const [showDismissed, setShowDismissed] = useState(false);
  const [picked, setPicked] = useState<Shown>();
  const { saving, dismissAll } = useDismissAll(fail);
  const self = useSelfHost();
  const detail = useRef<HTMLElement>(null);
  const rowId = useId();

  const open = placed.filter((need) => !need.dismissed);
  const present = KINDS.filter(({ id }) => open.some((need) => kindOf(need) === id));
  // A filter whose kind has left the list shows everything again.
  const filter = present.some(({ id }) => id === chosenFilter) ? chosenFilter : undefined;
  const shown = (need: HumanNeed) => !filter || kindOf(need) === filter;
  const active = open.filter(shown);
  const dismissed = placed.filter((need) => need.dismissed && shown(need));
  const groups = GROUPS.map(({ label, legacy, kinds }) => ({
    label,
    legacy,
    items: active.filter((need) => !!need.legacy === !!legacy && kinds.includes(kindOf(need))),
  })).filter((group) => group.items.length);
  const rows = [...groups.flatMap((group) => group.items), ...(showDismissed ? dismissed : [])];
  // What the filter leaves out is not seen.
  useNeedsShown(active);
  const keys = rows.map(needKey);
  const index = shownIndex(keys, picked);
  const current = index >= 0 ? rows[index] : undefined;
  // The row shown is the pick, by key, whatever showed it, so a row that sorts in above it never
  // takes its place and an answer begun in it stays.
  if (current && (picked?.key !== keys[index] || !sameKeys(picked.order, keys)))
    setPicked({ key: keys[index], order: keys });
  const currentOwner = current
    ? threads.find((thread) => thread.id === current.threadId && !thread.deleted)
    : undefined;
  const currentFiles = currentOwner
    ? {
        cwd: workspacePath(currentOwner),
        host: fileHost(currentOwner) ?? null,
        threadId: currentOwner.id,
      }
    : current?.ownerHost && current.ownerHost !== self
      ? { host: current.ownerHost, threadId: current.threadId }
      : undefined;
  const shownCurrent = current ? cachedShownNeed(current) : undefined;
  const currentRecommended = shownCurrent ? recommendedOptions(shownCurrent) : undefined;
  const item =
    current &&
    (current.kind === 'question' || current.kind === 'approval') &&
    items.find(
      (each) =>
        each.threadId === current.threadId &&
        each.id === current.itemId &&
        each.kind === current.kind &&
        each.state === 'pending',
    );
  const proposals = useProposedMemories(
    current && (!current.ownerHost || current.ownerHost === self) ? [current] : [],
  );
  const working = threads.filter((thread) => !thread.deleted && isRunning(thread.status)).length;

  const keysRef = useRef(keys);
  useLayoutEffect(() => {
    keysRef.current = keys;
  });
  const pick = useCallback((to: number) => {
    const currentKeys = keysRef.current;
    if (to >= 0 && to < currentKeys.length) setPicked({ key: currentKeys[to], order: currentKeys });
  }, []);
  const openCurrent = () => {
    if (current) openThread(current.threadId, current.question?.id ?? current.itemId, current.id);
  };
  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    // A key on one of the list's own buttons is that button's.
    if (event.target !== event.currentTarget) return;
    if (imeKey(event.nativeEvent) || event.metaKey || event.ctrlKey || event.altKey) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const to = Math.min(
        rows.length - 1,
        Math.max(0, index + (event.key === 'ArrowDown' ? 1 : -1)),
      );
      pick(to);
      const row = document.getElementById(`${rowId}-${to}`);
      if (row && 'scrollIntoView' in row) row.scrollIntoView({ block: 'nearest' });
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      openCurrent();
      return;
    }
    // A letter chooses that option of the open question, as it does on the question's own card.
    const letter =
      event.key.length === 1 && !event.repeat ? LETTERS.indexOf(event.key.toUpperCase()) : -1;
    if (letter < 0) return;
    const option = detail.current
      ?.querySelector('.question-card[open] fieldset:not(:disabled)')
      ?.querySelectorAll<HTMLButtonElement>('.question-option')[letter];
    if (!option) return;
    event.preventDefault();
    option.click();
    option.focus();
  }

  return (
    <>
      <DestinationHeader name="Inbox" counts={open.length ? inboxSummary(needs) : undefined}>
        {present.length > 1 && (
          <div className="inbox-filter" role="group" aria-label="Show">
            <button
              type="button"
              aria-pressed={!filter}
              onClick={() => {
                setFilter(undefined);
              }}
            >
              All
            </button>
            {present.map(({ id, many }) => (
              <button
                key={id}
                type="button"
                aria-pressed={filter === id}
                data-kind={id}
                onClick={() => {
                  setFilter(id);
                }}
              >
                {many}
              </button>
            ))}
          </div>
        )}
      </DestinationHeader>
      {children}
      <div className="inbox-columns" data-detail={current ? 'shown' : 'none'}>
        <div className="inbox-list-pane">
          {!open.length && (
            <div className="inbox-empty">
              <strong>Nothing is waiting on you</strong>
              <span>
                {working === 0
                  ? 'A thread shows up here when it asks you something.'
                  : working === 1
                    ? '1 thread is working. It shows up here when it asks you something.'
                    : `${working} threads are working. They show up here when they ask you something.`}
              </span>
            </div>
          )}
          {!!(rows.length || dismissed.length) && (
            <div
              className="inbox-list"
              role="listbox"
              aria-label="Inbox items"
              aria-activedescendant={current && `${rowId}-${index}`}
              tabIndex={0}
              onKeyDown={onKeyDown}
            >
              {groups.map(({ label, legacy, items: group }) => (
                <div key={label} role="group" aria-label={label} className="inbox-group">
                  <div className="inbox-group-heading" role="presentation">
                    <h2>{label}</h2>
                    <span className="inbox-group-count">{group.length}</span>
                    {legacy && (
                      <button
                        type="button"
                        disabled={saving}
                        onClick={() => {
                          void dismissAll(group);
                        }}
                      >
                        {saving ? 'Dismissing…' : 'Dismiss all'}
                      </button>
                    )}
                  </div>
                  {group.map((need) => {
                    const place = rows.indexOf(need);
                    const context = needContext(need, threads, warps);
                    return (
                      <Row
                        key={needKey(need)}
                        id={`${rowId}-${place}`}
                        need={need}
                        warp={context.warp}
                        threadTitle={context.subject?.title ?? need.threadTitle}
                        selected={place === index}
                        place={place}
                        onSelect={pick}
                      />
                    );
                  })}
                </div>
              ))}
              {!!dismissed.length && (
                <div role="group" aria-label="Dismissed" className="inbox-group inbox-dismissed">
                  <SectionHeading
                    label="Dismissed"
                    count={dismissed.length}
                    expanded={showDismissed}
                    setExpanded={setShowDismissed}
                  />
                  {showDismissed &&
                    dismissed.map((need) => {
                      const place = rows.indexOf(need);
                      const context = needContext(need, threads, warps);
                      return (
                        <Row
                          key={needKey(need)}
                          id={`${rowId}-${place}`}
                          need={need}
                          warp={context.warp}
                          threadTitle={context.subject?.title ?? need.threadTitle}
                          selected={place === index}
                          place={place}
                          onSelect={pick}
                        />
                      );
                    })}
                </div>
              )}
            </div>
          )}
          {!!rows.length && (
            <p className="inbox-keys">
              <kbd>↑</kbd>
              <kbd>↓</kbd> move <kbd>↵</kbd> open thread <kbd>A</kbd>–<kbd>Z</kbd> choose an answer
            </p>
          )}
        </div>
        {current && (
          <section ref={detail} className="inbox-detail" aria-label="Selected item">
            <header className="inbox-detail-head">
              <span className="inbox-detail-kind">
                {KINDS.find(({ id }) => id === kindOf(current))!.one}
              </span>
              <button
                type="button"
                className="inbox-open"
                onClick={() => {
                  openCurrent();
                }}
              >
                Open thread
              </button>
            </header>
            <div className="needs-human">
              <div className="needs-group">
                <ul>
                  <NeedCard
                    key={needKey(current)}
                    need={shownCurrent!}
                    threads={threads}
                    warps={warps}
                    selected={false}
                    proposal={current.memory ? proposals.get(current.memory) : undefined}
                    questionOpen
                    openThread={openThread}
                    files={currentFiles}
                    fail={fail}
                  />
                </ul>
              </div>
            </div>
            {item && item.kind === 'question' && (
              <DeclarerRepositories threadId={item.threadId}>
                <ThreadFiles thread={threads.find((thread) => thread.id === item.threadId)}>
                  <Recommendation value={currentRecommended}>
                    <QuestionCard key={item.id} item={item} fail={fail} />
                  </Recommendation>
                </ThreadFiles>
              </DeclarerRepositories>
            )}
            {item && item.kind === 'approval' && !item.request?.question && (
              <ApprovalReply key={item.id} item={item} fail={fail} />
            )}
          </section>
        )}
      </div>
    </>
  );
});

const Row = memo(function Row({
  id,
  need,
  warp,
  threadTitle,
  selected,
  place,
  onSelect,
}: {
  id: string;
  need: HumanNeed;
  warp: Warp | undefined;
  threadTitle: string;
  selected: boolean;
  place: number;
  onSelect(place: number): void;
}) {
  const kind = kindOf(need);
  const today = new Date(need.since).toDateString() === new Date().toDateString();
  const title = useMemo(() => withoutCitationMarkers(need.title), [need.title]);
  const preview = useMemo(
    () => (need.context ? markdownText(withoutCitationMarkers(need.context)) : undefined),
    [need.context],
  );
  return (
    <div
      id={id}
      className="inbox-row"
      role="option"
      aria-selected={selected}
      data-inbox-row={need.id}
      data-kind={kind}
      onClick={() => onSelect(place)}
    >
      <span className="inbox-row-top">
        <span className="inbox-row-kind">{KINDS.find((each) => each.id === kind)!.one}</span>
        <span className="inbox-row-thread">
          <TitleWarp warp={warp} />
          {threadTitle}
        </span>
        {need.priority && (
          <span className="inbox-row-priority" data-priority={need.priority}>
            {need.priority.toUpperCase()}
          </span>
        )}
        <Timestamp at={need.since} format={today ? 'time' : 'date'} />
      </span>
      <span className="inbox-row-title">{title}</span>
      {preview && <span className="inbox-row-context">{preview}</span>}
    </div>
  );
});

/**
 * Allows or declines a pending approval. The choice shows as sent on the
 * click; the row leaves when the host resolves the approval, and the buttons
 * come back if the host refuses.
 */
function ApprovalReply({ item, fail }: { item: Item; fail(error: unknown): void }) {
  const actions = useContext(Actions);
  const inFlight = useRef(false);
  const [sent, setSent] = useState<boolean>();
  async function respond(allow: boolean) {
    if (inFlight.current) return;
    inFlight.current = true;
    setSent(allow);
    try {
      await actions.act({
        action: 'approve',
        id: item.threadId,
        request: item.request?.id ?? item.id,
        allow,
        answers: {},
      });
    } catch (error) {
      fail(error);
      inFlight.current = false;
      setSent(undefined);
    }
  }
  return (
    <div className="approval-box inbox-approval" aria-busy={sent !== undefined}>
      <pre>{item.text}</pre>
      <div className="row">
        <button
          type="button"
          className="primary"
          disabled={sent !== undefined}
          onClick={() => {
            void respond(true);
          }}
        >
          {sent === true ? 'Allowing…' : 'Allow once'}
        </button>
        <button
          type="button"
          disabled={sent !== undefined}
          onClick={() => {
            void respond(false);
          }}
        >
          {sent === false ? 'Declining…' : 'Decline'}
        </button>
      </div>
    </div>
  );
}
