import { isPicture } from './attachmentPreviews';
import { attachmentLink, linksContent } from './attachmentReferences';
import type { Attachment } from './types';

/** What the composer calls a picture it attached: `Image 1`, `Image 2`, and so on. */
const IMAGE_NAME = /^Image (\d+)$/;

/**
 * The name for the next picture of a message holding `attachments`: one past the highest
 * `Image N` there, so a name is never reused while the message holds it, even after one is
 * taken out.
 */
export function nextImageName(attachments: readonly Pick<Attachment, 'name'>[]): string {
  const highest = Math.max(
    0,
    ...attachments.map((attachment) => Number(IMAGE_NAME.exec(attachment.name)?.[1] ?? 0)),
  );
  return `Image ${highest + 1}`;
}

/**
 * The message's pictures `query` matches, for `@` to name: each by its `Image N`, matched
 * case-insensitively from the start, with or without the space (`@image1`, `@Image 2`).
 */
export function matchImages(attachments: readonly Attachment[], query: string): Attachment[] {
  const needle = query.toLowerCase().replace(/\s+/g, '');
  return attachments.filter(
    (attachment) =>
      isPicture(attachment.mediaType) &&
      IMAGE_NAME.test(attachment.name) &&
      attachment.name.toLowerCase().replace(/\s+/g, '').startsWith(needle),
  );
}

/**
 * `prompt` as it is sent: each picture the message carries as `Image N`, and does not link
 * already, linked at its end by that name (`[Image 1](<path>)`). The message itself then says
 * which file each name is, whatever daemon reads it, and the transcript shows the names, never
 * the files' own.
 */
export function withPictureLinks(prompt: string, attachments: readonly Attachment[]): string {
  const links = attachments
    .filter(
      (attachment) =>
        isPicture(attachment.mediaType) &&
        IMAGE_NAME.test(attachment.name) &&
        !linksContent(prompt, attachment.path),
    )
    .map((attachment) => attachmentLink(attachment.name, attachment.path));
  if (!links.length) return prompt;
  const text = prompt.trimEnd();
  return `${text}${text ? '\n\n' : ''}${links.join(' ')}`;
}

/**
 * `text` without the links `withPictureLinks` added to it for `attachments`: the text the
 * composer holds, read back from a draft saved with its pictures linked. Text that does not
 * end in exactly those links comes back as it is.
 */
export function withoutPictureLinks(text: string, attachments: readonly Attachment[]): string {
  const block = text.lastIndexOf('\n\n');
  const candidates = block < 0 ? [''] : ['', text.slice(0, block)];
  for (const base of candidates.reverse()) {
    if (base !== text && withPictureLinks(base, attachments) === text) return base;
  }
  return text;
}
