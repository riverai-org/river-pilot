import { useCallback, useContext, useEffect, useState } from 'react';
import {
  previewArtifactShare,
  SHARE_PREVIEW_CAPABILITY,
  type ShareImageLeftOut,
  type SharePreview,
  type SharePreviewInput,
} from './artifactShares';
import { DaemonCapabilities } from './hooks';
import { ownerSupports } from './HostChip';
import { useHosts } from './hosts';
import { errorText } from './report';

/**
 * What a link to this artifact would leave out and give away, read from the
 * computer that has it. `supported` is false while either computer runs a version without it.
 */
export function useSharePreview(
  enabled: boolean,
  {
    host,
    threadId,
    provider,
    targetKind,
    targetRef,
    cwd,
    title,
    shareId,
  }: Partial<SharePreviewInput>,
  /** Changes when the link or its document did, so an earlier answer is not shown. */
  version = '',
): { supported: boolean; preview?: SharePreview; error: string; retry(): void } {
  const hub = useContext(DaemonCapabilities);
  const hosts = useHosts();
  const supported =
    hub.includes(SHARE_PREVIEW_CAPABILITY) &&
    ownerSupports(host, SHARE_PREVIEW_CAPABILITY, hub, hosts);
  const [attempt, setAttempt] = useState(0);
  const key = JSON.stringify([
    [host, threadId, provider, targetKind, targetRef, cwd, title, shareId],
    [version, attempt],
  ]);
  const [read, setRead] = useState<{ key: string; preview?: SharePreview; error: string }>();
  useEffect(() => {
    if (!enabled || !supported || !provider || !targetKind || !targetRef) return;
    let live = true;
    previewArtifactShare({
      ...{ host, threadId, provider, targetKind, targetRef, cwd, title, shareId },
    }).then(
      (preview) => live && setRead({ key, preview, error: '' }),
      (error: unknown) => live && setRead({ key, error: errorText(error) }),
    );
    return () => {
      live = false;
    };
  }, [
    cwd,
    enabled,
    host,
    key,
    provider,
    shareId,
    supported,
    targetKind,
    targetRef,
    threadId,
    title,
  ]);
  const retry = useCallback(() => setAttempt((count) => count + 1), []);
  const current = read?.key === key ? read : undefined;
  return { supported, preview: current?.preview, error: current?.error ?? '', retry };
}

/** The images a link describes instead of showing, and why. */
export function LeftOutImages({ images }: { images: readonly ShareImageLeftOut[] }) {
  if (images.length === 0) return null;
  const one = images.length === 1;
  return (
    <div className="share-left-out">
      <p>
        {one ? '1 image can’t be included.' : `${images.length} images can’t be included.`} The
        shared page shows {one ? 'its description' : 'their descriptions'} instead.
      </p>
      <details>
        <summary>{one ? 'Show which one' : 'Show which ones'}</summary>
        <ul>
          {images.map((image, index) => (
            <li key={index}>
              <span>{image.alt || image.name}</span>
              <span className="muted">{image.reason}</span>
            </li>
          ))}
        </ul>
      </details>
    </div>
  );
}

/** What the text says about the user's computers, all of it in sight. */
export function PersonalPaths({ paths }: { paths: readonly string[] }) {
  if (paths.length === 0) return null;
  const one = paths.length === 1;
  return (
    <div className="share-paths" role="status">
      <p>
        This document names {one ? 'a place' : `${paths.length} places`} on your computers. Anyone
        who can open the link can read {one ? 'it' : 'them'}.
      </p>
      <ul>
        {paths.map((path) => (
          <li key={path}>
            <code>{path}</code>
          </li>
        ))}
      </ul>
    </div>
  );
}
