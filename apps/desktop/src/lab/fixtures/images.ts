/** Pictures for the `images` scene, drawn here so the lab holds no image files. */

const picture = (svg: string) => `data:image/svg+xml;base64,${btoa(svg)}`;

const COLUMNS = 5;
const ROWS = 3;
const TILE = { width: 380, height: 240 };

/** A comparison sheet as an agent posts one: fifteen shots side by side, each with a small caption. */
function sheet() {
  const tiles = [...Array(COLUMNS * ROWS).keys()].map((index) => {
    const x = (index % COLUMNS) * TILE.width;
    const y = Math.floor(index / COLUMNS) * TILE.height;
    return [
      `<rect x="${x + 6}" y="${y + 6}" width="${TILE.width - 12}" height="${TILE.height - 40}" fill="hsl(${index * 24} 45% 42%)"/>`,
      `<circle cx="${x + 60 + index * 12}" cy="${y + 90}" r="34" fill="hsl(${index * 24 + 180} 60% 70%)"/>`,
      `<text x="${x + 8}" y="${y + TILE.height - 16}">build ${index + 1}: tide gauge ${4100 + index * 7}, ${index % 2 ? 'after' : 'before'} the rounding fix</text>`,
    ].join('');
  });
  const width = COLUMNS * TILE.width;
  const height = ROWS * TILE.height;
  return picture(
    `<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="0 0 ${width} ${height}" font-family="sans-serif" font-size="10"><rect width="100%" height="100%" fill="#fff"/>${tiles.join('')}</svg>`,
  );
}

const icon = picture(
  '<svg xmlns="http://www.w3.org/2000/svg" width="160" height="96" viewBox="0 0 160 96"><rect width="160" height="96" rx="12" fill="#1f6feb"/><path d="M16 64 q24 -40 48 0 t48 0 t48 0" fill="none" stroke="#fff" stroke-width="6"/></svg>',
);

/** Two frames, a white square that jumps from side to side. */
const blinking =
  'data:image/gif;base64,R0lGODlhIAAQAPABAB9v6////yH5BAAoAAAAIf8LTkVUU0NBUEUyLjADAQAAACwAAAAAIAAQAAACKISPqcvtH6Kc8TWKg2WZ7tVNnxJKY1JW55Fqq9G+cCoDsXy/ec33ZwEAIfkEACgAAAAsAAAAACAAEAAAAiiEj6nL7Q9RmLTOuKwOWG3bJV8VSuNVGiearlwKuHC8zjJ8t/XM90YBADs=';

/** A reply with a sheet far wider than its pane, a picture smaller than it, and an animation. */
export const imagesReply = [
  'The same fifteen stations before and after the fix. The captions are small on purpose:',
  '',
  `![Station comparison sheet](${sheet()})`,
  '',
  'The mark each station draws, at its own size:',
  '',
  `![Station mark](${icon})`,
  '',
  'And the gauge blinking while it reads:',
  '',
  `![Blinking gauge](${blinking})`,
].join('\n');
