import assert from 'node:assert/strict';
import console from 'node:console';
import { randomUUID } from 'node:crypto';
import { join } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { browser, $ } from '@wdio/globals';
import { describe, it } from 'mocha';
import { seedThreadOnReload } from './navigation-fixture.mjs';
import { seedLongTranscript } from './transcript-fixture.mjs';

async function invoke(command, args = {}) {
  const response = await browser.executeAsync(
    (command, args, done) => {
      window.__TAURI_INTERNALS__.invoke(command, args).then(
        (result) => done({ result }),
        (error) => done({ error: String(error) }),
      );
    },
    command,
    args,
  );
  assert.equal(response.error, undefined);
  return response.result;
}

/** ⌘F where the focus is, as the keyboard sends it. */
async function pressFind() {
  await browser.execute(() =>
    (document.activeElement ?? document.body).dispatchEvent(
      new window.KeyboardEvent('keydown', {
        key: 'f',
        code: 'KeyF',
        metaKey: true,
        bubbles: true,
        cancelable: true,
      }),
    ),
  );
}

/**
 * The longest the main thread goes without running a task over a second in
 * which the window does nothing. A loaded CI runner stalls an idle
 * WebKitGTK window 30–70 ms at times, so a budget for work on the main
 * thread allows for the stall the runner shows when idle.
 */
const idleGap = () =>
  browser.executeAsync((done) => {
    const channel = new window.MessageChannel();
    const started = window.performance.now();
    let last = started;
    let longest = 0;
    channel.port1.onmessage = () => {
      const now = window.performance.now();
      longest = Math.max(longest, now - last);
      last = now;
      if (now - started < 1000) channel.port2.postMessage(0);
      else done(longest);
    };
    channel.port2.postMessage(0);
  });

async function setValue(selector, value) {
  await browser.execute(
    (selector, value) => {
      const input = document.querySelector(selector);
      const prototype =
        input instanceof window.HTMLTextAreaElement
          ? window.HTMLTextAreaElement.prototype
          : window.HTMLInputElement.prototype;
      Object.getOwnPropertyDescriptor(prototype, 'value').set.call(input, value);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    },
    selector,
    value,
  );
}

const FIND = 'input[aria-label="Find in conversation"]';
// A fresh query each time: the bar leaves the page when it closes.
const bar = () => $('[role="search"][aria-label="Find in conversation"]');

async function status() {
  return $('.chat-find-status').getText();
}

async function waitStatus(test, message) {
  let last = '';
  try {
    await browser.waitUntil(async () => {
      last = await status();
      return test(last);
    });
  } catch {
    throw new Error(`${message}; the find bar shows "${last}" for "${await $(FIND).getValue()}"`);
  }
  return last;
}

/** How often `source` matches the transcript's rendered text, by the browser's own reading of it. */
async function renderedCount(source, flags) {
  return browser.execute(
    (source, flags) =>
      (document.querySelector('.messages-content').innerText.match(new RegExp(source, flags)) ?? [])
        .length,
    source,
    flags,
  );
}

/** The current match's place in the chat, where the Highlight API marks it. */
async function currentMatch() {
  return browser.execute(() => {
    if (typeof window.Highlight === 'undefined' || !window.CSS.highlights) return null;
    const [range] = window.CSS.highlights.get('chat-find-current') ?? [];
    if (!range) return { marked: window.CSS.highlights.get('chat-find')?.size ?? 0 };
    const match = range.getBoundingClientRect();
    const view = document.querySelector('.messages').getBoundingClientRect();
    const bar = document.querySelector('.chat-find').getBoundingClientRect();
    return {
      text: range.toString(),
      marked: window.CSS.highlights.get('chat-find').size,
      shown: match.top >= bar.bottom && match.bottom <= view.bottom,
    };
  });
}

/**
 * The matches of `source` on screen inside `selector`, below the find bar
 * and within every element around them that clips or scrolls, and how many
 * of them are not marked, once the page has drawn twice.
 */
async function unmarked(selector, source) {
  return browser.executeAsync(
    (selector, source, done) => {
      window.requestAnimationFrame(() =>
        window.requestAnimationFrame(() => {
          const scope = document.querySelector(selector);
          const bar = document.querySelector('.chat-find').getBoundingClientRect();
          const marked = [...window.CSS.highlights.get('chat-find')];
          const onScreen = (node, rect) => {
            if (rect.height === 0 || rect.top < bar.bottom) return false;
            for (let element = node.parentElement; element; element = element.parentElement) {
              const style = window.getComputedStyle(element);
              if (style.overflowX === 'visible' && style.overflowY === 'visible') continue;
              const box = element.getBoundingClientRect();
              if (
                rect.bottom <= box.top ||
                rect.top >= box.bottom ||
                rect.right <= box.left ||
                rect.left >= box.right
              )
                return false;
            }
            return true;
          };
          let shown = 0;
          let missing = 0;
          const walker = document.createTreeWalker(scope, window.NodeFilter.SHOW_TEXT);
          for (let node = walker.nextNode(); node; node = walker.nextNode()) {
            for (const found of node.data.matchAll(new RegExp(source, 'gi'))) {
              const range = document.createRange();
              range.setStart(node, found.index);
              range.setEnd(node, found.index + found[0].length);
              if (!onScreen(node, range.getBoundingClientRect())) continue;
              shown++;
              if (
                !marked.some(
                  (mark) => mark.startContainer === node && mark.startOffset === found.index,
                )
              )
                missing++;
            }
          }
          done({ shown, missing });
        }),
      );
    },
    selector,
    source,
  );
}

/** Waits until every match of `source` on screen inside `selector` is marked. */
async function waitMarked(selector, source, message) {
  let last;
  try {
    await browser.waitUntil(async () => {
      last = await unmarked(selector, source);
      return last.shown > 0 && last.missing === 0;
    });
  } catch {
    throw new Error(`${message}: ${JSON.stringify(last)}`);
  }
}

/** A thread whose reply follows a 300-line command output, every line a match. */
function seedLongOutput(id) {
  const output = Array.from({ length: 300 }, (_, line) => `build step ${line + 1}: needle`);
  const reply = Array.from({ length: 30 }, (_, line) => `- Reply line ${line + 1}: needle`);
  seedItems(id, [
    { kind: 'user', text: 'Show the build log' },
    {
      kind: 'tool',
      text: '',
      tool: {
        name: 'bash',
        arguments: { command: 'cat build.log', description: 'Read the build log' },
        output: output.join('\n'),
      },
    },
    {
      kind: 'assistant',
      text: [...reply, '', 'The log ends in a soft', 'wrapped line.'].join('\n'),
    },
  ]);
}

/** Writes `items` as `id`'s transcript, before the app reads it. */
function seedItems(id, items) {
  const db = new DatabaseSync(join(process.env.RIVER_PILOT_DATA_DIR, 'threads.sqlite'));
  try {
    db.exec('PRAGMA busy_timeout=5000; BEGIN IMMEDIATE');
    const insert = db.prepare('INSERT INTO items(thread_id,id,body,seq) VALUES(?,?,?,?)');
    let seq = 10000;
    items.forEach((item, at) => {
      const time = new Date(1700000000000 + at * 1000).toISOString();
      const body = { id: `${id}-${at}`, threadId: id, state: 'complete', at: time, doneAt: time };
      insert.run(id, body.id, JSON.stringify({ ...body, ...item }), seq++);
    });
    db.prepare("UPDATE sqlite_sequence SET seq=max(seq,?) WHERE name='events'").run(seq);
    db.exec('COMMIT');
  } finally {
    db.close();
  }
}

describe('Find in conversation', () => {
  it('finds text and regular expressions in the transcript as a browser does', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Find fixture', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    // Few enough matches that every turn's stay under the count's limit: find reads every turn.
    seedLongTranscript(id, 4);
    await seedThreadOnReload(id);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const composer = $('[aria-label="Message"]');
    await composer.waitForDisplayed();
    await composer.click();

    await pressFind();
    await bar().waitForDisplayed({ timeoutMsg: '⌘F did not open the find bar' });
    await browser.waitUntil(
      () =>
        browser.execute(
          () => document.activeElement?.getAttribute('aria-label') === 'Find in conversation',
        ),
      { timeoutMsg: 'the find input never took the focus' },
    );

    // Plain text ignores case and counts every match in the transcript: find
    // reads every turn not shown yet, and counts what they say.
    await setValue(FIND, 'SECOND result');
    let expected = 0;
    let first = '';
    await browser.waitUntil(
      async () => {
        expected = await renderedCount('second result', 'gi');
        first = await status();
        return (
          expected >= 4 * 200 &&
          !(await browser.execute(() =>
            [...document.querySelectorAll('[data-transcript-history] p')].some((line) =>
              line.textContent.includes('Loading earlier'),
            ),
          )) &&
          new RegExp(`^\\d+ of ${expected}$`).test(first)
        );
      },
      {
        timeoutMsg: `the find bar never counted every turn's matches; it shows "${first}" of ${expected}`,
      },
    );
    const at = Number(first.split(' ')[0]);
    const match = await currentMatch();
    if (match) {
      // Only the matches near the view are marked.
      assert.ok(match.marked > 0 && match.marked <= expected, JSON.stringify(match));
      assert.equal(match.text.toLowerCase(), 'second result');
      assert.ok(match.shown, 'the current match is not in view below the find bar');
    }
    await browser.keys('Enter');
    await waitStatus(
      (text) => text === `${(at % expected) + 1} of ${expected}`,
      'Enter did not move to the next match',
    );
    // The embedded WebKitGTK driver drops Shift from a chorded Enter, so send the keystroke itself.
    await browser.execute((selector) => {
      document.querySelector(selector).dispatchEvent(
        new window.KeyboardEvent('keydown', {
          key: 'Enter',
          code: 'Enter',
          shiftKey: true,
          bubbles: true,
          cancelable: true,
        }),
      );
    }, FIND);
    await waitStatus((text) => text === first, 'Shift+Enter did not move back');
    await $('button[aria-label="Previous match"]').click();
    await waitStatus(
      (text) => text === `${((at + expected - 2) % expected) + 1} of ${expected}`,
      'the previous-match button did not move back',
    );
    assert.ok((await currentMatch())?.shown ?? true, 'moving did not scroll to the match');

    // A match in a command's output, which scrolls on its own, scrolls that output too.
    await browser.execute(() => {
      const block = [...document.querySelectorAll('.messages .work-block')].at(-1);
      block.open = true;
      block.dispatchEvent(new Event('toggle'));
    });
    const header = '.messages .work-block[open] .run-header[aria-expanded="false"]';
    await $(header).waitForExist({ timeoutMsg: 'the opened work block shows no command' });
    await browser.execute((header) => document.querySelector(header).click(), header);
    const output = '.messages .run-block.open .run-output';
    await $(output).waitForExist({ timeoutMsg: 'the command output did not open' });
    const total = await renderedCount('second result', 'gi');
    assert.ok(total > expected, 'the opened output shows no more matches');
    await waitStatus(
      (text) => text.endsWith(` of ${total}`),
      `the opened output's matches were never counted to ${total}`,
    );
    if (match) {
      // Step with Enter to the output's last match, below its scrolled-off end.
      const nested = await browser.execute(
        (input, output, total) => {
          const scroller = document.querySelector(output);
          const inOutput = scroller.textContent.match(/second result/gi).length;
          const enter = () =>
            document.querySelector(input).dispatchEvent(
              new window.KeyboardEvent('keydown', {
                key: 'Enter',
                bubbles: true,
                cancelable: true,
              }),
            );
          const current = () => [...window.CSS.highlights.get('chat-find-current')][0];
          for (let step = 0; step < total && !scroller.contains(current().startContainer); step++)
            enter();
          for (let step = 1; step < inOutput; step++) enter();
          const match = current().getBoundingClientRect();
          const box = scroller.getBoundingClientRect();
          const view = document.querySelector('.messages').getBoundingClientRect();
          const bar = document.querySelector('.chat-find').getBoundingClientRect();
          return {
            inOutput,
            last: scroller.contains(current().startContainer),
            scrolled: scroller.scrollTop,
            shownInOutput: match.top >= box.top && match.bottom <= box.bottom,
            shownInChat: match.top >= bar.bottom && match.bottom <= view.bottom,
          };
        },
        FIND,
        output,
        total,
      );
      assert.ok(
        nested.last && nested.scrolled > 0 && nested.shownInOutput && nested.shownInChat,
        `the output's last match is not in view: ${JSON.stringify(nested)}`,
      );
    }

    // A message's time shows only on hover and is not the message: no match.
    const stamp = await browser.execute(() =>
      document.querySelector('.messages .message-meta').textContent.trim(),
    );
    assert.ok(stamp, 'the messages show no time to search for');
    await setValue(FIND, stamp);
    await waitStatus((text) => text === 'No results', `the hidden time "${stamp}" was found`);

    // A regular expression, with and without case.
    const regex = $('button[aria-label="Use regular expression"]');
    await regex.click();
    assert.equal(await regex.getAttribute('aria-pressed'), 'true');
    const matchCase = $('button[aria-label="Match case"]');
    await matchCase.click();
    await setValue(FIND, 'inspect result 1\\d\\d');
    await waitStatus((text) => text === 'No results', 'match case still matched another case');
    await matchCase.click();
    const numbered = await renderedCount('inspect result 1\\d\\d', 'gi');
    assert.ok(numbered > 0, 'the seeded transcript renders no numbered requests');
    await waitStatus(
      (text) => new RegExp(`^\\d+ of ${numbered}$`).test(text),
      `the regular expression never counted ${numbered} matches`,
    );
    await setValue(FIND, 'inspect (result');
    await waitStatus((text) => text === 'Invalid pattern', 'an invalid pattern was not reported');
    assert.equal(await $(FIND).getAttribute('aria-invalid'), 'true');
    assert.deepEqual((await currentMatch())?.marked ?? 0, 0);

    // Matches follow the transcript as a reply arrives.
    await regex.click();
    await setValue(FIND, 'Probe received');
    await waitStatus((text) => text === 'No results', 'the reply matched before it was sent');
    await composer.click();
    const lines = Array.from({ length: 24 }, (_, line) => `filler line ${line + 1}`);
    await setValue(
      '[aria-label="Message"]',
      ['send probe', ...lines, 'folded tail marker'].join('\n'),
    );
    await browser.keys('Enter');
    await waitStatus((text) => text === '1 of 1', 'the arriving reply was never found');

    // A match in the folded lines of a long message unfolds the message to show it.
    await setValue(FIND, 'folded tail marker');
    await waitStatus((text) => text === '1 of 1', 'the folded line was not counted');
    await browser.waitUntil(
      () => browser.execute(() => !!document.querySelector('.messages .bubble.expanded')),
      { timeoutMsg: 'the folded message never unfolded to show its match' },
    );
    if (match) assert.ok((await currentMatch()).shown, 'the unfolded match is not in view');

    // Escape closes the bar, unmarks the matches, and gives the focus back.
    await $(FIND).click();
    await browser.keys('Escape');
    await bar().waitForExist({ reverse: true, timeoutMsg: 'Escape did not close the find bar' });
    assert.equal((await currentMatch())?.marked ?? 0, 0);
    // The bar keeps its text for the next ⌘F, which selects it.
    await composer.click();
    await pressFind();
    await bar().waitForDisplayed();
    assert.equal(await $(FIND).getValue(), 'folded tail marker');
    await waitStatus((text) => text === '1 of 1', 'reopening did not search again');
    await browser.keys('Escape');
    await bar().waitForExist({ reverse: true });
    await browser.waitUntil(
      () => browser.execute(() => document.activeElement?.getAttribute('aria-label') === 'Message'),
      { timeoutMsg: 'closing the find bar did not return the focus to the message box' },
    );
  });

  it('keeps the window responsive while it searches a long transcript', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Find in long history', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    seedLongTranscript(id);
    await seedThreadOnReload(id);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    const users = () =>
      browser.execute(() => document.querySelectorAll('.messages .message.user').length);
    // Every turn of the history on the page, as far as scrolling up loads it.
    for (let shown = await users(); shown < 200;) {
      await browser.execute(() => {
        const viewport = document.querySelector('.messages');
        viewport.scrollTop = Math.min(300, viewport.clientHeight / 2);
        viewport.dispatchEvent(new Event('scroll'));
      });
      await browser.waitUntil(async () => (await users()) > shown, {
        timeoutMsg: `scrolling up stopped loading history at ${shown} turns`,
      });
      shown = await users();
    }
    // The longest the main thread goes without running a task.
    await browser.execute(() => {
      const channel = new window.MessageChannel();
      let last = 0;
      let longest = 0;
      let ticking = false;
      channel.port1.onmessage = () => {
        const now = window.performance.now();
        longest = Math.max(longest, now - last);
        last = now;
        if (ticking) channel.port2.postMessage(0);
      };
      window.findProbe = {
        start() {
          longest = 0;
          last = window.performance.now();
          ticking = true;
          channel.port2.postMessage(0);
        },
        stop() {
          ticking = false;
          return longest;
        },
      };
    });
    // A reply streaming into the last message, 40 tokens 25 ms apart.
    const stream = () =>
      browser.executeAsync((done) => {
        const replies = document.querySelectorAll('.messages .message.assistant .markdown p');
        const text = replies[replies.length - 1].firstChild;
        window.findProbe.start();
        let tokens = 0;
        const timer = window.setInterval(() => {
          text.data += ' token';
          if (++tokens < 40) return;
          window.clearInterval(timer);
          window.setTimeout(() => done(window.findProbe.stop()), 600);
        }, 25);
      });
    const bursts = async () => {
      const longest = [];
      for (let burst = 0; burst < 5; burst++) longest.push(Math.round(await stream()));
      return longest;
    };
    const median = (values) => [...values].sort((a, b) => a - b)[values.length >> 1];
    const closed = await bursts();

    await $('[aria-label="Message"]').click();
    await pressFind();
    await $(FIND).waitForDisplayed();
    await browser.execute(() => window.findProbe.start());
    await setValue(FIND, 'second result');
    await waitStatus((text) => text.endsWith(' of 2000+'), 'the long history was never searched');
    const first = await browser.execute(() => window.findProbe.stop());
    const open = await bursts();
    // The same bursts with find closed again, so the window's own stalls are
    // sampled on both sides of the first search.
    await $(FIND).click();
    await browser.keys('Escape');
    await bar().waitForExist({ reverse: true, timeoutMsg: 'Escape did not close the find bar' });
    const after = await bursts();
    console.log('Find while streaming:', JSON.stringify({ first, open, closed, after }));
    // Measured against what this window, in this run, does with find closed:
    // the longest of the ten streaming bursts around the search. One idle
    // sample was not: a loaded runner stalled the window 74 ms with find
    // closed, beside 9 ms idle, and the first search failed at 81 ms. A
    // search that reads and measures the transcript in one task still fails.
    const closedLongest = Math.max(...closed, ...after);
    assert.ok(
      first < Math.max(80, closedLongest + 30),
      `the first search held the main thread ${first} ms; streaming with find closed, ${closedLongest} ms at most (${[...closed, ...after].join(', ')} ms)`,
    );
    assert.ok(
      median(open) < median(closed) + 50,
      `streaming held the main thread a median ${median(open)} ms with find open (${open.join(', ')} ms), ${median(closed)} ms without (${closed.join(', ')} ms)`,
    );
  });

  it('marks every match on screen, around and inside a long scrolled output', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Find in a long output', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    seedLongOutput(id);
    await seedThreadOnReload(id);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await browser.execute(() => {
      const block = document.querySelector('.messages .work-block');
      block.open = true;
      block.dispatchEvent(new Event('toggle'));
    });
    const header = '.messages .work-block[open] .run-header[aria-expanded="false"]';
    await $(header).waitForExist({ timeoutMsg: 'the work block shows no command' });
    await browser.execute((header) => document.querySelector(header).click(), header);
    const output = '.messages .run-block.open .run-output';
    await $(output).waitForExist({ timeoutMsg: 'the command output did not open' });
    await $('[aria-label="Message"]').click();
    await pressFind();
    await $(FIND).waitForDisplayed();
    await setValue(FIND, 'needle');
    await waitStatus((text) => text.endsWith(' of 330'), 'the output and reply were not counted');
    if (!(await browser.execute(() => typeof window.Highlight !== 'undefined'))) return;

    // A chat that grows taller, with its content and scroll unchanged,
    // marks the matches it now shows.
    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.style.maxHeight = '160px';
      viewport.scrollTop = 0;
    });
    // Shrunk, it stops marking the reply's last line, far below it.
    await browser.waitUntil(
      () =>
        browser.execute(() => {
          const lines = document.querySelectorAll('.messages .message.assistant li');
          const last = lines[lines.length - 1];
          return ![...window.CSS.highlights.get('chat-find')].some((range) =>
            last.contains(range.startContainer),
          );
        }),
      { timeoutMsg: 'the shrunken chat kept marking matches far below it' },
    );
    await browser.execute(() =>
      document.querySelector('.messages').style.removeProperty('max-height'),
    );
    await waitMarked('.messages', 'needle', 'a taller chat left matches unmarked');
    // The output's hidden lines sit lower than the reply after it; the
    // reply's matches are marked all the same.
    await browser.execute(() => {
      const viewport = document.querySelector('.messages');
      viewport.scrollTop = viewport.scrollHeight;
    });
    await waitMarked('.messages', 'needle', 'matches after the output are not marked');
    // Scrolling the output by hand, in view, shows its later lines marked.
    await browser.execute((output) => {
      const scroller = document.querySelector(output);
      const viewport = document.querySelector('.messages');
      viewport.scrollTop +=
        scroller.getBoundingClientRect().top - viewport.getBoundingClientRect().top - 80;
      scroller.scrollTop = scroller.scrollHeight;
    }, output);
    await waitMarked(output, 'needle', 'matches scrolled into the output are not marked');
    // With far more matches than are marked, those on screen come first.
    await setValue(FIND, 'e');
    await waitStatus((text) => / of \d+\+?$/.test(text), 'the dense search never finished');
    await waitMarked('.messages', 'e', 'dense matches on screen are not all marked');
    // Text that wraps in the source reads on as one line, as the page shows it.
    await setValue(FIND, 'soft wrapped line');
    await waitStatus((text) => text === '1 of 1', 'a soft-wrapped line was not found as shown');
  });

  it('keeps the window responsive while it reads one very long message', async () => {
    await $('.status-bar').waitForExist();
    const id = randomUUID();
    await invoke('workflow', {
      threadId: id,
      operation: 'create',
      input: { title: 'Find in a long message', cwd: process.env.RIVER_PILOT_TEST_WORKSPACE },
    });
    const code = Array.from(
      { length: 10_000 },
      (_, line) => `const value${line} = compute(${line}, 'needle');`,
    );
    seedItems(id, [
      { kind: 'user', text: 'Show the generated table' },
      { kind: 'assistant', text: ['```ts', ...code, '```'].join('\n') },
    ]);
    await seedThreadOnReload(id);
    await browser.refresh();
    await $('.messages[data-history-loaded="true"]').waitForExist();
    await browser.waitUntil(
      () =>
        browser.execute(
          () =>
            (document.querySelector('.messages .message.assistant pre')?.textContent ?? '').length >
            400_000,
        ),
      { timeout: 30_000, timeoutMsg: 'the long message never rendered' },
    );
    await $('[aria-label="Message"]').click();
    await pressFind();
    await $(FIND).waitForDisplayed();
    const idle = await idleGap();
    const longest = await browser.executeAsync((selector, done) => {
      const channel = new window.MessageChannel();
      let last = window.performance.now();
      let longest = 0;
      let ticking = true;
      channel.port1.onmessage = () => {
        const now = window.performance.now();
        longest = Math.max(longest, now - last);
        last = now;
        if (ticking) channel.port2.postMessage(0);
      };
      channel.port2.postMessage(0);
      const viewport = document.querySelector('.messages');
      const from = viewport.scrollTop;
      const input = document.querySelector(selector);
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(
        input,
        'needle',
      );
      input.dispatchEvent(new Event('input', { bubbles: true }));
      const started = window.performance.now();
      const searched = () => {
        const status = document.querySelector('.chat-find-status').textContent;
        if (!/ of /.test(status) && window.performance.now() - started < 15_000)
          return window.setTimeout(searched, 5);
        ticking = false;
        done({ longest, status, scrolled: viewport.scrollTop - from });
      };
      searched();
    }, FIND);
    // Reading and measuring this one message at once held the thread 75–107
    // ms here; in slices, 29–34 ms.
    assert.match(longest.status, / of 2000\+$/);
    // The chat opens at the bottom of the message, past the 2000 matches the
    // search keeps: it stays there, and does not jump up to the last of them.
    assert.equal(longest.scrolled, 0, 'the search scrolled the chat away from its end');
    assert.ok(
      longest.longest < Math.max(60, idle + 30),
      `the search held the main thread ${longest.longest} ms; idle, ${idle} ms`,
    );
  });
});
