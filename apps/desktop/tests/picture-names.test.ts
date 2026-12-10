import { expect, it } from 'vitest';
import { matchImages, nextImageName, withPictureLinks } from '../src/pictureNames';
import type { Attachment } from '../src/types';

const picture = (name: string, path = `/a/${name}.png`): Attachment => ({
  path,
  name,
  mediaType: 'image/png',
});

it('names the next picture one past the highest Image N, never reusing one', () => {
  expect(nextImageName([])).toBe('Image 1');
  expect(nextImageName([picture('Image 1'), picture('notes.txt')])).toBe('Image 2');
  // Image 1 was taken out: the next is still past Image 3.
  expect(nextImageName([picture('Image 3'), picture('Image 2')])).toBe('Image 4');
  expect(nextImageName([picture('Image 2 copy'), picture('My Image 7')])).toBe('Image 1');
});

it('matches pictures by their Image N, with or without the space, in any case', () => {
  const attachments = [
    picture('Image 1'),
    picture('Image 12'),
    picture('Image 2'),
    picture('shot.png'),
    { path: '/a/Image 5.pdf', name: 'Image 5', mediaType: 'application/pdf' },
  ];
  const names = (query: string) => matchImages(attachments, query).map((image) => image.name);
  expect(names('')).toEqual(['Image 1', 'Image 12', 'Image 2']);
  expect(names('image1')).toEqual(['Image 1', 'Image 12']);
  expect(names('Image 2')).toEqual(['Image 2']);
  expect(names('IMAGE')).toEqual(['Image 1', 'Image 12', 'Image 2']);
  expect(names('img')).toEqual([]);
  expect(names('Image 5')).toEqual([]);
});

const ONE = `/h/attachments/${'1'.repeat(64)}.png`;
const TWO = `/h/attachments/${'2'.repeat(64)}.png`;

it('links each named picture by its name as the message is sent, so any daemon can read it', () => {
  const attachments = [
    picture('Image 1', ONE),
    picture('Image 2', TWO),
    { path: '/a/notes.txt', name: 'notes.txt', mediaType: 'text/plain' },
  ];
  expect(withPictureLinks('Compare Image 2 with Image 1 ', attachments)).toBe(
    `Compare Image 2 with Image 1\n\n[Image 1](<${ONE}>) [Image 2](<${TWO}>)`,
  );
  // A picture alone sends its link alone; one the text links already is not linked twice.
  expect(withPictureLinks('', attachments.slice(0, 1))).toBe(`[Image 1](<${ONE}>)`);
  expect(withPictureLinks(`See [Image 1](<${ONE}>)`, attachments.slice(0, 1))).toBe(
    `See [Image 1](<${ONE}>)`,
  );
  expect(withPictureLinks('Just text', [attachments[2]])).toBe('Just text');
});

it('links a picture saved on a Windows share with forward slashes, once', () => {
  const unc = `\\\\host\\share\\attachments\\${'a'.repeat(64)}.png`;
  const picture = { name: 'Image 1', path: unc, mediaType: 'image/png' } as Attachment;
  const sent = withPictureLinks('look', [picture]);
  expect(sent).toBe(`look\n\n[Image 1](<//host/share/attachments/${'a'.repeat(64)}.png>)`);
  expect(withPictureLinks(sent, [picture])).toBe(sent);
});
