import { useContext, useEffect, useState, type RefObject } from 'react';
import { ActionMenu, type MenuAction } from './ActionMenu';
import { getUrlScheme } from './extensions';
import { formatFileLocation, type FileLocation } from './fileReference';
import { isWindows, KeyConfig } from './keys';
import {
  copyLinkPath,
  copyLinkReference,
  copyLinkText,
  copyLinkUrl,
  openLinkBrowserTab,
  openLinkDefaultBrowser,
  openLinkRemoteForge,
  openLinkSidePanel,
  resolveRemoteFileUrl,
  revealLinkInFinder,
  type RemoteFileUrl,
} from './linkActions';
import { report } from './report';
import { mentionToken } from './threadMentions';
import { isLocalAbsolutePath, supportsInternalBrowser } from './workspace';

export type LinkMenuTarget =
  | { kind: 'web'; url: string; text?: string; threadId?: string; isHttp: boolean }
  | { kind: 'pr'; url: string; label?: string; threadId?: string }
  | { kind: 'commit'; url: string; sha: string; threadId?: string }
  | {
      kind: 'file';
      rawPath: string;
      resolvedPath?: string;
      location?: FileLocation;
      fileKind?: 'file' | 'directory' | 'missing' | 'other';
      cwd: string;
      host: string | null;
      href: string;
      threadId?: string;
      canRevealLocal?: boolean;
      openSidePanel(): void;
      capabilities: readonly string[];
      legacyGithubUrl?: string;
      onError?(error: unknown): void;
    }
  | { kind: 'thread'; id: string; title: string; threadId?: string; open(): void }
  | {
      kind: 'plan';
      id: string;
      artifactKind: 'plan' | 'brief';
      title: string;
      threadId?: string;
      open(): void;
    };

export function LinkContextMenu({
  x,
  y,
  anchor,
  target,
  onClose,
}: {
  x: number;
  y: number;
  anchor?: RefObject<HTMLElement | null>;
  target: LinkMenuTarget;
  onClose(): void;
}) {
  const [fetchedRemote, setFetchedRemote] = useState<{
    key: string;
    value: RemoteFileUrl | null;
  }>();

  const fileKey =
    target.kind === 'file'
      ? JSON.stringify([
          target.host,
          target.cwd,
          target.resolvedPath ?? target.rawPath,
          target.href,
        ])
      : '';
  const legacyRemote =
    target.kind === 'file' && target.legacyGithubUrl
      ? { url: target.legacyGithubUrl, forge: 'GitHub' }
      : null;

  useEffect(() => {
    if (target.kind !== 'file' || target.legacyGithubUrl) return;
    let active = true;
    const lookupPath = target.resolvedPath ?? target.rawPath;
    void resolveRemoteFileUrl(
      lookupPath,
      target.cwd,
      target.host,
      target.capabilities,
      target.href,
    ).then((resolved) => {
      if (active) setFetchedRemote({ key: fileKey, value: resolved });
    });
    return () => {
      active = false;
    };
  }, [target, fileKey]);

  const remoteUrl = legacyRemote ?? (fetchedRemote?.key === fileKey ? fetchedRemote.value : null);
  const defaultBrowser = useContext(KeyConfig).webLinks?.defaultBrowser === true;

  const internalBrowser = supportsInternalBrowser();
  const toastAnchor = () => anchor?.current ?? null;
  const reportFailure = (error: unknown) => {
    if (target.kind === 'file' && target.onError) target.onError(error);
    else void report(error, target.threadId);
  };

  const actions: MenuAction[] = [];
  switch (target.kind) {
    case 'web':
      actions.push({
        label: 'Copy URL',
        run: () => void copyLinkUrl(target.url, toastAnchor()).catch(reportFailure),
      });
      if (target.isHttp) {
        actions.push({
          label: 'Open in default browser',
          run: () => void openLinkDefaultBrowser(target.url).catch(reportFailure),
        });
      }
      if (target.isHttp && internalBrowser) {
        actions.push({
          label: 'Open in River Pilot tab',
          run: () => openLinkBrowserTab(target.url, target.threadId),
        });
      }
      if (target.text && target.text !== target.url) {
        actions.push({
          label: 'Copy link text',
          run: () => void copyLinkText(target.text!, toastAnchor()).catch(reportFailure),
        });
      }
      break;
    case 'pr':
      actions.push(
        {
          label: 'Copy PR URL',
          run: () => void copyLinkUrl(target.url, toastAnchor()).catch(reportFailure),
        },
        {
          label: 'Open in default browser',
          run: () => void openLinkDefaultBrowser(target.url).catch(reportFailure),
        },
      );
      if (internalBrowser) {
        actions.push({
          label: 'Open in River Pilot tab',
          run: () => openLinkBrowserTab(target.url, target.threadId),
        });
      }
      if (target.label && target.label !== target.url) {
        actions.push({
          label: `Copy ${target.label}`,
          run: () => void copyLinkReference(target.label!, toastAnchor()).catch(reportFailure),
        });
      }
      break;
    case 'commit':
      actions.push(
        {
          label: 'Copy commit URL',
          run: () => void copyLinkUrl(target.url, toastAnchor()).catch(reportFailure),
        },
        {
          label: 'Copy SHA',
          run: () => void copyLinkReference(target.sha, toastAnchor()).catch(reportFailure),
        },
        {
          label: 'Open in default browser',
          run: () => void openLinkDefaultBrowser(target.url).catch(reportFailure),
        },
      );
      if (internalBrowser) {
        actions.push({
          label: 'Open in River Pilot tab',
          run: () => openLinkBrowserTab(target.url, target.threadId),
        });
      }
      break;
    case 'file': {
      const displayPath = target.resolvedPath ?? target.rawPath;
      const isHomePath = target.rawPath === '~' || target.rawPath.startsWith('~/');
      const canRevealInFinder =
        target.canRevealLocal &&
        target.fileKind !== 'missing' &&
        Boolean(
          target.resolvedPath ||
          isLocalAbsolutePath(target.rawPath) ||
          isHomePath ||
          isLocalAbsolutePath(target.cwd),
        );
      actions.push({
        label: 'Copy path',
        run: () => void copyLinkPath(displayPath, toastAnchor()).catch(reportFailure),
      });
      if (target.location) {
        const withLine = formatFileLocation(displayPath, target.location);
        actions.push({
          label: 'Copy path with line',
          run: () => void copyLinkPath(withLine, toastAnchor()).catch(reportFailure),
        });
      }
      if (target.fileKind !== 'directory') {
        actions.push({
          label: 'Open in side panel',
          run: () => openLinkSidePanel(target.openSidePanel),
        });
      }
      if (remoteUrl) {
        actions.push({
          label: `Open on ${remoteUrl.forge}`,
          run: () => openLinkRemoteForge(remoteUrl.url, target.threadId, defaultBrowser),
        });
      }
      if (canRevealInFinder) {
        actions.push({
          label: isWindows() ? 'Reveal in File Explorer' : 'Reveal in Finder',
          run: () => void revealLinkInFinder(displayPath, target.cwd).catch(reportFailure),
        });
      }
      break;
    }
    case 'thread': {
      const scheme = getUrlScheme();
      actions.push(
        {
          label: 'Open',
          run: () => target.open(),
        },
        {
          label: 'Copy reference',
          run: () =>
            void copyLinkReference(
              mentionToken({ id: target.id, title: target.title }),
              toastAnchor(),
            ).catch(reportFailure),
        },
        {
          label: `Copy ${scheme}:// link`,
          run: () =>
            void copyLinkUrl(`${scheme}://thread/${target.id}`, toastAnchor()).catch(reportFailure),
        },
      );
      break;
    }
    case 'plan':
      actions.push(
        {
          label: 'Open',
          run: () => target.open(),
        },
        {
          label: 'Copy reference',
          run: () =>
            void copyLinkReference(
              `[${target.title}](${target.artifactKind}:${target.id})`,
              toastAnchor(),
            ).catch(reportFailure),
        },
      );
      break;
  }

  return (
    <ActionMenu
      at={{ x, y, from: anchor?.current ?? document.body }}
      label={target.kind === 'file' ? 'Path actions' : 'Link actions'}
      actions={actions}
      close={onClose}
    />
  );
}
