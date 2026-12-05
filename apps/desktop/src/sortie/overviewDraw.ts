import { FRAME_MS, LABEL_FACE, readout } from './draw';
import { fleetFeed, fleetNow, fleetReports, reportedAt, type FleetState } from './fleet';

/**
 * Sortie's Overview: the fleet as a globe, and the last minutes of its work
 * as a feed.
 *
 * The globe is the fleet now. Each warp is a ring round it, the list's first
 * warp nearest the pole, and each agent an arc of its warp's ring in the
 * colour of its state: yellow at work, orange while it waits on its own
 * agents, red while it waits on the user, pink where it failed,
 * green where it has finished and not been read, and faint where it rests.
 * The sphere inside is the Chief of Staff, lit while it works; a mark falls
 * from an arc to it each time that agent reports a step. The globe turns so
 * that every arc comes round to the front.
 *
 * The feed is the last three minutes, newest at the right. Above the line,
 * the agents in flight, one band to a warp; below it, the steps they
 * reported, as a rate. The scale beside it counts both, and the figures
 * beyond the scale are the totals now.
 *
 * Both are drawn on one canvas, eleven steps a second, from `fleet.ts`. The
 * drawing stops while the window is hidden or the canvas is off the page,
 * and holds still, redrawn once a second, for whoever asked for less motion.
 */

/** One turn of the globe. */
const TURN_MS = 60_000;
/** How much of the feed shows: three minutes of one-second notes. */
const SPAN = 180;
/** The reports of this many seconds make a rate. */
const RATE_OVER = 12;

/** The least whole scale that holds `most`, in steps a person counts in. */
function ceiling(most: number, least: number) {
  const want = Math.max(most, least);
  const unit = 10 ** Math.floor(Math.log10(want));
  for (const times of [1, 2, 5, 10]) if (unit * times >= want) return unit * times;
  return unit * 10;
}

export function drawOverview(canvas: HTMLCanvasElement): () => void {
  const ctx = canvas.getContext('2d');
  const near = document.createElement('canvas');
  const far = document.createElement('canvas');
  const nearCtx = near.getContext('2d');
  const farCtx = far.getContext('2d');
  if (!ctx || !nearCtx || !farCtx) return () => undefined;
  const root = document.documentElement;
  const still = matchMedia('(prefers-reduced-motion: reduce)');
  const started = performance.now();
  const scale = Math.min(devicePixelRatio || 1, 1.5);
  let timer = 0;
  let ended = false;
  let shown = true;
  const ink = {
    canvas: '#000',
    accent: '#f80',
    text: '#fff',
    warn: '#fd0',
    error: '#f46',
    hold: '#f43',
    ok: '#3e9',
    muted: '#cba',
    warps: [] as string[],
  };
  const readInk = () => {
    const style = getComputedStyle(root);
    const value = (name: string, otherwise: string) =>
      style.getPropertyValue(name).trim() || otherwise;
    ink.canvas = value('--canvas', ink.canvas);
    ink.accent = value('--accent', ink.accent);
    ink.text = value('--text', ink.text);
    ink.warn = value('--warning', ink.warn);
    ink.error = value('--error', ink.error);
    ink.hold = value('--needs-you', ink.hold);
    ink.ok = value('--unread', ink.ok);
    ink.muted = value('--muted', ink.muted);
    ink.warps = Array.from({ length: 14 }, (_, at) => value(`--warp-${at}`, ink.accent));
  };
  readInk();
  const mode = new MutationObserver(readInk);
  mode.observe(root, { attributeFilter: ['data-theme', 'data-palette', 'style'] });
  const seen = new IntersectionObserver(([entry]) => {
    shown = entry.isIntersecting;
  });
  seen.observe(canvas);

  // The picture answers the pointer: a warp under it, by its name beside the globe or its band in
  // the feed, stands out from the rest and says its figures, and a click keeps it standing out
  // until the next click. The warp under the pointer is found as the picture is drawn.
  let pointer: { x: number; y: number } | undefined;
  let hot: string | undefined;
  let kept: string | undefined;
  let soon = 0;
  const redraw = () => {
    window.cancelAnimationFrame(soon);
    soon = window.requestAnimationFrame(() => {
      if (!ended) draw(performance.now());
    });
  };
  // The globe is turned by hand: a drag across it spins it by as much as the drag is long, on top
  // of the turning it does by itself. Where it stood at the last drawing is where a drag may start.
  let globe: { x: number; y: number; r: number } | undefined;
  let turned = 0;
  let drag: { x: number; far: number; at: number } | undefined;
  // Let go while it is moving, it keeps turning and runs down over a second or so.
  let speed = 0;
  let coasting = 0;
  const coast = (last: number) => {
    coasting = window.requestAnimationFrame((now) => {
      if (ended || drag) return;
      const passed = Math.min(50, now - last);
      turned += speed * passed;
      speed *= Math.exp(-passed / 450);
      draw(now);
      if (Math.abs(speed) > 0.00004) coast(now);
      else speed = 0;
    });
  };
  /** Whether the last press was a drag, which is then not also a click. */
  let dragged = false;
  const onGlobe = () =>
    globe !== undefined &&
    pointer !== undefined &&
    Math.hypot(pointer.x - globe.x, pointer.y - globe.y) <= globe.r * 1.08;
  const point = () => {
    canvas.style.cursor = drag ? 'grabbing' : hot ? 'pointer' : onGlobe() ? 'grab' : '';
  };
  const moved = (event: PointerEvent) => {
    const edge = canvas.getBoundingClientRect();
    pointer = { x: event.clientX - edge.left, y: event.clientY - edge.top };
    if (drag && globe) {
      const by = event.clientX - drag.x;
      const passed = Math.max(1, event.timeStamp - drag.at);
      drag.x = event.clientX;
      drag.at = event.timeStamp;
      drag.far += Math.abs(by);
      // The near side goes the way the hand does.
      const turn = -by / globe.r;
      turned += turn;
      // How fast it is going, evened over the last few moves, in radians a millisecond.
      speed = speed * 0.6 + (turn / passed) * 0.4;
    }
    point();
    redraw();
  };
  const left0 = () => {
    if (drag) return;
    pointer = undefined;
    hot = undefined;
    canvas.style.cursor = '';
    redraw();
  };
  const pressed = (event: PointerEvent) => {
    dragged = false;
    const edge = canvas.getBoundingClientRect();
    pointer = { x: event.clientX - edge.left, y: event.clientY - edge.top };
    if (event.button !== 0 || hot || !onGlobe()) return;
    window.cancelAnimationFrame(coasting);
    speed = 0;
    drag = { x: event.clientX, far: 0, at: event.timeStamp };
    canvas.setPointerCapture(event.pointerId);
    point();
  };
  const released = (event: PointerEvent) => {
    if (!drag) return;
    dragged = drag.far > 4;
    // A hand that stopped before it let go has left the globe where it is.
    if (!dragged || event.timeStamp - drag.at > 80 || still.matches) speed = 0;
    drag = undefined;
    if (speed !== 0) coast(performance.now());
    if (canvas.hasPointerCapture(event.pointerId)) canvas.releasePointerCapture(event.pointerId);
    point();
  };
  const clicked = () => {
    if (dragged) return;
    kept = hot && hot !== kept ? hot : undefined;
    redraw();
  };
  canvas.addEventListener('pointermove', moved);
  canvas.addEventListener('pointerleave', left0);
  canvas.addEventListener('pointerdown', pressed);
  canvas.addEventListener('pointerup', released);
  canvas.addEventListener('pointercancel', released);
  canvas.addEventListener('click', clicked);

  const draw = (now: number) => {
    // What stood under the pointer at the last drawing stands out in this one.
    const focus = hot ?? kept;
    const faint = (key: string) => (focus !== undefined && focus !== key ? 0.28 : 1);
    let under: string | undefined;
    const width = Math.round(canvas.clientWidth);
    const height = Math.round(canvas.clientHeight);
    if (width < 320 || height < 160) return;
    if (
      canvas.width !== Math.round(width * scale) ||
      canvas.height !== Math.round(height * scale)
    ) {
      canvas.width = Math.round(width * scale);
      canvas.height = Math.round(height * scale);
    }
    ctx.setTransform(scale, 0, 0, scale, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const dark = root.dataset.theme === 'dark';
    const moving = !still.matches;
    const step = moving ? Math.floor((now - started) / FRAME_MS) : 0;
    const t = step * FRAME_MS;
    const lit = (color: string, alpha: number, thin = 1) => {
      ctx.strokeStyle = color;
      if (dark) {
        ctx.globalAlpha = alpha * 0.2;
        ctx.lineWidth = thin * 4;
        ctx.stroke();
      }
      ctx.globalAlpha = alpha;
      ctx.lineWidth = thin;
      ctx.stroke();
      ctx.globalAlpha = 1;
    };
    const face = (size: number, weight = 700) => `${weight} ${size}px ${LABEL_FACE}`;
    const spaced = ctx as CanvasRenderingContext2D & { letterSpacing?: string };
    if ('letterSpacing' in spaced) spaced.letterSpacing = '0.6px';
    ctx.textBaseline = 'middle';
    ctx.lineJoin = 'round';
    /** A label in its box: an outline with a second inside it, and its lines of words. */
    const box = (x: number, y: number, lines: [string, number, number?][], color: string) => {
      let wide = 0;
      let tall = 14;
      for (const [words, points, weight] of lines) {
        ctx.font = face(points, weight);
        wide = Math.max(wide, ctx.measureText(words).width);
        tall += points * 1.25;
      }
      wide += 20;
      ctx.beginPath();
      ctx.roundRect(x, y, wide, tall, 6);
      ctx.fillStyle = ink.canvas;
      ctx.globalAlpha = 0.8;
      ctx.fill();
      ctx.globalAlpha = 1;
      lit(color, 1, 1.5);
      let at = y + 8;
      for (const [words, points, weight] of lines) {
        ctx.font = face(points, weight);
        ctx.fillStyle = color;
        ctx.globalAlpha = 1;
        ctx.fillText(words, x + 10, at + points * 0.6);
        at += points * 1.25;
      }
      ctx.globalAlpha = 1;
      return [wide, tall] as const;
    };
    const colorOf = (index: number) =>
      index < 0 ? ink.muted : ink.warps[index % ink.warps.length];

    const fleet = fleetNow();
    const feed = fleetFeed();
    let inFlight = 0;
    let holds = 0;
    let agents = 0;
    for (const warp of fleet)
      for (const agent of warp.agents) {
        agents++;
        if (agent.state === 'run' || agent.state === 'relay') inFlight++;
        if (agent.state === 'hold') holds++;
      }

    // ── The globe ──────────────────────────────────────────────────────────
    // It has the left of a wide canvas, the feed beside it; on a narrow one it stands over the feed.
    const stacked = width < 820;
    const globeWide = stacked ? width : Math.max(440, Math.min(width * 0.5, 600));
    const globeHigh = stacked ? Math.min(height * 0.47, 340) : height;
    {
      const gx = globeWide * 0.5;
      const gy = globeHigh * 0.54;
      // The names to either side of it need their room: the globe takes what is left.
      const R = Math.max(60, Math.min(globeWide / 2 - 138, globeHigh * 0.37));
      const tilt = 0.4;
      const cosT = Math.cos(tilt);
      const sinT = Math.sin(tilt);
      const spin = (t / TURN_MS) * Math.PI * 2 + turned;
      globe = { x: gx, y: gy, r: R };
      /** A point of a sphere `r` globes wide, turned `by`: where it is drawn, and how near it is. */
      const at = (lat: number, lon: number, r = 1, by = spin): [number, number, number] => {
        const flat = Math.cos(lat);
        const x = flat * Math.cos(lon + by);
        const y = Math.sin(lat);
        const z = flat * Math.sin(lon + by);
        return [gx + R * r * x, gy - R * r * (y * cosT - z * sinT), y * sinT + z * cosT];
      };
      /** A run of points as two paths, the near side's and the far side's. */
      const run = (points: [number, number, number][], front: Path2D, back: Path2D) => {
        for (let k = 1; k < points.length; k++) {
          const a = points[k - 1];
          const b = points[k];
          const path = a[2] + b[2] >= 0 ? front : back;
          path.moveTo(a[0], a[1]);
          path.lineTo(b[0], b[1]);
        }
      };
      const stroke = (path: Path2D, color: string, alpha: number, thin: number) => {
        ctx.strokeStyle = color;
        if (dark) {
          ctx.globalAlpha = alpha * 0.2;
          ctx.lineWidth = thin * 3.5;
          ctx.stroke(path);
        }
        ctx.globalAlpha = alpha;
        ctx.lineWidth = thin;
        ctx.stroke(path);
        ctx.globalAlpha = 1;
      };

      // Its wire: a line of longitude every twenty degrees, a line of latitude every fifteen.
      const wireFront = new Path2D();
      const wireBack = new Path2D();
      for (let k = 0; k < 18; k++) {
        const points: [number, number, number][] = [];
        for (let lat = -90; lat <= 90; lat += 9)
          points.push(at((lat * Math.PI) / 180, (k * Math.PI) / 9));
        run(points, wireFront, wireBack);
      }
      for (let lat = -75; lat <= 75; lat += 15) {
        const points: [number, number, number][] = [];
        for (let lon = 0; lon <= 360; lon += 10)
          points.push(at((lat * Math.PI) / 180, (lon * Math.PI) / 180));
        run(points, wireFront, wireBack);
      }
      stroke(wireBack, ink.accent, 0.1, 0.75);
      stroke(wireFront, ink.accent, 0.3, 0.75);

      // The Chief of Staff: a sphere inside, turning the other way, lit by what it is doing.
      const chief = fleet.flatMap((warp) => warp.agents).find((agent) => agent.chief);
      const coreFront = new Path2D();
      const coreBack = new Path2D();
      for (let k = 0; k < 8; k++) {
        const points: [number, number, number][] = [];
        for (let lat = -90; lat <= 90; lat += 15)
          points.push(at((lat * Math.PI) / 180, (k * Math.PI) / 4, 0.38, -spin * 1.7));
        run(points, coreFront, coreBack);
      }
      for (const lat of [-45, 0, 45]) {
        const points: [number, number, number][] = [];
        for (let lon = 0; lon <= 360; lon += 15)
          points.push(at((lat * Math.PI) / 180, (lon * Math.PI) / 180, 0.38, -spin * 1.7));
        run(points, coreFront, coreBack);
      }
      const [coreColor, coreBright] = !chief
        ? [ink.muted, 0.25]
        : chief.state === 'hold'
          ? [ink.hold, 1]
          : chief.state === 'fault'
            ? [ink.error, 0.9]
            : chief.state === 'run' || chief.state === 'relay'
              ? [ink.accent, 0.95]
              : [ink.accent, 0.5];
      stroke(coreBack, coreColor, coreBright * 0.35, 1);
      stroke(coreFront, coreColor, coreBright, 1.25);

      // The warps: a ring each, and on it an arc for each agent.
      const rings = fleet.length;
      const latOf = (index: number) =>
        rings === 1 ? 0 : ((62 - (index * 124) / (rings - 1)) * Math.PI) / 180;
      const byState: Record<FleetState, { front: Path2D; back: Path2D }> = {
        run: { front: new Path2D(), back: new Path2D() },
        relay: { front: new Path2D(), back: new Path2D() },
        hold: { front: new Path2D(), back: new Path2D() },
        fault: { front: new Path2D(), back: new Path2D() },
        done: { front: new Path2D(), back: new Path2D() },
        idle: { front: new Path2D(), back: new Path2D() },
      };
      fleet.forEach((warp, index) => {
        const lat = latOf(index);
        const ringFront = new Path2D();
        const ringBack = new Path2D();
        const round: [number, number, number][] = [];
        for (let lon = 0; lon <= 360; lon += 8) round.push(at(lat, (lon * Math.PI) / 180));
        run(round, ringFront, ringBack);
        stroke(ringBack, colorOf(warp.color), 0.14 * faint(warp.key), 0.75);
        stroke(
          ringFront,
          colorOf(warp.color),
          (focus === warp.key ? 1 : 0.42) * faint(warp.key),
          focus === warp.key ? 1.75 : 0.75,
        );
        const share = (Math.PI * 2) / warp.agents.length;
        warp.agents.forEach((agent, nth) => {
          // The ring is offset by its own place, so the gaps of one ring do not line up with the next.
          const from = (nth + 0.1) * share + index * 0.7;
          const to = (nth + 0.9) * share + index * 0.7;
          const points: [number, number, number][] = [];
          const pieces = Math.max(2, Math.ceil((to - from) / 0.14));
          for (let piece = 0; piece <= pieces; piece++)
            points.push(at(lat, from + ((to - from) * piece) / pieces));
          run(points, byState[agent.state].front, byState[agent.state].back);
          // A step it reported falls from its arc to the Chief of Staff.
          const since = now - reportedAt(agent.id);
          if (moving && since >= 0 && since < 700) {
            const fall = since / 700;
            const [px, py, depth] = at(lat, (from + to) / 2, 1 - 0.62 * fall);
            ctx.fillStyle = ink.text;
            ctx.globalAlpha = depth >= 0 ? 0.95 : 0.4;
            ctx.fillRect(px - 2, py - 2, 4, 4);
            ctx.globalAlpha = 1;
          }
        });
      });
      const looks: [FleetState, string, number, number][] = [
        ['idle', ink.muted, 0.22, 1.5],
        ['done', ink.ok, 0.9, 3],
        ['relay', ink.accent, 0.85, 3],
        ['run', ink.warn, 1, 3.5],
        ['fault', ink.error, 0.95, 3.5],
        ['hold', ink.hold, 1, 4],
      ];
      for (const [state, color, alpha, thin] of looks)
        stroke(byState[state].back, color, alpha * 0.3, thin * 0.55);
      for (const [state, color, alpha, thin] of looks)
        stroke(byState[state].front, color, alpha, thin);

      // Each ring's name, on a line led out from a point of the ring to the side that point is on.
      // The point goes round with the hand, not with the globe's own turning: a drag carries the
      // names across, and they fall into place again on the side they come to.
      ctx.font = face(9.5);
      const sides: {
        x: number;
        y: number;
        near: boolean;
        warp: (typeof fleet)[number];
        index: number;
      }[][] = [[], []];
      fleet.forEach((warp, index) => {
        const [x, y, depth] = at(latOf(index), index * 2.4, 1, turned);
        sides[x >= gx ? 1 : 0].push({ x, y, near: depth >= 0, warp, index });
      });
      sides.forEach((side, right) => {
        // Names keep a line's height apart, from the top down.
        side.sort((a, b) => a.y - b.y);
        let floor = -Infinity;
        for (const entry of side) {
          const y = Math.max(entry.y, floor + 13);
          floor = y;
          const dir = right ? 1 : -1;
          const from = entry.x;
          const elbow = gx + dir * (R + 16);
          const up = entry.warp.agents.filter(
            ({ state }) => state === 'run' || state === 'relay',
          ).length;
          const words = `${entry.warp.name.toUpperCase()} ${String(up).padStart(2, '0')}/${String(entry.warp.agents.length).padStart(2, '0')}`;
          const color = colorOf(entry.warp.color);
          ctx.beginPath();
          ctx.moveTo(from, entry.y);
          ctx.lineTo(elbow, y);
          ctx.lineTo(elbow + dir * 8, y);
          lit(color, (entry.near ? 0.7 : 0.35) * faint(entry.warp.key), 0.75);
          ctx.fillStyle = color;
          ctx.globalAlpha = faint(entry.warp.key);
          ctx.textAlign = right ? 'left' : 'right';
          ctx.fillText(words, elbow + dir * 12, y);
          ctx.globalAlpha = 1;
          // A name is under the pointer along its whole line.
          const wide = ctx.measureText(words).width + 20;
          if (
            pointer &&
            Math.abs(pointer.y - y) <= 7 &&
            (right
              ? pointer.x >= elbow && pointer.x <= elbow + wide
              : pointer.x <= elbow && pointer.x >= elbow - wide)
          )
            under = entry.warp.key;
        }
      });
      ctx.textAlign = 'left';
      box(
        12,
        12,
        [
          ['FLEET BY WARP', 14],
          [
            `${String(inFlight).padStart(3, '0')} IN FLIGHT · ${String(agents).padStart(3, '0')} ON WATCH`,
            9.5,
          ],
        ],
        ink.accent,
      );
    }

    // ── The feed ───────────────────────────────────────────────────────────
    const left = stacked ? 14 : globeWide + 14;
    const scaleAt = width - 132;
    const top = stacked ? globeHigh + 10 : 14;
    const bottom = height - 14;
    const line = (top + bottom) / 2;
    const notes = feed.slice(-SPAN);
    const keys = fleet.map((warp) => warp.key);
    // A band's height at a note: the warp's count, eased over the notes round it so bands flow.
    const eased = (pick: (at: number, key: string) => number) =>
      keys.map((key) =>
        notes.map((_, at) => {
          let sum = 0;
          let over = 0;
          for (let near = Math.max(0, at - 3); near <= Math.min(notes.length - 1, at + 1); near++) {
            sum += pick(near, key);
            over++;
          }
          return over ? sum / over : 0;
        }),
      );
    const flying = eased((at, key) => notes[at].warps.get(key)?.up ?? 0);
    const rate = eased((at, key) => {
      let sum = 0;
      for (let back = Math.max(0, at - RATE_OVER + 1); back <= at; back++)
        sum += notes[back].warps.get(key)?.reports ?? 0;
      return (sum * 60) / RATE_OVER;
    });
    const sumAt = (bands: number[][], at: number) => bands.reduce((sum, band) => sum + band[at], 0);
    let mostUp = 0;
    let mostRate = 0;
    for (let at = 0; at < notes.length; at++) {
      mostUp = Math.max(mostUp, sumAt(flying, at));
      mostRate = Math.max(mostRate, sumAt(rate, at));
    }
    const upScale = ceiling(mostUp, 10);
    const rateScale = ceiling(mostRate, 20);
    const half = line - top - 6;
    const stepWide = (scaleAt - left) / (SPAN - 1);
    // Between notes the feed slides on, so it flows and does not jump once a second.
    const slide =
      moving && notes.length > 0
        ? Math.min(1, (now - notes[notes.length - 1].at) / 1000) * stepWide
        : 0;
    const xOf = (at: number) => scaleAt - (notes.length - 1 - at) * stepWide - slide;

    // Its ruling: the scale's lines, green above the line and red below, as the scale is read.
    for (let tick = 1; tick <= 5; tick++) {
      for (const [dir, color] of [
        [-1, ink.ok],
        [1, ink.hold],
      ] as const) {
        const y = line + (dir * (half * tick)) / 5;
        ctx.beginPath();
        ctx.moveTo(left, y);
        ctx.lineTo(width - 8, y);
        lit(color, 0.26, 0.75);
      }
    }

    const bands = (values: number[][], unit: number, dir: -1 | 1) => {
      if (notes.length < 2) return;
      const below = notes.map(() => 0);
      values.forEach((band, index) => {
        const above = below.map((base, at) => base + band[at]);
        const color = colorOf(fleet[index].color);
        ctx.beginPath();
        for (let at = 0; at < notes.length; at++) {
          const x = Math.max(left, xOf(at));
          const y = line + dir * above[at] * unit;
          if (at === 0) ctx.moveTo(x, y);
          else {
            const px = Math.max(left, xOf(at - 1));
            const py = line + dir * above[at - 1] * unit;
            ctx.quadraticCurveTo(px, py, (px + x) / 2, (py + y) / 2);
          }
        }
        ctx.lineTo(xOf(notes.length - 1), line + dir * above[notes.length - 1] * unit);
        for (let at = notes.length - 1; at >= 0; at--)
          ctx.lineTo(Math.max(left, xOf(at)), line + dir * below[at] * unit);
        ctx.closePath();
        // A band is its warp's colour, fuller the newer it is.
        const fill = ctx.createLinearGradient(left, 0, scaleAt, 0);
        fill.addColorStop(0, 'transparent');
        fill.addColorStop(0.12, color);
        fill.addColorStop(1, color);
        ctx.fillStyle = fill;
        ctx.globalAlpha = (dark ? 0.62 : 0.5) * faint(keys[index]);
        ctx.fill();
        // A band is under the pointer between its two edges, at the note the pointer is over.
        if (pointer && pointer.x >= left && pointer.x <= scaleAt) {
          const at = Math.round(notes.length - 1 - (scaleAt - slide - pointer.x) / stepWide);
          if (at >= 0 && at < notes.length) {
            const a = line + dir * below[at] * unit;
            const b = line + dir * above[at] * unit;
            if (above[at] > below[at] && pointer.y >= Math.min(a, b) && pointer.y <= Math.max(a, b))
              under = keys[index];
          }
        }
        ctx.globalAlpha = 1;
        // And its upper edge is a lit contour.
        ctx.beginPath();
        for (let at = 0; at < notes.length; at++) {
          const x = Math.max(left, xOf(at));
          const y = line + dir * above[at] * unit;
          if (at === 0) ctx.moveTo(x, y);
          else {
            const px = Math.max(left, xOf(at - 1));
            const py = line + dir * above[at - 1] * unit;
            ctx.quadraticCurveTo(px, py, (px + x) / 2, (py + y) / 2);
          }
        }
        lit(ink.text, 0.6, 1);
        for (let at = 0; at < notes.length; at++) below[at] = above[at];
      });
    };
    bands(flying, half / upScale, -1);
    bands(rate, half / rateScale, 1);

    // The warp that stands out says its figures, by the pointer or, kept, at the feed's head: said
    // last, over everything else that is written here.
    const told = fleet.findIndex((warp) => warp.key === focus);
    const tell = () => {
      if (told < 0 || notes.length === 0) return;
      const warp = fleet[told];
      const last = notes.length - 1;
      const lines: [string, number, number?][] = [
        [warp.name.toUpperCase(), 13],
        [`${Math.round(flying[told][last])} IN FLIGHT · ${warp.agents.length} AGENTS`, 10],
        [`${Math.round(rate[told][last])} STEPS A MINUTE`, 10],
      ];
      const x = pointer && hot ? Math.min(pointer.x + 14, width - 230) : left + 10;
      const y = pointer && hot ? Math.max(8, Math.min(pointer.y + 14, height - 70)) : bottom - 64;
      box(x, y, lines, colorOf(warp.color));
    };
    if (under !== hot) {
      hot = under;
      point();
      redraw();
    }

    // The line the two halves stand on.
    ctx.beginPath();
    ctx.moveTo(left, line);
    ctx.lineTo(width - 8, line);
    lit(ink.text, 0.9, 1.25);

    // The scale: a count of agents above the line, steps a minute below it.
    ctx.beginPath();
    ctx.moveTo(scaleAt + 8, top);
    ctx.lineTo(scaleAt + 8, bottom);
    for (let tick = -5; tick <= 5; tick++) {
      const y = line + (half * tick) / 5;
      ctx.moveTo(scaleAt + 3, y);
      ctx.lineTo(scaleAt + 13, y);
    }
    lit(ink.accent, 0.85, 1);
    ctx.font = face(9);
    ctx.fillStyle = ink.accent;
    for (let tick = -5; tick <= 5; tick++) {
      const y = line + (half * tick) / 5;
      const words =
        tick === 0
          ? '±00'
          : tick < 0
            ? `+${Math.round((upScale * -tick) / 5)}`
            : `-${Math.round((rateScale * tick) / 5)}`;
      ctx.fillText(words, scaleAt + 17, y);
    }

    // Beyond the scale, the totals now, as a readout shows figures.
    const rateNow = notes.length ? Math.round(sumAt(rate, notes.length - 1)) : 0;
    const figures = (value: number, sign: string) =>
      `${sign}${String(Math.min(value, 999999)).padStart(6, '0')}`;
    const totals: [string, string, number, string][] = [
      ['IN FLIGHT', figures(inFlight, '+'), top + 8, ink.warn],
      ['STEPS ON WATCH', figures(fleetReports(), '+'), top + 44, ink.accent],
      ['STEPS / MIN', figures(rateNow, '-'), bottom - 62, ink.accent],
      ['AWAITING YOU', figures(holds, '-'), bottom - 26, holds > 0 ? ink.hold : ink.accent],
    ];
    for (const [name, value, y, color] of totals) {
      ctx.font = face(7.5);
      ctx.fillStyle = color;
      ctx.globalAlpha = 0.9;
      ctx.fillText(name, scaleAt + 46, y);
      ctx.globalAlpha = 1;
      readout(ctx, value, scaleAt + 44, y + 6, 16, color, 1);
    }

    // What each half is, in a box over its oldest end.
    if (scaleAt - left > 300) {
      box(
        left + 10,
        top + 6,
        [
          ['REALTIME FLEET FEED', 14],
          ['AGENTS IN FLIGHT, BY WARP', 10],
          [`LAST THREE MINUTES · ${fleet.length} WARPS`, 10],
        ],
        ink.accent,
      );
      box(
        left + 10,
        line + 10,
        [
          ['REALTIME FLEET FEED', 14],
          ['STEPS REPORTED A MINUTE, BY WARP', 10],
          [`${agents} AGENTS ON WATCH`, 10],
        ],
        ink.accent,
      );
    }
    tell();

    // Light bleed, at night: the picture laid back over itself, soft and softer.
    if (dark) {
      const w = canvas.width;
      const h = canvas.height;
      const nearW = Math.max(1, w >> 2);
      const nearH = Math.max(1, h >> 2);
      if (near.width !== nearW || near.height !== nearH) {
        near.width = nearW;
        near.height = nearH;
      }
      const farW = Math.max(1, w >> 4);
      const farH = Math.max(1, h >> 4);
      if (far.width !== farW || far.height !== farH) {
        far.width = farW;
        far.height = farH;
      }
      nearCtx.clearRect(0, 0, nearW, nearH);
      nearCtx.drawImage(canvas, 0, 0, nearW, nearH);
      farCtx.clearRect(0, 0, farW, farH);
      farCtx.drawImage(near, 0, 0, farW, farH);
      ctx.save();
      ctx.setTransform(1, 0, 0, 1, 0, 0);
      ctx.globalCompositeOperation = 'lighter';
      ctx.imageSmoothingEnabled = true;
      ctx.imageSmoothingQuality = 'high';
      ctx.globalAlpha = 0.2;
      ctx.drawImage(near, 0, 0, w, h);
      ctx.globalAlpha = 0.28;
      ctx.drawImage(far, 0, 0, w, h);
      ctx.restore();
    }
  };

  const frame = () => {
    if (ended) return;
    timer = window.setTimeout(frame, still.matches ? 1000 : FRAME_MS);
    if (document.hidden || !shown) return;
    draw(performance.now());
  };
  frame();

  return () => {
    ended = true;
    window.clearTimeout(timer);
    window.cancelAnimationFrame(soon);
    window.cancelAnimationFrame(coasting);
    canvas.removeEventListener('pointermove', moved);
    canvas.removeEventListener('pointerleave', left0);
    canvas.removeEventListener('pointerdown', pressed);
    canvas.removeEventListener('pointerup', released);
    canvas.removeEventListener('pointercancel', released);
    canvas.removeEventListener('click', clicked);
    mode.disconnect();
    seen.disconnect();
  };
}
