import { invoke } from '@tauri-apps/api/core';
import { createPortal } from 'react-dom';
import {
  useContext,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { textMatcher, type FindStatus, type TextIndex } from './findInChat';
import { registerFrameFind } from './frameFind';
import { onFrameKey } from './frameKeys';
import { DaemonCapabilities, FileHost, FileThread } from './hooks';
import { useOwnerSupports } from './HostChip';
import { fileArgs, selfHostId } from './hosts';
import { KeyConfig } from './keys';
import { openLink, opensLink } from './openLink';
import { useLinkOpeners } from './useLinkOpeners';
import {
  canonicalPagePath,
  decidePage,
  GestureGate,
  isPlainObject,
  lapsePageReplies,
  pageDecision,
  pageDecisionPersisted,
  pageEpoch,
  pageGrantsVersion,
  PageRateLimiter,
  parsePageMessage,
  previewDocumentPath,
  subscribePageGrants,
  type PageGrant,
  type ParsedPageMessage,
} from './pageBridge';
import {
  CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  deletePageState,
  extractPageIdentity,
  getPageState,
  MAX_PAGE_STATE_READS_PER_WINDOW,
  MAX_PAGE_STATE_WRITES_PER_WINDOW,
  PAGE_STATE_READ_WINDOW_MS,
  PAGE_STATE_WRITE_WINDOW_MS,
  parsePageStateMessage,
  reconcilePageState,
  RollingRateLimiter,
  setValidatedPageState,
} from './pageState';
import { onPagePreview, WORKSPACE_FRAME_INTERACT } from './pagePreview';
import { submit as submitOutbox } from './outbox';
import { quotePreviewSelection, type QuoteTarget } from './QuoteSelection';
import { report } from './report';

/** What `page_preview_open` answers: the session, its URL, and the SHA-256 of the bytes it serves. */
interface PreviewOpen {
  session: string;
  url: string;
  sha256: string;
}

/** The preview the frame shows, with the document it was opened for, so a reply names that one. */
interface ShownPreview extends PreviewOpen {
  name: string;
  /** The file's path, absolute where its folder is known. */
  path: string;
  /** Canonical path (symlinks and `..` resolved) isolating host-held page view state. */
  statePath: string;
  /** Read-only identity (`<meta name="river-pilot-state-id">` or `<title>`) of the served bytes. */
  pageId: string;
  /** False for empty/whitespace HTML (e.g. a transient non-atomic truncate). */
  nonEmptyHtml: boolean;
  /** The file's host; `null` for this machine. */
  host: string | null;
  /**
   * Whether this displayed preview session's bytes and `statePath` were
   * verified against a serving daemon advertising `canonical_document_paths`.
   */
  pageStateVerified: boolean;
}

/** A reply a page posted on a click, on its way to the thread or waiting to be. */
interface PageReplyDraft {
  /** The outbox request id, kept across retries so the host deduplicates them. */
  id: string;
  /** The preview session the page that sent it ran in. */
  session: string;
  /** The rate limit's key: the document's host and path. */
  key: string;
  /** The thread it goes to. */
  threadId: string;
  /** The file's host, `null` for this machine, and path, which its answer is for. */
  host: string | null;
  path: string;
  /** `pageEpoch` as the page sent it: a reset of the page's answer since lets it lapse. */
  epoch: string;
  text: string;
  data?: unknown;
}

/** What a page hears back about a reply. */
type PageAck = 'sent' | 'dismissed' | 'limited' | 'failed';

const pageReplyRateLimiter = new PageRateLimiter();
/**
 * At most this many of a page's replies are failed or being sent at once;
 * past it, its next reply is refused until some are sent or dismissed.
 */
const MAX_QUEUED_REPLIES = 8;

const keyOf = (shown: ShownPreview) => `${shown.host ?? 'local'}:${shown.path}`;

/** The answer key for `shown`'s file replying to `threadId`. */
const grantOf = (shown: ShownPreview, threadId: string): PageGrant => ({
  threadId,
  host: shown.host,
  path: shown.path,
});

const replies = (count: number) => `${count} ${count === 1 ? 'reply' : 'replies'}`;

/**
 * Renders an HTML file interactively in an opaque-origin `river-pilot-page:` frame
 * (`sandbox="allow-scripts"`, never `allow-same-origin`). The file's bytes are
 * served untouched with a strict response CSP that blocks network traffic,
 * nested frames, forms, and `<base>` tags while allowing inline scripts/styles
 * and session-scoped workspace images (`page_preview.rs`). Trusted `<a href>`
 * clicks and `quote_selection` (`⌘E`/`Ctrl+E`) text selections are forwarded
 * from an isolated WebKit script world without mutating the page DOM.
 *
 * When `pageReplies` is opted into in Settings, a page may post one
 * `river-pilot.reply` or `river-pilot.open` per trusted gesture the isolated world saw in
 * the frame, while the frame has the keyboard. The first reply waits while a
 * stripe above the page asks whether to allow it (Always or Never), persisted
 * per `(thread, host, file)` across thread switches, file edits, and restarts
 * until changed; after Always, each reply goes on its own click with the live
 * SHA-256 of the bytes shown. Once answered, an icon in the document's action
 * row shows the answer and switches it.
 */
export function HtmlPreview({
  html,
  name,
  path,
  resolvedPath,
  dir,
  host,
  openDocument,
  quoteTarget,
  allowScripts = true,
  pageReplies = false,
  pageStateEnabled = true,
  toolbar,
}: {
  html: string;
  name: string;
  /** File path shown as attribution for `river-pilot.reply`; defaults to `name`. */
  path?: string;
  /** Canonical path resolved on the file's host (e.g. `FileDocument.path` with symlinks resolved). */
  resolvedPath?: string;
  dir?: string;
  /** `null`: this machine; absent: resolve from `dir`. */
  host: string | null;
  /** Opens a file the page links to; without it, file links are ignored. */
  openDocument?(path: string): void;
  /** Where text selected in the page quotes to; absent with no chat to quote in. */
  quoteTarget?: QuoteTarget;
  /**
   * Whether the preview's response CSP permits inline scripts and workspace
   * images. Interactive HTML files default to `true`; rich HTML briefs pass
   * `false` for scriptless `default-src 'none'` isolation.
   */
  allowScripts?: boolean;
  /** Opt-in (`config.pageReplies`) enabling `river-pilot.reply` / `river-pilot.open` page messages. */
  pageReplies?: boolean;
  /**
   * Whether the caller verified the displayed document's canonical identity
   * against a daemon advertising `canonical_document_paths`. Combined with the
   * file-serving daemon's live capability check.
   */
  pageStateEnabled?: boolean;
  /**
   * The document's action row, where the icon for the page's answer goes;
   * absent, the icon gets a row of its own above the page.
   */
  toolbar?: HTMLElement | null;
}) {
  const keys = useContext(KeyConfig);
  const thread = useContext(FileThread);
  const threadHost = useContext(FileHost);
  const hub = useContext(DaemonCapabilities);
  const ownerTakesReplies = useOwnerSupports(threadHost ?? undefined, 'page_reply');
  // A typed reply goes only where every hop keeps it typed: this window's daemon and the owner.
  const typedReplies = hub.includes('page_reply') && ownerTakesReplies;
  // Page-state isolation relies on the file-serving daemon's verified canonical paths;
  // bind verification provenance to the displayed preview session so an in-place
  // upgrade never authorizes a still-mounted unverified frame while its replacement opens.
  const fileHostCanonicalPaths = useOwnerSupports(
    host ?? undefined,
    CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  );
  const nextSessionVerified = pageStateEnabled && fileHostCanonicalPaths;
  const openers = useLinkOpeners(openDocument);

  const frame = useRef<HTMLIFrameElement>(null);
  const selection = useRef('');
  const activeSession = useRef<string | null>(null);
  const findSeq = useRef(0);
  const regexMatcher = useRef<ReturnType<typeof textMatcher> | null>(null);
  const activeFind = useRef<
    | {
        id: number;
        mode: 'literal';
        query: string;
        matchCase: boolean;
        cover: number;
        answered: boolean;
        onStatus: (status: FindStatus) => void;
      }
    | {
        id: number;
        mode: 'regex';
        pattern: RegExp;
        cover: number;
        answered: boolean;
        onStatus: (status: FindStatus) => void;
      }
    | null
  >(null);
  /** Pairs each page message with the trusted gesture in the frame that authorizes it. */
  const [gate] = useState(() => new GestureGate<ParsedPageMessage>());
  /** Per-session write/read flood protection for the host-held page-state channel. */
  const [stateWriteLimiter] = useState(
    () => new RollingRateLimiter(MAX_PAGE_STATE_WRITES_PER_WINDOW, PAGE_STATE_WRITE_WINDOW_MS),
  );
  const [stateReadLimiter] = useState(
    () => new RollingRateLimiter(MAX_PAGE_STATE_READS_PER_WINDOW, PAGE_STATE_READ_WINDOW_MS),
  );
  const [shown, setShown] = useState<ShownPreview | null>(null);
  const shownHostCanonicalPaths = useOwnerSupports(
    shown?.host ?? undefined,
    CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  );
  const pageStateAllowed = Boolean(shown?.pageStateVerified) && shownHostCanonicalPaths;
  /** The page's first reply, held while the stripe asks whether to allow the page. */
  const [asking, setAsking] = useState<PageReplyDraft | null>(null);
  /** Replies that could not be saved, kept for Retry. */
  const [failed, setFailed] = useState<PageReplyDraft[]>([]);
  /** The page passed the rate limit in this session: until when. */
  const [limited, setLimited] = useState<{ session: string; until: number } | null>(null);
  /** The page tried to reply in this session to a thread whose host cannot take it. */
  const [unsupported, setUnsupported] = useState<string | null>(null);
  /**
   * Replies on their way to the outbox, by preview session, each holding a
   * place should it fail.
   */
  const sending = useRef(new Map<string, number>());
  /** Replies this preview already told its page were dropped, so it hears that once. */
  const lapsed = useRef(new WeakSet<PageReplyDraft>());
  /** `sending` for the session shown, to draw from. */
  const [sendingShown, setSendingShown] = useState(0);
  const bumpSending = (session: string, by: number) => {
    const count = (sending.current.get(session) ?? 0) + by;
    if (count > 0) sending.current.set(session, count);
    else sending.current.delete(session);
    if (session === activeSession.current) setSendingShown(count);
  };
  const answersVersion = useSyncExternalStore(
    subscribePageGrants,
    pageGrantsVersion,
    pageGrantsVersion,
  );
  const here = pageReplies && shown && quoteTarget ? shown : null;
  const grant = here && quoteTarget ? grantOf(here, quoteTarget.threadId) : null;
  const decision = grant ? pageDecision(grant) : undefined;
  const decisionPersisted = grant && decision ? pageDecisionPersisted(grant) : true;
  /** A reply still standing: its page shows, and its answer has not been reset since. */
  const standing = (draft: PageReplyDraft) =>
    !!shown && draft.session === shown.session && draft.epoch === pageEpoch(draft);
  const ofThisPage = (draft: PageReplyDraft) =>
    !!here && standing(draft) && draft.threadId === quoteTarget?.threadId;
  const question = asking && !decision && typedReplies && ofThisPage(asking) ? asking : null;
  const failedHere = failed.filter(ofThisPage);
  /** No place left: the page's next reply is refused until some are sent or dismissed. */
  const full = !!here && failedHere.length + sendingShown >= MAX_QUEUED_REPLIES;
  const limitedHere = here && limited?.session === here.session ? limited : null;
  const allowed = decision === 'always' && typedReplies;
  const sourcePath = path ?? name;
  const documentPath = previewDocumentPath(sourcePath, dir);
  const canonicalStatePath = canonicalPagePath(
    previewDocumentPath(resolvedPath || sourcePath, dir),
  );
  const stateThreadId = quoteTarget?.threadId ?? thread;

  const reportOpenError = useEffectEvent((error: unknown) => report(error, thread));

  useLayoutEffect(() => {
    let cancelled = false;
    const args = allowScripts ? fileArgs(dir ?? '', host === null ? null : { host }) : null;
    void invoke<PreviewOpen>('page_preview_open', {
      html,
      cwd: args?.cwd || null,
      host: args?.host ?? null,
      ...(allowScripts ? {} : { allowScripts: false }),
    }).then(
      (opened) => {
        if (cancelled) {
          void invoke('page_preview_close', { session: opened.session }).catch(() => {});
          return;
        }
        const previous = activeSession.current;
        activeSession.current = opened.session;
        selection.current = '';
        gate.reset(Date.now());
        stateWriteLimiter.reset();
        stateReadLimiter.reset();
        const nonEmptyHtml = html.trim().length > 0;
        const pageId = nonEmptyHtml ? extractPageIdentity(html) : '';
        setAsking((held) => (held?.session === opened.session ? held : null));
        setFailed((list) => list.filter((draft) => draft.session === opened.session));
        setLimited(null);
        setUnsupported(null);
        setSendingShown(sending.current.get(opened.session) ?? 0);
        setShown({
          ...opened,
          name,
          path: documentPath,
          statePath: canonicalStatePath,
          pageId,
          nonEmptyHtml,
          host,
          pageStateVerified: nextSessionVerified,
        });
        if (previous && previous !== opened.session) {
          void invoke('page_preview_close', { session: previous }).catch(() => {});
        }
      },
      (error: unknown) => {
        if (!cancelled) reportOpenError(error);
      },
    );
    return () => {
      cancelled = true;
    };
  }, [
    html,
    dir,
    host,
    name,
    allowScripts,
    documentPath,
    canonicalStatePath,
    nextSessionVerified,
    gate,
    stateWriteLimiter,
    stateReadLimiter,
  ]);

  useEffect(
    () => () => {
      const current = activeSession.current;
      activeSession.current = null;
      if (current) {
        void invoke('page_preview_close', { session: current }).catch(() => {});
      }
    },
    [],
  );

  const handleLink = useEffectEvent((href: string, external = false) => {
    const linkOpeners = external ? { ...openers, externalBrowser: true } : openers;
    if (!opensLink(href, linkOpeners)) return;
    void openLink(href, linkOpeners).catch((error: unknown) => report(error, thread));
  });

  const acknowledge = (session: string, status: PageAck) => {
    if (activeSession.current !== session) return;
    frame.current?.contentWindow?.postMessage({ type: 'river-pilot.ack', status }, '*');
  };

  /**
   * Saves `draft` to the outbox as a page reply, within the rate limit. The
   * page hears `sent` once it is saved, `limited` past the limit, and `failed`
   * when saving failed, the reply then kept for Retry. False when it did not go.
   */
  const send = (draft: PageReplyDraft): boolean => {
    if (!shown) return false;
    if (!pageReplyRateLimiter.record(draft.key)) {
      setLimited({ session: draft.session, until: pageReplyRateLimiter.retryAt(draft.key) });
      acknowledge(draft.session, 'limited');
      return false;
    }
    bumpSending(draft.session, 1);
    // The machine the file is on, named outright so the reply's source opens there.
    const recordedHost = shown.host ?? (selfHostId() || undefined);
    void submitOutbox(
      {
        id: draft.id,
        threadId: draft.threadId,
        prompt: `From ${shown.name}: ${draft.text}`,
        skills: [],
        attachments: [],
        delivery: 'steer',
        page: {
          ...(recordedHost ? { host: recordedHost } : {}),
          path: shown.path,
          sha256: shown.sha256,
          text: draft.text,
          ...(draft.data !== undefined ? { data: draft.data } : {}),
          // The user allowed the page, not this text, which they never saw.
          reviewed: false,
        },
      },
      null,
    ).then(
      () => {
        bumpSending(draft.session, -1);
        acknowledge(draft.session, 'sent');
      },
      (error: unknown) => {
        bumpSending(draft.session, -1);
        report(error, draft.threadId);
        // A reset of the page's answer while it was on its way dropped it: the
        // page hears so, and nothing is kept for Retry.
        if (draft.epoch !== pageEpoch(draft)) {
          lapsed.current.add(draft);
          acknowledge(draft.session, 'dismissed');
          return;
        }
        // Kept for Retry; bytes the preview no longer shows take none of its
        // places, and replies a reset dropped go as this one comes.
        if (draft.session === activeSession.current)
          setFailed((list) => [
            ...list.filter(
              (kept) => kept.session === draft.session && kept.epoch === pageEpoch(kept),
            ),
            draft,
          ]);
        acknowledge(draft.session, 'failed');
      },
    );
    return true;
  };

  /**
   * Takes a page message a gesture authorized, while replies are on, the frame
   * shows that session, and the frame has the keyboard.
   */
  const accept = useEffectEvent((message: ParsedPageMessage, session: string) => {
    const targetFrame = frame.current;
    if (!pageReplies || !shown || shown.session !== session || !targetFrame) return;
    if (document.activeElement !== targetFrame) return;
    if (message.type === 'river-pilot.open') {
      handleLink(message.url);
      return;
    }
    if (!quoteTarget || quoteTarget.locked) return;
    const answer = pageDecision(grantOf(shown, quoteTarget.threadId));
    // Never: the page's replies are ignored, without a word, until allowed again.
    if (answer === 'never') {
      acknowledge(session, 'dismissed');
      return;
    }
    if (!typedReplies) {
      setUnsupported(session);
      return;
    }
    const draft: PageReplyDraft = {
      id: crypto.randomUUID(),
      session,
      key: keyOf(shown),
      threadId: quoteTarget.threadId,
      host: shown.host,
      path: shown.path,
      epoch: pageEpoch(grantOf(shown, quoteTarget.threadId)),
      text: message.text,
      ...(message.data !== undefined ? { data: message.data } : {}),
    };
    // Failed and sending replies each hold a place, as does a reply held for
    // the answer, which keeps it as it goes: with none left, the reply is
    // refused, and the notice says so.
    const placesTaken = failedHere.length + (sending.current.get(session) ?? 0);
    if (answer === 'always') {
      if (placesTaken >= MAX_QUEUED_REPLIES) return;
      send(draft);
      return;
    }
    // Unanswered: the first reply waits for the answer, and later ones until then are not taken.
    if (asking && ofThisPage(asking)) return;
    if (placesTaken >= MAX_QUEUED_REPLIES) return;
    setAsking(draft);
  });

  /** A trusted gesture the isolated world saw in the frame at `at`. */
  const gestured = useEffectEvent((session: string, at: number) => {
    if (!pageReplies || !shown || shown.session !== session) return;
    if (document.activeElement !== frame.current) return;
    const message = gate.gesture(at, Date.now());
    if (message) accept(message, session);
  });

  useLayoutEffect(() => {
    if (!shown) return;
    return onPagePreview(shown.session, (event) => {
      if (event.kind === 'link') handleLink(event.href, event.external === true);
      else if (event.kind === 'selection') selection.current = event.text;
      else if (event.kind === 'interact') {
        if (frame.current?.closest('.document-pane')) {
          window.dispatchEvent(new Event(WORKSPACE_FRAME_INTERACT));
        }
        gestured(event.session, event.at);
      } else if (event.kind === 'escape') {
        if (frame.current && document.activeElement === frame.current) {
          window.dispatchEvent(
            new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
          );
        }
      } else if (event.kind === 'find') {
        const current = activeFind.current;
        if (current && current.id === event.id) {
          current.answered = true;
          current.onStatus({
            count: event.count,
            current: event.current,
            more: event.more === true,
          });
        }
      } else if (event.kind === 'find_text') {
        const current = activeFind.current;
        if (!current || current.mode !== 'regex' || current.id !== event.id) return;
        const matcher = (regexMatcher.current ??= textMatcher());
        const textIndex = {
          text: event.text,
          nodes: [],
          starts: [],
          lengths: [],
          data: [],
          maps: [],
        } satisfies TextIndex;
        void matcher.find(current.pattern, [{ key: event.revision, index: textIndex }]).then(
          (outcome) => {
            if (activeFind.current !== current) return;
            if (!outcome) return;
            if ('error' in outcome) {
              current.answered = true;
              if (activeSession.current === shown.session) {
                frame.current?.contentWindow?.postMessage({ type: 'river-pilot.findClear' }, '*');
              }
              current.onStatus(outcome);
              return;
            }
            const first = outcome[0];
            if (activeSession.current !== shown.session) return;
            frame.current?.contentWindow?.postMessage(
              {
                type: 'river-pilot.findApply',
                id: current.id,
                revision: event.revision,
                offsets: first?.offsets ?? [],
                more: Boolean(first?.more) || event.truncated === true,
                cover: current.cover,
              },
              '*',
            );
          },
          (error: unknown) => {
            if (activeFind.current !== current) return;
            current.answered = true;
            current.onStatus({ error: 'Find failed' });
            void report(error);
          },
        );
      }
    });
  }, [shown]);

  useLayoutEffect(() => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown) return;
    activeFind.current = null;
    const post = (message: Record<string, unknown>) => {
      if (activeSession.current !== shown.session || frame.current !== targetFrame) return;
      targetFrame.contentWindow?.postMessage(message, '*');
    };
    const clear = () => {
      activeFind.current = null;
      regexMatcher.current?.dispose();
      regexMatcher.current = null;
      post({ type: 'river-pilot.findClear' });
    };
    const unregister = registerFrameFind(targetFrame, {
      search(query, options, pattern, { cover }, onStatus) {
        const id = ++findSeq.current;
        if (!options.regex) {
          regexMatcher.current?.dispose();
          regexMatcher.current = null;
          const entry = {
            id,
            mode: 'literal' as const,
            query,
            matchCase: options.matchCase,
            cover,
            answered: false,
            onStatus,
          };
          activeFind.current = entry;
          post({
            type: 'river-pilot.find',
            id,
            query,
            matchCase: options.matchCase,
            cover,
          });
          return () => {
            if (activeFind.current === entry) activeFind.current = null;
          };
        }
        const entry = {
          id,
          mode: 'regex' as const,
          pattern,
          cover,
          answered: false,
          onStatus,
        };
        activeFind.current = entry;
        post({ type: 'river-pilot.findRead', id, cover });
        return () => {
          if (activeFind.current === entry) {
            activeFind.current = null;
            regexMatcher.current?.dispose();
            regexMatcher.current = null;
          }
        };
      },
      step(delta, { cover }) {
        const current = activeFind.current;
        if (!current) return;
        current.cover = cover;
        post({ type: 'river-pilot.findStep', id: current.id, delta, cover });
      },
      clear,
    });
    return () => {
      unregister();
      activeFind.current = null;
      regexMatcher.current?.dispose();
      regexMatcher.current = null;
    };
  }, [shown]);

  const pressed = useEffectEvent((event: KeyboardEvent, targetFrame: HTMLIFrameElement) =>
    quotePreviewSelection(
      keys,
      event,
      selection.current,
      () => {
        selection.current = '';
        targetFrame.contentWindow?.postMessage({ type: 'river-pilot.clearSelection' }, '*');
      },
      quoteTarget,
    ),
  );

  useLayoutEffect(() => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown) return;
    return onFrameKey(targetFrame, (event) => pressed(event, targetFrame));
  }, [shown]);

  const handlePageMessage = useEffectEvent((event: MessageEvent) => {
    const targetFrame = frame.current;
    if (!pageReplies || !targetFrame || !shown || event.source !== targetFrame.contentWindow)
      return;
    const message = parsePageMessage(event.data);
    if (!message) return;
    // A page without the keyboard speaks for no gesture, now or to come.
    if (document.activeElement !== targetFrame) return;
    const taken = gate.message(message, Date.now());
    if (taken) accept(taken, shown.session);
  });

  useEffect(() => {
    if (!pageReplies || !shown) return;
    const listener = (event: MessageEvent) => handlePageMessage(event);
    window.addEventListener('message', listener);
    return () => window.removeEventListener('message', listener);
  }, [pageReplies, shown]);

  /**
   * Handles client-side view state (`river-pilot.state` / `river-pilot.state.get`)
   * strictly isolated from `pageReplies`, gestures, chat, outbox, and Tauri IPC.
   * Requires neither `pageReplies` opt-in nor a user gesture nor iframe focus,
   * and accepts messages only from this exact active top-level iframe.
   */
  const handlePageStateMessage = useEffectEvent((event: MessageEvent) => {
    if (!pageStateAllowed) return;
    const targetFrame = frame.current;
    if (!targetFrame || !targetFrame.isConnected || !shown) return;
    if (activeSession.current !== shown.session) return;
    if (!targetFrame.contentWindow || event.source !== targetFrame.contentWindow) return;
    // Sandboxed `allow-scripts` frames always have opaque origin `"null"` (empty in synthetic tests).
    if (event.origin && event.origin !== 'null') return;
    if (!stateThreadId) return;
    if (!isPlainObject(event.data)) return;
    const type = event.data.type;
    if (type !== 'river-pilot.state' && type !== 'river-pilot.state.get') return;

    const scope = { threadId: stateThreadId, host: shown.host, path: shown.statePath };
    if (type === 'river-pilot.state.get') {
      if (!stateReadLimiter.allow()) return;
      const message = parsePageStateMessage(event.data);
      if (!message || message.type !== 'river-pilot.state.get') return;
      const saved = getPageState(scope, shown.pageId);
      if (saved === undefined) return;
      if (activeSession.current !== shown.session || frame.current !== targetFrame) return;
      targetFrame.contentWindow.postMessage(
        { type: 'river-pilot.state.restore', state: saved },
        '*',
      );
      return;
    }

    if (!stateWriteLimiter.allow()) return;
    const message = parsePageStateMessage(event.data);
    if (!message || message.type !== 'river-pilot.state') return;
    if (message.clear) {
      deletePageState(scope);
    } else {
      setValidatedPageState(scope, shown.pageId, message);
    }
  });

  // Attached in `useLayoutEffect` (synchronously after iframe commit) so an
  // early inline `<script>` posting `river-pilot.state.get` is never missed.
  useLayoutEffect(() => {
    if (!shown || !pageStateAllowed) return;
    const listener = (event: MessageEvent) => handlePageStateMessage(event);
    window.addEventListener('message', listener);
    return () => window.removeEventListener('message', listener);
  }, [shown, pageStateAllowed]);

  const handleFrameLoad = () => {
    const targetFrame = frame.current;
    if (!targetFrame || !targetFrame.isConnected || !shown) return;
    if (activeSession.current !== shown.session) return;
    const pendingFind = activeFind.current;
    if (pendingFind && !pendingFind.answered) {
      if (pendingFind.mode === 'literal') {
        targetFrame.contentWindow?.postMessage(
          {
            type: 'river-pilot.find',
            id: pendingFind.id,
            query: pendingFind.query,
            matchCase: pendingFind.matchCase,
            cover: pendingFind.cover,
          },
          '*',
        );
      } else {
        targetFrame.contentWindow?.postMessage(
          {
            type: 'river-pilot.findRead',
            id: pendingFind.id,
            cover: pendingFind.cover,
          },
          '*',
        );
      }
    }
    if (!pageStateAllowed) return;
    if (!stateThreadId || !shown.nonEmptyHtml) return;
    reconcilePageState(
      { threadId: stateThreadId, host: shown.host, path: shown.statePath },
      shown.pageId,
    );
  };

  /**
   * After any reset of pending replies (blocking, revoking, a thread switch
   * while unanswered, turning replies off, another preview), and after every
   * reply held or kept commits, tells the page once of each of its replies the
   * reset dropped. They stay in state, standing no more: nothing shows, counts,
   * or sends them, and the next reply held or failed replaces or prunes them.
   */
  const tellLapsed = useEffectEvent(() => {
    if (!shown) return;
    for (const draft of [...(asking ? [asking] : []), ...failed]) {
      if (draft.session !== shown.session || standing(draft) || lapsed.current.has(draft)) continue;
      lapsed.current.add(draft);
      acknowledge(draft.session, 'dismissed');
    }
  });
  useEffect(() => tellLapsed(), [answersVersion, asking, failed, shown]);

  // Turning replies off or on, or the keyboard leaving the frame, voids every
  // gesture before it and every waiting message; turning them off also drops
  // any replies held or kept for Retry while keeping saved page choices dormant.
  const wasPageReplies = useRef(pageReplies);
  useEffect(() => {
    const turnedOff = wasPageReplies.current && !pageReplies;
    wasPageReplies.current = pageReplies;
    gate.reset(Date.now());
    if (turnedOff) lapsePageReplies();
  }, [pageReplies, gate]);
  useEffect(() => {
    const targetFrame = frame.current;
    if (!targetFrame || !shown) return;
    const left = (event: FocusEvent) => {
      if (event.type === 'blur' || event.target !== targetFrame) gate.reset(Date.now());
    };
    targetFrame.addEventListener('blur', left);
    document.addEventListener('focusin', left, true);
    return () => {
      targetFrame.removeEventListener('blur', left);
      document.removeEventListener('focusin', left, true);
    };
  }, [shown, gate]);

  // The rate limit's notice goes once its window frees a place.
  const limitedUntil = limitedHere?.until ?? 0;
  useEffect(() => {
    if (!limitedUntil) return;
    const timer = setTimeout(
      () => setLimited((current) => (current?.until === limitedUntil ? null : current)),
      Math.max(0, limitedUntil - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [limitedUntil]);

  // Switching threads drops any unanswered or failed reply held for the previous
  // thread without revoking its saved Always/Never choice.
  const grantThread = useRef<string | undefined>(undefined);
  const shownHost = shown?.host ?? null;
  const shownPath = shown?.path;
  useEffect(() => {
    const previous = grantThread.current;
    grantThread.current = quoteTarget?.threadId;
    if (previous && previous !== quoteTarget?.threadId && shownPath !== undefined)
      lapsePageReplies({ threadId: previous, host: shownHost, path: shownPath });
  }, [quoteTarget?.threadId, shownHost, shownPath]);

  const reportPersistFailure = (threadId: string, action: 'allow' | 'block') => {
    void report(
      new Error(
        `Could not save the page reply permission (${action}) for ${shown?.name ?? name} to local storage; this choice applies for this session only.`,
      ),
      threadId,
    );
  };

  const answerAlways = () => {
    if (!shown || !question || !quoteTarget || quoteTarget.locked) return;
    if (!decidePage(grantOf(shown, question.threadId), 'always')) {
      reportPersistFailure(question.threadId, 'allow');
    }
    setAsking(null);
    send(question);
  };

  const answerNever = () => {
    if (!shown || !question) return;
    if (!decidePage(grantOf(shown, question.threadId), 'never')) {
      reportPersistFailure(question.threadId, 'block');
    }
    setAsking(null);
    acknowledge(question.session, 'dismissed');
  };

  /** Switches the page's answer between Always and Never. */
  const toggleReplies = () => {
    if (!grant || !decision) return;
    if (decision === 'always') {
      // A reset first: replies kept for Retry lapse with the leave they were sent under.
      lapsePageReplies(grant);
      if (!decidePage(grant, 'never')) reportPersistFailure(grant.threadId, 'block');
    } else if (!decidePage(grant, 'always')) {
      reportPersistFailure(grant.threadId, 'allow');
    }
  };

  const retryFailed = () => {
    // Only while the page is still allowed to reply, and the thread takes it.
    if (!allowed || !quoteTarget || quoteTarget.locked) return;
    const retrying = failedHere;
    setFailed((list) => list.filter((draft) => !retrying.includes(draft)));
    for (const draft of retrying) if (!send(draft)) setFailed((list) => [...list, draft]);
  };

  const dismissFailed = () => {
    const dismissing = failedHere;
    setFailed((list) => list.filter((draft) => !dismissing.includes(draft)));
    for (const draft of dismissing) acknowledge(draft.session, 'dismissed');
  };

  const closeUnsupported = () => {
    setUnsupported(null);
  };

  const repliesToggle =
    here && decision && typedReplies ? (
      <button
        type="button"
        className="html-preview-replies-toggle"
        aria-pressed={allowed}
        aria-label={allowed ? 'Page replies allowed' : 'Page replies blocked'}
        data-tooltip={
          allowed
            ? decisionPersisted
              ? `Replies allowed: ${here.name} can send messages to this thread when you click in it. Remembered across edits and restarts; click to block.`
              : `Replies allowed for this session only: ${here.name} can send messages to this thread when you click in it, but this choice could not be saved to local storage. Click to block.`
            : decisionPersisted
              ? `Replies blocked: River Pilot ignores the messages ${here.name} sends to this thread. Remembered across edits and restarts; click to allow.`
              : `Replies blocked for this session only: River Pilot ignores the messages ${here.name} sends to this thread, but this choice could not be saved to local storage. Click to allow.`
        }
        onClick={toggleReplies}
      >
        <RepliesIcon blocked={!allowed} />
      </button>
    ) : null;

  return (
    <>
      {repliesToggle &&
        (toolbar ? (
          createPortal(repliesToggle, toolbar)
        ) : (
          <div className="html-preview-toolbar">{repliesToggle}</div>
        ))}
      {question && here && (
        <div className="html-preview-permission" role="region" aria-label="Page permission">
          <RepliesIcon className="html-preview-permission-icon" />
          <span className="html-preview-permission-question">
            Allow this page to interact with chat?
          </span>
          <span
            className="html-preview-permission-info"
            role="img"
            tabIndex={0}
            aria-label="About page replies"
            data-tooltip={`${here.name} runs sandboxed and offline: it cannot reach the web, your files, or River Pilot. It can send replies to this thread when you click or press a key inside it. Each reply shows "From ${here.name}" in the chat, and the agent is told it came from the page. Your choice is remembered for this file in this thread across file edits, thread switches, and restarts until you change it with the replies icon.`}
          >
            i
          </span>
          <span className="html-preview-permission-actions">
            <button
              type="button"
              className="primary"
              disabled={!quoteTarget || quoteTarget.locked}
              onClick={answerAlways}
            >
              Always
            </button>
            <button type="button" onClick={answerNever}>
              Never
            </button>
          </span>
        </div>
      )}
      {here && limitedHere && (
        <p className="html-preview-notice" role="status">
          This page sent 5 replies in the last minute. Its next reply can go shortly.
        </p>
      )}
      {here && failedHere.length > 0 && (
        <p className="html-preview-notice" role="alert">
          <span>River Pilot could not send {replies(failedHere.length)} from this page.</span>
          <button
            type="button"
            className="link"
            disabled={!allowed || !quoteTarget || quoteTarget.locked}
            onClick={retryFailed}
          >
            Retry
          </button>
          <button
            type="button"
            className="html-preview-notice-close"
            aria-label="Dismiss"
            onClick={dismissFailed}
          >
            ×
          </button>
        </p>
      )}
      {full && (
        <p className="html-preview-notice" role="status">
          {replies(MAX_QUEUED_REPLIES)} from this page are still being sent or waiting to be
          retried. It can reply again once they are sent or dismissed.
        </p>
      )}
      {here && unsupported === here.session && !typedReplies && (
        <p className="html-preview-notice" role="status">
          <span>This thread’s host cannot take page replies yet.</span>
          <button
            type="button"
            className="html-preview-notice-close"
            aria-label="Dismiss"
            onClick={closeUnsupported}
          >
            ×
          </button>
        </p>
      )}
      {shown && (
        <iframe
          ref={frame}
          key={shown.session}
          className="html-preview"
          title={`Preview of ${name}`}
          // Scripts run in a unique opaque origin (`river-pilot-page:`), never sharing
          // River Pilot's origin, storage, DOM, or `__TAURI_INTERNALS__`.
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          src={shown.url}
          onLoad={handleFrameLoad}
        />
      )}
    </>
  );
}

/** A speech bubble: a page talking to the chat; struck through while it may not. */
function RepliesIcon({ blocked = false, className }: { blocked?: boolean; className?: string }) {
  return (
    <svg viewBox="0 0 16 16" className={className} aria-hidden="true">
      <path d="M3 3h10a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1H7.5L4.5 13.5V11H3a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1Z" />
      {blocked && <path d="M2 1.5 14.5 14" />}
    </svg>
  );
}
