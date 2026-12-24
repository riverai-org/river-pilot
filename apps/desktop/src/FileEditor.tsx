import {
  useCallback,
  useContext,
  useEffect,
  useEffectEvent,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';
import { invoke } from '@tauri-apps/api/core';
import { fileArgs, fileHost, hostLabel, hostName } from './hosts';
import { openLinkOtherCopy } from './linkActions';
import type { AlternateHost } from './workspace';
import { documentViewActions, DocumentViewToggle, useDocumentView } from './DocumentView';
import { Markdown } from './Markdown';
import { DocumentReaderLayout } from './DocumentOutline';
import { listen } from '@tauri-apps/api/event';
import { basicSetup, EditorView } from 'codemirror';
import { SearchQuery, openSearchPanel, setSearchQuery } from '@codemirror/search';
import { EditorState, StateEffect } from '@codemirror/state';
import { keymap } from '@codemirror/view';
import { indentWithTab } from '@codemirror/commands';
import { indentUnit } from '@codemirror/language';
import { registerEditorFind } from './editorFind';
import { editorLanguage, editorTheme } from './editorTheme';
import { fileDraftKey, useSession } from './session';
import { useEditorTypography } from './editorTypography';
import type { RefObject } from 'react';
import type { EditorCommands } from './editorCommands';
import {
  indentation,
  receiveDocument,
  savedDocument,
  tooLargeToEdit,
  type FileBuffer,
  type FileDocument,
} from './fileBuffer';

import { preserveFileDraft, recoverFileDraft, unsavedDraftErrors } from './fileDrafts';
import {
  beginDocumentCacheRequest,
  deleteCachedDocument,
  getCachedDocument,
  rememberCachedDocument,
} from './documentCache';
import { DaemonCapabilities, FileHost, FileThread } from './hooks';
import { ownerSupports, useOwnerSupports } from './HostChip';
import { ShareTrigger } from './SharePopover';
import { CANONICAL_DOCUMENT_PATHS_CAPABILITY } from './pageBridge';
import { fileReference } from './fileReference';
import { documentBasename, documentDirectory, isLocalAbsolutePath, onMachineOf } from './workspace';
import { HtmlPreview } from './HtmlPreview';
import {
  draftChanged,
  lastSaved,
  saveNow,
  saveReturned,
  savesRunning,
  savesWaiting,
  useDocumentSaves,
} from './documentSaves';
import { copyShownRichText } from './contentActions';
import { ContentContextMenu, type ContentContextMenuHandle } from './ContentContextMenu';
import { copyRichSelection, elementRichHtml, markdownToRichHtml } from './richCopy';
import { KeyConfig, pressed } from './keys';
import { useKeptScroll } from './keptScroll';
import { ranVia, trackCommand } from './usage';
import { DocumentQuote, quoteInMessage, type QuoteTarget } from './QuoteSelection';

window.addEventListener('beforeunload', (event) => {
  if (unsavedDraftErrors.size) {
    event.preventDefault();
    event.returnValue = '';
  }
});

type FileEvent = { token: string; document?: FileDocument; error?: string };
type SaveResult = { status: 'saved' | 'conflict'; document: FileDocument };

export default function FileEditor({
  path,
  cwd,
  host,
  active,
  location,
  alternateHost,
  onOpenAlternate,
  dirtyChanged,
  errorChanged,
  commands,
  renamed,
  viewActions,
  fileActions = null,
  threadId,
  threadFlags,
  threadDeleted = false,
  openDocument,
  quoteTarget,
  pageReplies = false,
}: {
  path: string;
  cwd: string;
  /** The host the file is on; `null` for this machine. */
  host: string | null;
  active: boolean;
  location?: { line: number; column: number; request: number };
  /** Another host holding a copy of this file path (shown as a quiet header switcher). */
  alternateHost?: AlternateHost;
  onOpenAlternate?(alternate: AlternateHost): void;
  dirtyChanged(dirty: boolean): void;
  errorChanged?(failed: boolean): void;
  commands: RefObject<EditorCommands | null>;
  renamed(document: FileDocument): void;
  viewActions: HTMLDivElement | null;
  /** The right of the document's action row, beside Reveal, where document icons portal. */
  fileActions?: HTMLDivElement | null;
  /** Owning thread id for thread-scoped sharing workflows; falls back to `FileThread`. */
  threadId?: string;
  /** Owning thread flags (e.g. `private`) used to gate sharing on private threads. */
  threadFlags?: readonly string[];
  /** Whether the owning thread is deleted, which disallows sharing. */
  threadDeleted?: boolean;
  openDocument(path: string): void;
  /** Where text selected in the Markdown or HTML preview quotes to; absent with no chat to quote in. */
  quoteTarget?: QuoteTarget;
  /** Opt-in (`config.pageReplies`) enabling HTML preview `river-pilot.reply` messages. */
  pageReplies?: boolean;
}) {
  const contextFileHost = useContext(FileHost);
  const contextThreadId = useContext(FileThread);
  const normalizedFileHost = host ? (fileHost({ host }) ?? null) : null;
  const normalizedContextHost = contextFileHost
    ? (fileHost({ host: contextFileHost }) ?? null)
    : null;
  const effectiveThreadId =
    threadId !== undefined
      ? threadId
      : normalizedFileHost === normalizedContextHost
        ? contextThreadId
        : undefined;
  const canRouteShare = normalizedFileHost === null || Boolean(effectiveThreadId);
  const preview = /\.(md|markdown)$/i.test(path)
    ? 'markdown'
    : /\.html?$/i.test(path)
      ? 'html'
      : undefined;
  const draftKey = fileDraftKey(cwd, path, host);
  const label = host ? hostLabel(host) : undefined;
  const legacyDraftKey = label ? fileDraftKey(cwd, path, label) : undefined;
  const [peerSession, setPeerSession] = useState(0);
  const [mode, setMode] = useDocumentView(`river-pilot-file-view-${draftKey}`, 'preview');
  const keys = useContext(KeyConfig);
  const hub = useContext(DaemonCapabilities);
  const hubRef = useRef(hub);
  useLayoutEffect(() => {
    hubRef.current = hub;
  }, [hub]);
  const servingCanonicalPaths = useOwnerSupports(
    host ?? undefined,
    CANONICAL_DOCUMENT_PATHS_CAPABILITY,
  );
  const isServingCanonicalNow = useCallback(
    () => ownerSupports(host ?? undefined, CANONICAL_DOCUMENT_PATHS_CAPABILITY, hubRef.current),
    [host],
  );
  const stampDocument = (doc: FileDocument, verified: boolean): FileDocument => ({
    ...doc,
    canonicalVerified: verified,
  });
  const directory = documentDirectory(path, cwd);
  const openRelative = (href: string) => {
    const ref = fileReference(href);
    const absoluteOrHome =
      /^(\/|~\/|~\\|file:|[a-zA-Z]:[\\/]|\\\\)/i.test(href) ||
      (ref !== undefined &&
        (isLocalAbsolutePath(ref.path) ||
          ref.path === '~' ||
          ref.path.startsWith('~/') ||
          ref.path.startsWith('~\\')));
    openDocument(absoluteOrHome ? href : `${directory}${href}`);
  };
  const [initial] = useState(() => {
    const draft = recoverFileDraft(draftKey, localStorage, legacyDraftKey);
    if (draft) return { buffer: draft, revalidated: true };
    const cached = getCachedDocument(host, cwd, path);
    if (cached)
      return {
        buffer: { text: cached.content, base: cached, disk: cached } satisfies FileBuffer,
        revalidated: false,
      };
    return { buffer: undefined, revalidated: true };
  });
  const [buffer, setBuffer] = useState<FileBuffer | undefined>(initial.buffer);
  const onDisk = buffer?.base.content;
  const edited = !!buffer && buffer.text !== onDisk;
  // A page too large to edit or save shows only as a page. One being edited stays in the editor.
  const previewOnly = useMemo(
    () => preview === 'html' && !edited && onDisk !== undefined && tooLargeToEdit(onDisk),
    [preview, edited, onDisk],
  );
  const showSource = !previewOnly && (!preview || mode !== 'preview');
  const [revalidated, setRevalidated] = useState(initial.revalidated);
  const [sourceMounted, setSourceMounted] = useState(showSource);
  if (showSource && !sourceMounted) setSourceMounted(true);
  const [draftError, setDraftError] = useState(unsavedDraftErrors.get(draftKey) ?? '');
  const current = useRef(buffer);
  const [error, setError] = useState('');
  const [watching, setWatching] = useState(false);
  const mounted = useRef(true);
  const generation = useRef(0);
  const editor = useRef<EditorView | null>(null);
  const rendered = useRef<HTMLDivElement>(null);
  const scrollKey = `river-pilot-file-scroll-${draftKey}`;
  const renderedRef = useKeptScroll(rendered, scrollKey);
  const contentMenu = useRef<ContentContextMenuHandle>(null);
  const dirty = !!buffer && (!!buffer.retainText || buffer.text !== buffer.base.content);
  const conflict =
    !!buffer && (buffer.base.hash !== buffer.disk.hash || buffer.base.path !== buffer.disk.path);
  const loaded = !!buffer;
  const navigated = useRef<number>(undefined);
  useEffect(() => {
    if (!active || !loaded) return;
    if (location && location.request !== navigated.current && !previewOnly) {
      if (!showSource) {
        setMode('editor');
        return;
      }
      const view = editor.current;
      if (!view) return;
      if (revalidated) {
        const line = view.state.doc.line(Math.min(location.line, view.state.doc.lines));
        const anchor = Math.min(line.to, line.from + location.column - 1);
        view.dispatch({
          selection: { anchor },
          effects: EditorView.scrollIntoView(anchor, { y: 'center' }),
        });
        navigated.current = location.request;
      }
    }
    if (showSource && editor.current) {
      editor.current.requestMeasure();
      if (!document.activeElement?.closest('[role="dialog"], dialog[open]')) {
        editor.current.focus();
      }
    }
  }, [active, location, loaded, revalidated, showSource, previewOnly, setMode]);
  const notifyDirty = useEffectEvent(dirtyChanged);
  useEffect(() => notifyDirty(dirty), [dirty]);
  const notifyError = useEffectEvent((failed: boolean) => errorChanged?.(failed));
  useEffect(() => {
    notifyError(!!error);
    return () => notifyError(false);
  }, [error]);
  const persist = (next: FileBuffer) => {
    current.current = next;
    setBuffer(next);
    setDraftError(preserveFileDraft(draftKey, next, localStorage));
  };
  /**
   * Takes a version of the file from disk. With `keep`, a draft kept for a
   * save stays kept, though disk now holds its text: a queued save needs it.
   */
  const receive = (disk: FileDocument, keep: boolean) => {
    const next = receiveDocument(current.current, disk);
    persist(keep && current.current?.retainText ? { ...next, retainText: true } : next);
  };
  const received = useEffectEvent((disk: FileDocument) => receive(disk, savesRunning(draftKey)));
  /** Drops a clean (cached or saved) buffer when the file vanishes or cannot be read, preserving any unsaved draft. */
  const clearCleanBuffer = useEffectEvent(() => {
    const shown = current.current;
    if (!shown) return;
    if (shown.retainText || shown.text !== shown.base.content) return;
    current.current = undefined;
    setBuffer(undefined);
  });
  const session = useSession();
  useEffect(() => {
    mounted.current = true;
    const token = crypto.randomUUID();
    let active = true;
    let stop: (() => void) | undefined;
    let events = 0;
    let watchTicket = beginDocumentCacheRequest(host);
    const start = async () => {
      stop = await listen<FileEvent>('file-changed', ({ payload }) => {
        if (!active || payload.token !== token) return;
        events++;
        generation.current++;
        if (payload.document) {
          const doc = stampDocument(payload.document, isServingCanonicalNow());
          rememberCachedDocument(host, cwd, path, doc);
          received(doc);
          setRevalidated(true);
          setError('');
        } else if (payload.error) {
          deleteCachedDocument(host, cwd, path);
          clearCleanBuffer();
          setRevalidated(true);
          setError(payload.error);
        }
      });
      if (!active) {
        stop();
        return;
      }
      watchTicket = beginDocumentCacheRequest(host);
      const canonicalBefore = isServingCanonicalNow();
      try {
        const rawDocument = await invoke<FileDocument>('watch_document', {
          path,
          ...fileArgs(cwd, host === null ? null : { host }),
          token,
        });
        if (!active) return;
        const document = stampDocument(rawDocument, canonicalBefore && isServingCanonicalNow());
        // Revalidation (from cache or after a reconnect) that finds the same
        // file on disk changes nothing on screen so an active preview keeps
        // its frame; only different bytes are applied.
        if (!events) {
          rememberCachedDocument(host, cwd, path, document, watchTicket);
          const disk = current.current?.disk;
          if (
            disk?.hash !== document.hash ||
            disk?.content !== document.content ||
            disk?.path !== document.path ||
            Boolean(disk?.canonicalVerified) !== Boolean(document.canonicalVerified)
          ) {
            received(document);
          }
          setError('');
        }
        setRevalidated(true);
        setWatching(true);
      } finally {
        if (!active) await invoke('unwatch_document', { token });
      }
    };
    void start().catch((error) => {
      if (!active) return;
      deleteCachedDocument(host, cwd, path, watchTicket);
      clearCleanBuffer();
      setRevalidated(true);
      setError(String(error));
    });
    return () => {
      active = false;
      mounted.current = false;
      stop?.();
      void invoke('unwatch_document', { token }).catch(console.error);
    };
  }, [path, cwd, host, session, peerSession, directory, isServingCanonicalNow]);
  // A watch on another host ends when its link drops; once the hub has
  // that host current again, the watch is opened afresh.
  useEffect(() => {
    if (!host) return;
    let active = true;
    const stop = listen<{ host: string }>('river-pilot-peer-synced', ({ payload }) => {
      if (active && payload.host === host) setPeerSession((generation) => generation + 1);
    });
    return () => {
      active = false;
      void stop.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [host]);
  // Saves run one at a time per file, in order, and outlast this view: each
  // reads the stored draft when it starts and records its result there.
  const saving = useDocumentSaves(draftKey, () => {
    const stored = recoverFileDraft(draftKey, localStorage);
    if (stored) {
      current.current = stored;
      setBuffer(stored);
      return;
    }
    // A save that left the file clean leaves no draft; take the document it saved.
    const saved = lastSaved<FileDocument>(draftKey);
    const shown = current.current;
    if (saved && shown && shown.base.hash !== saved.hash && shown.text === saved.content) {
      current.current = { text: saved.content, base: saved, disk: saved };
      setBuffer(current.current);
    }
  });
  /**
   * Writes the stored draft over the version it names. While it runs the
   * draft is retained, so a revert to the saved text outlasts it, and what
   * is left takes the new version.
   */
  const writeStored = (overwrite: boolean) => async () => {
    const submitted = recoverFileDraft(draftKey, localStorage);
    if (!submitted || (!submitted.retainText && submitted.text === submitted.base.content)) return;
    // Written even when it matches the version this view last knew: after a
    // failed save, disk may hold another writer's version, which the hash check refuses.
    const content = submitted.text;
    persist({ ...submitted, retainText: true });
    draftChanged(draftKey);
    setError('');
    try {
      const saveTicket = beginDocumentCacheRequest(host);
      const saveCanonicalBefore = isServingCanonicalNow();
      const result = await invoke<SaveResult>('write_document', {
        path,
        ...fileArgs(cwd, host === null ? null : { host }),
        content,
        hash: overwrite ? submitted.disk.hash : submitted.base.hash,
      });
      const resultDoc = stampDocument(
        result.document,
        saveCanonicalBefore && isServingCanonicalNow(),
      );
      const latest = recoverFileDraft(draftKey, localStorage) ?? submitted;
      rememberCachedDocument(host, cwd, path, resultDoc, saveTicket);
      if (result.status === 'saved') saveReturned(draftKey, resultDoc);
      // The draft stays for a save still waiting, which needs the new version.
      persist(
        result.status === 'saved'
          ? { ...savedDocument(latest, resultDoc), retainText: savesWaiting(draftKey) }
          : { ...latest, disk: resultDoc },
      );
      if (!mounted.current) return;
      const version = generation.current;
      const readTicket = beginDocumentCacheRequest(host);
      const readCanonicalBefore = isServingCanonicalNow();
      const rawDisk = await invoke<FileDocument>('read_document', {
        path,
        ...fileArgs(cwd, host === null ? null : { host }),
      });
      const disk = stampDocument(rawDisk, readCanonicalBefore && isServingCanonicalNow());
      if (mounted.current && version === generation.current) {
        rememberCachedDocument(host, cwd, path, disk, readTicket);
        receive(disk, savesWaiting(draftKey));
      }
    } catch (error) {
      setError(String(error));
    }
  };
  /**
   * An explicit save writes the latest draft; whether there was anything to
   * write. A clean file has nothing (`writeStored`), so its Save does
   * nothing, and is not counted.
   */
  const save = (overwrite = false) => {
    const draft = recoverFileDraft(draftKey, localStorage);
    if (!watching || !draft || (!draft.retainText && draft.text === draft.base.content))
      return false;
    saveNow(draftKey, writeStored(overwrite));
    return true;
  };
  const change = (text: string) => {
    if (!current.current) return;
    persist({ ...current.current, text });
  };
  /** Reload from the conflict note, or Revert file from the tab's menu: the copy on disk. */
  const reloadClicked = () => {
    void reload();
  };
  const reload = async () => {
    const submitted = current.current;
    const version = generation.current;
    const readTicket = beginDocumentCacheRequest(host);
    const canonicalBefore = isServingCanonicalNow();
    try {
      const rawDisk = await invoke<FileDocument>('read_document', {
        path,
        ...fileArgs(cwd, host === null ? null : { host }),
      });
      if (!mounted.current || version !== generation.current) return;
      const disk = stampDocument(rawDisk, canonicalBefore && isServingCanonicalNow());
      rememberCachedDocument(host, cwd, path, disk, readTicket);
      setError('');
      persist(
        current.current?.text === submitted?.text
          ? { text: disk.content, base: disk, disk }
          : receiveDocument(current.current, disk),
      );
    } catch (error) {
      if (version === generation.current) deleteCachedDocument(host, cwd, path, readTicket);
      setError(String(error));
    }
  };
  const renameDocument = async (name: string) => {
    const renameTicket = beginDocumentCacheRequest(host);
    const canonicalBefore = isServingCanonicalNow();
    const rawDocument = await invoke<FileDocument>('rename_document', {
      path,
      ...fileArgs(cwd, host === null ? null : { host }),
      name,
    });
    const document = stampDocument(rawDocument, canonicalBefore && isServingCanonicalNow());
    deleteCachedDocument(host, cwd, path, renameTicket);
    rememberCachedDocument(host, cwd, document.path, document, renameTicket);
    const next = receiveDocument(current.current, document);
    const renamedKey = fileDraftKey(cwd, document.path, host);
    preserveFileDraft(
      renamedKey,
      {
        ...next,
        base: {
          ...next.base,
          path: document.path,
          canonicalVerified: Boolean(next.base.canonicalVerified && document.canonicalVerified),
        },
      },
      localStorage,
    );
    preserveFileDraft(
      draftKey,
      { text: document.content, base: document, disk: document },
      localStorage,
    );
    localStorage.setItem(`river-pilot-file-view-${renamedKey}`, mode);
    localStorage.removeItem(`river-pilot-file-view-${draftKey}`);
    renamed(document);
  };
  useImperativeHandle(commands, (): EditorCommands => ({
    name: path.split('/').pop() ?? path,
    save: () => save(),
    rename: async (name) => {
      if (saving) throw new Error('Wait for the current save before renaming.');
      await new Promise<void>((resolve, reject) =>
        saveNow(draftKey, () => renameDocument(name).then(resolve, reject)),
      );
    },
    actions: [
      ...(preview && !previewOnly ? documentViewActions(mode, setMode) : []),
      {
        label: 'Revert file',
        disabled: !dirty || saving,
        run: reloadClicked,
      },
    ],
  }));
  return (
    <section
      className="file-editor"
      aria-label="File editor"
      onKeyDown={(event) => {
        if (pressed(keys, 'save', event.nativeEvent)) {
          event.preventDefault();
          event.stopPropagation();
          if (save()) trackCommand('save', ranVia(event.nativeEvent));
        }
      }}
    >
      {viewActions &&
        ((preview && !previewOnly) || (alternateHost && onOpenAlternate)) &&
        createPortal(
          <>
            {alternateHost && onOpenAlternate && (
              <button
                type="button"
                className="file-host-switch"
                title={`Currently showing copy on ${hostName({ host: host ?? undefined }) || 'this computer'}. Click to open copy on ${hostName({ host: alternateHost.host ?? undefined }) || 'this computer'}.`}
                onClick={() => openLinkOtherCopy(() => onOpenAlternate(alternateHost))}
              >
                <span className="file-host-current">
                  {hostName({ host: host ?? undefined }) || 'Local'}
                </span>
                <span className="file-host-arrow" aria-hidden="true">
                  ⇄
                </span>
                <span>{hostName({ host: alternateHost.host ?? undefined }) || 'Local'}</span>
              </button>
            )}
            {preview && !previewOnly && <DocumentViewToggle mode={mode} onChange={setMode} />}
          </>,
          viewActions,
        )}
      {fileActions &&
        canRouteShare &&
        createPortal(
          <ShareTrigger
            host={normalizedFileHost ?? undefined}
            threadId={effectiveThreadId}
            threadFlags={threadFlags}
            disabledReason={threadDeleted ? 'Deleted threads cannot be shared' : undefined}
            targetKind="file"
            targetRef={path}
            resolvedTargetRef={buffer?.base.path}
            cwd={cwd}
            title={documentBasename(path, cwd)}
          />,
          fileActions,
        )}
      {(error || draftError) && (
        <p className="document-error" role="alert">
          {error || draftError}
        </p>
      )}
      {conflict && (
        <div className="file-conflict" role="alert">
          <span>Changed on disk. Your edits are kept.</span>
          <button disabled={saving} onClick={reloadClicked}>
            Reload
          </button>
          <button
            disabled={saving || !watching}
            onClick={() => {
              save(true);
            }}
          >
            Overwrite
          </button>
        </div>
      )}
      {buffer ? (
        <>
          {sourceMounted && !previewOnly && (
            <CodeEditor
              path={path}
              text={buffer.text}
              onChange={change}
              editorRef={editor}
              hidden={!showSource}
            />
          )}
          {!showSource && preview === 'html' && active && (
            <div className="document-body file-preview html-file-preview">
              <HtmlPreview
                html={buffer.text}
                scrollKey={scrollKey}
                name={documentBasename(path, cwd)}
                path={path}
                resolvedPath={buffer.base.path}
                dir={onMachineOf(cwd, directory)}
                host={host}
                openDocument={openRelative}
                quoteTarget={quoteTarget}
                pageReplies={pageReplies}
                pageStateEnabled={servingCanonicalPaths && buffer.base.canonicalVerified === true}
                toolbar={fileActions}
              />
            </div>
          )}
          {!showSource && preview === 'markdown' && (
            <>
              <DocumentReaderLayout
                scroller={rendered}
                contentKey={`${path}:${buffer.text.length}`}
              >
                <div
                  className="document-body file-preview"
                  tabIndex={0}
                  ref={renderedRef}
                  onCopy={copyRichSelection}
                  onContextMenu={(event) => contentMenu.current?.handleContextMenu(event)}
                >
                  <div className="markdown">
                    <Markdown
                      text={buffer.text}
                      cwd={onMachineOf(cwd, directory)}
                      host={host}
                      openDocument={openRelative}
                    />
                  </div>
                </div>
              </DocumentReaderLayout>
              <DocumentQuote scroller={rendered} target={quoteTarget} />
              <ContentContextMenu
                ref={contentMenu}
                scroller={rendered}
                quote={
                  quoteTarget ? (text) => quoteInMessage(quoteTarget.threadId, text) : undefined
                }
                quoteDisabled={quoteTarget?.locked ?? true}
                documentCopy={
                  buffer.text.trim()
                    ? {
                        label: 'Copy file',
                        copy: (anchor) => {
                          const text = current.current?.text ?? buffer.text;
                          if (!text.trim()) return;
                          const body = rendered.current?.querySelector('.markdown');
                          const html = body ? elementRichHtml(body) : markdownToRichHtml(text);
                          copyShownRichText(text, html, anchor);
                        },
                      }
                    : undefined
                }
                label="Document actions"
              />
            </>
          )}
        </>
      ) : (
        !error && <p className="muted">Opening file…</p>
      )}
    </section>
  );
}

function CodeEditor({
  path,
  text,
  onChange,
  editorRef,
  hidden,
}: {
  path: string;
  text: string;
  onChange(text: string): void;
  editorRef: React.RefObject<EditorView | null>;
  hidden: boolean;
}) {
  const host = useRef<HTMLDivElement>(null);
  useEditorTypography(editorRef);
  const [initial] = useState(text);
  const changed = useEffectEvent(onChange);
  const replacing = useRef(false);
  useEffect(() => {
    const positionKey = `river-pilot-file-position-${path}`;
    const stored = localStorage.getItem(positionKey);
    const position = stored
      ? (JSON.parse(stored) as { anchor: number; head: number; scroll: number })
      : undefined;
    const view = new EditorView({
      parent: host.current!,
      doc: initial,
      extensions: [
        basicSetup,
        EditorView.lineWrapping,
        editorTheme,
        keymap.of([indentWithTab]),
        indentUnit.of(indentation(initial)),
        EditorState.tabSize.of(indentation(initial) === '\t' ? 4 : indentation(initial).length),
        EditorState.lineSeparator.of(initial.includes('\r\n') ? '\r\n' : '\n'),
        EditorView.contentAttributes.of({ 'aria-label': 'File contents' }),
        EditorView.updateListener.of((update) => {
          if (update.docChanged && !replacing.current) changed(update.state.sliceDoc());
        }),
      ],
    });
    editorRef.current = view;
    const unregisterFind = registerEditorFind(view.dom, (initial) => {
      if (!openSearchPanel(view)) return false;
      if (initial && (initial.query || initial.matchCase || initial.regex)) {
        view.dispatch({
          effects: setSearchQuery.of(
            new SearchQuery({
              search: initial.query,
              caseSensitive: initial.matchCase,
              regexp: initial.regex,
            }),
          ),
        });
      }
      return true;
    });
    if (position) {
      view.dispatch({
        selection: {
          anchor: Math.min(position.anchor, view.state.doc.length),
          head: Math.min(position.head, view.state.doc.length),
        },
      });
      view.scrollDOM.scrollTop = position.scroll;
    }
    let active = true;
    const language = editorLanguage(path);
    if (language)
      void language
        .then((support) => {
          if (active) view.dispatch({ effects: StateEffect.appendConfig.of(support) });
        })
        .catch(console.error);
    const remember = () =>
      localStorage.setItem(
        positionKey,
        JSON.stringify({
          anchor: view.state.selection.main.anchor,
          head: view.state.selection.main.head,
          scroll: view.scrollDOM.scrollTop,
        }),
      );
    window.addEventListener('beforeunload', remember);
    return () => {
      active = false;
      unregisterFind();
      remember();
      window.removeEventListener('beforeunload', remember);
      editorRef.current = null;
      view.destroy();
    };
  }, [initial, path, editorRef]);
  useEffect(() => {
    const view = editorRef.current;
    if (!view || view.state.sliceDoc() === text) return;
    const old = view.state.doc.toString();
    const next = text.replace(/\r\n/g, '\n');
    let from = 0;
    while (from < old.length && from < next.length && old[from] === next[from]) from++;
    let end = old.length;
    let nextEnd = next.length;
    while (end > from && nextEnd > from && old[end - 1] === next[nextEnd - 1]) {
      end--;
      nextEnd--;
    }
    const scroll = view.scrollDOM.scrollTop;
    replacing.current = true;
    view.dispatch({
      changes: { from, to: end, insert: next.slice(from, nextEnd) },
      selection: {
        anchor: Math.min(view.state.selection.main.anchor, next.length),
        head: Math.min(view.state.selection.main.head, next.length),
      },
    });
    replacing.current = false;
    view.scrollDOM.scrollTop = scroll;
  }, [text, editorRef]);
  return <div className="code-editor" ref={host} hidden={hidden} />;
}
