import { invoke } from '@tauri-apps/api/core';
import { useContext, useState, type MouseEvent } from 'react';
import { ActionMenu, atPointer, type MenuPlace } from './ActionMenu';
import { fileKind, isPicture, pathReference } from './attachmentPreviews';
import { FileHost, Files } from './hooks';
import { ImagePreview } from './ImagePreview';
import { report } from './report';
import { saveAttachmentAs } from './saveFile';
import { showToast } from './Toast';
import type { Attachment } from './types';

/**
 * A message's attachments: a thumbnail of each picture, which enlarges like
 * any image in the thread, and a card for each other file and for a picture
 * that cannot be shown.
 */
export function MessageAttachments({
  attachments,
  fail,
}: {
  attachments: Attachment[];
  fail(error: unknown): void;
}) {
  const files = useContext(Files);
  // A thread's attachments are saved on the host that runs it.
  const host = useContext(FileHost);
  const [menu, setMenu] = useState<{ at: MenuPlace; attachment: Attachment }>();
  if (!attachments.length) return null;
  // Opening and saving use the file itself, so they are offered only for one here.
  const here = files.local && host === null;
  const card = (attachment: Attachment) => (
    <FileCard
      key={attachment.path}
      attachment={attachment}
      title={here ? `Open ${attachment.name}` : `${attachment.name} is on the thread's host`}
      open={
        here
          ? () => void invoke('open_attachment', { path: attachment.path }).catch(fail)
          : undefined
      }
      menu={
        here
          ? (event) => setMenu({ at: atPointer(event, event.currentTarget), attachment })
          : undefined
      }
    />
  );
  return (
    <div className="message-attachments" aria-label="Attachments">
      {attachments.map((attachment) =>
        isPicture(attachment.mediaType) ? (
          <ImagePreview
            key={attachment.path}
            src={pathReference(attachment.path)}
            alt={attachment.name}
            name={attachment.name}
            host={host}
            variant="attachment"
            // A picture that cannot be shown is still a file to open or save.
            fallback={card(attachment)}
          />
        ) : (
          card(attachment)
        ),
      )}
      {menu && (
        <ActionMenu
          at={menu.at}
          label="Attachment actions"
          actions={[
            {
              label: 'Save as…',
              run: () => {
                const anchor = menu.at.from as HTMLElement;
                void saveAttachmentAs(menu.attachment.path, menu.attachment.name).then(
                  (saved) => saved && showToast('Saved', anchor),
                  report,
                );
              },
            },
          ]}
          close={() => setMenu(undefined)}
        />
      )}
    </div>
  );
}

/**
 * A file's card: a page, the file's name, and its kind. A button that opens
 * the file when `open` is given, otherwise a label.
 */
export function FileCard({
  attachment,
  title,
  open,
  menu,
}: {
  attachment: Attachment;
  title?: string;
  open?: () => void;
  /** Opens the card's context menu. */
  menu?: (event: MouseEvent<HTMLElement>) => void;
}) {
  const kind = fileKind(attachment);
  const body = (
    <>
      <svg className="attachment-glyph" viewBox="0 0 24 30" aria-hidden="true">
        <path d="M5 1.5h10l6.5 6.5v18.5a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-23a2 2 0 0 1 2-2Z" />
        <path d="M15 1.5V8h6.5" />
      </svg>
      <span className="attachment-file-text">
        <span className="attachment-file-name">{attachment.name}</span>
        <span className="attachment-file-kind">{kind}</span>
      </span>
    </>
  );
  return open ? (
    <button
      type="button"
      className="attachment-file"
      title={title}
      onClick={() => {
        open();
      }}
      onContextMenu={(event) => {
        if (!menu) return;
        event.preventDefault();
        event.stopPropagation();
        menu(event);
      }}
    >
      {body}
    </button>
  ) : (
    <span className="attachment-file" title={title ?? attachment.name}>
      {body}
    </span>
  );
}
