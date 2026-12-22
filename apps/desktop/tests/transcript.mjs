import assert from 'node:assert/strict';
import { browser } from '@wdio/globals';

/**
 * Every item of a thread's transcript, oldest first, with each finished tool
 * call's full output: the specs check that output, which the window's own
 * (lean) pages leave out until a call is expanded.
 */
export async function readTranscript(invoke, threadId) {
  const pages = [];
  let before;
  do {
    const page = await invoke('transcript_page', {
      threadId,
      lean: false,
      ...(before === undefined ? {} : { before }),
    });
    assert.equal(page.threadId, threadId);
    assert.ok(
      page.before === null ||
        (Number.isSafeInteger(page.before) && (before === undefined || page.before < before)),
      `Transcript cursor did not advance for ${threadId}: ${before} -> ${page.before}`,
    );
    pages.push(page.items);
    before = page.before;
  } while (before !== null);
  return pages.reverse().flat();
}

/**
 * Opens every folded span in the shown transcript (the work, notices and peer
 * events between messages), as a reader clicking each summary does. A span
 * the transcript shows later stays folded until this runs again.
 */
export function openSpans() {
  return browser.execute(() => {
    for (const summary of document.querySelectorAll(
      '.messages .collapsed-updates:not([open]) > summary',
    ))
      summary.click();
  });
}
