import type { NeedsHuman, StatusActivity, Thread } from '../../types';
import type { WorkReport } from '../../workLog';

/**
 * What the four destinations read, written by hand for the sample project:
 * three things in the Inbox, two of them waiting on the user, and an empty
 * work log and status history. Not recorded from a host.
 */
export function inboxNeeds(threads: Thread[]): NeedsHuman[] {
  const need = (
    index: number,
    kind: NeedsHuman['kind'],
    title: string,
    blockedOn: string,
  ): NeedsHuman => {
    const thread = threads[index % threads.length];
    return {
      id: `lab-need-${kind}`,
      kind,
      dismissed: false,
      version: 'lab',
      title,
      blockedOn,
      url: `thread:${thread.id}`,
      threadId: thread.id,
      threadTitle: thread.title,
      since: '2026-11-16T23:41:00Z',
    };
  };
  return [
    need(
      3,
      'question',
      'Which third tide station?',
      'The agent stopped to ask which station to add.',
    ),
    need(1, 'approval', 'Run npm test', 'The agent wants to run a command outside its sandbox.'),
    need(2, 'decision', 'Keep the brute-force search?', 'Either answer lets the thread go on.'),
  ];
}

export const emptyWork: WorkReport = {
  from: '2026-11-10',
  to: '2026-11-16',
  coverage: 'Results and pull request merges recorded by threads on this host.',
  threads: [],
  warps: [],
  outcomes: [],
  merges: [],
  planned: [],
};

export const emptyStatus: StatusActivity = {
  events: [],
  before: null,
  stats: {
    threads: { running: 0, waiting: 0, idle: 4, failed: 0 },
    warpsActive: 0,
    prs: { open: 0, green: 0, awaitingApproval: 0 },
    questionsPending: 1,
    workersSpawnedToday: 0,
    prsMergedToday: 0,
  },
};
