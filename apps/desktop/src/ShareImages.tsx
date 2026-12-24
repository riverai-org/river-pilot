import { useCallback, useContext, useEffect, useMemo, useState } from 'react';
import {
  previewArtifactShare,
  SHARE_PREVIEW_CAPABILITY,
  type ShareImage,
  type ShareImageChoices,
  type ShareImageLeftOut,
  type SharePreview,
  type SharePreviewInput,
} from './artifactShares';
import { DaemonCapabilities } from './hooks';
import { ownerSupports } from './HostChip';
import { useHosts } from './hosts';
import { errorText } from './report';

export interface SharePreviewState {
  /** False while either computer runs a version that cannot answer. */
  supported: boolean;
  preview?: SharePreview;
  error: string;
  /** Images to upload: those picked for the user, as they changed it. */
  included: ReadonlySet<string>;
  pick(images: readonly ShareImage[], include: boolean): void;
  /** Reads the document again. What the user picked stays, image by image. */
  retry(): void;
}

/**
 * What a link to this artifact would hold, leave out and give away, read from
 * the computer that has it.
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
  /** The link's revision. What was picked for one is not for the next. */
  revision?: number,
  /** Changes when the link's document did, so an earlier answer is not shown. */
  version = '',
): SharePreviewState {
  const hub = useContext(DaemonCapabilities);
  const hosts = useHosts();
  const supported =
    hub.includes(SHARE_PREVIEW_CAPABILITY) &&
    ownerSupports(host, SHARE_PREVIEW_CAPABILITY, hub, hosts);
  const [attempt, setAttempt] = useState(0);
  const target = JSON.stringify([
    [host, threadId, provider, targetKind, targetRef, cwd],
    [shareId, revision],
  ]);
  const key = JSON.stringify([target, title, version, attempt]);
  const [read, setRead] = useState<{ key: string; preview?: SharePreview; error: string }>();
  const [picks, setPicks] = useState<{ target: string; by: ReadonlyMap<string, boolean> }>();
  // Gone for good, so that a link made after this one was revoked starts afresh.
  if (picks && picks.target !== target) setPicks(undefined);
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
  const pick = useCallback(
    (images: readonly ShareImage[], include: boolean) =>
      setPicks((current) => {
        const by = new Map(current?.target === target ? current.by : []);
        for (const image of images) by.set(image.sha256, include);
        return { target, by };
      }),
    [target],
  );
  const current = read?.key === key ? read : undefined;
  const preview = current?.preview;
  const included = useMemo(() => {
    const by = picks?.target === target ? picks.by : undefined;
    const images = preview?.images ?? [];
    return new Set(
      images.filter((i) => by?.get(i.sha256) ?? i.picked).map((image) => image.sha256),
    );
  }, [target, picks, preview]);
  return { supported, preview, error: current?.error ?? '', included, pick, retry };
}

/** The user's picks as the daemon takes them; undefined when it cannot. */
export function imageChoices({
  preview,
  included,
}: SharePreviewState): ShareImageChoices | undefined {
  if (!preview?.images) return undefined;
  const hashes = preview.images.map((image) => image.sha256);
  return {
    include: hashes.filter((hash) => included.has(hash)),
    leaveOut: hashes.filter((hash) => !included.has(hash)),
  };
}

function summary(count: number, all: number): string {
  if (count === all)
    return `${all} ${all === 1 ? 'image' : 'images'} will be uploaded with this document.`;
  if (count > 0)
    return `${count} of ${all} images will be uploaded with this document. The page shows descriptions for the rest.`;
  return all === 1
    ? 'The image won’t be uploaded. The page shows its description instead.'
    : `None of the ${all} images will be uploaded. The page shows their descriptions instead.`;
}

const folderOf = (path: string) => path.replace(/[\\/][^\\/]*$/, '');

/** Every image a link would upload, for the user to look at and pick from. */
export function ShareImagePicker({
  state,
  disabled,
  isLink = false,
}: {
  state: SharePreviewState;
  /** An upload runs, with what was picked when it started. */
  disabled: boolean;
  /** The link is there already, so nothing need be about to be uploaded. */
  isLink?: boolean;
}) {
  const { preview, included, pick } = state;
  const images = preview?.images ?? [];
  const groups = useMemo(() => {
    // The project's own come first: only the other groups have a heading.
    const folders = new Map<string, ShareImage[]>([['', []]]);
    for (const image of preview?.images ?? []) {
      const folder = image.elsewhere ? folderOf(image.path) : '';
      folders.set(folder, [...(folders.get(folder) ?? []), image]);
    }
    return [...folders].filter(([, members]) => members.length > 0);
  }, [preview]);
  if (images.length === 0) return null;
  return (
    <section className="share-images" aria-label="Images">
      <p role="status">
        {isLink
          ? 'Tick the images this link should show. The rest appear as descriptions.'
          : summary(included.size, images.length)}
      </p>
      <div className="share-image-groups">
        {groups.map(([folder, members]) => {
          const every = members.every((image) => included.has(image.sha256));
          return (
            <div key={folder} role="group" aria-label={folder || 'This project'}>
              {folder && (
                <div className="share-image-folder">
                  <span>
                    Outside this project, in <code>{folder}</code>
                  </span>
                  <button type="button" disabled={disabled} onClick={() => pick(members, !every)}>
                    {members.length === 1
                      ? every
                        ? 'Leave it out'
                        : 'Include it'
                      : every
                        ? 'Leave all out'
                        : 'Include all'}
                  </button>
                </div>
              )}
              <ul>
                {members.map((image) => (
                  <li key={image.sha256}>
                    <label title={image.path}>
                      <img src={image.thumbnail} alt="" />
                      <span>
                        <input
                          type="checkbox"
                          disabled={disabled}
                          checked={included.has(image.sha256)}
                          onChange={(event) => pick([image], event.target.checked)}
                        />
                        {image.alt || image.name}
                      </span>
                    </label>
                  </li>
                ))}
              </ul>
            </div>
          );
        })}
      </div>
    </section>
  );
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
