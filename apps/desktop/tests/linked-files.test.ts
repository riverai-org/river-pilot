import { invoke } from '@tauri-apps/api/core';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { attachmentMediaType } from '../src/attachmentPreviews';
import { saveAttachment } from '../src/attachments';
import { findLinkedFile, mediaTypeOf } from '../src/linkedFiles';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }));
vi.mock('../src/attachments', () => ({ saveAttachment: vi.fn() }));
vi.mock('../src/hosts', () => ({
  fileHost: (thread: { host?: string }) => thread.host,
  fileHosts: () => [undefined, 'vm'],
}));

const hash = 'a'.repeat(64);
const mac = `/Users/v/Library/Application Support/river-pilot/attachments/${hash}.png`;
const vm = `/home/v/.local/share/river-pilot/attachments/${hash}.png`;
const notes = `/home/v/.local/share/river-pilot/attachments/${'b'.repeat(64)}.txt`;
const pixel = 'data:image/png;base64,AQID';
/** A picture saved without an extension, as one dropped under a bare name is. */
const bare = `/home/v/.local/share/river-pilot/attachments/${'c'.repeat(64)}`;
const link = (label: string, ...targets: string[]) => ({ label, targets });

/**
 * Hosts that hold `files`, by host then path, answering the way `read_image`
 * and `classify_path` do; `read_image` tells a picture by its bytes, here by
 * `pictures`. A host in `failing` fails every request.
 */
function hosts(
  files: Record<string, string[]>,
  pictures: string[] = [mac, vm, bare],
  failing: string[] = [],
) {
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    const { path, host = '' } = args as { path: string; host?: string };
    if (failing.includes(host)) throw new Error('permission denied');
    const there = files[host]?.includes(path);
    if (command === 'read_image') {
      if (!there || !pictures.includes(path)) throw new Error(`no picture at ${path}`);
      return { url: pixel };
    }
    if (command === 'classify_path') return { path, kind: there ? 'file' : 'missing' };
    throw new Error(`unexpected ${command}`);
  });
}

afterEach(() => vi.resetAllMocks());

describe('files a message links', () => {
  it("finds a picture on the thread's host, with the picture read", async () => {
    hosts({ '': [mac] });
    expect(await findLinkedFile(link('shot.png', mac), { id: 't' })).toEqual({
      file: { path: mac, name: 'shot.png', mediaType: 'image/png' },
      preview: pixel,
    });
    expect(saveAttachment).not.toHaveBeenCalled();
  });

  it('finds any other file there by its extension', async () => {
    hosts({ vm: [notes] });
    expect(await findLinkedFile(link('notes.txt', notes), { id: 't', host: 'vm' })).toEqual({
      file: { path: notes, name: 'notes.txt', mediaType: 'text/plain' },
    });
  });

  it("copies a picture from another host to the thread's", async () => {
    hosts({ vm: [vm] });
    vi.mocked(saveAttachment).mockImplementation(async (file) => ({
      path: mac,
      name: file.name,
      mediaType: file.type,
    }));
    expect(await findLinkedFile(link('shot.png', vm), { id: 't' })).toEqual({
      file: { path: mac, name: 'shot.png', mediaType: 'image/png' },
      preview: pixel,
    });
    const [copy, thread] = vi.mocked(saveAttachment).mock.calls[0];
    expect(thread).toEqual({ id: 't' });
    expect([...new Uint8Array(await copy.arrayBuffer())]).toEqual([1, 2, 3]);
  });

  it('reports a file it finds nowhere it may take it from', async () => {
    // Another host's file that is not a picture is not copied.
    hosts({ vm: [notes] });
    await expect(findLinkedFile(link('notes.txt', notes), { id: 't' })).rejects.toThrow(
      /notes\.txt is not on this thread's host/,
    );
    hosts({});
    await expect(findLinkedFile(link('shot.png', mac), { id: 't' })).rejects.toThrow(/shot\.png/);
    expect(saveAttachment).not.toHaveBeenCalled();
  });

  it('tells a picture by its bytes, whatever its name ends in', async () => {
    hosts({ '': [bare] });
    expect(await findLinkedFile(link('shot', bare), { id: 't' })).toEqual({
      file: { path: bare, name: 'shot', mediaType: 'image/png' },
      preview: pixel,
    });
    // A file named for another kind is not read as a picture.
    vi.mocked(invoke).mockClear();
    hosts({ '': [notes] });
    await findLinkedFile(link('notes.txt', notes), { id: 't' });
    expect(vi.mocked(invoke).mock.calls.map(([command]) => command)).toEqual(['classify_path']);
  });

  it("looks on other hosts when the thread's host fails, and reports why when none has it", async () => {
    hosts({ vm: [vm] }, undefined, ['']);
    vi.mocked(saveAttachment).mockImplementation(async (file) => ({
      path: mac,
      name: file.name,
      mediaType: file.type,
    }));
    expect((await findLinkedFile(link('shot.png', vm), { id: 't' })).file.path).toBe(mac);
    hosts({}, undefined, ['']);
    await expect(findLinkedFile(link('shot.png', vm), { id: 't' })).rejects.toThrow(
      /shot\.png could not be attached: Error: permission denied/,
    );
  });

  it('finds a file by any path the message links it by, here or on another host', async () => {
    const gone = mac.replace(/\.png$/, '.PNG');
    hosts({ '': [mac] });
    expect((await findLinkedFile(link('shot.PNG', gone, mac), { id: 't' })).file).toEqual({
      path: mac,
      name: 'shot.PNG',
      mediaType: 'image/png',
    });
    hosts({ vm: [vm] });
    vi.mocked(saveAttachment).mockImplementation(async (file) => ({
      path: mac,
      name: file.name,
      mediaType: file.type,
    }));
    expect((await findLinkedFile(link('shot.png', gone, vm), { id: 't' })).file.path).toBe(mac);
  });

  it('asks the host once for a file two edits link at the same time', async () => {
    hosts({ '': [mac] });
    const [first, second] = await Promise.all([
      findLinkedFile(link('shot.png', mac), { id: 't' }),
      findLinkedFile(link('shot.png', mac), { id: 't' }),
    ]);
    expect(second).toBe(first);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it('reads a media type from the extension, whatever its case, ignoring Object.prototype keys', () => {
    expect(mediaTypeOf(`/a/attachments/${hash}.JPG`)).toBe('image/jpeg');
    expect(mediaTypeOf(`/a/attachments/${hash}`)).toBe('application/octet-stream');
    expect(mediaTypeOf(`C:\\Users\\dev.box\\attachments\\${hash}.WEBP`)).toBe('image/webp');
    expect(mediaTypeOf(`C:\\Users\\dev.box\\attachments\\${hash}`)).toBe(
      'application/octet-stream',
    );
    expect(mediaTypeOf('notes.constructor')).toBe('application/octet-stream');
    expect(mediaTypeOf('notes.__proto__')).toBe('application/octet-stream');
    expect(mediaTypeOf('notes.toString')).toBe('application/octet-stream');
    expect(attachmentMediaType({ name: 'notes.constructor', type: '' })).toBe(
      'application/octet-stream',
    );
    expect(attachmentMediaType({ name: 'notes.__proto__', type: '' })).toBe(
      'application/octet-stream',
    );
    expect(attachmentMediaType({ name: 'x.bin', type: 'constructor' })).toBe('constructor');
  });
});
