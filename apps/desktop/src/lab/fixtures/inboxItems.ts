import type { Batch, Entry } from '../../rows';
import type { Item, NeedsHuman, Thread } from '../../types';

/**
 * An Inbox with one of each declared kind, written by hand for the sample
 * project: a question and an approval with the open items behind them, so
 * both are answered in place, then a pull request, an action, three
 * decisions as a Chief of Staff posts them (each with its question in the
 * transcript, its context, a recommendation, and a priority), and a
 * dismissed decision. Not recorded from a host.
 */
export function inboxItems(threads: Thread[], rows: Batch): { rows: Batch; needs: NeedsHuman[] } {
  const at = '2026-11-16T23:41:00Z';
  const [first, second, third, fourth] = [0, 1, 2, 3].map((n) => threads[n % threads.length]);
  const question: Item = {
    id: 'lab-question',
    threadId: fourth.id,
    kind: 'question',
    state: 'pending',
    text: 'Which third tide station should I add?',
    at,
    request: {
      id: 'lab-question',
      question: true,
      questions: [
        {
          id: 'station',
          question: 'Which third tide station should I add to `src/stations.js`?',
          options: ['Boston, MA', 'Seattle, WA', 'San Francisco, CA'],
        },
        {
          id: 'test',
          question: 'Do you want a test for the new station?',
          options: ['Yes, add a test', 'No test needed'],
        },
      ],
    },
  };
  const approval: Item = {
    id: 'lab-approval',
    threadId: second.id,
    kind: 'approval',
    state: 'pending',
    text: 'npm install --save-dev typescript',
    at,
    request: { id: 'lab-approval-request', question: false },
  };
  // Decisions a thread that acts for the user posts: each puts a question that
  // does not pause the thread into its transcript, as `ask_question` does.
  const asked = (id: string, thread: Thread, text: string, options: string[]): Item => ({
    id,
    threadId: thread.id,
    kind: 'question',
    state: 'pending',
    text,
    at,
    request: {
      id,
      question: true,
      blocking: false,
      questions: [{ id, question: text, options }],
    },
  });
  const search = asked('lab-decision-search', third, 'Keep the brute-force search?', [
    'Keep it',
    'Switch to the interval tree',
  ]);
  const deploy = asked(
    'lab-decision-deploy',
    first,
    'Deploy the tide API to staging before the demo?',
    ['Deploy now', 'Wait for the cache fix'],
  );
  const units = asked('lab-decision-units', fourth, 'Show heights in feet or metres?', [
    'Feet',
    'Metres',
    'Follow the station',
  ]);
  const decisions = [search, deploy, units];
  const entries: Entry[] = [question, approval, ...decisions].map((item, index) => ({
    tbl: 'items',
    key: JSON.stringify([item.threadId, item.id]),
    thread: item.threadId,
    seq: rows.through + index + 1,
    row: { seq: rows.through + index + 1, body: item },
  }));
  const need = (
    id: string,
    kind: NeedsHuman['kind'],
    thread: Thread,
    title: string,
    more: Partial<NeedsHuman> = {},
  ): NeedsHuman => ({
    id: `lab-need-${id}`,
    kind,
    dismissed: false,
    version: 'lab',
    title,
    url: `thread:${thread.id}`,
    threadId: thread.id,
    threadTitle: thread.title,
    since: at,
    ...more,
  });
  return {
    rows: {
      ...rows,
      entries: [...rows.entries, ...entries],
      through: rows.through + entries.length,
    },
    needs: [
      need('question', 'question', fourth, question.request!.questions![0].question, {
        itemId: question.id,
      }),
      need('approval', 'approval', second, approval.text, { itemId: approval.id }),
      need('pr', 'pr_approval', second, 'Fix formatDuration rounding', {
        declaredKind: 'pr_approval',
        url: 'https://github.com/example/tidewatch/pull/12',
        action: 'merge',
      }),
      need('action', 'decision', third, 'Rotate the NOAA API token', {
        declaredKind: 'action',
        body: '1. Open the NOAA developer page.\n2. Create a new token.\n3. Put it in `.env`.',
        due: '2026-11-20T17:00:00Z',
      }),
      need('deploy', 'decision', first, deploy.text, {
        declaredKind: 'decision',
        itemId: deploy.id,
        question: deploy,
        blockedOn: 'Say whether staging gets this build before the 3 pm demo.',
        context:
          "The demo at 3 pm runs against staging, which still has last week's build without the Boston station. The new build passes CI, but its cache can serve a stale forecast for up to ten minutes after a deploy. Deploying now gives the demo the new station; waiting for [#14](https://github.com/example/tidewatch/pull/14) avoids the stale window but misses the demo.",
        recommendation: 'Deploy now',
        priority: 'p0',
      }),
      need('decision', 'decision', third, search.text, {
        declaredKind: 'decision',
        itemId: search.id,
        question: search,
        blockedOn: 'Either answer lets the thread go on.',
        context:
          '`nextHighTide` scans every prediction, about 40 ms per station today. An interval tree brings that under 1 ms but adds a dependency and 200 lines. Nothing is slow yet; the scan matters only once we pass about 50 stations.',
        recommendation: 'Keep it',
        priority: 'p1',
      }),
      need('units', 'decision', fourth, units.text, {
        declaredKind: 'decision',
        itemId: units.id,
        question: units,
        blockedOn: 'Pick the unit the chart shows by default.',
        context:
          'NOAA reports US stations in feet and the two new Canadian stations in metres. The chart converts everything to feet today, so the Canadian readings look odd next to their official tables.',
        recommendation: 'Follow the station',
        priority: 'p3',
      }),
      need('dismissed', 'decision', first, 'Rename the CLI binary?', {
        declaredKind: 'decision',
        dismissed: true,
      }),
    ],
  };
}
