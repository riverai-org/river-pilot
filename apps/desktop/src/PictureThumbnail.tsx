import { useContext, useEffect, useState } from 'react';
import { localPreview } from './attachmentPreviews';
import { FileHost, Files } from './hooks';

/**
 * A small picture of the file attached at `path`, as a message box shows it
 * in a chip or the @ menu: the picture this window was given or last read,
 * else read once from the thread's host. Nothing shows until it has been
 * read, nor if it cannot be.
 */
export function PictureThumbnail({ path, className }: { path: string; className: string }) {
  const files = useContext(Files);
  const host = useContext(FileHost);
  const held = localPreview(path) ?? files.heldImage?.(path, '', host)?.url;
  const [read, setRead] = useState<{ path: string; url: string }>();
  useEffect(() => {
    if (held) return;
    let live = true;
    files.readImage(path, '', host).then(
      (image) => live && setRead({ path, url: image.url }),
      (error: unknown) => console.debug('a picture thumbnail could not be read', error),
    );
    return () => {
      live = false;
    };
  }, [held, files, path, host]);
  const url = held ?? (read?.path === path ? read.url : undefined);
  return url ? <img className={className} src={url} alt="" /> : null;
}
