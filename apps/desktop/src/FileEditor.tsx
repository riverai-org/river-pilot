import {
  useCallback,
  useContext,
  useEffect,
  useEffectEvent,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from 'react';
import { createPortal } from 'react-dom';
import { invoke } from '@tauri-apps/api/core';
import { fileArgs, hostLabel, hostName } from './hosts';
import { openLinkOtherCopy } from './linkActions';
import type { AlternateHost } from './workspace';
import {
  autosaveDelay,
  documentViewActions,
  DocumentViewSwitch,
  useDocumentView,
  type DocumentMode,
} from './DocumentView';
import { Markdown } from './Markdown';
import { DocumentReaderLayout } from './DocumentOutline';
import { listen } from '@tauri-apps/api/event';
import { basicSetup, EditorView } from 'codemirror';
import { SearchQuery, openSearchPanel, setSearchQuery } from '@codemirror/search';
import { Compartment, EditorState, StateEffect } from '@codemirror/state';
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
import { DaemonCapabilities } from './hooks';
import { ownerSupports, useOwnerSupports } from './HostChip';
import { CANONICAL_DOCUMENT_PATHS_CAPABILITY } from './pageBridge';
import { fileReference } from './fileReference';
import { documentBasename, documentDirectory, isLocalAbsolutePath, onMachineOf } from './workspace';
import { HtmlPreview } from './HtmlPreview';
import { LivePreviewBlocks, useLivePreview } from './LivePreviewBlocks';
import {
  cancelScheduled,
  draftChanged,
  flushSaves,
  lastSaved,
  saveNow,
  saveReturned,
  saveSoon,
  savesPending,
  savesRunning,
  savesWaiting,
  useDocumentSaves,
} from './liveSave';
import { copyRichSelection } from './richCopy';
import { KeyConfig, pressed } from './keys';
import { DocumentQuote, type QuoteTarget } from './QuoteSelection';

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
  /** The right of the document's action row, beside Reveal, where the HTML preview's own icon goes. */
  fileActions?: HTMLDivElement | null;
  openDocument(path: string): void;
  /** Where text selected in the Markdown or HTML preview quotes to; absent with no chat to quote in. */
  quoteTarget?: QuoteTarget;
  /** Opt-in (`config.pageReplies`) enabling HTML preview `river-pilot.reply` messages. */
  pageReplies?: boolean;
}) {
  const preview = /\.(md|markdown)$/i.test(path)
    ? 'markdown'
    : /\.html?$/i.test(path)
      ? 'html'
      : undefined;
  const draftKey = fileDraftKey(cwd, path, host);
  const label = host ? hostLabel(host) : undefined;
  const legacyDraftKey = label ? fileDraftKey(cwd, path, label) : undefined;
  const [peerSession, setPeerSession] = useState(0);
  const [storedMode, setMode] = useDocumentView(`river-pilot-file-view-${draftKey}`, 'preview');
  const mode = storedMode === 'live' && preview !== 'markdown' ? 'editor' : storedMode;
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
  const showSource = !preview || mode !== 'preview';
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
  const dirty = !!buffer && (!!buffer.retainText || buffer.text !== buffer.base.content);
  const conflict =
    !!buffer && (buffer.base.hash !== buffer.disk.hash || buffer.base.path !== buffer.disk.path);
  const loaded = !!buffer;
  const navigated = useRef<number>(undefined);
  useEffect(() => {
    if (!active || !loaded) return;
    if (location && location.request !== navigated.current) {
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
  }, [active, location, loaded, revalidated, showSource, setMode]);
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
   * Writes the stored draft over the version it names, with `text` as its
   * content when given: live preview saves the text it saw, not Editor edits
   * made after leaving it. While it runs the draft is retained, so a revert
   * to the saved text outlasts it, and what is left takes the new version.
   */
  const writeStored = (overwrite: boolean, text?: string) => async () => {
    const submitted = recoverFileDraft(draftKey, localStorage);
    if (!submitted || (!submitted.retainText && submitted.text === submitted.base.content)) return;
    // Written even when it matches the version this view last knew: after a
    // failed save, disk may hold another writer's version, which the hash check refuses.
    const content = text ?? submitted.text;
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
   * An explicit save writes the latest draft, which covers any scheduled
   * live save; whether there was anything to write. A clean file has
   * nothing (`writeStored`), so its Save does nothing, and is not counted.
   */
  const save = (overwrite = false) => {
    const draft = recoverFileDraft(draftKey, localStorage);
    if (!watching || !draft || (!draft.retainText && draft.text === draft.base.content))
      return false;
    cancelScheduled(draftKey);
    saveNow(draftKey, writeStored(overwrite));
    return true;
  };
  const live = preview === 'markdown' && mode === 'live';
  const change = (text: string) => {
    if (!current.current) return;
    persist({ ...current.current, text });
    // Live preview saves after a pause; a scheduled save still runs once the view closes.
    if (live && !conflict && watching) saveSoon(draftKey, writeStored(false, text), autosaveDelay);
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
  /** Leaving live preview saves its edits after any save in flight. */
  const changeMode = (next: DocumentMode) => {
    if (live && next !== 'live') flushSaves(draftKey);
    // Entering live preview with unsaved edits saves them after the pause.
    if (next === 'live' && !live && preview === 'markdown' && dirty && !conflict && watching)
      saveSoon(draftKey, writeStored(false, current.current?.text), autosaveDelay);
    setMode(next);
  };
  // A file reopened in live preview with unsaved edits saves them after the pause.
  const resume = useEffectEvent(() => {
    if (live && dirty && !conflict && current.current && !savesPending(draftKey))
      saveSoon(draftKey, writeStored(false, current.current.text), autosaveDelay);
  });
  useEffect(() => {
    if (watching) resume();
  }, [watching]);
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
      // A live save waiting for its pause goes first, under the old name.
      flushSaves(draftKey);
      await new Promise<void>((resolve, reject) =>
        saveNow(draftKey, () => renameDocument(name).then(resolve, reject)),
      );
    },
    actions: [
      ...(preview ? documentViewActions(mode, changeMode, preview === 'markdown') : []),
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
          save();
        }
      }}
    >
      {viewActions &&
        (preview || (alternateHost && onOpenAlternate)) &&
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
            {preview && (
              <DocumentViewSwitch mode={mode} onChange={changeMode} live={preview === 'markdown'} />
            )}
          </>,
          viewActions,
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
          {sourceMounted && (
            <CodeEditor
              path={path}
              text={buffer.text}
              onChange={change}
              editorRef={editor}
              hidden={!showSource}
              active={active && showSource}
              live={live}
              cwd={onMachineOf(cwd, directory)}
              host={host}
              openDocument={openRelative}
            />
          )}
          {!showSource && preview === 'html' && active && (
            <div className="document-body file-preview html-file-preview">
              <HtmlPreview
                html={buffer.text}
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
                  ref={rendered}
                  onCopy={copyRichSelection}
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
  active,
  live,
  cwd,
  host: fileHost,
  openDocument,
}: {
  path: string;
  text: string;
  onChange(text: string): void;
  editorRef: React.RefObject<EditorView | null>;
  hidden: boolean;
  /** Whether this editor is currently shown in the active workspace tab. */
  active: boolean;
  /** Show Markdown rendered, with the Markdown under the cursor as source. */
  live: boolean;
  cwd: string;
  host: string | null;
  openDocument(path: string): void;
}) {
  const host = useRef<HTMLDivElement>(null);
  useEditorTypography(editorRef);
  const [initial] = useState(text);
  const changed = useEffectEvent(onChange);
  const replacing = useRef(false);
  const preview = useLivePreview(openDocument, active);
  const [mode] = useState(() => new Compartment());
  const modeExtension = useEffectEvent(() => (live ? preview.extension : []));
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
        mode.of(modeExtension()),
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
  }, [initial, path, editorRef, mode]);
  useEffect(() => {
    editorRef.current?.dispatch({ effects: mode.reconfigure(live ? preview.extension : []) });
  }, [live, mode, preview, editorRef]);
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
  return (
    <>
      <div
        className={live ? 'document-body file-preview code-editor-live' : 'code-editor'}
        ref={host}
        hidden={hidden}
      />
      <LivePreviewBlocks preview={preview} cwd={cwd} host={fileHost} openDocument={openDocument} />
    </>
  );
}
