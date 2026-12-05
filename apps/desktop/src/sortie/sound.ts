/**
 * Sortie's sounds: the blips, tones and rattle of a console display, made
 * here from oscillators and noise as they are asked for. Nothing is recorded
 * and the build carries no audio file.
 *
 * Every sound is one of four voices. A blip is a short high tone, nearly a
 * sine. A tone is a pure sine that swells in and fades. A thump is a low
 * thud that drops in pitch as it dies, and a hiss is a breath of noise in
 * one band. A cue is a few of them, and whatever tells of the fleet starts on
 * one clock, a step of 90 ms, so many agents at work sound like one machine.
 *
 * This plays for hours beside someone's work, so it is quiet: a blip peaks
 * near -18 dB of full scale and the alert near -10, and a limiter holds
 * whatever piles up to about -8. The audio context is made the first time a
 * sound is wanted, sleeps after twenty seconds of silence and wakes for the
 * next cue. Where there is no Web Audio, as in a test, every method does
 * nothing.
 */

export type Cue =
  | 'tick' // one agent step landed (a tool call finished): the short data blip; called often
  | 'launch' // an agent started working
  | 'done' // an agent finished its turn
  | 'alert' // something needs the user: approval, question, decision. Three turns of the blip cycle, then it stops
  | 'fail' // an agent failed
  | 'select' // the user picked a thread / moved in a list: tiny UI click
  | 'send' // the user sent a message
  | 'boot'; // the title card on load: one short power-up swell, about a second

export interface SortieSound {
  /** Whether cues play. Saved in localStorage under 'river-pilot-sortie-sound' (only 'on' plays them; off by default). */
  enabled(): boolean;
  setEnabled(on: boolean): void;
  /** Starts the audio context; call from any user gesture, any number of times. */
  unlock(): void;
  play(cue: Cue): void;
  /** 0..1, how busy the agents are. Drives a quiet bed of telemetry chatter (sparse random blips); 0 is silence. */
  setActivity(level: number): void;
  /** Stops everything and releases the context (the theme was switched off). */
  stop(): void;
}

type Timer = ReturnType<typeof setTimeout>;

interface Rig {
  ctx: AudioContext;
  /** Every voice plays into this. */
  bus: GainNode;
  /** The last stage before the speakers: it closes while sound is off. */
  out: GainNode;
  noise: AudioBuffer;
  /** The blip's wave: a sine with a trace of third harmonic. */
  wave: PeriodicWave;
  /** Cues asked for while the context was waking, each with the time it stops being worth playing. */
  waking?: { cue: Cue; by: number }[];
  /** Whether silence put the context to sleep: only the next sound wakes it then. */
  asleep: boolean;
  /** The step of the clock the last tick took: a step holds one. */
  tickAt: number;
  /** When the alert that sounds now ends, by the context's clock. */
  alertEnd: number;
}

const STORAGE_KEY = 'river-pilot-sortie-sound';

/** One step of the clock, in seconds. */
const STEP = 0.09;

/** The blip cycle: three pitches, rising. */
const BLIPS = [2380, 2475, 2620];

/** A level in decibels of full scale, as a gain. */
const db = (level: number) => 10 ** (level / 20);

/**
 * The limiter's ceiling, in decibels of full scale. A compressor node adds
 * gain of its own to make up for what it takes away, fixed by its settings:
 * with no knee, 0.6 of what a full-scale wave loses, in decibels. The stage
 * after it takes that gain back out, so a sound under the ceiling leaves at
 * the level it was made at.
 */
const CEILING = -9;
const RATIO = 20;
const MAKEUP = -0.6 * CEILING * (1 - 1 / RATIO);

/** A compressor node opens over the first tenth of a second of its context's life: nothing sounds before that. */
const OPEN = 0.1;

/** How far ahead of the context's clock a cue starts, so no part of it is already late. */
const LEAD = 0.012;

/** The least time between two of one cue, in milliseconds: one asked for sooner is dropped, not kept for later. */
const GAP: Record<Cue, number> = {
  tick: 1000 / 12,
  launch: 300,
  done: 300,
  // The alert's gap is its own length: it never starts over itself.
  alert: 0,
  fail: 500,
  select: 60,
  send: 250,
  boot: 2000,
};

/** How late a cue may start and still mean something, in milliseconds, when the context has to wake first. */
const PATIENCE: Record<Cue, number> = {
  tick: 120,
  launch: 400,
  done: 400,
  alert: 1500,
  fail: 400,
  select: 120,
  send: 200,
  boot: 1500,
};

/** Silence for this long, in milliseconds, puts the context to sleep. */
const IDLE_MS = 20_000;

/** The chatter is laid down this far ahead, in seconds, and looked at again this often, in milliseconds. */
const AHEAD = 0.4;
const LOOK_MS = 150;

let rig: Rig | undefined;
/** After a context could not be made, when to try again, by the window's clock. */
let retryAt = 0;
/** The last choice made here, for a window with no storage to keep it in. */
let chosen: boolean | undefined;
/** When each cue may next start, by the window's clock. */
const next: Partial<Record<Cue, number>> = {};
/** When the last sound laid down ends, by the window's clock. */
let busyUntil = 0;
let idleTimer: Timer | undefined;
let activity = 0;
let chatterTimer: Timer | undefined;
/** The next step of the clock the chatter has not yet decided. */
let chatterAt = 0;
/** What the chatter's last step was, if it sounded: a run keeps to one kind. */
let chatterRun: 'rattle' | 'blip' | 'hiss' | undefined;
let lastBlip = -1;

function enabled() {
  try {
    // Off until it is turned on: only a saved `on` is a choice to hear them.
    return localStorage.getItem(STORAGE_KEY) === 'on';
  } catch {
    return chosen ?? false;
  }
}

const hidden = () => typeof document !== 'undefined' && document.hidden;

function build(): Rig | undefined {
  if (typeof AudioContext === 'undefined' || performance.now() < retryAt) return undefined;
  try {
    const ctx = new AudioContext();
    const bus = ctx.createGain();
    const limiter = ctx.createDynamicsCompressor();
    limiter.threshold.value = CEILING;
    limiter.knee.value = 0;
    limiter.ratio.value = RATIO;
    limiter.attack.value = 0.001;
    limiter.release.value = 0.12;
    const out = ctx.createGain();
    out.gain.value = db(-MAKEUP);
    bus.connect(limiter);
    limiter.connect(out);
    out.connect(ctx.destination);
    const noise = ctx.createBuffer(1, ctx.sampleRate, ctx.sampleRate);
    const samples = noise.getChannelData(0);
    for (let at = 0; at < samples.length; at++) samples[at] = Math.random() * 2 - 1;
    const wave = ctx.createPeriodicWave(
      new Float32Array([0, 0, 0, 0]),
      new Float32Array([0, 1, 0, -0.06]),
    );
    if (typeof document !== 'undefined') document.addEventListener('visibilitychange', seen);
    return { ctx, bus, out, noise, wave, asleep: false, tickAt: -1, alertEnd: 0 };
  } catch {
    // A machine with no audio device, or no room for another context: silence, and no asking again at every cue.
    retryAt = performance.now() + 5000;
    return undefined;
  }
}

/**
 * Gives a started source its envelope and its way into the bus, and takes it
 * out of the graph once it has ended. The envelope rises and falls in
 * straight lines of two milliseconds at the least, so nothing starts or stops
 * with a click. Returns when the voice ends.
 */
function shape(
  { ctx, bus }: Rig,
  source: AudioScheduledSourceNode,
  at: number,
  peak: number,
  rise: number,
  hold: number,
  fall: number,
  through?: AudioNode,
) {
  const end = at + rise + hold + fall;
  const envelope = ctx.createGain();
  envelope.gain.value = 0;
  envelope.gain.setValueAtTime(0, at);
  envelope.gain.linearRampToValueAtTime(peak, at + rise);
  envelope.gain.setValueAtTime(peak, at + rise + hold);
  envelope.gain.linearRampToValueAtTime(0, end);
  if (through) {
    source.connect(through);
    through.connect(envelope);
  } else source.connect(envelope);
  envelope.connect(bus);
  source.onended = () => {
    source.disconnect();
    through?.disconnect();
    envelope.disconnect();
  };
  source.stop(end + 0.01);
  return end;
}

/** A short high tone with soft edges: the data blip. */
function blip(rig: Rig, at: number, hz: number, peak: number, length = 0.028) {
  const source = rig.ctx.createOscillator();
  source.setPeriodicWave(rig.wave);
  source.frequency.value = hz;
  source.start(at);
  return shape(rig, source, at, peak, length * 0.3, length * 0.25, length * 0.45);
}

/** A pure tone that swells in, holds and fades. */
function tone(
  rig: Rig,
  at: number,
  hz: number,
  peak: number,
  rise: number,
  hold: number,
  fall: number,
) {
  const source = rig.ctx.createOscillator();
  source.frequency.value = hz;
  source.start(at);
  return shape(rig, source, at, peak, rise, hold, fall);
}

/**
 * A low thud that drops an octave as it dies, as a struck thing does, with a
 * partial above it that small speakers can still give.
 */
function thump(rig: Rig, at: number, peak: number, hz = 132) {
  const source = rig.ctx.createOscillator();
  source.frequency.setValueAtTime(hz, at);
  source.frequency.exponentialRampToValueAtTime(hz / 2, at + 0.03);
  source.start(at);
  tone(rig, at, 322, peak * 0.6, 0.004, 0.004, 0.016);
  return shape(rig, source, at, peak, 0.005, 0.004, 0.026);
}

/** Noise in the band round `hz`. Each breath starts somewhere else in the noise, so no two are the same. */
function hiss(
  rig: Rig,
  at: number,
  hz: number,
  peak: number,
  rise: number,
  hold: number,
  fall: number,
) {
  const source = rig.ctx.createBufferSource();
  source.buffer = rig.noise;
  source.loop = true;
  const band = rig.ctx.createBiquadFilter();
  band.type = 'bandpass';
  band.frequency.value = hz;
  band.Q.value = 2.5;
  source.start(at, Math.random() * rig.noise.duration);
  return shape(rig, source, at, peak, rise, hold, fall, band);
}

/** The shortest hiss there is: a click. */
const click = (rig: Rig, at: number, peak: number) => hiss(rig, at, 6500, peak, 0.002, 0.002, 0.01);

/** One step of the rattle: a thud, a weaker and higher one half a step on, then a click and a fainter one. */
function rattle(rig: Rig, at: number, peak: number) {
  thump(rig, at, peak);
  thump(rig, at + STEP / 2, peak * 0.5, 188);
  click(rig, at + 0.053, peak);
  return click(rig, at + 0.076, peak * 0.5);
}

/**
 * One turn of the blip cycle, three steps long: the first blip plain, the
 * second longer with a soft echo, the third short.
 */
function cycle(rig: Rig, at: number, peak: number) {
  blip(rig, at, BLIPS[0], peak);
  blip(rig, at + STEP, BLIPS[1], peak, 0.046);
  blip(rig, at + STEP + 0.052, BLIPS[1], peak * 0.5, 0.014);
  return blip(rig, at + 2 * STEP, BLIPS[2], peak, 0.024);
}

/** A blip of the cycle, never the one before it: strays never fall into the cycle's own order for long. */
function strayBlip(rig: Rig, at: number, peak: number) {
  let pitch = Math.floor(Math.random() * (BLIPS.length - 1));
  if (pitch >= lastBlip) pitch++;
  lastBlip = pitch;
  return blip(rig, at, BLIPS[pitch], peak);
}

/** What each cue is made of. Each lays its voices down from `at` and returns when the last of them ends. */
const CUES: Record<Cue, (rig: Rig, at: number) => number> = {
  tick: (rig, at) => strayBlip(rig, at, db(-18)),

  // Three tones climbing by fourths, each swelling in under the one before.
  launch(rig, at) {
    tone(rig, at, 529, db(-21), 0.04, 0.06, 0.22);
    tone(rig, at + 1.5 * STEP, 710, db(-21), 0.04, 0.06, 0.22);
    return tone(rig, at + 3 * STEP, 961, db(-21), 0.04, 0.08, 0.3);
  },

  // A high tone, then two below it that come to rest together a sixth apart.
  done(rig, at) {
    tone(rig, at, 961, db(-22), 0.03, 0.05, 0.2);
    tone(rig, at + 1.5 * STEP, 601, db(-22), 0.05, 0.12, 0.45);
    return tone(rig, at + 3 * STEP, 358, db(-22), 0.06, 0.1, 0.42);
  },

  // The blip cycle three times round, with thuds under it and a rough pair of tones swelling in behind.
  alert(rig, at) {
    tone(rig, at + 2 * STEP, 488, db(-30), 0.2, 0.3, 0.25);
    tone(rig, at + 2 * STEP, 529, db(-30), 0.2, 0.3, 0.25);
    for (let step = 0; step < 9; step++) {
      thump(rig, at + step * STEP, db(-27));
      thump(rig, at + (step + 0.5) * STEP, db(-33), 188);
    }
    cycle(rig, at, db(-12.5));
    cycle(rig, at + 3 * STEP, db(-12.5));
    return cycle(rig, at + 6 * STEP, db(-12.5));
  },

  // Two low pairs of tones, each beating against itself, the second lower and slower.
  fail(rig, at) {
    tone(rig, at, 412, db(-20), 0.03, 0.14, 0.1);
    tone(rig, at, 396, db(-20), 0.03, 0.14, 0.1);
    thump(rig, at, db(-22));
    thump(rig, at + 3 * STEP, db(-22));
    tone(rig, at + 3 * STEP, 301, db(-20), 0.04, 0.22, 0.32);
    return tone(rig, at + 3 * STEP, 297, db(-20), 0.04, 0.22, 0.32);
  },

  select: (rig, at) => click(rig, at, db(-17)),

  // A thud and two blips up.
  send(rig, at) {
    thump(rig, at, db(-26));
    blip(rig, at, BLIPS[0], db(-20));
    return blip(rig, at + STEP, BLIPS[2], db(-17));
  },

  // The rattle, a cluster of tones and a breath of hiss swelling for nine steps, closed by a blip.
  boot(rig, at) {
    for (let step = 0; step < 9; step++) {
      thump(rig, at + step * STEP, db(-36 + step * 1.6));
      thump(rig, at + (step + 0.5) * STEP, db(-42 + step * 1.6), 188);
    }
    tone(rig, at, 439, db(-27), 0.72, 0.09, 0.22);
    tone(rig, at + 2 * STEP, 785, db(-27), 0.54, 0.09, 0.22);
    tone(rig, at + 4 * STEP, 887, db(-28), 0.36, 0.09, 0.22);
    tone(rig, at + 6 * STEP, 1169, db(-32), 0.18, 0.09, 0.22);
    hiss(rig, at, 4800, db(-30), 0.76, 0.05, 0.12);
    return blip(rig, at + 9 * STEP, BLIPS[0], db(-18));
  },
};

/** Puts the context to sleep once it has been silent long enough. */
function rest() {
  idleTimer = undefined;
  if (!rig) return;
  const wait = busyUntil + IDLE_MS - performance.now();
  // The chatter counts as sound even between its blips.
  if (wait > 0 || chatterTimer !== undefined) {
    idleTimer = setTimeout(rest, Math.max(wait, 1000));
    return;
  }
  // A context that never started has nothing to put to sleep, and still waits for its first gesture.
  if (rig.ctx.state !== 'running') return;
  rig.asleep = true;
  void rig.ctx.suspend().catch(() => undefined);
}

/** Notes that sound is laid down until `end`, by the context's clock. */
function busy(rig: Rig, end: number) {
  busyUntil = Math.max(busyUntil, performance.now() + (end - rig.ctx.currentTime) * 1000);
  idleTimer ??= setTimeout(rest, IDLE_MS);
}

/** The first moment a sound can start, and the first step of the clock from then. */
const soon = ({ ctx }: Rig) => Math.max(ctx.currentTime + LEAD, OPEN);
const onStep = (time: number) => Math.ceil(time / STEP);

function lay(rig: Rig, cue: Cue) {
  // What the user did sounds at once. What the fleet did waits for the clock's next step, a tenth of a second at most.
  let at = soon(rig);
  if (cue !== 'select' && cue !== 'send') {
    const step = onStep(at);
    at = step * STEP;
    if (cue === 'tick') {
      // A step holds one tick, and none while the alert sounds: its blips are the same three.
      if (step <= rig.tickAt || at < rig.alertEnd) return;
      rig.tickAt = step;
    }
  }
  const end = CUES[cue](rig, at);
  busy(rig, end);
  if (cue === 'alert') {
    rig.alertEnd = end;
    next.alert = performance.now() + (end - rig.ctx.currentTime) * 1000;
  }
}

/**
 * Wakes a sleeping context, and plays what was asked for meanwhile if it is
 * not too late by then. A context the window may not start yet stays asleep,
 * and what was asked of it is dropped: nothing plays late in a burst.
 *
 * One request to wake is enough for any number of cues. A gesture asks again
 * all the same: a window that would not start the context before a gesture
 * starts it only for a request made in one.
 */
function wake(now: Rig, cue?: Cue, gesture = false) {
  now.asleep = false;
  const time = performance.now();
  const asking = now.waking !== undefined;
  now.waking = (now.waking ?? []).filter(({ by }) => by >= time);
  if (cue) now.waking.push({ cue, by: time + PATIENCE[cue] });
  if (asking && !gesture) return;
  const woken = () => {
    const due = now.waking ?? [];
    now.waking = undefined;
    if (rig !== now || now.ctx.state !== 'running') return;
    const landed = performance.now();
    for (const { cue, by } of due) if (by >= landed) lay(now, cue);
    busy(now, now.ctx.currentTime);
  };
  now.ctx.resume().then(woken, () => {
    now.waking = undefined;
  });
}

/** One step of the chatter: silence most of the time, else a step of the rattle, a stray blip or a breath of hiss. */
function chatterStep(rig: Rig, at: number) {
  // A step is likelier to sound after one that did, so the chatter comes in short runs.
  const chance = chatterRun ? 0.35 + 0.3 * activity : 0.004 + 0.17 * activity ** 1.5;
  // The alert has the clock to itself.
  if (Math.random() >= chance || at < rig.alertEnd) {
    chatterRun = undefined;
    return;
  }
  if (!chatterRun) {
    const kind = Math.random();
    chatterRun = kind < 0.5 ? 'rattle' : kind < 0.8 ? 'blip' : 'hiss';
  }
  if (chatterRun === 'rattle') busy(rig, rattle(rig, at, db(-25)));
  else if (chatterRun === 'blip') busy(rig, strayBlip(rig, at, db(-26)));
  else busy(rig, hiss(rig, at, 4800, db(-22), 0.012, 0.03, 0.045));
}

/** Lays the chatter down a little ahead, then looks again. */
function chatter() {
  chatterTimer = undefined;
  if (!rig || activity <= 0 || hidden() || !enabled()) return;
  chatterTimer = setTimeout(chatter, LOOK_MS);
  const { ctx } = rig;
  if (ctx.state !== 'running') {
    wake(rig);
    return;
  }
  // After a pause the chatter starts from now, not from where it left off.
  chatterAt = Math.max(chatterAt, onStep(soon(rig)));
  for (; chatterAt * STEP < ctx.currentTime + AHEAD; chatterAt++)
    chatterStep(rig, chatterAt * STEP);
}

function hush() {
  if (chatterTimer !== undefined) clearTimeout(chatterTimer);
  chatterTimer = undefined;
  chatterRun = undefined;
}

function seen() {
  if (hidden()) hush();
  else if (chatterTimer === undefined) chatter();
}

function unlock() {
  if (!enabled()) return;
  rig ??= build();
  if (!rig) return;
  // A context that silence put to sleep stays asleep: a gesture is not a sound, and the user makes many.
  if (rig.ctx.state !== 'running' && !rig.asleep) wake(rig, undefined, true);
  idleTimer ??= setTimeout(rest, IDLE_MS);
}

function setEnabled(on: boolean) {
  chosen = on;
  try {
    localStorage.setItem(STORAGE_KEY, on ? 'on' : 'off');
  } catch {
    // Nowhere to save it: the choice holds for as long as this window does.
  }
  if (rig) {
    const { ctx, out } = rig;
    out.gain.cancelScheduledValues(ctx.currentTime);
    out.gain.setTargetAtTime(on ? db(-MAKEUP) : 0, ctx.currentTime, 0.01);
  }
  if (!on) {
    hush();
    return;
  }
  unlock();
  if (chatterTimer === undefined) chatter();
}

function play(cue: Cue) {
  if (!enabled()) return;
  // What only tells of work under way keeps quiet in a window nobody is looking at.
  if (cue === 'tick' && hidden()) return;
  const time = performance.now();
  if (time < (next[cue] ?? 0)) return;
  rig ??= build();
  if (!rig) return;
  next[cue] = time + GAP[cue];
  if (rig.ctx.state === 'running') lay(rig, cue);
  // The user's own cues come from gestures.
  else wake(rig, cue, cue === 'select' || cue === 'send');
}

function setActivity(level: number) {
  activity = Number.isFinite(level) ? Math.min(1, Math.max(0, level)) : 0;
  if (activity <= 0) {
    hush();
    return;
  }
  if (chatterTimer !== undefined || hidden() || !enabled()) return;
  rig ??= build();
  chatter();
}

function stop() {
  hush();
  if (idleTimer !== undefined) clearTimeout(idleTimer);
  idleTimer = undefined;
  activity = 0;
  busyUntil = 0;
  chatterAt = 0;
  for (const cue of Object.keys(next) as Cue[]) delete next[cue];
  const old = rig;
  rig = undefined;
  if (!old) return;
  if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', seen);
  void old.ctx.close().catch(() => undefined);
}

export const sortieSound: SortieSound = { enabled, setEnabled, unlock, play, setActivity, stop };
