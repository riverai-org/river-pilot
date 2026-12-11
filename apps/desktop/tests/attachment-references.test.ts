import type { Element } from 'hast';
import { describe, expect, it } from 'vitest';
import {
  attachmentLink,
  canonicalLinks,
  linksContent,
  linksFile,
  newlyLinked,
  relinkFiles,
  shelf,
  shelve,
  shelved as shelvedFile,
  attachmentLinks,
  referenceLabel,
  retarget,
  sameContent,
  settle,
  settleUpload,
  uploadTarget,
  withoutUploads,
  withSettledUploads,
} from '../src/attachmentReferences';
import { fileReference } from '../src/fileReference';
import { classifyLink } from '../src/linkClassifier';
import { parseMarkdownTree } from '../src/markdownTree';
import { applyShownEdit, chipText, composerText } from '../src/threadMentions';
import { isWindowsAbsolutePath } from '../src/workspace';

const saved = (hash: string, extension = '.png') =>
  `/Users/v/Library/Application Support/river-pilot/attachments/${hash.repeat(64 / hash.length)}${extension}`;
const screen = saved('a');
const notes = saved('b', '.txt');

describe('attachment references', () => {
  it('reads links to saved files and uploads, and nothing else', () => {
    const text = `See ${attachmentLink('screen.png', screen)} and ${attachmentLink('log', uploadTarget('u1'))}, [docs](/tmp/attachments/readme.md) [@x](thread:x) [y](https://example.com/attachments/${'c'.repeat(64)})`;
    expect(attachmentLinks(text).map(({ label, target }) => [label, target])).toEqual([
      ['screen.png', screen],
      ['log', 'upload:u1'],
    ]);
    // A path without spaces may be written bare.
    expect(attachmentLinks(`[a.png](/data/attachments/${'d'.repeat(64)}.png)`)).toHaveLength(1);
  });

  it('writes a label without brackets or line breaks', () => {
    expect(attachmentLink('shot [1]\n.png', screen)).toBe(`[shot 1 .png](<${screen}>)`);
    expect(attachmentLink(' ', screen)).toBe(`[file](<${screen}>)`);
  });

  it('numbers a name another file in the message already has', () => {
    const text = `${attachmentLink('image.png', screen)} ${attachmentLink('image 2.png', uploadTarget('u'))}`;
    expect(referenceLabel('image.png', text)).toBe('image 3.png');
    expect(referenceLabel('notes', `${attachmentLink('notes', notes)}`)).toBe('notes 2');
    expect(referenceLabel('other.png', text)).toBe('other.png');
  });

  it('points an upload at the saved file, or drops it with its space', () => {
    const upload = uploadTarget('u1');
    const text = `Look at ${attachmentLink('screen.png', upload)} now`;
    const caret = text.length;
    const landed = retarget(text, upload, screen, caret);
    expect(landed.text).toBe(`Look at ${attachmentLink('screen.png', screen)} now`);
    expect(landed.caret).toBe(landed.text.length);
    expect(retarget(text, upload, undefined, caret)).toEqual({
      text: 'Look at now',
      caret: 'Look at now'.length,
    });
    // A caret inside the link moves to its end.
    expect(retarget(text, upload, undefined, 12).caret).toBe('Look at '.length);
    expect(retarget(`${attachmentLink('a', upload)}`, upload).text).toBe('');
  });

  it('links the same file pasted twice the same way, wherever and whenever it lands', () => {
    const file = { path: screen, name: 'image.png' };
    const copy = uploadTarget('copy');
    const same = (between: string) =>
      `${attachmentLink('image.png', screen)}${between}${attachmentLink('image.png', screen)}`;
    // After the first landed.
    const after = `${attachmentLink('image.png', screen)} again ${attachmentLink('image 2.png', copy)}`;
    expect(settle(after, 'copy', file, after.length)).toEqual({
      text: same(' again '),
      caret: same(' again ').length,
    });
    // Pasted before the first in the text: the first keeps its name.
    const before = `${attachmentLink('image 2.png', copy)} then ${attachmentLink('image.png', screen)}`;
    expect(settle(before, 'copy', file).text).toBe(same(' then '));
    // The copy landed before the original: both read as the file's own name.
    const original = uploadTarget('original');
    const early = `${attachmentLink('image.png', original)} again ${attachmentLink('image 2.png', screen)}`;
    expect(settle(early, 'original', file).text).toBe(same(' again '));
    // Numbered apart from another file, the file keeps the name its first link has.
    const other = attachmentLink('image.png', notes);
    const numbered = `${other} ${attachmentLink('image 2.png', screen)} ${attachmentLink('image 3.png', copy)}`;
    expect(settle(numbered, 'copy', file).text).toBe(
      `${other} ${attachmentLink('image 2.png', screen)} ${attachmentLink('image 2.png', screen)}`,
    );
    // The same bytes under another name are the one file the tray shows.
    const renamed = `${attachmentLink('a.png', screen)} ${attachmentLink('b.png', copy)}`;
    expect(settle(renamed, 'copy', { path: screen, name: 'a.png' }).text).toBe(
      `${attachmentLink('a.png', screen)} ${attachmentLink('a.png', screen)}`,
    );
  });

  it('leaves other files, and a failed upload takes only its own link', () => {
    const copy = uploadTarget('copy');
    const text = `${attachmentLink('image.png', screen)} ${attachmentLink('image 2.png', copy)} ${attachmentLink('n', notes)}`;
    expect(settle(text, 'copy', undefined).text).toBe(
      `${attachmentLink('image.png', screen)} ${attachmentLink('n', notes)}`,
    );
    expect(settle(text, 'copy', { path: saved('c'), name: 'image.png' }).text).toBe(
      `${attachmentLink('image.png', screen)} ${attachmentLink('image 2.png', saved('c'))} ${attachmentLink('n', notes)}`,
    );
  });

  it('changes nothing for an upload whose link is gone, as after an undo', () => {
    const text = `${attachmentLink('a.png', screen)} ${attachmentLink('b.png', screen)}`;
    expect(settle(text, 'gone', { path: screen, name: 'a.png' }, 3)).toEqual({ text, caret: 3 });
    expect(settle(text, 'gone', undefined, 3)).toEqual({ text, caret: 3 });
  });

  it('tells the same content saved under another extension', () => {
    const hash = 'e'.repeat(64);
    const directory = '/Users/v/Library/Application Support/river-pilot/attachments';
    expect(sameContent(`${directory}/${hash}.png`, `${directory}/${hash}.PNG`)).toBe(true);
    expect(sameContent(`${directory}/${hash}.png`, `${directory}/${hash}`)).toBe(true);
    expect(sameContent(`${directory}/${hash}.png`, `${directory}/${'f'.repeat(64)}.png`)).toBe(
      false,
    );
    // Another host saves the same bytes under its own folder.
    expect(sameContent(`/elsewhere/attachments/${hash}.png`, `${directory}/${hash}.png`)).toBe(
      true,
    );
    expect(sameContent('/attachments/a.png', '/attachments/a.jpg')).toBe(false);
  });

  it('removes every link to a file the user took out', () => {
    const link = attachmentLink('screen.png', screen);
    expect(retarget(`${link} then ${link} and ${attachmentLink('n', notes)}`, screen).text).toBe(
      `then and ${attachmentLink('n', notes)}`,
    );
  });

  it('sends no link to an upload that never landed', () => {
    const text = `${attachmentLink('a.png', uploadTarget('lost'))} Fix ${attachmentLink('b.png', screen)}`;
    expect(withoutUploads(text)).toBe(`Fix ${attachmentLink('b.png', screen)}`);
  });

  it('settles earlier composer states the way a landed upload settled the draft', () => {
    const first = uploadTarget('settle-1');
    const second = uploadTarget('settle-2');
    const text = `A ${attachmentLink('one.png', first)} B ${attachmentLink('two.png', second)} C`;
    settleUpload('settle-1', { path: screen, name: 'one.png' });
    settleUpload('settle-2', undefined);
    const draft = retarget(retarget(text, first, screen).text, second).text;
    const settled = withSettledUploads(text, text.length);
    expect(settled).toEqual({ text: draft, caret: draft.length });
    expect(withSettledUploads('plain', 3)).toEqual({ text: 'plain', caret: 3 });
  });
});

describe('attachment chips', () => {
  const link = attachmentLink('screen.png', screen);
  const thread = '[@Chief](thread:af83e517)';
  const text = `Is ${link} like ${thread}?`;

  it('shows each attachment link as its label, beside thread chips', () => {
    const view = composerText(text);
    expect(view.shown).toBe(`Is ${chipText('screen.png', true)} like @Chief?`);
    expect(view.mentions.map(({ id, attachment, label }) => ({ id, attachment, label }))).toEqual([
      { id: screen, attachment: true, label: 'screen.png' },
      { id: 'af83e517', attachment: undefined, label: '@Chief' },
    ]);
  });

  it('removes the whole link when part of its chip is deleted', () => {
    const cut = `Is ${chipText('screen.png', true).slice(0, -1)}`;
    const edit = applyShownEdit(text, `${cut} like @Chief?`, cut.length);
    expect(edit.text).toBe(`Is  like ${thread}?`);
  });
});

describe('files follow their links', () => {
  const file = (path: string, name = 'image.png') => ({ path, name, mediaType: 'image/png' });
  const a = file(screen);
  const b = file(notes, 'notes.txt');
  const linkA = attachmentLink('image.png', screen);
  const linkB = attachmentLink('notes.txt', notes);
  const shelfOf = (...files: ReturnType<typeof file>[]) => {
    const shelved = new Map();
    for (const held of files) shelve(shelved, held);
    return shelved;
  };

  it('takes a file out with its last link, and keeps it while another link stays', () => {
    const files = [a, b];
    const shelved = new Map();
    expect(relinkFiles(files, `${linkA} and ${linkB}`, ` and ${linkB}`, shelved)).toEqual([b]);
    expect(shelvedFile(shelved, screen)).toBe(a);
    expect(relinkFiles(files, `${linkA} ${linkA} ${linkB}`, `${linkA} ${linkB}`)).toBe(files);
  });

  it('brings a file back when an edit links it again from the shelf', () => {
    expect(relinkFiles([b], linkB, `${linkB} ${linkA}`, shelfOf(a))).toEqual([b, a]);
    // A link to a file this message never had attaches nothing.
    expect(relinkFiles([b], linkB, `${linkB} ${linkA}`, new Map())).toEqual([b]);
  });

  it('counts a link to the same bytes under another extension as the file', () => {
    const upper = screen.replace(/\.png$/, '.PNG');
    const linkUpper = attachmentLink('image.PNG', upper);
    // The file stays while a link to its content does, and goes with the last.
    expect(relinkFiles([a], `${linkA} ${linkUpper}`, linkUpper)).toEqual([a]);
    expect(relinkFiles([a], `${linkA} ${linkUpper}`, '', new Map())).toEqual([]);
    // A shelved copy does not come back beside the file that holds its content.
    expect(relinkFiles([a], linkA, `${linkA} ${linkUpper}`, shelfOf(file(upper)))).toEqual([a]);
  });

  it('leaves files the edit did not touch, linked or not', () => {
    const files = [a, b];
    // A draft from before links: its files have no link to lose.
    expect(relinkFiles(files, 'Look', 'Look here')).toBe(files);
    expect(relinkFiles(files, linkB, `${linkB}!`)).toBe(files);
    // A link to an upload under way is no file yet.
    const upload = attachmentLink('c.png', uploadTarget('c'));
    expect(relinkFiles(files, `${upload} ${linkB}`, linkB)).toBe(files);
  });

  it('keeps the newest files on a shelf, a file shelved again counting as new', () => {
    const shelved = new Map();
    const many = Array.from({ length: 70 }, (_, index) =>
      file(saved(index.toString(16).padStart(2, '0'))),
    );
    shelve(shelved, many[0]);
    for (const held of many.slice(1, 64)) shelve(shelved, held);
    // Shelved again just now, the first is the newest, and the next is let go instead.
    shelve(shelved, many[0]);
    shelve(shelved, many[64]);
    expect(shelvedFile(shelved, many[0].path)).toBe(many[0]);
    expect(shelvedFile(shelved, many[1].path)).toBeUndefined();
    expect(shelved.size).toBe(64);
  });

  it('keeps each thread its own shelf', () => {
    shelve(shelf('thread-a'), a);
    expect(shelvedFile(shelf('thread-a'), screen)).toBe(a);
    expect(shelvedFile(shelf('thread-b'), screen)).toBeUndefined();
  });

  it('tells whether a message still links an upload or its file', () => {
    const upload = attachmentLink('c.png', uploadTarget('c'));
    expect(linksFile(upload, 'c', screen)).toBe(true);
    expect(linksFile(linkA, 'c', screen)).toBe(true);
    expect(linksFile(linkA, 'c', screen.replace(/\.png$/, '.PNG'))).toBe(true);
    expect(linksFile(linkB, 'c', screen)).toBe(false);
  });

  it('counts the same bytes saved on another host as the file', () => {
    const there = `/home/v/.local/share/river-pilot/attachments/${'a'.repeat(64)}.png`;
    expect(sameContent(screen, there)).toBe(true);
    expect(linksContent(attachmentLink('image.png', there), screen)).toBe(true);
    expect(relinkFiles([a], linkA, attachmentLink('image.png', there))).toEqual([a]);
  });
});

describe('files a pasted message links', () => {
  const file = (path: string, name = 'image.png') => ({ path, name, mediaType: 'image/png' });
  const linkA = attachmentLink('image.png', screen);
  const linkB = attachmentLink('notes.txt', notes);

  it('names each file an edit newly links that the message does not hold, once', () => {
    const pasted = `Look at ${linkA} and ${linkB}, ${linkA} again`;
    expect(newlyLinked([], '', pasted)).toEqual([
      { label: 'image.png', targets: [screen] },
      { label: 'notes.txt', targets: [notes] },
    ]);
    // A file the message holds, or the edit linked before, is not asked for.
    expect(newlyLinked([file(screen)], '', pasted).map((linked) => linked.targets)).toEqual([
      [notes],
    ]);
    expect(newlyLinked([], linkB, pasted).map((linked) => linked.targets)).toEqual([[screen]]);
    // An upload is no saved file yet, and an edit that changed nothing names none.
    expect(newlyLinked([], '', attachmentLink('c.png', uploadTarget('c')))).toEqual([]);
    expect(newlyLinked([], pasted, pasted)).toEqual([]);
  });

  it('names every path a message links one file by, so any of them may be found', () => {
    const upper = screen.replace(/\.png$/, '.PNG');
    const there = `/home/v/.local/share/river-pilot/attachments/${'a'.repeat(64)}.png`;
    const pasted = `${attachmentLink('shot.PNG', upper)} ${linkA} ${attachmentLink('x', there)} ${linkA}`;
    expect(newlyLinked([], '', pasted)).toEqual([
      { label: 'shot.PNG', targets: [upper, screen, there] },
    ]);
  });

  it('points each link at the file the message carries with its content', () => {
    const here = `/home/v/.local/share/river-pilot/attachments/${'a'.repeat(64)}.png`;
    const text = `Look at ${linkA} and ${linkB}`;
    expect(canonicalLinks(text, [file(here), file(notes, 'notes.txt')])).toBe(
      `Look at ${attachmentLink('image.png', here)} and ${linkB}`,
    );
    // A link to a file the message does not carry stays as written.
    expect(canonicalLinks(text, [])).toBe(text);
  });

  it('supports Windows drive and UNC attachment paths and normalizes Markdown links to forward slashes', () => {
    const hash = 'a'.repeat(64);
    const winNative = `C:\\Users\\_dev\\.river-pilot\\attachments\\${hash}.png`;
    const winSlash = `C:/Users/_dev/.river-pilot/attachments/${hash}.png`;
    const unc = `\\\\fileserver\\share\\attachments\\${hash}.png`;
    const uncSlash = `//fileserver/share/attachments/${hash}.png`;

    // attachmentLink normalizes both drive-letter and UNC backslashes to forward slashes
    // so CommonMark never unescapes `\_`, `\.`, or leading `\\`, while parsing both forms.
    expect(attachmentLink('shot.png', winNative)).toBe(`[shot.png](<${winSlash}>)`);
    expect(attachmentLink('shot.png', unc)).toBe(`[shot.png](<${uncSlash}>)`);
    expect(attachmentLinks(`[shot.png](<${winNative}>)`).map((l) => l.target)).toEqual([winNative]);
    expect(attachmentLinks(`[shot.png](<${winSlash}>)`).map((l) => l.target)).toEqual([winSlash]);
    expect(attachmentLinks(`[shot.png](<${unc}>)`).map((l) => l.target)).toEqual([unc]);
    expect(attachmentLinks(`[shot.png](<${uncSlash}>)`).map((l) => l.target)).toEqual([uncSlash]);

    // Round-trip both Windows drive and UNC links through the actual Markdown parser and fileReference.
    const extractHref = (markdown: string) => {
      const tree = parseMarkdownTree(markdown);
      const paragraph = tree.children[0] as Element;
      const anchor = paragraph.children[0] as Element;
      return String(anchor.properties.href);
    };
    const parsedWinHref = extractHref(attachmentLink('shot.png', winNative));
    expect(parsedWinHref).toBe(winSlash);
    expect(fileReference(parsedWinHref)).toEqual({ path: winSlash, location: undefined });
    expect(classifyLink(parsedWinHref)).toEqual({
      kind: 'file',
      reference: { path: winSlash, location: undefined },
    });

    const parsedUncHref = extractHref(attachmentLink('shot.png', unc));
    expect(parsedUncHref).toBe(uncSlash);
    expect(fileReference(parsedUncHref)).toEqual({ path: uncSlash, location: undefined });
    expect(classifyLink(parsedUncHref)).toEqual({
      kind: 'file',
      reference: { path: uncSlash, location: undefined },
    });
    expect(isWindowsAbsolutePath(parsedUncHref)).toBe(true);
    expect(sameContent(parsedUncHref, unc)).toBe(true);

    // Same bytes across Windows native, Windows forward-slash, UNC, and macOS paths.
    expect(sameContent(winNative, screen)).toBe(true);
    expect(sameContent(winNative, winSlash)).toBe(true);
    expect(sameContent(unc, screen)).toBe(true);
    expect(sameContent(uncSlash, screen)).toBe(true);

    // Composer renders Windows links as chips, settle deduplicates, and unlink/relink/canonicalLinks work.
    const view = composerText(`Check ${attachmentLink('shot.png', winNative)} please`);
    expect(view.shown).toBe(`Check ${chipText('shot.png', true)} please`);
    expect(view.mentions).toHaveLength(1);
    expect(view.mentions[0]).toMatchObject({ attachment: true, label: 'shot.png', id: winSlash });

    const duplicate = `${attachmentLink('shot.png', winNative)} and ${attachmentLink('shot 2.png', uploadTarget('u2'))}`;
    expect(settle(duplicate, 'u2', { path: winNative, name: 'shot.png' }).text).toBe(
      `${attachmentLink('shot.png', winNative)} and ${attachmentLink('shot.png', winNative)}`,
    );

    const legacy = `Look at [shot.png](<${winNative}>) here`;
    expect(canonicalLinks(legacy, [file(winNative, 'shot.png')])).toBe(
      `Look at [shot.png](<${winSlash}>) here`,
    );
    expect(canonicalLinks(`See [shot.png](<${unc}>)`, [file(unc, 'shot.png')])).toBe(
      `See [shot.png](<${uncSlash}>)`,
    );
    expect(relinkFiles([file(winNative, 'shot.png')], legacy, 'Look at here')).toEqual([]);
    expect(newlyLinked([], '', `Look at [shot.png](<${winNative}>)`)).toEqual([
      { label: 'shot.png', targets: [winNative] },
    ]);
    expect(retarget(legacy, winNative)).toEqual({
      text: 'Look at here',
      caret: 'Look at here'.length,
    });
    // POSIX filenames with literal backslashes in their extension remain recognized,
    // while nested backslash suffixes under Windows drive or UNC paths (both `\\` and `//`) are rejected.
    const posixBackslash = `/tmp/attachments/${hash}.a\\b`;
    expect(attachmentLinks(`[x](<${posixBackslash}>)`).map((l) => l.target)).toEqual([
      posixBackslash,
    ]);
    expect(sameContent(posixBackslash, screen)).toBe(true);
    for (const nested of [
      `\\\\fileserver\\share\\attachments\\${hash}.dir\\photo.png`,
      `//fileserver/share/attachments/${hash}.dir\\photo.png`,
      `C:/data/attachments/${hash}.dir\\photo.png`,
    ]) {
      const link = `[nested](<${nested}>)`;
      expect(attachmentLinks(link)).toEqual([]);
      expect(sameContent(nested, screen)).toBe(false);
    }
  });
});
