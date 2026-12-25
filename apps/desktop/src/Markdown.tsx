import {
  createContext,
  memo,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { invoke } from '@tauri-apps/api/core';
import { fileArgs, fileHost, hostName, isHostOffline, rankHostsForPath } from './hosts';
import { ownerRuns, ownerSupports } from './HostChip';
import { isLinkError } from './linkError';
import { errorText, report } from './report';
import type { Thread } from './types';
import { copyText } from './clipboard';
import { ActionMenu, below, type MenuPlace } from './ActionMenu';
import {
  ContentContextMenu,
  copyCodeClicked,
  registerCodeBlockCopy,
  type ContentContextMenuHandle,
} from './ContentContextMenu';
import { isContextMenuOnSpanningLinkSelection } from './contextMenuGuard';
import { copyShownText, CopyIcon, saveShown } from './contentActions';
import { csvTable, markdownTable, tableCells, tsvTable } from './tableExport';
import { ChatMarkdown, DaemonCapabilities, FileHost, FileThread, Files, useDismiss } from './hooks';
import { CutText } from './transcriptView';
import { ImagePreview } from './ImagePreview';
import { isVideoSource } from './attachmentPreviews';
import { Lightbox } from './Lightbox';
import { VideoPreview } from './VideoPreview';
import { copyRichSelection } from './richCopy';
import { ChatFontSize, ChatTextDirection, firstStrongDirection } from './chatTypography';
import { MermaidDiagram } from './MermaidDiagram';
import { fencedSource, Tex } from './MarkdownMath';
import { highlightedCode } from './highlightedCode';
import { streamingMarkdown } from './streamingMarkdown';
import type { PrContext } from './githubRepositories';
import { remarkPrLinks } from './prLinks';
import { PrLink } from './PrLink';
import { pullRequestUrl } from './prPreviews';
import { useCommit } from './githubCommits';
import { localTimeTooltip, remarkLocalTimes, writtenInstant } from './localTimes';
import type { Components, ExtraProps } from 'react-markdown';
import { Fragment, jsx, jsxs } from 'react/jsx-runtime';
import { toJsxRuntime } from 'hast-util-to-jsx-runtime';
import type { Element, ElementContent, Root } from 'hast';
import type { PluggableList } from 'unified';
import { markdownPlugins } from './markdownTree';
import { mayContainGitHubReference, parseChatMarkdown, referenceSignature } from './markdownCache';
import {
  bareFileCandidate,
  fileReference,
  formatFileLocation,
  inlineFileReference,
  resolveInlineFileReference,
} from './fileReference';
import { classifyLink, formatWebDestination, isRedundantWebDestination } from './linkClassifier';
import {
  copyLinkPath,
  copyLinkUrl,
  findFileInWorkspace,
  isExternalBrowserClick,
  openLinkOtherCopy,
  shouldIgnoreLinkClick,
} from './linkActions';
import { LinkContextMenu, type LinkMenuTarget } from './LinkContextMenu';
import { isLocalAbsolutePath } from './workspace';
import { placeAbove } from './placement';
import { PlanReference, remarkPlanIds } from './PlanReference';
import { LiveTasks, useSpinner } from './threadSpinner';
import { ThreadReference } from './ThreadReference';
import { useLinkOpeners } from './useLinkOpeners';
import { RESOLVE_WORKSPACE_BASENAMES, useWorkspaceBasename } from './workspaceFiles';
import remarkBreaks from 'remark-breaks';
import { openLink } from './openLink';
import {
  OPEN_MACHINE_FILE,
  recordAlternateHost,
  type AlternateHost,
  type MachineFileRequest,
} from './workspace';

function renderTree(tree: Root, componentMap: Components = components) {
  return toJsxRuntime(tree, {
    Fragment,
    jsx,
    jsxs,
    components: componentMap,
    ignoreInvalidStyle: true,
    passKeys: true,
    passNode: true,
  });
}

/** True inside any link/chip so inline `<code>` children never become nested `<PathChip>` links. */
const InsideLink = createContext(false);
/** Outer link `href` around a Markdown image (`[![alt](img)](href)`). */
const ImageLinkHref = createContext<string | undefined>(undefined);
/** State of the enclosing Markdown `.task-list-item`, so its `.task-mark` registers when spinning. */
const TaskItemState = createContext<'in_progress' | 'next' | undefined>(undefined);

const MarkdownContext = createContext<{
  cwd?: string;
  /** When the text was written, or first shown when that is unknown, in milliseconds: a time of
   * day it names without a date is the occurrence nearest this. */
  written: number;
  /** The host the document is on; `null` for this machine. */
  host: string | null;
  /** The thread whose files it links: see `FileThread`. */
  thread?: string;
  open(href: string, options?: { externalBrowser?: boolean }): void;
  /** The text is a message in a thread's chat: see `ChatMarkdown`. */
  chat?: boolean;
  /** Whether the text is still streaming, so speculative network lookups wait until it settles. */
  streaming?: boolean;
  /** Whether chat direction is non-LTR (`auto` or `rtl`), requiring explicit bidi isolation on technical runs. */
  bidi?: boolean;
}>({
  written: 0,
  host: null,
  open: () => {},
});

const ignoreDocument = () => {};

interface MarkdownProps {
  text: string;
  /** A tree parsed with standard Markdown; documents only, so `breaks` does not apply. */
  tree?: Root;
  /** Render each single newline as a line break, as typed in a message. */
  breaks?: boolean;
  cwd?: string;
  /** The host the document is on; `null` for this machine; absent to take the surface's `FileHost`. */
  host?: string | null;
  /** The thread whose files it links; absent to take the surface's `FileThread`. */
  threadId?: string;
  repoUrl?: string;
  /** Other GitHub repositories this thread works with, for `name #N` references. */
  repositories?: readonly string[];
  /** The thread's PRs, for the repository a bare `#N` means; absent means unknown. */
  prs?: PrContext;
  /** Repositories GitHub lists for the known owners, for `name #N` with no known repository. */
  listed?: readonly string[];
  /** When the text was written, to place a time of day it names without a date. */
  at?: string;
  /** Whether the message is still streaming. */
  streaming?: boolean;
  openDocument?(path: string): void;
}

function areMarkdownPropsEqual(prev: MarkdownProps, next: MarkdownProps): boolean {
  if (
    prev.text !== next.text ||
    prev.tree !== next.tree ||
    Boolean(prev.breaks) !== Boolean(next.breaks) ||
    prev.cwd !== next.cwd ||
    prev.host !== next.host ||
    prev.threadId !== next.threadId ||
    prev.at !== next.at ||
    Boolean(prev.streaming) !== Boolean(next.streaming) ||
    prev.openDocument !== next.openDocument
  ) {
    return false;
  }
  if (!prev.repoUrl && !next.repoUrl) return true;
  if (!mayContainGitHubReference(next.text)) return true;
  if (
    prev.repoUrl === next.repoUrl &&
    prev.repositories === next.repositories &&
    prev.prs === next.prs &&
    prev.listed === next.listed
  ) {
    return true;
  }
  return referenceSignature(prev) === referenceSignature(next);
}

export const Markdown = memo(function Markdown({
  text,
  tree,
  breaks,
  cwd,
  host,
  threadId,
  repoUrl,
  repositories,
  prs,
  listed,
  at,
  streaming = false,
  openDocument = ignoreDocument,
}: MarkdownProps) {
  const surfaceHost = useContext(FileHost);
  const surfaceThread = useContext(FileThread);
  const chat = useContext(ChatMarkdown);
  const direction = useContext(ChatTextDirection);
  const openers = useLinkOpeners(openDocument);
  const activeThread = threadId ?? surfaceThread;
  const activeComponents = direction === 'auto' ? autoComponents : components;
  const bidi = direction !== 'ltr';

  const hasReferences = Boolean(repoUrl && mayContainGitHubReference(text));
  const activeRepoUrl = hasReferences ? repoUrl : undefined;
  const activeRepositories = hasReferences ? repositories : undefined;
  const activePrs = hasReferences ? prs : undefined;
  const activeListed = hasReferences ? listed : undefined;

  // Keep the same renderer through completion, including the last selected text.
  const [incremental] = useState(streaming);
  const streamRender = useMemo(() => {
    if (!incremental) return undefined;
    const plugins: PluggableList = [...markdownPlugins];
    if (breaks) plugins.push(remarkBreaks);
    if (activeRepoUrl)
      plugins.push([
        remarkPrLinks,
        {
          repoUrl: activeRepoUrl,
          repositories: activeRepositories,
          prs: activePrs,
          listed: activeListed,
        },
      ]);
    // Local times split text nodes, so they follow the plugins that read source positions.
    plugins.push(remarkPlanIds, remarkLocalTimes);
    return streamingMarkdown(plugins, !!activeRepoUrl, (root) =>
      renderTree(root, activeComponents),
    );
  }, [
    incremental,
    breaks,
    activeRepoUrl,
    activeRepositories,
    activePrs,
    activeListed,
    activeComponents,
  ]);
  const hast = useMemo(() => {
    if (incremental) return undefined;
    if (tree && !hasReferences) return tree;
    return parseChatMarkdown(text, {
      breaks: !!breaks,
      repoUrl: activeRepoUrl,
      repositories: activeRepositories,
      prs: activePrs,
      listed: activeListed,
    });
  }, [
    incremental,
    tree,
    hasReferences,
    text,
    breaks,
    activeRepoUrl,
    activeRepositories,
    activePrs,
    activeListed,
  ]);
  const content = useMemo(
    () => (streamRender ? streamRender(text) : renderTree(hast!, activeComponents)),
    [streamRender, hast, text, activeComponents],
  );
  const [shown] = useState(Date.now);
  const writtenAt = Date.parse(at ?? '');
  // A text delta must not wake every code span and link in the cached blocks.
  const context = useMemo<React.ContextType<typeof MarkdownContext>>(
    () => ({
      cwd,
      written: Number.isFinite(writtenAt) ? writtenAt : shown,
      host: host === undefined ? surfaceHost : host,
      thread: activeThread,
      open(href, options) {
        void openLink(
          href,
          options?.externalBrowser ? { ...openers, externalBrowser: true } : openers,
        ).catch((error) => report(`Opening the link ${href}: ${errorText(error)}`, activeThread));
      },
      chat,
      streaming,
      bidi,
    }),
    [cwd, writtenAt, shown, host, surfaceHost, activeThread, openers, chat, streaming, bidi],
  );
  return (
    <MarkdownContext.Provider value={context}>
      <FileThread value={activeThread}>{content}</FileThread>
    </MarkdownContext.Provider>
  );
}, areMarkdownPropsEqual);

function MarkdownCode({ children, className, node }: ComponentProps<'code'> & ExtraProps) {
  const insideLink = useContext(InsideLink);
  const { cwd, host, bidi } = useContext(MarkdownContext);
  const capabilities = useContext(DaemonCapabilities);
  const ltr = bidi ? 'ltr' : undefined;
  const text = String(children);
  const inline =
    !className && node?.position?.start.line === node?.position?.end.line && !text.includes('\n');
  const language = /\blanguage-(\S+)/.exec(className ?? '')?.[1];
  const explicit = !insideLink && inline && inlineFileReference(text);
  const explicitRef = explicit ? fileReference(text) : undefined;
  const bare = !insideLink && inline && !explicit && bareFileCandidate(text);
  const candidateName = bare
    ? text
    : explicitRef?.location && !explicitRef.path.includes('/') && !explicitRef.path.includes('\\')
      ? explicitRef.path
      : undefined;
  const canResolveBasenames = candidateName
    ? ownerRuns(host ?? undefined, RESOLVE_WORKSPACE_BASENAMES, capabilities)
    : undefined;
  const resolvedPath = useWorkspaceBasename(cwd, host, candidateName, canResolveBasenames);

  if (language === 'math')
    return <Tex tex={text} display={/\bmath-display\b/.test(className ?? '')} />;
  if (language) return <HighlightedCode text={text} language={language} className={className} />;
  if (insideLink || !inline)
    return (
      <code dir={ltr} className={className}>
        {children}
      </code>
    );

  const basenames =
    candidateName && resolvedPath !== undefined
      ? new Map<string, string | null>([[candidateName, resolvedPath]])
      : undefined;
  const matched = resolveInlineFileReference(text, basenames);
  return matched ? (
    <PathChip href={matched.href} visibleText={text}>
      <code dir={ltr}>{children}</code>
    </PathChip>
  ) : (
    <code dir={ltr} className={className}>
      {children}
    </code>
  );
}

const HighlightedCode = memo(function HighlightedCode({
  text,
  language,
  className,
}: {
  text: string;
  language: string;
  className?: string;
}) {
  const [result, setResult] = useState<{
    text: string;
    language: string;
    content?: ReactNode[];
    error?: string;
  }>();
  useEffect(() => {
    let active = true;
    void highlightedCode(text, language)
      .then((runs) => {
        if (!active || !runs) return;
        const content = runs.map((run, index) =>
          run.className ? (
            <span key={index} className={run.className}>
              {run.text}
            </span>
          ) : (
            run.text
          ),
        );
        setResult({ text, language, content });
      })
      .catch((error: unknown) => {
        if (active)
          setResult({ text, language, error: `Could not highlight ${language}: ${String(error)}` });
      });
    return () => {
      active = false;
    };
  }, [text, language]);
  const { bidi } = useContext(MarkdownContext);
  const current = result?.text === text && result.language === language ? result : undefined;
  return (
    <>
      <code dir={bidi ? 'ltr' : undefined} className={className}>
        {current?.content ?? text}
      </code>
      {current?.error && <span role="alert">{current.error}</span>}
    </>
  );
});

function MarkdownLink({ href, children, node }: ComponentProps<'a'> & ExtraProps) {
  const { open, chat, streaming, thread } = useContext(MarkdownContext);
  const capabilities = useContext(DaemonCapabilities);
  if (node?.children.some((child) => child.type === 'element' && child.tagName === 'img')) {
    return <ImageLinkHref.Provider value={href}>{children}</ImageLinkHref.Provider>;
  }
  const visible = textContent(node).trim();
  const classified = classifyLink(href);

  if (classified.kind === 'thread') {
    const bare = node?.properties.dataBareThreadUri !== undefined;
    return (
      <ThreadReference
        id={classified.id}
        label={bare ? '' : textContent(node)}
        fallback={bare ? children : undefined}
        chatLink={chat}
      />
    );
  }
  if (classified.kind === 'plan')
    return (
      <InsideLink.Provider value={true}>
        <PlanReference
          reference={classified.reference}
          fallbackHref={node?.properties.dataBarePlanId === undefined ? href : undefined}
          onOpen={() => open(href!)}
        >
          {children}
        </PlanReference>
      </InsideLink.Provider>
    );
  if (classified.kind === 'file')
    return (
      <InsideLink.Provider value={true}>
        <PathChip href={href!} visibleText={visible}>
          {children}
        </PathChip>
      </InsideLink.Provider>
    );
  if (node?.properties.dataCommit !== undefined) {
    const commit = (
      <InsideLink.Provider value={true}>
        <CommitLink
          href={href}
          fallbacks={node.properties.dataRepositories as string | undefined}
          enabled={!streaming && capabilities.includes('github_commits')}
        >
          {children}
        </CommitLink>
      </InsideLink.Provider>
    );
    // The PR linker takes an 8-digit plan ID prefix in prose for a commit SHA; one it names as
    // `owner/repo@sha` is a commit.
    const sha = String(node.properties.dataCommit);
    const text = node.children[0];
    return sha.length === 8 && text?.type === 'text' && text.value === sha ? (
      <PlanReference reference={sha} onOpen={() => open(`plan:${sha}`)}>
        {commit}
      </PlanReference>
    ) : (
      commit
    );
  }
  const pullRequest = pullRequestUrl(href);
  // A daemon from before `pr_preview` cannot read PRs, so its links stay plain.
  if (pullRequest && chat && capabilities.includes('pr_preview'))
    return (
      <InsideLink.Provider value={true}>
        <PrLink
          key={pullRequest}
          url={pullRequest}
          href={href!}
          text={visible}
          threadId={thread}
          open={(target, options) => {
            open(target, options);
          }}
        >
          {children}
        </PrLink>
      </InsideLink.Provider>
    );
  return (
    <InsideLink.Provider value={true}>
      <WebLink
        href={href}
        visible={visible}
        isHttp={classified.kind === 'web'}
        url={
          classified.kind === 'web' || classified.kind === 'contact' ? classified.url : (href ?? '')
        }
        kind={classified.kind}
      >
        {children}
      </WebLink>
    </InsideLink.Provider>
  );
}

function WebLink({
  href,
  visible,
  isHttp,
  url,
  kind,
  children,
}: {
  href?: string;
  visible: string;
  isHttp: boolean;
  url: string;
  kind: ReturnType<typeof classifyLink>['kind'];
  children?: ReactNode;
}) {
  const { open, thread, bidi } = useContext(MarkdownContext);
  const anchorRef = useRef<HTMLAnchorElement>(null);
  const [menu, setMenu] = useState<{ x: number; y: number }>();

  const copyable =
    kind === 'web' || kind === 'contact' || kind === 'river-pilot' || kind === 'warp';
  const candidateDest = isHttp ? formatWebDestination(url) : url;
  const redundant =
    kind === 'web' || kind === 'contact'
      ? isRedundantWebDestination(visible, url, candidateDest)
      : !!visible && (visible === url || visible === (href ?? ''));
  const hoverDest = !copyable || redundant ? undefined : candidateDest;

  const menuTarget: LinkMenuTarget | undefined = copyable
    ? {
        kind: 'web',
        url,
        text: visible || undefined,
        threadId: thread,
        isHttp,
      }
    : undefined;

  const className =
    kind === 'web'
      ? 'web-link'
      : kind === 'contact'
        ? 'contact-link'
        : kind === 'river-pilot' || kind === 'warp'
          ? 'internal-link'
          : undefined;

  return (
    <>
      <a
        ref={anchorRef}
        dir={bidi ? 'auto' : undefined}
        href={href}
        draggable={false}
        className={className}
        data-link-copy={copyable ? url : undefined}
        data-link-copy-kind={copyable ? 'url' : undefined}
        data-link-dest={hoverDest}
        data-link-external-url={isHttp ? url : undefined}
        data-link-thread={thread}
        onClick={(event) => {
          event.preventDefault();
          if (shouldIgnoreLinkClick(event.nativeEvent)) return;
          if (event.altKey && copyable) {
            void copyLinkUrl(url, anchorRef.current).catch((err) => void report(err, thread));
            return;
          }
          if (href) {
            open(href, { externalBrowser: isHttp && isExternalBrowserClick(event.nativeEvent) });
          }
        }}
        onContextMenu={(event) => {
          if (!menuTarget || isContextMenuOnSpanningLinkSelection(event.currentTarget, event))
            return;
          event.preventDefault();
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        {children}
      </a>
      {menu && menuTarget && (
        <LinkContextMenu
          x={menu.x}
          y={menu.y}
          anchor={anchorRef}
          target={menuTarget}
          onClose={() => setMenu(undefined)}
        />
      )}
    </>
  );
}

/** A SHA the PR linker found in prose: plain text until GitHub confirms the commit, then a link
 * to it by its full SHA in the repository that has it, titled with its headline. */
function CommitLink({
  href,
  fallbacks,
  enabled,
  children,
}: {
  href?: string;
  /** Other repositories to ask, in turn, when `href`'s has no such commit. */
  fallbacks?: string;
  /** The daemon can look commits up; one from before `github_commits` leaves SHAs plain. */
  enabled: boolean;
  children?: ReactNode;
}) {
  const { open, thread, bidi } = useContext(MarkdownContext);
  const anchorRef = useRef<HTMLAnchorElement>(null);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  const commit = useCommit(href, enabled, fallbacks);
  if (!commit) return children;
  const url = `https://github.com/${commit.repository}/commit/${commit.oid}`;
  return (
    <>
      <a
        ref={anchorRef}
        dir={bidi ? 'ltr' : undefined}
        href={url}
        draggable={false}
        className="commit-link"
        title={commit.headline}
        data-link-copy={url}
        data-link-copy-kind="url"
        data-link-dest={commit.headline || `${commit.repository}@${commit.oid.slice(0, 8)}`}
        data-link-external-url={url}
        data-link-thread={thread}
        onClick={(event) => {
          event.preventDefault();
          if (shouldIgnoreLinkClick(event.nativeEvent)) return;
          if (event.altKey) {
            void copyLinkUrl(url, anchorRef.current).catch((err) => void report(err, thread));
            return;
          }
          open(url, { externalBrowser: isExternalBrowserClick(event.nativeEvent) });
        }}
        onContextMenu={(event) => {
          if (isContextMenuOnSpanningLinkSelection(event.currentTarget, event)) return;
          event.preventDefault();
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        {children}
      </a>
      {menu && (
        <LinkContextMenu
          x={menu.x}
          y={menu.y}
          anchor={anchorRef}
          target={{ kind: 'commit', url, sha: commit.oid, threadId: thread }}
          onClose={() => setMenu(undefined)}
        />
      )}
    </>
  );
}

interface PathInfo {
  path: string;
  kind: 'file' | 'directory' | 'missing' | 'other';
  /** Legacy GitHub page returned by daemons predating lazy `file_remote_url`. */
  github?: string;
}

/** What a path names on one machine: `host` is `null` for this one. */
interface PathCopy {
  info: PathInfo;
  host: string | null;
}

/** `info`'s legacy GitHub page, at the line `href` names when it names a file's line. */
function githubPage(info: PathInfo, href: string) {
  const line = fileReference(href)?.location?.line;
  return info.github && line && info.kind === 'file' ? `${info.github}#L${line}` : info.github;
}

/** Whether there is something on disk at the path. */
function present(info: PathInfo) {
  return info.kind !== 'missing';
}

/** A daemon capability: its file requests take `~` as its own home (`link::HOME_PATHS`). */
const HOME_PATHS = 'home_paths';

/** Delay before showing the border shimmer on slow remote `classify_path` calls. */
const RESOLVING_DELAY_MS = 80;

/** Whether `path` is in the home of the machine it is looked up on. */
function homePath(path: string) {
  return path === '~' || path.startsWith('~/');
}

/** What to call the machine `host` names (`null` for this one) to the user. */
function machineName(host: string | null) {
  return hostName({ host: host ?? undefined }) || 'this computer';
}

/** `promise`'s outcome, either way: a lookup asked ahead of being needed never rejects unheard. */
function settle<T>(promise: Promise<T>): Promise<{ value?: T; error?: unknown }> {
  return promise.then(
    (value) => ({ value }),
    (error: unknown) => ({ error }),
  );
}

/** Gives what `thread` renders its files' host and thread, as its chat and workspace pane take
 * them; `undefined` for no thread, whose files are this machine's. */
export function ThreadFiles({
  thread,
  children,
}: {
  thread: Pick<Thread, 'id' | 'host'> | undefined;
  children?: ReactNode;
}) {
  return (
    <FileHost value={thread ? (fileHost(thread) ?? null) : null}>
      <FileThread value={thread?.id}>{children}</FileThread>
    </FileHost>
  );
}

function PathChip({
  href,
  visibleText,
  children,
}: {
  href: string;
  visibleText?: string;
  children?: ReactNode;
}) {
  const files = useContext(Files);
  const { cwd, host, bidi } = useContext(MarkdownContext);
  if (!files.local)
    return (
      <span dir={bidi ? 'ltr' : undefined} className="file-reference" title={href}>
        {children}
      </span>
    );
  // A lookup still running for another target is dropped with the chip that asked it.
  return (
    <LocalPathChip key={JSON.stringify([cwd, host, href])} href={href} visibleText={visibleText}>
      {children}
    </LocalPathChip>
  );
}

/** A file path outside Markdown text, opened the way a file link in a message is. */
export function FileLink({
  path,
  cwd,
  openDocument,
  children,
}: {
  path: string;
  cwd?: string;
  openDocument(path: string): void;
  children?: ReactNode;
}) {
  const host = useContext(FileHost);
  const thread = useContext(FileThread);
  return (
    <MarkdownContext.Provider value={{ cwd, written: 0, host, thread, open: openDocument }}>
      <PathChip href={path}>{children}</PathChip>
    </MarkdownContext.Provider>
  );
}

type MissingPopoverState =
  | {
      kind: 'missing';
      heading: string;
      pathText: string;
      basename: string;
      reported: boolean;
    }
  | {
      kind: 'offline';
      heading: string;
      pathText: string;
      fallbackCopy?: PathCopy;
    };

/**
 * A path a message names, looked up on click with OS/home-aware bidirectional VM ↔ Mac routing.
 * - Left-click ALWAYS opens files in River Pilot's side panel (never silently hijacked to GitHub).
 * - Fast opens (<80 ms) show no loading indicator; slower remote probes animate a zero-layout-shift
 *   border shimmer (`data-resolving="true"`), never inserting `"Checking…"` text.
 * - Dual-host paths (`~/…`, `/etc/…`) pass `alternateHost` to the workspace tab header switcher
 *   instead of hashing files or mutating chat prose.
 * - Missing files show an anchored popover (`Copy path` + `Find in workspace`) and still report
 *   to the thread's agent via `report()` so the agent can fix broken paths.
 * - Right-click opens the instant unified `LinkContextMenu` (`Copy path` is always enabled at 0 ms;
 *   `Open on GitHub` resolves lazily via `file_remote_url`).
 */
function LocalPathChip({
  href,
  visibleText,
  children,
}: {
  href: string;
  visibleText?: string;
  children?: ReactNode;
}) {
  const { cwd, host, thread, open, bidi } = useContext(MarkdownContext);
  const capabilities = useContext(DaemonCapabilities);
  const anchor = useRef<HTMLAnchorElement>(null);
  const [menu, setMenu] = useState<{ x: number; y: number }>();
  const [path, setPath] = useState<PathCopy>();
  const [busy, setBusy] = useState(false);
  const [resolving, setResolving] = useState(false);
  const [missing, setMissing] = useState<MissingPopoverState>();
  const requests = useRef(0);
  const shimmerTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const reference = fileReference(href)!;

  useEffect(() => () => clearTimeout(shimmerTimer.current), []);

  /** Reports what kept the link from opening to the thread's agent. A dead link is not the
   * agent's to fix: the offline popover and status bar host chip show it, so it is not reported. */
  function fail(error: unknown) {
    if (!isLinkError(error))
      void report(`Opening the file link ${href}: ${errorText(error)}`, thread);
  }

  function openCopy(found: PathCopy, alternate?: AlternateHost) {
    recordAlternateHost(found.host, found.info.path, alternate);
    if (found.host === host) {
      open(href);
      return;
    }
    window.dispatchEvent(
      new CustomEvent(OPEN_MACHINE_FILE, {
        detail: {
          path: found.info.path,
          host: found.host,
          location: reference.location,
          threadId: thread,
          ...(alternate ? { alternateHost: alternate } : {}),
        } satisfies MachineFileRequest,
      }),
    );
  }

  async function act(found: PathCopy, alternate?: AlternateHost) {
    if (found.info.kind === 'file') openCopy(found, alternate);
    else await copyLinkPath(found.info.path, anchor.current);
  }

  function lookUp(machine: string | null, from: string) {
    if (homePath(reference.path) && !ownerSupports(machine ?? undefined, HOME_PATHS, capabilities))
      return undefined;
    return settle(
      invoke<PathInfo>('classify_path', {
        path: reference.path,
        ...fileArgs(from, machine === null ? null : { host: machine }),
      }),
    );
  }

  async function classify() {
    const request = ++requests.current;
    const current = () => request === requests.current && !!anchor.current?.isConnected;
    setBusy(true);
    setMissing(undefined);
    clearTimeout(shimmerTimer.current);
    shimmerTimer.current = setTimeout(() => {
      if (current()) setResolving(true);
    }, RESOLVING_DELAY_MS);

    const plan = rankHostsForPath(reference.path, host);
    const cwdFor = (machine: string | null) => (machine === host ? (cwd ?? '') : '');

    // Start primary (and parallel fallback for dual-host `~/` or generic POSIX paths) at once.
    const primaryPromise = lookUp(plan.primary, cwdFor(plan.primary));
    const parallelHost = plan.parallel ? plan.fallbacks[0] : undefined;
    const parallelPromise =
      parallelHost !== undefined ? lookUp(parallelHost, cwdFor(parallelHost)) : undefined;

    try {
      const primaryResult = await primaryPromise;
      if (!current()) return;
      const primaryCopy = primaryResult?.value && {
        info: primaryResult.value,
        host: plan.primary,
      };

      if (primaryCopy && present(primaryCopy.info)) {
        setPath(primaryCopy);
        // Open the primary file immediately without waiting for the optional alternate-host stat.
        await act(primaryCopy, undefined);
        if (parallelPromise && parallelHost !== undefined && primaryCopy.info.kind === 'file') {
          void parallelPromise.then((otherResult) => {
            if (!current()) return;
            const alt: AlternateHost | undefined =
              otherResult?.value?.kind === 'file'
                ? { host: parallelHost, path: otherResult.value.path }
                : undefined;
            recordAlternateHost(primaryCopy.host, primaryCopy.info.path, alt);
          });
        }
        return;
      }

      // Check fallback hosts in order.
      const missingCopies: PathCopy[] = primaryCopy ? [primaryCopy] : [];
      let fallbackFailure = '';
      let localFallbackDown = false;
      let offlineFallbackCopy: PathCopy | undefined;

      const primaryOffline =
        (primaryResult && 'error' in primaryResult && isLinkError(primaryResult.error)) ||
        (!primaryResult && isHostOffline(plan.primary));

      const primaryCouldNotAnswer = !primaryCopy;

      for (let i = 0; i < plan.fallbacks.length; i++) {
        const fbHost = plan.fallbacks[i];
        const fbResult =
          i === 0 && parallelPromise ? await parallelPromise : await lookUp(fbHost, cwdFor(fbHost));
        if (!current()) return;
        const fbCopy = fbResult?.value && { info: fbResult.value, host: fbHost };
        if (fbCopy && present(fbCopy.info)) {
          if (primaryCouldNotAnswer) {
            // Primary host could not answer (offline, error, or predates `home_paths`), so never
            // silently substitute another host's copy: offer it explicitly in the anchored popover.
            if (fbCopy.info.kind === 'file') {
              offlineFallbackCopy = fbCopy;
              break;
            }
            continue;
          }
          setPath(fbCopy);
          await act(fbCopy);
          return;
        }
        if (fbCopy) missingCopies.push(fbCopy);
        else if (fbResult && 'error' in fbResult) {
          if (isLinkError(fbResult.error)) {
            if (fbHost === null) localFallbackDown = true;
          } else {
            fallbackFailure += `; looking on ${machineName(fbHost)} failed: ${errorText(fbResult.error)}`;
          }
        }
      }

      if (primaryOffline) {
        setMissing({
          kind: 'offline',
          heading: `${machineName(plan.primary)} is offline`,
          pathText: reference.path,
          fallbackCopy: offlineFallbackCopy,
        });
        return;
      }

      if (missingCopies.length > 0 && !primaryCouldNotAnswer) {
        setPath(missingCopies[0]);
        const hostsText = missingCopies
          .map((entry) => `${machineName(entry.host)} (${entry.info.path})`)
          .join(' or ');
        const shouldReport = !localFallbackDown;
        if (shouldReport) fail(`not found on ${hostsText}${fallbackFailure}`);
        const base = reference.path.split('/').pop() || reference.path;
        setMissing({
          kind: 'missing',
          heading: `Not found on ${missingCopies.map((entry) => machineName(entry.host)).join(' or ')}`,
          pathText: missingCopies[0].info.path,
          basename: base,
          reported: shouldReport && !!thread,
        });
        return;
      }

      if (primaryResult && 'error' in primaryResult) {
        fail(`${errorText(primaryResult.error)}${fallbackFailure}`);
        setMissing(
          offlineFallbackCopy
            ? {
                kind: 'offline',
                heading: `Could not check ${machineName(plan.primary)}`,
                pathText: reference.path,
                fallbackCopy: offlineFallbackCopy,
              }
            : {
                kind: 'missing',
                heading: `Could not open on ${machineName(plan.primary)}`,
                pathText: reference.path,
                basename: reference.path.split('/').pop() || reference.path,
                reported: !!thread,
              },
        );
      } else if (ownerRuns(plan.primary ?? undefined, HOME_PATHS, capabilities) === false) {
        fail(
          `${machineName(plan.primary)} runs a River Pilot from before ~ paths, so it could not look ${reference.path} up; update River Pilot there${fallbackFailure}`,
        );
        setMissing(
          offlineFallbackCopy
            ? {
                kind: 'offline',
                heading: `${machineName(plan.primary)} needs an update for ~ paths`,
                pathText: reference.path,
                fallbackCopy: offlineFallbackCopy,
              }
            : {
                kind: 'missing',
                heading: `${machineName(plan.primary)} needs an update for ~ paths`,
                pathText: reference.path,
                basename: reference.path.split('/').pop() || reference.path,
                reported: !!thread,
              },
        );
      } else if (primaryCouldNotAnswer) {
        setMissing({
          kind: 'offline',
          heading: `${machineName(plan.primary)} is not ready yet`,
          pathText: reference.path,
          fallbackCopy: offlineFallbackCopy,
        });
      }
    } catch (error) {
      if (current()) fail(error);
    } finally {
      clearTimeout(shimmerTimer.current);
      if (request === requests.current) {
        setBusy(false);
        setResolving(false);
      }
    }
  }

  const copyPathValue = path?.info.path ?? reference.path;
  const formattedDest = formatFileLocation(copyPathValue, reference.location);
  const shownText = (visibleText ?? '').trim();
  const isLiteralPath =
    !!shownText &&
    (shownText === reference.path ||
      shownText === href ||
      shownText === formattedDest ||
      shownText === copyPathValue);
  const hoverDest = isLiteralPath ? undefined : formattedDest;
  const hoverHost = path && path.host !== host ? machineName(path.host) : undefined;
  const routedHost =
    path !== undefined ? path.host : menu ? rankHostsForPath(reference.path, host).primary : host;
  const effectiveCwd = routedHost === host ? (cwd ?? '') : '';
  const canRevealLocal =
    routedHost === null && (!effectiveCwd || isLocalAbsolutePath(effectiveCwd));

  return (
    <>
      <a
        ref={anchor}
        dir={bidi ? 'ltr' : undefined}
        href={href}
        draggable={false}
        className="file-reference"
        title={href}
        aria-busy={busy}
        data-resolving={resolving ? 'true' : undefined}
        data-missing={missing ? 'true' : undefined}
        data-link-copy={copyPathValue}
        data-link-copy-kind="path"
        data-link-dest={hoverDest}
        data-link-host={hoverHost}
        data-link-thread={thread}
        onClick={(event) => {
          event.preventDefault();
          if (shouldIgnoreLinkClick(event.nativeEvent)) return;
          if (event.altKey) {
            void copyLinkPath(copyPathValue, anchor.current).catch(fail);
            return;
          }
          if (busy) return;
          void classify();
        }}
        onContextMenu={(event) => {
          if (isContextMenuOnSpanningLinkSelection(event.currentTarget, event)) return;
          event.preventDefault();
          setMissing(undefined);
          setMenu({ x: event.clientX, y: event.clientY });
        }}
      >
        <FileIcon />
        {children}
      </a>
      {missing && (
        <MissingFilePopover
          anchor={anchor}
          state={missing}
          threadId={thread}
          onClose={() => setMissing(undefined)}
          onOpenCopy={(copy) => {
            setMissing(undefined);
            openCopy(copy);
          }}
        />
      )}
      {menu && (
        <LinkContextMenu
          x={menu.x}
          y={menu.y}
          anchor={anchor}
          target={{
            kind: 'file',
            rawPath: reference.path,
            resolvedPath: path?.info.path,
            location: reference.location,
            fileKind: path?.info.kind,
            cwd: effectiveCwd,
            host: routedHost,
            href,
            threadId: thread,
            canRevealLocal,
            openSidePanel: () => {
              if (path && path.info.kind === 'file') openCopy(path);
              else void classify();
            },
            capabilities,
            legacyGithubUrl: path ? githubPage(path.info, href) : undefined,
            onError: fail,
          }}
          onClose={() => setMenu(undefined)}
        />
      )}
    </>
  );
}

function MissingFilePopover({
  anchor,
  state,
  threadId,
  onClose,
  onOpenCopy,
}: {
  anchor: React.RefObject<HTMLAnchorElement | null>;
  state: MissingPopoverState;
  threadId?: string;
  onClose(): void;
  onOpenCopy(copy: PathCopy): void;
}) {
  const popRef = useRef<HTMLDivElement>(null);
  useDismiss(true, popRef, onClose);

  useLayoutEffect(() => {
    const el = popRef.current;
    const target = anchor.current;
    if (!el || !target) return;
    el.showPopover?.();
    placeAbove(el, target.getBoundingClientRect());
    const place = () => {
      if (anchor.current?.isConnected && popRef.current)
        placeAbove(popRef.current, anchor.current.getBoundingClientRect());
    };
    window.addEventListener('scroll', place, true);
    window.addEventListener('resize', place);
    return () => {
      window.removeEventListener('scroll', place, true);
      window.removeEventListener('resize', place);
      el.hidePopover?.();
    };
  }, [anchor]);

  return createPortal(
    <div
      ref={popRef}
      popover="manual"
      role="dialog"
      aria-label={state.heading}
      className="link-missing-popover"
    >
      <div className="link-missing-heading">{state.heading}</div>
      <div className="link-missing-path">{state.pathText}</div>
      <div className="link-missing-actions">
        {state.kind === 'offline' && state.fallbackCopy && (
          <button
            type="button"
            className="primary"
            onClick={() => openLinkOtherCopy(() => onOpenCopy(state.fallbackCopy!))}
          >
            Open copy on {machineName(state.fallbackCopy.host)}
          </button>
        )}
        <button
          type="button"
          onClick={() => {
            onClose();
            void copyLinkPath(state.pathText, anchor.current).catch(
              (err) => void report(err, threadId),
            );
          }}
        >
          Copy path
        </button>
        {state.kind === 'missing' && (
          <button
            type="button"
            onClick={() => {
              onClose();
              findFileInWorkspace(state.basename, threadId);
            }}
          >
            Find in workspace
          </button>
        )}
      </div>
      {state.kind === 'missing' && state.reported && (
        <div className="link-missing-note">Reported to agent</div>
      )}
    </div>,
    anchor.current?.closest('dialog[open]') ?? document.body,
  );
}

function textContent(node: ExtraProps['node']): string {
  if (!node) return '';
  return node.children
    .map((child) =>
      child.type === 'text' ? child.value : child.type === 'element' ? textContent(child) : '',
    )
    .join('');
}

function LocalTime({ className, children }: ComponentProps<'time'>) {
  const { written } = useContext(MarkdownContext);
  const instant = writtenInstant(String(children), written);
  if (instant === undefined) return children;
  return (
    <time
      dateTime={new Date(instant).toISOString()}
      className={className}
      data-tooltip={localTimeTooltip(instant)}
      tabIndex={0}
    >
      {children}
    </time>
  );
}

function MarkdownImage({ src, alt }: ComponentProps<'img'>) {
  const { cwd, host, open, streaming } = useContext(MarkdownContext);
  const linkHref = useContext(ImageLinkHref);
  const rawSrc = typeof src === 'string' ? src : '';
  if (!linkHref && isVideoSource(rawSrc)) {
    return (
      <VideoPreview src={rawSrc} alt={alt ?? ''} cwd={cwd} host={host} streaming={streaming} />
    );
  }
  return (
    <ImagePreview
      src={rawSrc}
      alt={alt ?? ''}
      cwd={cwd}
      host={host}
      streaming={streaming}
      linkHref={linkHref}
      onOpenLink={linkHref ? (target, options) => open(target, options) : undefined}
    />
  );
}

const SKIPPED_BIDI_TAGS = new Set([
  'a',
  'code',
  'pre',
  'table',
  'kbd',
  'samp',
  'var',
  'script',
  'style',
]);

function firstStrongInHast(
  node: Element | ElementContent,
  skipTechnical: boolean,
): 'ltr' | 'rtl' | undefined {
  if (node.type === 'text') return firstStrongDirection(node.value);
  if (node.type !== 'element') return undefined;
  if (skipTechnical && SKIPPED_BIDI_TAGS.has(node.tagName)) return undefined;
  for (const child of node.children) {
    const dir = firstStrongInHast(child, skipTechnical);
    if (dir) return dir;
  }
  return undefined;
}

/**
 * Resolves a Markdown block's direction from its HAST prose rather than emitting
 * nested `dir="auto"`. HTML specifies that `dir="auto"` skips descendants with
 * their own `dir`, which would make RTL blockquotes, loose lists, and link-only
 * paragraphs fall back to LTR.
 */
function detectNodeDirection(node: Element | undefined): 'ltr' | 'rtl' {
  if (!node) return 'ltr';
  return firstStrongInHast(node, true) ?? firstStrongInHast(node, false) ?? 'ltr';
}

function makeAutoBlock<
  Tag extends 'p' | 'h1' | 'h2' | 'h3' | 'h4' | 'h5' | 'h6' | 'blockquote' | 'ul' | 'ol',
>(Tag: Tag) {
  return function AutoBlock(props: ComponentProps<Tag> & ExtraProps) {
    const domProps = { ...props };
    const node = domProps.node;
    delete domProps.node;
    const isGallery =
      Tag === 'p' &&
      typeof domProps.className === 'string' &&
      domProps.className.includes('markdown-image-gallery');
    const dir = domProps.dir ?? (isGallery ? 'ltr' : detectNodeDirection(node));
    const Element = Tag as 'p';
    return <Element {...(domProps as ComponentProps<'p'>)} dir={dir} />;
  };
}

const components: Components = {
  code: MarkdownCode,
  pre: CodeBlock,
  table: MarkdownTable,
  a: MarkdownLink,
  img: MarkdownImage,
  time: LocalTime,
  li: MarkdownListItem,
  input: TaskMark,
};

const autoComponents: Components = {
  ...components,
  p: makeAutoBlock('p'),
  h1: makeAutoBlock('h1'),
  h2: makeAutoBlock('h2'),
  h3: makeAutoBlock('h3'),
  h4: makeAutoBlock('h4'),
  h5: makeAutoBlock('h5'),
  h6: makeAutoBlock('h6'),
  blockquote: makeAutoBlock('blockquote'),
  ul: makeAutoBlock('ul'),
  ol: makeAutoBlock('ol'),
};

function MarkdownListItem({
  children,
  className,
  id,
  value,
  dir,
  node,
  'data-state': dataState,
  'data-next': dataNext,
}: ComponentProps<'li'> & ExtraProps & { 'data-state'?: string; 'data-next'?: string }) {
  const direction = useContext(ChatTextDirection);
  const item = (
    <li
      className={className}
      id={id}
      value={value}
      dir={dir ?? (direction === 'auto' ? detectNodeDirection(node) : undefined)}
      data-state={dataState}
      data-next={dataNext}
    >
      {children}
    </li>
  );
  if (!className?.includes('task-list-item')) return item;
  const state =
    dataState === 'in_progress' ? 'in_progress' : dataNext !== undefined ? 'next' : undefined;
  return <TaskItemState.Provider value={state}>{item}</TaskItemState.Provider>;
}

/** A task list's checkbox, drawn as a mark: a filled check when done, an empty circle when open, a spinner under way (from its item). */
function TaskMark({ type, checked }: ComponentProps<'input'>) {
  const state = useContext(TaskItemState);
  const live = useContext(LiveTasks);
  const spinning =
    type === 'checkbox' && !checked && (state === 'in_progress' || (state === 'next' && live));
  const spinner = useSpinner(spinning);
  if (type !== 'checkbox') return null;
  return (
    <span
      ref={spinner}
      className="task-mark"
      data-checked={checked ? '' : undefined}
      role="img"
      aria-label={checked ? 'Done' : 'Not done'}
    >
      {checked && (
        <svg viewBox="0 0 12 12" width="10" height="10" aria-hidden="true">
          <path
            d="M2.5 6.2 5 8.5 9.5 3.5"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )}
    </span>
  );
}

function FileIcon() {
  return (
    <svg viewBox="0 0 16 16" aria-hidden="true">
      <path d="M9 2H4a1 1 0 0 0-1 1v10a1 1 0 0 0 1 1h8a1 1 0 0 0 1-1V6z M9 2v4h4" />
    </svg>
  );
}

function MarkdownTable({ children }: { children?: ReactNode }) {
  const fontSize = useContext(ChatFontSize);
  const { bidi } = useContext(MarkdownContext);
  const region = useRef<HTMLDivElement>(null);
  const [overflowing, setOverflowing] = useState(false);
  const [canScrollRight, setCanScrollRight] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const [menu, setMenu] = useState<MenuPlace>();
  const copyButton = useRef<HTMLButtonElement>(null);
  const lightboxContent = useRef<HTMLDivElement>(null);
  const lightboxMenu = useRef<ContentContextMenuHandle>(null);
  const cut = useContext(CutText);
  const cells = () => tableCells(region.current!.querySelector('table')!);
  useEffect(() => {
    const element = region.current!;
    const measure = () => {
      const over = element.scrollWidth > element.clientWidth + 1;
      setOverflowing(over);
      setCanScrollRight(over && element.scrollLeft + element.clientWidth < element.scrollWidth - 1);
    };
    const onScroll = () => {
      const over = element.scrollWidth > element.clientWidth + 1;
      setCanScrollRight(over && element.scrollLeft + element.clientWidth < element.scrollWidth - 1);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    observer.observe(element.firstElementChild!);
    element.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      observer.disconnect();
      element.removeEventListener('scroll', onScroll);
    };
  }, []);
  return (
    <div
      dir={bidi ? 'ltr' : undefined}
      className={`markdown-table-block${overflowing ? ' is-overflowing' : ''}`}
    >
      {/* The table and its tools, placed together where chat lets tables leave the text column. */}
      <div className="markdown-table-frame" data-scroll-right={canScrollRight ? '' : undefined}>
        {(overflowing || !cut) && (
          <div className="markdown-table-tools" data-open={menu ? 'true' : undefined}>
            <span className="markdown-table-actions">
              {!cut && (
                <button
                  ref={copyButton}
                  type="button"
                  className="copy-table"
                  aria-label="Copy table"
                  title="Copy table"
                  aria-haspopup="menu"
                  aria-expanded={!!menu}
                  onClick={(event) => {
                    setMenu(below(event.currentTarget));
                  }}
                >
                  <CopyIcon size={12} />
                  Copy
                </button>
              )}
              {overflowing && (
                <button
                  type="button"
                  className="expand-table"
                  aria-label="Expand table"
                  title="Expand table"
                  onClick={() => {
                    setExpanded(true);
                  }}
                >
                  <svg
                    viewBox="0 0 16 16"
                    width="13"
                    height="13"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.3"
                    strokeLinecap="round"
                    aria-hidden="true"
                  >
                    <path d="M9.5 2.5h4v4M13.5 2.5 9 7M6.5 13.5h-4v-4M2.5 13.5 7 9" />
                  </svg>
                  Expand
                </button>
              )}
            </span>
          </div>
        )}
        {menu && (
          <ActionMenu
            at={menu}
            label="Table actions"
            actions={[
              {
                label: 'Copy as Markdown',
                run: () => copyShownText(markdownTable(cells()), copyButton.current),
              },
              {
                label: 'Copy for spreadsheet (TSV)',
                run: () => copyShownText(tsvTable(cells()), copyButton.current),
              },
              {
                label: 'Save as CSV…',
                run: () => saveShown('table.csv', csvTable(cells()), copyButton.current),
              },
            ]}
            close={() => setMenu(undefined)}
          />
        )}
        <div className="markdown-table-clip">
          <div
            ref={region}
            className="markdown-table"
            role="region"
            aria-label="Table"
            tabIndex={0}
          >
            <table>{children}</table>
          </div>
        </div>
      </div>
      {expanded && (
        <Lightbox
          className="table-lightbox"
          label="Table"
          closeLabel="Close table"
          anchor={region}
          close={() => setExpanded(false)}
        >
          <div
            className="table-lightbox-content markdown"
            ref={lightboxContent}
            onCopy={copyRichSelection}
            onContextMenu={(event) => lightboxMenu.current?.handleContextMenu(event)}
          >
            <table style={{ fontSize: (12 * fontSize) / 14 }}>{children}</table>
          </div>
          <ContentContextMenu
            ref={lightboxMenu}
            scroller={lightboxContent}
            extraActions={() => [
              {
                label: 'Copy as Markdown',
                run: () => copyShownText(markdownTable(cells()), lightboxContent.current),
              },
              {
                label: 'Copy for spreadsheet (TSV)',
                run: () => copyShownText(tsvTable(cells()), lightboxContent.current),
              },
            ]}
            label="Table text actions"
          />
        </Lightbox>
      )}
    </div>
  );
}

function CodeBlock({ children, node }: ComponentProps<'pre'> & ExtraProps) {
  const diagram = fencedSource(node, 'mermaid');
  const math = fencedSource(node, 'math');
  const block = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLPreElement>(null);
  const reset = useRef<ReturnType<typeof setTimeout>>(undefined);
  const [copied, setCopied] = useState(false);
  const [error, setError] = useState('');
  const cut = useContext(CutText);
  const { bidi } = useContext(MarkdownContext);
  useEffect(() => () => clearTimeout(reset.current), []);
  useLayoutEffect(() => {
    if (cut || !block.current) return;
    return registerCodeBlockCopy(
      block.current,
      () => diagram ?? math ?? content.current?.querySelector('code')?.textContent ?? '',
    );
  }, [cut, diagram, math]);

  async function copy() {
    try {
      await copyText(diagram ?? math ?? content.current?.querySelector('code')?.textContent ?? '');
      setError('');
      setCopied(true);
      clearTimeout(reset.current);
      reset.current = setTimeout(() => setCopied(false), 1400);
    } catch (error) {
      setCopied(false);
      setError(`Could not copy code: ${String(error)}`);
    }
  }

  return (
    <div dir={bidi ? 'ltr' : undefined} className="markdown-code-block" ref={block}>
      {diagram !== undefined ? (
        <MermaidDiagram text={diagram} />
      ) : math !== undefined ? (
        <Tex tex={math} display />
      ) : (
        <pre ref={content}>{children}</pre>
      )}
      {!cut && (
        <button
          type="button"
          className="copy-code"
          aria-label={copied ? 'Code copied' : 'Copy code'}
          title={copied ? 'Copied' : 'Copy code'}
          onClick={() => {
            copyCodeClicked(() => void copy());
          }}
        >
          <svg
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
            aria-hidden="true"
          >
            {copied ? (
              <path d="m3 8 3 3 7-7" />
            ) : (
              <>
                <rect x="5.5" y="5.5" width="8" height="8" rx="1.5" />
                <path d="M10.5 5.5v-2a1 1 0 0 0-1-1h-6a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2" />
              </>
            )}
          </svg>
        </button>
      )}
      {error && <div role="alert">{error}</div>}
    </div>
  );
}
