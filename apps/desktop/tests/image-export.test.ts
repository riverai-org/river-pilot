// @vitest-environment jsdom
import { Buffer } from 'node:buffer';
import { expect, it, vi } from 'vitest';
import { fileName, imageExtension, imageFile, svgSize } from '../src/imageExport';

it('decodes the bytes and type of a base64 image', async () => {
  const file = await imageFile('data:image/PNG;base64,iVBORw0KGgo=');
  expect(file.type).toBe('image/png');
  expect([...file.bytes]).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
});

it('decodes a percent-encoded SVG, as a rendered diagram is shown', async () => {
  const svg =
    '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="5"><text>é #</text></svg>';
  const file = await imageFile(`data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`);
  expect(file.type).toBe('image/svg+xml');
  expect(new TextDecoder().decode(file.bytes)).toBe(svg);
});

it('refuses an image the window has not loaded', async () => {
  await expect(imageFile('https://example.com/a.png')).rejects.toThrow();
});

/**
 * Runs `test` with `Uint8Array.fromBase64` set to `decoder`, or removed for
 * `undefined`, whichever the runtime has: Node has it from version 25.
 */
async function withNativeDecoder(
  decoder: ((text: string) => Uint8Array) | undefined,
  test: () => Promise<void>,
) {
  const saved = Object.getOwnPropertyDescriptor(Uint8Array, 'fromBase64');
  if (decoder)
    Object.defineProperty(Uint8Array, 'fromBase64', {
      value: decoder,
      configurable: true,
      writable: true,
    });
  else delete (Uint8Array as { fromBase64?: unknown }).fromBase64;
  try {
    await test();
  } finally {
    if (saved) Object.defineProperty(Uint8Array, 'fromBase64', saved);
    else delete (Uint8Array as { fromBase64?: unknown }).fromBase64;
  }
}

it('decodes an image larger than one chunk without the native decoder', async () => {
  await withNativeDecoder(undefined, async () => {
    // Two whole 1 Mi-character chunks and a partial third.
    const original = new Uint8Array(1_700_000);
    for (let i = 0; i < original.length; i++) original[i] = (i * 7) % 256;
    const file = await imageFile(
      `data:image/png;base64,${Buffer.from(original).toString('base64')}`,
    );
    expect(Buffer.from(file.bytes).equals(Buffer.from(original))).toBe(true);
  });
});

it('decodes with the native decoder where the runtime has one', async () => {
  const decoded = new Uint8Array([1, 2, 3]);
  const decoder = vi.fn<(text: string) => Uint8Array>(() => decoded);
  await withNativeDecoder(decoder, async () => {
    const file = await imageFile('data:image/png;base64,AQID');
    expect(decoder).toHaveBeenCalledExactlyOnceWith('AQID');
    expect(file.bytes).toBe(decoded);
  });
});

it('names a saved image after its file or caption, with its own extension', () => {
  expect(fileName('latency.png', 'png')).toBe('latency.png');
  expect(fileName('photo.jpeg', 'jpg')).toBe('photo.jpeg');
  expect(fileName('Decode latency', 'svg')).toBe('Decode latency.svg');
  expect(fileName('a/b: c?', 'png')).toBe('a-b- c-.png');
  expect(fileName('..hidden', 'png')).toBe('hidden.png');
  expect(fileName('  ', 'gif')).toBe('image.gif');
  expect(imageExtension('image/jpeg')).toBe('jpg');
  expect(imageExtension('image/x-unknown')).toBe('png');
});

it('reads an SVG size from its attributes, or else its viewBox', () => {
  expect(svgSize('<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"/>')).toEqual({
    width: 40,
    height: 20,
  });
  expect(svgSize('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 150"/>')).toEqual({
    width: 300,
    height: 150,
  });
  expect(svgSize('<svg xmlns="http://www.w3.org/2000/svg"/>')).toBeUndefined();
});

it('reads an SVG size in absolute units, and falls back to its viewBox for relative ones', () => {
  const svg = (attributes: string) => `<svg xmlns="http://www.w3.org/2000/svg" ${attributes}/>`;
  expect(svgSize(svg('width="2in" height="1in" viewBox="0 0 192 96"'))).toEqual({
    width: 192,
    height: 96,
  });
  expect(svgSize(svg('width="72pt" height="36pt"'))).toEqual({ width: 96, height: 48 });
  expect(svgSize(svg('width="100%" height="100%" viewBox="0 0 300 150"'))).toEqual({
    width: 300,
    height: 150,
  });
  expect(svgSize(svg('width="600" height="50%" viewBox="0 0 300 150"'))).toEqual({
    width: 600,
    height: 300,
  });
  expect(svgSize(svg('width="10em" height="5em"'))).toBeUndefined();
});
