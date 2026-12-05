import { sortieSound, type Cue } from '../sortie/sound';

/**
 * The lab's sound board, for judging Sortie's sounds by ear: a button for
 * each cue, the chatter on a slider, sound on and off, and ten seconds of a
 * busy fleet. It is plain DOM on the real sounds, so what plays here is what
 * the window plays. A browser lets a page make sound only after a click, and
 * every control here is one.
 */

const CUES: [Cue, string][] = [
  ['tick', 'an agent step landed'],
  ['launch', 'an agent started working'],
  ['done', 'an agent finished its turn'],
  ['alert', 'something needs you'],
  ['fail', 'an agent failed'],
  ['select', 'picked a thread, moved in a list'],
  ['send', 'sent a message'],
  ['boot', 'the title card on load'],
];

/**
 * Ten seconds of a fleet at work, as times in milliseconds: the title card,
 * three agents starting one after another, one finishing, one asking for the
 * user, one failing, and the last finishing as the chatter dies away.
 */
const BUSY: [number, Cue | number][] = [
  [0, 'boot'],
  [1300, 'launch'],
  [1300, 0.3],
  [2300, 'launch'],
  [2300, 0.6],
  [3500, 'launch'],
  [3500, 0.9],
  [5300, 'done'],
  [5300, 0.6],
  [6500, 'alert'],
  [6500, 0.35],
  [8100, 'fail'],
  [8100, 0.15],
  [9300, 'done'],
];
const BUSY_MS = 10_000;

/** The gaps between an agent's steps, in milliseconds, round and round: bursts, then a pause. */
const STEP_GAPS = [140, 260, 90, 420, 180, 110, 330, 95, 240, 160, 520, 130];

const STYLE = `
.sound-board {
  box-sizing: border-box;
  min-height: 100vh;
  padding: 32px;
  background: #0a0603;
  color: #ff8a1f;
  font: 15px/1.5 ui-monospace, SFMono-Regular, Menlo, Monaco, 'Cascadia Mono', Consolas, 'Ubuntu Sans Mono', 'Ubuntu Mono', 'DejaVu Sans Mono', monospace;
  letter-spacing: 0.04em;
}
.sound-board h1 {
  margin: 0 0 4px;
  font-size: 22px;
  letter-spacing: 0.12em;
}
.sound-board p {
  margin: 0 0 24px;
  max-width: 760px;
  color: #c96a14;
}
.sound-board .cues {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: 12px;
  max-width: 980px;
}
.sound-board button {
  min-height: 72px;
  padding: 12px 16px;
  border: 1px solid #ff8a1f;
  border-radius: 6px;
  background: #1a0e04;
  color: #ffb14d;
  font: inherit;
  font-size: 18px;
  font-weight: 700;
  letter-spacing: 0.1em;
  text-align: left;
  text-transform: uppercase;
  cursor: pointer;
}
.sound-board button small {
  display: block;
  color: #c96a14;
  font-size: 12px;
  font-weight: 400;
  letter-spacing: 0.04em;
  text-transform: none;
}
.sound-board button:hover {
  background: #2a1606;
}
.sound-board button:active {
  background: #ff8a1f;
  color: #0a0603;
}
.sound-board button:active small {
  color: #0a0603;
}
.sound-board button:focus-visible {
  outline: 2px solid #ffd9a0;
  outline-offset: 2px;
}
.sound-board[data-sound='off'] .cues button {
  opacity: 0.45;
}
.sound-board .row {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 16px 24px;
  max-width: 980px;
  margin-top: 24px;
}
.sound-board label {
  display: flex;
  flex: 1 1 320px;
  align-items: center;
  gap: 16px;
  min-height: 72px;
  font-weight: 700;
  letter-spacing: 0.1em;
}
.sound-board input[type='range'] {
  flex: 1;
  height: 32px;
  accent-color: #ff8a1f;
  cursor: pointer;
}
.sound-board output {
  min-width: 4ch;
  color: #ffb14d;
}
.sound-board .log {
  min-height: 1.5em;
  margin-top: 16px;
  color: #c96a14;
}
`;

function element<K extends keyof HTMLElementTagNameMap>(tag: K, text = '', className = '') {
  const made = document.createElement(tag);
  if (text) made.textContent = text;
  if (className) made.className = className;
  return made;
}

function button(name: string, about: string, press: () => void) {
  const made = element('button', name);
  made.type = 'button';
  if (about) made.append(element('small', about));
  made.addEventListener('click', () => {
    // A click is what lets a browser start the sound at all.
    sortieSound.unlock();
    press();
  });
  return made;
}

export function mountSoundBoard(root: HTMLElement): void {
  document.title = 'River Pilot UI lab: Sortie sounds';
  const board = element('div', '', 'sound-board');
  const log = element('div', '', 'log');
  const say = (words: string) => {
    log.textContent = words;
  };

  const cues = element('div', '', 'cues');
  for (const [cue, about] of CUES)
    cues.append(
      button(cue, about, () => {
        sortieSound.play(cue);
        say(sortieSound.enabled() ? cue : `${cue}: sound is off`);
      }),
    );

  // The chatter: how busy the fleet is, from none of it to all of it.
  const slider = element('input');
  slider.type = 'range';
  slider.min = '0';
  slider.max = '1';
  slider.step = '0.01';
  slider.value = '0';
  const level = element('output', '0.00');
  const chatter = (value: number) => {
    level.textContent = value.toFixed(2);
    sortieSound.setActivity(value);
  };
  slider.addEventListener('input', () => {
    sortieSound.unlock();
    chatter(Number(slider.value));
  });
  const activity = element('label', 'Chatter');
  activity.append(slider, level);

  const power = button('', '', () => {
    sortieSound.setEnabled(!sortieSound.enabled());
    shown();
  });
  const shown = () => {
    const on = sortieSound.enabled();
    board.dataset.sound = on ? 'on' : 'off';
    power.textContent = on ? 'Sound on' : 'Sound off';
    power.append(element('small', on ? 'click to silence' : 'click to hear it'));
  };
  shown();

  // The busy ten seconds: every timer of a run is kept, so a second click starts it over.
  let timers: ReturnType<typeof setTimeout>[] = [];
  const busy = button(
    'Play a busy 10 seconds',
    'boot, three launches, steps, done, alert, fail',
    () => {
      for (const timer of timers) clearTimeout(timer);
      timers = [];
      const later = (ms: number, run: () => void) => timers.push(setTimeout(run, ms));
      for (const [ms, what] of BUSY)
        later(ms, () => {
          if (typeof what === 'number') {
            chatter(what);
            return;
          }
          sortieSound.play(what);
          say(`${(ms / 1000).toFixed(1)} s  ${what}`);
        });
      // Steps land from the first launch on, thinning out once the agents start to finish.
      let at = 1500;
      for (let step = 0; at < 9200; step++) {
        later(at, () => sortieSound.play('tick'));
        at += STEP_GAPS[step % STEP_GAPS.length] * (at > 6500 ? 2 : 1);
      }
      later(BUSY_MS, () => {
        // Back to what the slider says.
        chatter(Number(slider.value));
        say('');
        timers = [];
      });
    },
  );

  const row = element('div', '', 'row');
  row.append(power, activity, busy);
  board.append(
    element('style', STYLE),
    element('h1', 'Sortie sound board'),
    element(
      'p',
      'Every sound is made in the page as it plays. Ticks play at most twelve a second, an alert never starts over itself, and the chatter stops while this tab is hidden.',
    ),
    cues,
    row,
    log,
  );
  root.replaceChildren(board);
}
