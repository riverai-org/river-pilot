/**
 * What Sortie's two displays share: their clock, their label face, and the
 * small sums both draw with.
 */

/** The displays' clock: eleven steps a second, the beat such consoles are cut to. */
export const FRAME_MS = 90;
export const LABEL_FACE =
  "'Sortie Label', 'Helvetica Neue', Helvetica, Arial, system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', 'Ubuntu Sans', Ubuntu, Cantarell, 'Noto Sans', 'Liberation Sans', sans-serif";

/** A number from nought to one that is the same each time for the same `seed`: a frame's own chance. */
export function chance(seed: number) {
  const x = Math.sin(seed * 127.1 + 311.7) * 43758.5453;
  return x - Math.floor(x);
}

/** `color` with nothing of it showing: a gradient that fades to `transparent` fades through black. */
export function clear(color: string) {
  const hex = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(color);
  if (!hex) return 'transparent';
  return `rgba(${parseInt(hex[1], 16)}, ${parseInt(hex[2], 16)}, ${parseInt(hex[3], 16)}, 0)`;
}

/**
 * Which of a figure's seven strokes are lit, each named a to g: top, upper
 * right, lower right, bottom, lower left, upper left, middle.
 */
const STROKES: Record<string, string> = {
  '0': 'abcdef',
  '1': 'bc',
  '2': 'abdeg',
  '3': 'abcdg',
  '4': 'bcfg',
  '5': 'acdfg',
  '6': 'acdefg',
  '7': 'abc',
  '8': 'abcdefg',
  '9': 'abcdfg',
  '-': 'g',
  '+': 'g',
};

/**
 * Figures as a seven-stroke readout shows them, leaning a little, the unlit
 * strokes just visible. Draws `text` with its top left at `x`, `y`, `high`
 * tall, and answers how wide it came to.
 */
export function readout(
  ctx: CanvasRenderingContext2D,
  text: string,
  x: number,
  y: number,
  high: number,
  color: string,
  bright = 1,
) {
  const wide = high * 0.5;
  const thick = Math.max(1.5, high * 0.12);
  const gap = high * 0.2;
  const half = high / 2;
  ctx.save();
  ctx.translate(x + high * 0.12, y);
  ctx.transform(1, 0, -0.12, 1, 0, 0);
  ctx.fillStyle = color;
  let at = 0;
  for (const figure of text) {
    const lit = STROKES[figure] ?? '';
    const strokes: [string, number, number, number, number][] = [
      ['a', thick * 0.6, 0, wide - thick * 1.2, thick],
      ['b', wide - thick, thick * 0.6, thick, half - thick * 0.9],
      ['c', wide - thick, half + thick * 0.3, thick, half - thick * 0.9],
      ['d', thick * 0.6, high - thick, wide - thick * 1.2, thick],
      ['e', 0, half + thick * 0.3, thick, half - thick * 0.9],
      ['f', 0, thick * 0.6, thick, half - thick * 0.9],
      ['g', thick * 0.6, half - thick / 2, wide - thick * 1.2, thick],
    ];
    for (const [name, sx, sy, sw, sh] of strokes) {
      ctx.globalAlpha = lit.includes(name) ? bright : 0.07;
      ctx.fillRect(at + sx, sy, sw, sh);
    }
    if (figure === '+') {
      ctx.globalAlpha = bright;
      ctx.fillRect(at + wide / 2 - thick / 2, half - high * 0.2, thick, high * 0.4);
    }
    at += wide + gap;
  }
  ctx.restore();
  ctx.globalAlpha = 1;
  return at;
}
