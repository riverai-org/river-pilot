import { listen } from '@tauri-apps/api/event';
import {
  createContext,
  memo,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { useOwnerSupports, useSelfHost } from './HostChip';
import { openWebUrl, safeWebUrl } from './openLink';
import { shownNeed } from './citationMarkers';
import { DecisionContext } from './DecisionContext';
import { Actions, FileHost, FileThread, Recommendation, recommendedOptions } from './hooks';
import { ThreadRepositories } from './githubRepositories';
import { useThreadReferences } from './threadReferences';
import { linkedThread, needTarget } from './needNavigation';
import { byUrgency } from './needOrder';
import { Markdown, ThreadFiles } from './Markdown';
import { copyRichSelection } from './richCopy';
import { scopeLabel } from './Memory';
import { QuestionCard } from './QuestionCard';
import { SectionHeading } from './SectionHeading';
import { fetchWhenSubscribed } from './subscribed';
import { PrMergeState } from './PrMergeState';
import { ThreadChip } from './ThreadChip';
import { TitleWarp } from './ThreadLabel';
import { Truncated } from './Truncated';
import type { ActivityPart, Item, MemoryList, MemoryNote, NeedsHuman, Thread, Warp } from './types';
import type { LinkFiles } from './workspace';

export type HumanNeed = NeedsHuman & {
  kind: Exclude<NeedsHuman['kind'], 'pr_failed' | 'pr_blocked' | 'pr_pending'>;
};

export function isHumanNeed(need: NeedsHuman): need is HumanNeed {
  return (
    need.kind !== 'pr_failed' &&
    need.kind !== 'pr_blocked' &&
    need.kind !== 'pr_pending' &&
    !(need.legacy && need.dismissed)
  );
}

const SEEN_NEEDS_KEY = 'river-pilot-seen-needs';

/** How a need is remembered as seen: by id and version, so one reissued or changed is new again. */
export const seenKey = (need: Pick<NeedsHuman, 'id' | 'version'>) => `${need.id}@${need.version}`;

/**
 * Where a page that draws needs' cards says which it draws now, by `seenKey`: the window counts
 * them as seen while it is focused. A page that draws none, or leaves, says so with an empty list.
 */
export const NeedsShown = createContext<(source: string, keys: readonly string[]) => void>(
  () => {},
);

/** Reports the needs whose cards this component draws, for as long as it draws them. */
export function useNeedsShown(needs: readonly Pick<NeedsHuman, 'id' | 'version'>[]) {
  const report = useContext(NeedsShown);
  const source = useId();
  // As JSON, so the effect reruns only when the keys change, and a key whose id spans lines
  // arrives whole.
  const keys = JSON.stringify(needs.map(seenKey));
  useEffect(() => {
    report(source, JSON.parse(keys) as string[]);
    return () => report(source, []);
  }, [report, source, keys]);
}

/** The Needs-you items the user has looked at, by id. */
export function readSeenNeeds(): ReadonlySet<string> {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(SEEN_NEEDS_KEY) ?? '[]');
    return new Set(Array.isArray(saved) ? saved.filter((id) => typeof id === 'string') : []);
  } catch {
    return new Set();
  }
}

export function saveSeenNeeds(seen: ReadonlySet<string>) {
  localStorage.setItem(SEEN_NEEDS_KEY, JSON.stringify([...seen]));
}

/**
 * The seen record once the window shows `shown`, or `seen` itself when nothing shown is new, so
 * the window can update it while drawing. What still waits or is still on screen keeps its mark;
 * answered ones leave once no card draws them.
 *
 * Every shown key is in the result, so one update settles. A card can stay on screen after it
 * stops waiting (just answered, or an older version of a replaced decision) until the page that
 * draws it reports again. Dropping such a key because it no longer waits would make it fresh on
 * the next render, and with another fresh key beside it the record would flip on every render
 * until React stops with "Too many re-renders" and the window cannot draw.
 */
export function markSeen(
  seen: ReadonlySet<string>,
  shown: readonly string[],
  waiting: readonly string[],
): ReadonlySet<string> {
  const fresh = shown.filter((key) => !seen.has(key));
  if (!fresh.length) return seen;
  const kept = new Set([...waiting, ...shown]);
  return new Set([...[...seen].filter((key) => kept.has(key)), ...fresh]);
}

/** What waits on the user: every Needs-you item not dismissed. */
export function openNeeds(needs: readonly NeedsHuman[]): HumanNeed[] {
  return needs.filter((need): need is HumanNeed => !need.dismissed && isHumanNeed(need));
}

const EMPTY_SET: ReadonlySet<string> = new Set();

const shownNeedCache = new WeakMap<HumanNeed, HumanNeed>();
export function cachedShownNeed(need: HumanNeed): HumanNeed {
  const cached = shownNeedCache.get(need);
  if (cached) return cached;
  const result = shownNeed(need);
  shownNeedCache.set(need, result);
  return result;
}

const renderNeedCardFilesEqual = (
  a: Partial<LinkFiles> | undefined,
  b: Partial<LinkFiles> | undefined,
) =>
  a === b ||
  (!!a &&
    !!b &&
    a.cwd === b.cwd &&
    a.openDocument === b.openDocument &&
    a.host === b.host &&
    a.threadId === b.threadId);

export function needControlKey(need: HumanNeed): string | undefined {
  if (need.kind === 'question' && need.itemId) return `${need.threadId}\0question:${need.itemId}`;
  if (need.kind === 'approval' && need.itemId) return `${need.threadId}\0approval:${need.itemId}`;
  if (need.kind === 'decision' && need.question?.state === 'pending')
    return `${need.threadId}\0question:${need.question.id}`;
  return undefined;
}

/**
 * Tracks question/approval items whose resolution arrived via `rows`/`event`
 * before the separate `NeedsHuman` snapshot caught up, since `rowsStore` drops
 * resolved items from `state.items`. Returns `current` when unchanged.
 */
export function updateResolvedControls(
  current: ReadonlySet<string>,
  items: readonly Item[],
): ReadonlySet<string> {
  let next: Set<string> | undefined;
  for (const item of items) {
    if (item.kind !== 'question' && item.kind !== 'approval') continue;
    const key = `${item.threadId}\0${item.kind}:${item.id}`;
    if (item.state === 'pending') {
      if ((next ?? current).has(key)) {
        next ??= new Set(current);
        next.delete(key);
      }
    } else if (!(next ?? current).has(key)) {
      next ??= new Set(current);
      next.add(key);
    }
  }
  return next ?? current;
}

/**
 * Drops resolved control keys once a fresh `needs` snapshot no longer carries
 * them as pending. Returns `current` when unchanged.
 */
export function pruneResolvedControls(
  current: ReadonlySet<string>,
  needs: readonly NeedsHuman[],
): ReadonlySet<string> {
  if (!current.size) return current;
  const pending = new Set<string>();
  for (const need of openNeeds(needs)) {
    const key = needControlKey(need);
    if (key) pending.add(key);
  }
  let next: Set<string> | undefined;
  for (const key of current) {
    if (!pending.has(key)) {
      next ??= new Set(current);
      next.delete(key);
    }
  }
  return next ?? current;
}

/**
 * Open in-thread items waiting on the user, counted per thread id: pending
 * decisions (`kind: 'decision'` with a pending `question`), pending questions
 * (`kind: 'question'`), and pending tool approvals (`kind: 'approval'`),
 * merged with open control `items`, minus answers already held locally and
 * items whose resolution arrived via `rows`/`event` before `needs` refreshed.
 *
 * Matches what opens inside a thread (`DecisionDock` + `ApprovalPanel`):
 * `pr_approval`, legacy decisions, and action cards have no pending question or
 * approval item and stay on Needs you only. Dismissing a Needs-you card hides
 * the card but leaves a still-pending question or approval item in `items`, so
 * both the badge and the thread keep counting it until answered or resolved.
 */
export function threadNeedCounts(
  needs: readonly NeedsHuman[],
  items: readonly Item[] = [],
  heldAnswers: ReadonlyMap<string, ReadonlySet<string>> = new Map(),
  resolvedControls: ReadonlySet<string> = EMPTY_SET,
): Map<string, number> {
  const open = new Map<string, Set<string>>();
  const add = (threadId: string, key: string) => {
    let keys = open.get(threadId);
    if (!keys) {
      keys = new Set();
      open.set(threadId, keys);
    }
    keys.add(key);
  };
  const drop = (threadId: string, key: string) => {
    const keys = open.get(threadId);
    if (!keys) return;
    keys.delete(key);
    if (!keys.size) open.delete(threadId);
  };
  for (const need of openNeeds(needs)) {
    const full = needControlKey(need);
    if (!full || resolvedControls.has(full)) continue;
    const sep = full.indexOf('\0');
    add(full.slice(0, sep), full.slice(sep + 1));
  }
  for (const item of items) {
    if (item.kind === 'question' || item.kind === 'approval') {
      const key = `${item.kind}:${item.id}`;
      if (item.state === 'pending') add(item.threadId, key);
      else drop(item.threadId, key);
    }
  }
  for (const [threadId, questions] of heldAnswers) {
    for (const questionId of questions) drop(threadId, `question:${questionId}`);
  }
  const counts = new Map<string, number>();
  for (const [threadId, keys] of open) {
    if (keys.size > 0) counts.set(threadId, keys.size);
  }
  return counts;
}

export function threadNeeds(needs: NeedsHuman[], thread: Thread, threads: Thread[]): NeedsHuman[] {
  if (thread.delegate) return needs.filter(isHumanNeed);
  const children = new Map<string, string[]>();
  for (const child of threads) {
    if (!child.parent) continue;
    const siblings = children.get(child.parent) ?? [];
    siblings.push(child.id);
    children.set(child.parent, siblings);
  }
  const family = new Set<string>();
  const pending = [thread.id];
  while (pending.length) {
    const id = pending.pop()!;
    if (family.has(id)) continue;
    family.add(id);
    pending.push(...(children.get(id) ?? []));
  }
  return needs.filter((need) => family.has(need.threadId) || (need.via && family.has(need.via)));
}

export const NeedsYou = memo(function NeedsYou({
  needs,
  threads,
  warps,
  selectedThreadId,
  showEmpty = false,
  reportShown = false,
  openThread,
  filesOf,
  fail,
}: {
  needs: NeedsHuman[];
  /** The threads this window holds; a card's declaring thread among them shows as a chip. */
  threads: Thread[];
  warps: Warp[];
  selectedThreadId?: string;
  showEmpty?: boolean;
  /** Says which cards it draws (`useNeedsShown`): only where the list is on screen. */
  reportShown?: boolean;
  openThread(threadId: string, itemId?: string, needId?: string): void;
  /** Where the files a card links to resolve and open, by its declaring thread; absent, as plain links. */
  filesOf?(threadId: string): LinkFiles;
  fail(error: unknown): void;
}) {
  const [expanded, setExpanded] = useState(true);
  const [showDismissed, setShowDismissed] = useState(false);
  const self = useSelfHost();
  // This window's daemon's memory answers only its own threads' cards.
  const ownCard = (need: NeedsHuman) => !need.ownerHost || need.ownerHost === self;
  const proposals = useProposedMemories(needs.filter(ownCard));
  const humanNeeds = usePlacedNeeds(needs);
  const { saving, dismissAll } = useDismissAll(fail);
  // Its cards, while the section is open: a folded one draws none.
  useNeedsShown(reportShown && expanded ? humanNeeds.filter((need) => !need.dismissed) : []);
  if (!humanNeeds.length && !showEmpty) return null;
  const active = humanNeeds.filter((need) => !need.dismissed);
  const dismissed = humanNeeds.filter((need) => need.dismissed);
  const isAction = (need: HumanNeed) => need.declaredKind === 'action';
  const groups = [
    { label: 'PR approvals', kinds: ['pr_approval'] },
    { label: 'Actions', kinds: ['decision'], action: true },
    { label: 'Decisions', kinds: ['question', 'approval', 'decision'] },
    { label: 'Legacy decisions', kinds: ['decision'], legacy: true },
  ]
    .map(({ label, kinds, legacy = false, action = false }) => ({
      label,
      legacy,
      items: active.filter(
        (need) =>
          kinds.includes(need.kind) && !!need.legacy === legacy && isAction(need) === action,
      ),
    }))
    .filter(({ items }) => items.length);
  const renderNeed = (need: HumanNeed) => (
    <NeedCard
      key={needKey(need)}
      need={cachedShownNeed(need)}
      threads={threads}
      warps={warps}
      selected={need.threadId === selectedThreadId}
      proposal={need.memory && ownCard(need) ? proposals.get(need.memory) : undefined}
      openThread={openThread}
      files={filesOf?.(need.threadId)}
      fail={fail}
    />
  );
  return (
    <section className="needs-human" aria-label="Needs you">
      <SectionHeading
        label="Needs you"
        count={active.length}
        expanded={expanded}
        setExpanded={setExpanded}
      />
      {expanded && (
        <>
          {!active.length && <p className="needs-empty">Nothing needs you.</p>}
          {groups.map(({ label, items, legacy }) => (
            <section className="needs-group" aria-label={label} key={label}>
              {(groups.length > 1 || label !== 'Decisions') && (
                <div className="needs-group-heading">
                  <h3>{label}</h3>
                  {legacy && (
                    <button
                      type="button"
                      disabled={saving}
                      onClick={() => {
                        void dismissAll(items);
                      }}
                    >
                      {saving ? 'Dismissing…' : 'Dismiss all'}
                    </button>
                  )}
                </div>
              )}
              <ul>{items.map(renderNeed)}</ul>
            </section>
          ))}
          {!!dismissed.length && (
            <div className="needs-dismissed">
              <SectionHeading
                label="Dismissed"
                count={dismissed.length}
                expanded={showDismissed}
                setExpanded={setShowDismissed}
              />
              {showDismissed && <ul>{dismissed.map(renderNeed)}</ul>}
            </div>
          )}
        </>
      )}
    </section>
  );
});

/** Where a need is placed: by its row and its priority, so a new priority is a new place. */
const placeKey = (need: HumanNeed) => `${needKey(need)}\0${need.priority ?? ''}`;

/**
 * The needs the list shows, most urgent first (`byUrgency`). Among needs as urgent as each other,
 * each keeps where it was first shown and a new one goes after the rest. One whose priority
 * changes is new to its new priority: it moves once, after the others there, as a fresh list
 * would show it, since the daemon lists a redeclared need as new.
 */
export function usePlacedNeeds(needs: NeedsHuman[]): HumanNeed[] {
  const shown = needs.filter(isHumanNeed);
  const [order, setOrder] = useState<Order>(() => placeRows(undefined, shown.map(placeKey)));
  const placed = placeRows(order, shown.map(placeKey));
  if (placed !== order) setOrder(placed);
  return shown
    .map((need) => ({ need, place: placed.places.get(placeKey(need))! }))
    .sort((a, b) => byUrgency(a.need, b.need) || a.place - b.place)
    .map(({ need }) => need);
}

/** Dismisses several needs at once; `saving` holds while any is out. */
export function useDismissAll(fail: (error: unknown) => void) {
  const actions = useContext(Actions);
  const dismissing = useRef(false);
  const [saving, setSaving] = useState(false);
  async function dismissAll(items: HumanNeed[]) {
    if (dismissing.current) return;
    dismissing.current = true;
    setSaving(true);
    await Promise.all(
      items.map(async (need) => {
        try {
          await actions.act({
            action: 'dismiss_need',
            id: need.threadId,
            need: need.id,
            version: need.version,
          });
        } catch (error) {
          fail(error);
        }
      }),
    );
    dismissing.current = false;
    setSaving(false);
  }
  return { saving, dismissAll };
}

/**
 * What a need is about, among the threads this window holds: the thread its
 * link names or that owns its pull request, else the one that declared it.
 */
export function needContext(need: HumanNeed, threads: Thread[], warps: Warp[]) {
  const held = (id: string | undefined) => threads.find((each) => each.id === id && !each.deleted);
  const declarer = held(need.threadId);
  const named = held(linkedThread(need.url) ?? need.pr?.threadId);
  const thread = named ?? declarer;
  return {
    declarer,
    /** The thread the need is about, when another thread declared it. */
    subject: named === declarer ? undefined : named,
    warp: warps.find((warp) => warp.id === thread?.warp),
  };
}

interface NeedCardProps {
  need: HumanNeed;
  /** The threads this window holds; the declaring thread among them shows as a chip. */
  threads: Thread[];
  warps: Warp[];
  selected: boolean;
  /** The proposed memory this card asks about, when this window's daemon holds it undecided. */
  proposal?: MemoryNote;
  /** Whether a question the card carries starts unfolded. */
  questionOpen?: boolean;
  openThread(threadId: string, itemId?: string, needId?: string): void;
  /** Where the files the card links to resolve and open: its declaring thread's, as in that thread's chat. */
  files?: Partial<LinkFiles>;
  fail(error: unknown): void;
}

function sameNeedCardProps(previous: NeedCardProps, next: NeedCardProps): boolean {
  if (
    previous.need !== next.need ||
    previous.selected !== next.selected ||
    previous.proposal !== next.proposal ||
    previous.questionOpen !== next.questionOpen ||
    previous.openThread !== next.openThread ||
    previous.fail !== next.fail ||
    !renderNeedCardFilesEqual(previous.files, next.files)
  )
    return false;
  if (previous.threads === next.threads && previous.warps === next.warps) return true;
  const prevCtx = needContext(previous.need, previous.threads, previous.warps);
  const nextCtx = needContext(next.need, next.threads, next.warps);
  if (
    prevCtx.declarer !== nextCtx.declarer ||
    prevCtx.subject !== nextCtx.subject ||
    prevCtx.warp !== nextCtx.warp
  )
    return false;
  const prevDeclarerWarp = previous.warps.find((warp) => warp.id === prevCtx.declarer?.warp);
  const nextDeclarerWarp = next.warps.find((warp) => warp.id === nextCtx.declarer?.warp);
  if (prevDeclarerWarp !== nextDeclarerWarp) return false;
  const questionThreadId = next.need.question?.threadId;
  if (questionThreadId) {
    const prevAsker = previous.threads.find((thread) => thread.id === questionThreadId);
    const nextAsker = next.threads.find((thread) => thread.id === questionThreadId);
    if (prevAsker !== nextAsker) return false;
  }
  return true;
}

/**
 * One need as its card: the warp and thread it is about, what it is, and its
 * own controls. A decision that asks a question carries the question's card.
 */
export const NeedCard = memo(function NeedCard({
  need,
  threads,
  warps,
  selected,
  proposal,
  questionOpen = false,
  openThread,
  files,
  fail,
}: NeedCardProps) {
  const context = needContext(need, threads, warps);
  const references = useThreadReferences(need.threadId);
  const chip = (thread: Thread | undefined, label: string): ActivityPart | undefined =>
    thread && {
      kind: 'thread',
      id: thread.id,
      label,
      status: thread.status,
      openTask: thread.nudge?.task,
      waitingFor: thread.waitingFor ?? undefined,
      warp: warps.find((warp) => warp.id === thread.warp) ?? null,
    };
  const subject = chip(context.subject, context.subject?.title ?? '');
  const origin = {
    need,
    warp: context.warp,
    subject,
    declarer: chip(context.declarer, need.threadTitle),
    openSubject: () => subject?.id && openThread(subject.id),
  };
  const { host, threadId, ...links } = files ?? {};
  const card = cardOf(links);
  // A card's file links resolve where its declaring thread works, as in that thread's chat.
  return files ? (
    <FileHost value={host ?? null}>
      <FileThread value={threadId}>{card}</FileThread>
    </FileHost>
  ) : (
    card
  );

  function cardOf(links: Partial<CardFiles>) {
    if (!need.question || need.dismissed)
      return (
        <Need
          need={need}
          selected={selected}
          proposal={proposal}
          origin={origin}
          openThread={openThread}
          files={links}
          fail={fail}
        />
      );
    return question(need.question, links);
  }
  function question(item: NonNullable<HumanNeed['question']>, links: Partial<CardFiles>) {
    // The answer's pictures are saved on the host of the thread that asked: the card
    // learns it here, wherever the card is listed.
    const asker = threads.find((thread) => thread.id === item.threadId);
    const asked = (card: ReactNode) =>
      asker ? <ThreadFiles thread={asker}>{card}</ThreadFiles> : card;
    const recommended = recommendedOptions(need);
    const needPrUrl = need.pr ? safeWebUrl(need.pr.url) : undefined;
    return (
      <li
        className={`need-question${selected ? ' selected' : ''}`}
        data-need-id={need.id}
        data-kind={need.kind}
      >
        <Context {...origin} openDeclarer={() => openThread(need.threadId, item.id, need.id)} />
        {need.pr && (
          <>
            {needPrUrl ? (
              <a
                className="need-pr-link"
                href={needPrUrl}
                rel="noopener noreferrer"
                title={`Open PR #${need.pr.number} on GitHub (${needPrUrl})`}
                onClick={(event) => {
                  event.preventDefault();
                  void openWebUrl(needPrUrl).catch(fail);
                }}
              >
                #{need.pr.number} {need.pr.title}
              </a>
            ) : (
              <span className="need-pr-link">
                #{need.pr.number} {need.pr.title}
              </span>
            )}
            <PrMergeState pr={need.pr} fail={fail} />
          </>
        )}
        <DeclaredBy {...origin} openDeclarer={() => openThread(need.threadId, item.id, need.id)} />
        {/* A form's card names its form itself. */}
        {!need.pr && need.context && !item.request?.form && (
          <p className="need-headline">{item.text}</p>
        )}
        {need.blockedOn && (need.pr || !need.context) && (
          <p className="need-why">
            <strong>{need.pr ? 'needs you:' : 'Why:'}</strong> {need.blockedOn}
          </p>
        )}
        {need.context && (
          <DecisionContext className="need-brief" onCopy={copyRichSelection}>
            <Markdown text={need.context} breaks {...references} {...links} />
          </DecisionContext>
        )}
        {!!recommended.length && (
          <p className="need-recommendation">
            <strong>Recommended:</strong> {recommended.join(', ')}
          </p>
        )}
        <DeclarerRepositories threadId={need.threadId}>
          {asked(
            <Recommendation value={recommended}>
              <QuestionCard
                key={item.id}
                item={item}
                {...links}
                fail={fail}
                collapsedByDefault={!questionOpen}
              />
            </Recommendation>,
          )}
        </DeclarerRepositories>
      </li>
    );
  }
}, sameNeedCardProps);

const U64_MAX = BigInt('18446744073709551615');
const NEED_EXPANDED_KEY = 'river-pilot-need-expanded:';

/** A row's key: its id, or its pull request, which several hosts may each declare. */
export function needKey(need: HumanNeed) {
  if (need.kind !== 'pr_approval') return need.id;
  const url = need.pr?.url ?? need.url;
  const [owner, repo, pull, number] = url.startsWith('https://github.com/')
    ? url.slice('https://github.com/'.length).split('/')
    : [];
  return owner !== undefined &&
    repo !== undefined &&
    pull === 'pull' &&
    number !== undefined &&
    /^\+?\d+$/.test(number) &&
    BigInt(number) <= U64_MAX
    ? `pr:${owner.toLowerCase()}/${repo.toLowerCase()}/${BigInt(number)}`
    : `pr:${url}`;
}

type Order = { places: ReadonlyMap<string, number>; next: number };

/** Keeps each row's place among `keys`, drops rows that left, and puts new ones after the rest. */
export function placeRows(order: Order | undefined, keys: readonly string[]): Order {
  const places = new Map<string, number>();
  let next = order?.next ?? 0;
  for (const key of keys) {
    if (places.has(key)) continue;
    const place = order?.places.get(key);
    places.set(key, place ?? next++);
  }
  if (
    order &&
    next === order.next &&
    places.size === order.places.size &&
    [...places.keys()].every((key) => order.places.has(key))
  )
    return order;
  return { places, next };
}

/**
 * The proposed memories this window's daemon holds that one of its own cards (`needs`) asks
 * about, by id: read from the store once for the list, and again whenever memory changes,
 * so a card decides the memory as it stands. Empty while no card names one.
 */
export function useProposedMemories(needs: NeedsHuman[]): Map<string, MemoryNote> {
  const actions = useContext(Actions);
  const [held, setHeld] = useState<Map<string, MemoryNote>>(new Map());
  const wanted = needs
    .filter((need) => need.memory && !need.dismissed)
    .map((need) => need.memory!)
    .sort()
    .join(' ');
  useEffect(() => {
    if (!wanted) return;
    let active = true;
    // Only the newest read is applied: an older one answering late would
    // put back a revision memory has moved past.
    let newest = 0;
    const ids = new Set(wanted.split(' '));
    const load = () => {
      const read = ++newest;
      const current = () => active && read === newest;
      void actions
        .act({ action: 'memory', op: { op: 'list' } })
        .then((list) => {
          if (!current()) return;
          const notes = ((list as MemoryList | undefined)?.notes ?? []).filter(
            (note) => ids.has(note.id) && note.status === 'candidate' && note.class === 'note',
          );
          setHeld(new Map(notes.map((note) => [note.id, note])));
        })
        .catch(() => {
          // The card still says where to decide it.
          if (current()) setHeld(new Map());
        });
    };
    const stop = listen('river-pilot-memory', load);
    const resync = listen('river-pilot-resync', load);
    fetchWhenSubscribed([stop, resync], load, () => active);
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten()).catch(() => {});
      void resync.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [actions, wanted]);
  // What was read for cards since gone is not offered: each card asks by id.
  return wanted ? held : NO_PROPOSALS;
}
const NO_PROPOSALS: Map<string, MemoryNote> = new Map();

/**
 * A proposed memory, decided where it is asked: its words as memory holds them now, never
 * kept on the card, with Confirm and Retire.
 */
function MemoryProposal({ note, fail }: { note: MemoryNote; fail(error: unknown): void }) {
  const actions = useContext(Actions);
  // A daemon from before confirmations would drop the request unanswered.
  const canConfirm = useOwnerSupports(undefined, 'memory_confirm');
  const [deciding, setDeciding] = useState<'confirm' | 'retire'>();
  const inFlight = useRef(false);
  // One request id for this card's confirmation, so a retry after a lost
  // answer confirms once.
  const request = useRef(crypto.randomUUID());
  const decide = async (decision: 'confirm' | 'retire') => {
    if (inFlight.current) return;
    inFlight.current = true;
    setDeciding(decision);
    try {
      await actions.act({
        action: 'memory',
        op:
          decision === 'confirm'
            ? { op: 'promote', id: note.id, revision: note.revision, request: request.current }
            : { op: 'invalidate', id: note.id, revision: note.revision },
      });
    } catch (error) {
      fail(error);
    } finally {
      inFlight.current = false;
      setDeciding(undefined);
    }
  };
  return (
    <div className="need-memory">
      <p className="need-memory-reach">
        A proposed {note.kind}, for {scopeLabel(note.scope)}. Confirm makes it a directive the
        threads in that scope see.
      </p>
      <pre className="memory-layer">{note.text}</pre>
      <div className="need-memory-actions">
        {canConfirm && note.author.who !== 'external' && (
          <button
            type="button"
            className="primary"
            title="Make this a directive the threads in its scope see"
            disabled={Boolean(deciding)}
            onClick={() => {
              void decide('confirm');
            }}
          >
            {deciding === 'confirm' ? 'Confirming…' : 'Confirm'}
          </button>
        )}
        <button
          type="button"
          title="Retire this proposal; it stays in the Memory tab's history"
          disabled={Boolean(deciding)}
          onClick={() => {
            void decide('retire');
          }}
        >
          {deciding === 'retire' ? 'Retiring…' : 'Retire'}
        </button>
      </div>
    </div>
  );
}

function Declarer({
  need,
  thread,
  open,
}: {
  need: HumanNeed;
  thread: ActivityPart | undefined;
  open(): void;
}) {
  if (!thread) return <Truncated text={need.threadTitle} />;
  return <ThreadChip thread={thread} onClick={open} />;
}

/** Where a card comes from: the thread it is about, that thread's warp, and the thread that declared it. */
type Origin = {
  need: HumanNeed;
  warp: Warp | undefined;
  /** Set when the card is about another thread than its declarer. */
  subject: ActivityPart | undefined;
  declarer: ActivityPart | undefined;
  openSubject(): void;
};

/** A card's first line, as the title bar names a thread: its warp, then the thread the card is about. */
function Context({
  need,
  warp,
  subject,
  declarer,
  openSubject,
  openDeclarer,
}: Origin & { openDeclarer(): void }) {
  return (
    <div className={`need-thread need-context${subject ? '' : ' need-declaration'}`}>
      <TitleWarp warp={warp} />
      {subject ? (
        <ThreadChip thread={subject} onClick={openSubject} />
      ) : (
        <>
          <Declarer need={need} thread={declarer} open={openDeclarer} />
          {need.retired && ' (retired)'}
        </>
      )}
    </div>
  );
}

/** Who declared a card that is about another thread. */
function DeclaredBy({ need, subject, declarer, openDeclarer }: Origin & { openDeclarer(): void }) {
  if (!subject) return null;
  return (
    <div className="need-thread need-declaration">
      Declared by <Declarer need={need} thread={declarer} open={openDeclarer} />
      {need.retired && ' (retired)'}
    </div>
  );
}

/** Where a card's file links resolve and open; the host is the card's `FileHost`. */
type CardFiles = Omit<LinkFiles, 'host' | 'threadId'>;

/** References in a card resolve as in the chat of the thread that declared it. */
export function DeclarerRepositories({
  threadId,
  children,
}: {
  threadId: string;
  children: ReactNode;
}) {
  return <ThreadRepositories value={useThreadReferences(threadId)}>{children}</ThreadRepositories>;
}

function Need({
  need,
  selected,
  proposal,
  origin,
  openThread,
  files,
  fail,
}: {
  need: HumanNeed;
  selected: boolean;
  /** The proposed memory this card asks about, when this window's daemon holds it undecided. */
  proposal?: MemoryNote;
  origin: Origin;
  openThread(threadId: string, itemId?: string, needId?: string): void;
  files: Partial<CardFiles>;
  fail(error: unknown): void;
}) {
  const actions = useContext(Actions);
  const references = useThreadReferences(need.threadId);
  const inFlight = useRef(false);
  const [saving, setSaving] = useState(false);
  const action = need.declaredKind === 'action';
  // A daemon from before Done would drop the request unanswered.
  const completable = useOwnerSupports(need.ownerHost, 'complete_need');
  const [expanded, setExpanded] = useState(
    () => localStorage.getItem(`${NEED_EXPANDED_KEY}${need.id}`) === 'true',
  );
  const body = proposal && !need.dismissed ? undefined : need.body;
  function toggle() {
    setExpanded(!expanded);
    try {
      if (expanded) localStorage.removeItem(`${NEED_EXPANDED_KEY}${need.id}`);
      else localStorage.setItem(`${NEED_EXPANDED_KEY}${need.id}`, 'true');
    } catch (error) {
      fail(error);
    }
  }
  const label =
    need.kind === 'pr_approval'
      ? 'PR'
      : action
        ? 'Action'
        : {
            question: 'Question',
            approval: 'Approval',
            decision: 'Decision',
          }[need.kind];
  async function open() {
    try {
      const target = needTarget(need);
      if (target.kind === 'url') await openWebUrl(target.url);
      else openThread(target.threadId, target.itemId);
    } catch (error) {
      fail(error);
    }
  }
  async function setDismissed(dismissed: boolean) {
    if (inFlight.current) return;
    inFlight.current = true;
    setSaving(true);
    try {
      await actions.act({
        action: dismissed ? 'dismiss_need' : 'restore_need',
        id: need.threadId,
        need: need.id,
        version: need.version,
      });
    } catch (error) {
      fail(error);
    } finally {
      inFlight.current = false;
      setSaving(false);
    }
  }
  /** An action the user did: the card resolves, as the thread's own resolve would. */
  async function complete() {
    if (inFlight.current) return;
    inFlight.current = true;
    setSaving(true);
    try {
      await actions.act({
        action: 'complete_need',
        id: need.threadId,
        need: need.id,
        version: need.version,
      });
      localStorage.removeItem(`${NEED_EXPANDED_KEY}${need.id}`);
    } catch (error) {
      fail(error);
    } finally {
      inFlight.current = false;
      setSaving(false);
    }
  }
  const tooltip = `${need.title}\n${need.threadTitle}\nSince ${need.since}`;
  const headline = (
    <span className="need-headline">
      {(need.kind !== 'decision' || action) && (
        <span className="need-kind">
          {need.pr?.readyToMerge && (
            <span className="need-checks" role="img" aria-label="Checks passed">
              ✓
            </span>
          )}
          {label}
        </span>
      )}
      {/* A space between them, as the card is read and copied; the grid lays them out apart. */}
      {need.kind !== 'decision' || action ? ' ' : null}
      <span className="need-title">{need.title}</span>
      {((need.kind === 'pr_approval' && need.action) || need.due) && (
        <span className="need-tags">
          {need.kind === 'pr_approval' && need.action && (
            <span className="need-action" data-action={need.action}>
              {need.action}
            </span>
          )}
          {need.due && (
            <time className="need-due" dateTime={need.due} title={need.due}>
              due{' '}
              {new Date(need.due).toLocaleString([], {
                dateStyle: 'medium',
                timeStyle: 'short',
              })}
            </time>
          )}
        </span>
      )}
    </span>
  );
  const openDeclarer = () => openThread(need.threadId, need.itemId, need.id);
  const externalNeedUrl = safeWebUrl(need.url, { httpsOnly: true });
  const internalNeedUrl = need.url.startsWith('thread:') ? need.url : undefined;
  const headerHref =
    need.kind === 'question' || need.kind === 'approval' || !need.url
      ? `thread:${need.threadId}`
      : (externalNeedUrl ?? internalNeedUrl ?? '#');
  const openHref = externalNeedUrl ?? internalNeedUrl ?? '#';
  const externalRel = externalNeedUrl ? 'noopener noreferrer' : undefined;
  return (
    <li
      className={selected ? 'selected' : undefined}
      data-need-id={need.id}
      data-kind={need.kind}
      aria-busy={saving}
      onKeyDown={(event) => {
        if (event.key !== 'Escape' || need.dismissed || need.legacy) return;
        event.preventDefault();
        event.stopPropagation();
        void setDismissed(true);
      }}
    >
      <div className="need-content">
        <Context {...origin} openDeclarer={openDeclarer} />
        {body ? (
          <button
            type="button"
            className="need-header"
            aria-expanded={expanded}
            title={tooltip}
            onClick={() => {
              toggle();
            }}
          >
            <span className="caret" aria-hidden="true">
              {expanded ? '▾' : '▸'}
            </span>
            {headline}
          </button>
        ) : (
          <a
            className="need-header"
            href={headerHref}
            rel={externalRel}
            title={tooltip}
            onClick={(event) => {
              event.preventDefault();
              void open();
            }}
          >
            {headline}
          </a>
        )}
        {need.pr && <PrMergeState pr={need.pr} fail={fail} />}
        {proposal && !need.dismissed ? (
          // In place of the card's own description, which was written when
          // the proposal was and may say what is no longer so.
          <MemoryProposal note={proposal} fail={fail} />
        ) : (
          body &&
          expanded && (
            <div className="need-body" onCopy={copyRichSelection}>
              <Markdown text={body} breaks {...references} {...files} />
            </div>
          )
        )}
        <DeclaredBy {...origin} openDeclarer={openDeclarer} />
      </div>
      {body && need.url && (
        <a
          className="need-open"
          href={openHref}
          rel={externalRel}
          aria-label={`Open: ${need.title}`}
          title={externalNeedUrl ?? internalNeedUrl}
          onClick={(event) => {
            event.preventDefault();
            void open();
          }}
        >
          Open
        </a>
      )}
      {need.legacy ? null : need.dismissed ? (
        <button
          type="button"
          className="need-restore"
          aria-label={`Restore: ${need.title}`}
          disabled={saving}
          onClick={() => {
            void setDismissed(false);
          }}
        >
          {saving ? 'Saving…' : 'Restore'}
        </button>
      ) : (
        <>
          {action && !need.retired && completable && !need.memory && (
            <button
              type="button"
              className="need-done"
              aria-label={`Done: ${need.title}`}
              title="Mark this done: the item resolves and does not come back"
              disabled={saving}
              onClick={() => {
                void complete();
              }}
            >
              Done
            </button>
          )}
          <button
            type="button"
            className="need-dismiss"
            aria-label={`Dismiss: ${need.title}`}
            disabled={saving}
            onClick={() => {
              void setDismissed(true);
            }}
          >
            {saving ? '…' : '×'}
          </button>
        </>
      )}
    </li>
  );
}
