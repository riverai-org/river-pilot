// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest';

const SOUND_KEY = 'river-pilot-sortie-sound';

describe("Sortie's sounds", () => {
  beforeEach(() => {
    localStorage.clear();
    vi.resetModules();
  });
  afterEach(() => vi.restoreAllMocks());

  test('are off until they are turned on', async () => {
    const { sortieSound } = await import('../src/sortie/sound');
    expect(sortieSound.enabled()).toBe(false);
    sortieSound.setEnabled(true);
    expect(sortieSound.enabled()).toBe(true);
    expect(localStorage.getItem(SOUND_KEY)).toBe('on');
    sortieSound.setEnabled(false);
    expect(sortieSound.enabled()).toBe(false);
  });

  test('are off where nothing can be saved, until they are turned on in this window', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('no storage');
    });
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('no storage');
    });
    const { sortieSound } = await import('../src/sortie/sound');
    expect(sortieSound.enabled()).toBe(false);
    sortieSound.setEnabled(true);
    expect(sortieSound.enabled()).toBe(true);
  });
});

describe("Sortie's version tabs", () => {
  const WIDE = 150;
  const box = (left: number, width: number) =>
    ({
      left,
      right: left + width,
      top: 0,
      bottom: 28,
      width,
      height: 28,
      x: left,
      y: 0,
    }) as DOMRect;

  beforeEach(() => {
    vi.resetModules();
    document.body.innerHTML = `
      <header class="title-bar">
        <div class="title-side"></div>
        <div class="title-side end"><button class="workspace-menu">Workspace</button><button class="pane-toggle">Pane</button></div>
      </header>`;
    // The strip is as wide as its three tabs; the right side of the bar starts at 700, its
    // first button at 900.
    vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains('sortie-versions') ? WIDE : 0;
    });
    vi.spyOn(Element.prototype, 'getBoundingClientRect').mockImplementation(function (
      this: Element,
    ) {
      if (this.classList.contains('end')) return box(700, 300);
      if (this.classList.contains('workspace-menu')) return box(900, 40);
      return box(0, 0);
    });
  });
  afterEach(async () => {
    const { stopVersions } = await import('../src/sortie/versions');
    stopVersions();
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });

  test('stand in room the title bar keeps for them, short of its first button', async () => {
    const { startVersions } = await import('../src/sortie/versions');
    startVersions();
    const strip = document.querySelector<HTMLElement>('.sortie-versions')!;
    const menu = document.querySelector('.workspace-menu')!.getBoundingClientRect();
    // The bar is told how much room to keep, and the strip ends where that room does.
    expect(document.documentElement.style.getPropertyValue('--sortie-versions-wide')).toBe(
      `${WIDE}px`,
    );
    const left = parseFloat(strip.style.left);
    expect(left).toBeGreaterThanOrEqual(700);
    expect(left + WIDE).toBeLessThanOrEqual(menu.left);
  });

  test('have a button that puts the text out of sight, until Escape or the button again', async () => {
    const { startVersions } = await import('../src/sortie/versions');
    const { chooseVersion } = await import('../src/sortie/version');
    document.body.insertAdjacentHTML(
      'beforeend',
      '<main class="conversation"><section class="thread-pane"><div class="transcript-scroll"></div><div class="conversation-dock"><textarea></textarea></div></section><section class="inbox-page"><textarea></textarea></section></main>',
    );
    chooseVersion('default');
    startVersions();
    const root = document.documentElement;
    const watch = document.querySelector<HTMLButtonElement>('.sortie-watch')!;
    expect(watch.getAttribute('aria-pressed')).toBe('false');

    watch.click();
    expect('sortieWatch' in root.dataset).toBe(true);
    expect(watch.getAttribute('aria-pressed')).toBe('true');
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect('sortieWatch' in root.dataset).toBe(false);
    expect(watch.getAttribute('aria-pressed')).toBe('false');

    // The message box stays in use and the pane is the display's to be turned by: a press on
    // either ends nothing, and the button itself does.
    watch.click();
    document.querySelector<HTMLElement>('.conversation-dock textarea')!.click();
    document.querySelector<HTMLElement>('.thread-pane')!.click();
    expect('sortieWatch' in root.dataset).toBe(true);
    const { onDisplay } = await import('../src/sortie/watch');
    expect(onDisplay(document.querySelector('.thread-pane'))).toBe(true);
    expect(onDisplay(document.querySelector('.conversation-dock textarea'))).toBe(false);
    // A page in the conversation's place is not the display: a press there is its own.
    expect(onDisplay(document.querySelector('.inbox-page textarea'))).toBe(false);
    watch.click();
    expect('sortieWatch' in root.dataset).toBe(false);

    // The calm version has no display: the watch ends with it and the button goes.
    watch.click();
    chooseVersion('calm');
    expect('sortieWatch' in root.dataset).toBe(false);
    expect(watch.hidden).toBe(true);
    chooseVersion('default');
    expect(watch.hidden).toBe(false);
  });

  test('end the watch when the theme comes off', async () => {
    const { startVersions, stopVersions } = await import('../src/sortie/versions');
    startVersions();
    document.querySelector<HTMLButtonElement>('.sortie-watch')!.click();
    stopVersions();
    expect('sortieWatch' in document.documentElement.dataset).toBe(false);
  });

  test('work out their room again when the eye comes or goes', async () => {
    const { startVersions } = await import('../src/sortie/versions');
    startVersions();
    const root = document.documentElement;
    expect(root.style.getPropertyValue('--sortie-versions-wide')).toBe(`${WIDE}px`);
    // The display says its eye is wanted: the strip is wider by it, and says so.
    const wider = WIDE + 30;
    vi.spyOn(HTMLElement.prototype, 'offsetWidth', 'get').mockImplementation(function (
      this: HTMLElement,
    ) {
      return this.classList.contains('sortie-versions') ? wider : 0;
    });
    root.dataset.sortieEye = '';
    await new Promise((done) => setTimeout(done, 0));
    await new Promise((done) => requestAnimationFrame(() => done(undefined)));
    expect(root.style.getPropertyValue('--sortie-versions-wide')).toBe(`${wider}px`);
    const strip = document.querySelector<HTMLElement>('.sortie-versions')!;
    const menu = document.querySelector('.workspace-menu')!.getBoundingClientRect();
    expect(parseFloat(strip.style.left) + wider).toBeLessThanOrEqual(menu.left);
    delete root.dataset.sortieEye;
  });

  test('take their room back when the theme comes off', async () => {
    const { startVersions, stopVersions } = await import('../src/sortie/versions');
    startVersions();
    stopVersions();
    expect(document.querySelector('.sortie-versions')).toBeNull();
    expect(document.documentElement.style.getPropertyValue('--sortie-versions-wide')).toBe('');
  });
});

describe("Sortie's message box", () => {
  const worn = () => {
    const style = document.createElement('style');
    style.textContent = readFileSync(`${import.meta.dirname}/../src/sortie.css`, 'utf8').replace(
      /@import[^;]+;/g,
      '',
    );
    document.head.append(style);
    document.documentElement.dataset.palette = 'sortie';
    document.body.innerHTML = `
      <div class="composer"><div class="mention-input">
        <textarea></textarea><div class="mention-overlay"></div>
      </div></div>`;
    return () => {
      style.remove();
      delete document.documentElement.dataset.palette;
      document.body.innerHTML = '';
    };
  };

  test('squeezes the layer that marks mentions exactly as it squeezes the text', () => {
    const off = worn();
    const text = getComputedStyle(document.querySelector('textarea')!);
    const marks = getComputedStyle(document.querySelector('.mention-overlay')!);
    expect(text.transform).toContain('scaleX');
    expect(marks.transform).toBe(text.transform);
    expect(marks.transformOrigin).toBe(text.transformOrigin);
    off();
  });

  test('sizes its text and a reply from the chat text size chosen in Settings', () => {
    const off = worn();
    document.body.insertAdjacentHTML(
      'beforeend',
      '<div class="messages-content"><div class="markdown"><p>reply</p></div></div>',
    );
    // Neither is a fixed size: each is a share of the size Settings gives the chat's text.
    for (const selector of ['.composer textarea', '.messages-content .markdown']) {
      const size = getComputedStyle(document.querySelector(selector)!).fontSize;
      expect(size).toContain('var(--font-reading');
      expect(size).not.toMatch(/^\d+(\.\d+)?px$/);
    }
    off();
  });

  test('widens that layer by its edge, so room taken off it for a scrollbar still narrows it', () => {
    const off = worn();
    const marks = getComputedStyle(document.querySelector('.mention-overlay')!);
    // A width of its own would make the margin MentionTextarea gives it for the text's scrollbar
    // do nothing; set out by its right edge, the layer is still that much narrower.
    expect(['', 'auto']).toContain(marks.width);
    expect(marks.right).toContain('100% / var(--sortie-read-squeeze)');
    off();
  });
});

describe('a text box drawn narrower than it is laid out', () => {
  test('is fitted to its height at its layout width, not the width it is drawn at', async () => {
    const { fitTextHeight } = await import('../src/composerAssist');
    document.body.innerHTML = '<textarea></textarea>';
    const area = document.querySelector('textarea')!;
    // Laid out 500 wide and drawn 420 wide, as a squeezed box is.
    vi.spyOn(area, 'offsetWidth', 'get').mockReturnValue(500);
    vi.spyOn(area, 'clientWidth', 'get').mockReturnValue(500);
    vi.spyOn(area, 'getBoundingClientRect').mockReturnValue({ width: 420 } as DOMRect);
    const widths: string[] = [];
    const append = document.body.append.bind(document.body);
    vi.spyOn(document.body, 'append').mockImplementation((...nodes) => {
      for (const node of nodes)
        if (node instanceof HTMLTextAreaElement) widths.push(node.style.width);
      append(...nodes);
    });
    fitTextHeight(area);
    // The copy its text is measured in wraps where the box's own text does.
    expect(widths).toEqual(['500px']);
    vi.restoreAllMocks();
    document.body.innerHTML = '';
  });
});

describe("Sortie's model picker", () => {
  test('is no taller than the window, scrolls between its search and its last row, and gives an opened offer the place of what is chosen', () => {
    const style = document.createElement('style');
    style.textContent = readFileSync(`${import.meta.dirname}/../src/sortie/models.css`, 'utf8');
    document.head.append(style);
    document.documentElement.dataset.palette = 'sortie';
    document.body.innerHTML = `
      <div class="palette model-palette" aria-label="Choose model">
        <div class="palette-body">
          <ul role="listbox"></ul>
          <div class="palette-side">
            <div class="palette-footer"></div>
            <div class="model-sharing"><div class="model-sharing-more"></div></div>
          </div>
        </div>
        <div class="palette-actions"></div>
      </div>`;
    const of = (selector: string) => getComputedStyle(document.querySelector(selector)!);
    // The dialog is held to the window, and what is between its fixed rows is what scrolls.
    expect(of('.palette').maxHeight).toContain('100vh');
    expect(of('.palette-body').overflowY).toBe('auto');
    expect(of('.palette-actions').flexShrink).toBe('0');
    // With an offer's details open, the chosen model's settings step aside as in the picker's own
    // layout, and the details are part of what scrolls.
    expect(of('.palette-footer').display).toBe('none');
    expect(of('.model-sharing-more').overflow).toBe('visible');
    document.querySelector('.model-sharing-more')!.remove();
    expect(of('.palette-footer').display).toBe('grid');
    style.remove();
    delete document.documentElement.dataset.palette;
    document.body.innerHTML = '';
  });
});

describe('words written out in the display', () => {
  test('come a letter at a time, keeping their shape, and go on from where they were when they grow', async () => {
    const { typed } = await import('../src/sortie/typed');
    const holder = document.createElement('div');
    const words = document.createElement('div');
    words.innerHTML = '<p>One <strong>two</strong></p><ul><li>three</li></ul>';
    const writing = typed(holder);
    writing.set(words.cloneNode(true), 0, false);
    expect(holder.textContent).toBe('');
    // Nothing of the list is written yet, so its item, and its bullet, are out of sight.
    expect(holder.querySelector('li')!.hidden).toBe(true);

    writing.step(10, false);
    expect(holder.textContent).toBe('One ');
    expect(holder.querySelector('strong')).not.toBeNull();

    // The same words, grown: what was written stays, and the rest follows.
    words.innerHTML = '<p>One <strong>two</strong></p><ul><li>three</li><li>four</li></ul>';
    writing.set(words.cloneNode(true), 10, true);
    expect(holder.textContent).toBe('One ');
    writing.step(5000, false);
    expect(holder.textContent).toBe('One twothreefour');
    expect(holder.querySelector('li')!.hidden).toBe(false);

    // Words that grow faster than they are drawn are still written: each change is taken and
    // stepped at the same moment, and the time between those moments is not lost.
    words.innerHTML = '<p>abcdefghijklmnopqrstuvwxyz</p>';
    writing.set(words.cloneNode(true), 0, false);
    for (const at of [10, 20, 30]) {
      words.innerHTML = `<p>abcdefghijklmnopqrstuvwxyz${'!'.repeat(at)}</p>`;
      writing.set(words.cloneNode(true), at, true);
      writing.step(at, false);
    }
    expect(holder.textContent!.length).toBeGreaterThanOrEqual(13);
    words.innerHTML = '<p>One <strong>two</strong></p><ul><li>three</li><li>four</li></ul>';

    // Where nothing moves, it is all there at once.
    writing.set(words.cloneNode(true), 0, false);
    writing.step(0, true);
    expect(holder.textContent).toBe('One twothreefour');
  });
});

describe("the display's foreground pieces in a split", () => {
  // A conversation 1200 wide, split evenly, the figure's middle at 600.
  const left = { left: 0, right: 596 };
  const right = { left: 604, right: 1200 };

  test('the small picture stands inside the focused pane, whichever side that is', async () => {
    const { peekPlace } = await import('../src/sortie/placing');
    // Each pane's text ends 180 short of its right side.
    const inLeft = peekPlace(left, 416, 55, 600)!;
    expect(inLeft.left).toBeGreaterThanOrEqual(416);
    expect(inLeft.left + inLeft.wide).toBeLessThanOrEqual(left.right);
    const inRight = peekPlace(right, 1020, 55, 600)!;
    expect(inRight.left).toBeGreaterThanOrEqual(1020);
    expect(inRight.left + inRight.wide).toBeLessThanOrEqual(right.right);
    // A margin too narrow for it has none, and the eye in the title bar stands in.
    expect(peekPlace(left, 520, 55, 600)).toBeUndefined();
  });

  test("the prompt is beside the figure's middle only where that is over its own pane", async () => {
    const { promptBeside } = await import('../src/sortie/placing');
    // Left pane focused: the middle is past its right side, so the prompt heads the pane.
    expect(promptBeside(600, left, left.right, 400)).toBeUndefined();
    // Right pane focused: the middle is not over it either (it starts at 604).
    expect(promptBeside(600, right, right.right, 400)).toBeUndefined();
    // One pane: beside the middle, and never past the small picture.
    const whole = { left: 0, right: 1200 };
    expect(promptBeside(600, whole, 1036, 400)).toBe(400);
    expect(600 + 16 + promptBeside(600, whole, 800, 400)!).toBeLessThanOrEqual(800);
  });

  test("the text set small starts at its box's own corner, under a split pane's header too", async () => {
    const { chatSmall, peekPlace } = await import('../src/sortie/placing');
    const box = peekPlace(right, 1020, 83, 600)!;
    const column = { left: 660, width: 360 };
    for (const header of [0, 28]) {
      // The transcript is what is scaled and cut: in a split it starts under the pane's header.
      const transcript = { left: 604, top: 41 + header, width: 596, height: 700 - header };
      const { k, x, y, clip } = chatSmall(box, transcript, column, 600);
      // Where the cut's corner lands once scaled and moved: inside the box, under its label.
      const [top, , , left] = clip;
      expect(transcript.left + x + left * k).toBeCloseTo(box.left + 6);
      expect(transcript.top + y + top * k).toBeCloseTo(box.top + 19);
      // And its foot is the text's foot, inside the box.
      const shown = transcript.height - clip[2] - top;
      expect(transcript.top + y + (top + shown) * k).toBeLessThanOrEqual(box.top + box.tall);
      expect(transcript.top + top + shown).toBeCloseTo(600);
    }
  });

  test('where the text lies is read from the layout, whatever it is drawn as', async () => {
    const { laidOut } = await import('../src/sortie/placing');
    // A pane, its transcript under a 28px header, a scroller scrolled 400 down, and the text.
    const box = (
      offsetLeft: number,
      offsetTop: number,
      offsetParent: object | null,
      parentElement: object | null,
      more: object = {},
    ) =>
      ({
        offsetLeft,
        offsetTop,
        offsetParent,
        parentElement,
        scrollLeft: 0,
        scrollTop: 0,
        offsetWidth: 0,
        offsetHeight: 0,
        ...more,
      }) as unknown as HTMLElement;
    const pane = box(0, 0, null, null);
    const transcript = box(0, 28, pane, pane);
    const scroller = box(0, 0, transcript, transcript, { scrollTop: 400 });
    const text = box(190, 14, transcript, scroller, { offsetWidth: 760, offsetHeight: 1200 });
    expect(laidOut(text, pane)).toEqual({
      left: 190,
      top: 28 + 14 - 400,
      width: 760,
      height: 1200,
    });
    // Text that is not laid out against the pane has no place in it.
    expect(laidOut(text, box(0, 0, null, null))).toBeUndefined();
  });

  test("a press in the other pane of a split is that pane's own, and ends the watch", async () => {
    const { onDisplay, onOtherPane } = await import('../src/sortie/watch');
    document.body.innerHTML =
      '<main class="conversation">' +
      '<section class="thread-pane" data-pane-thread="a"><p id="mine">text</p></section>' +
      '<section class="thread-pane" data-pane-thread="b"><textarea id="theirs"></textarea></section>' +
      '</main>';
    const mine = document.getElementById('mine');
    const theirs = document.getElementById('theirs');
    // Watching a: its own pane is the display, to be turned by a drag; b's question box is not.
    expect(onDisplay(mine, 'a')).toBe(true);
    expect(onOtherPane(mine, 'a')).toBe(false);
    expect(onDisplay(theirs, 'a')).toBe(false);
    expect(onOtherPane(theirs, 'a')).toBe(true);
    // Before the watched thread is known, nothing is another's.
    expect(onOtherPane(theirs, undefined)).toBe(false);
    document.body.innerHTML = '';
  });
});

describe("a press on the reply's copy", () => {
  test('is passed to what it was copied from, and to nothing once the reply has changed shape', async () => {
    const { pairedWith, shapeOf } = await import('../src/sortie/placing');
    const own = document.createElement('div');
    own.innerHTML = '<p>Fixed in abc1234, see <a href="https://example.com/pr">the PR</a>.</p>';
    const copy = own.cloneNode(true) as Element;
    const shape = shapeOf(own);
    const hit = copy.querySelector('a')!;
    expect(pairedWith(copy, hit, own)).toBe(own.querySelector('a'));

    // The commit's name is made a link, as the chat does a moment after it draws the reply: not a
    // letter of the text changes, and the PR's link is now the second in its paragraph.
    const before = own.textContent;
    own.innerHTML =
      '<p>Fixed in <a href="https://example.com/commit">abc1234</a>, see <a href="https://example.com/pr">the PR</a>.</p>';
    expect(own.textContent).toBe(before);
    // The press on the old copy's link is not passed to the commit's link in its old place.
    expect(pairedWith(copy, hit, own)).toBeUndefined();
    // And the change of shape is seen, so the copy is taken again.
    expect(shapeOf(own)).not.toBe(shape);
    const again = own.cloneNode(true) as Element;
    expect(pairedWith(again, again.querySelectorAll('a')[1], own)).toBe(
      own.querySelectorAll('a')[1],
    );
  });
});
