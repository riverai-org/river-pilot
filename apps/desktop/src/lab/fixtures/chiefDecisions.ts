import type { TranscriptPage } from '../../transcripts';
import type { Item, NeedsHuman, Thread } from '../../types';

/**
 * A Chief of Staff's evening across four projects, written by hand: captains
 * report in turn, the Chief of Staff answers each and posts decisions without
 * naming what they are about, and the user sends one message to every warp and
 * one from Research. Not recorded from a host.
 */
export function chiefEvening(
  chief: Thread,
  threads: Thread[],
): { page: TranscriptPage; needs: NeedsHuman[] } {
  const titled = (title: string) => threads.find((thread) => thread.title === title)!;
  const forecast = titled('Forecast captain');
  const research = titled('Research captain');
  const riverPilot = titled('River Pilot captain');
  const stations = titled('Stations captain');
  let seq = 200_000;
  let minute = 0;
  const base = (id: string) => ({
    id,
    threadId: chief.id,
    at: `2026-11-24T02:${String(10 + minute++).padStart(2, '0')}:00.000Z`,
    seq: ++seq,
    state: 'complete' as const,
    display: 'reply' as const,
  });
  const user = (id: string, text: string): Item => ({
    ...base(id),
    kind: 'user',
    text,
    message: { type: 'text', text },
  });
  const from = (id: string, sender: Thread, text: string): Item => ({
    ...base(id),
    kind: 'peer',
    from: sender.id,
    text,
    peer: { kind: 'message' },
  });
  const said = (id: string, text: string): Item => ({ ...base(id), kind: 'assistant', text });
  const needs: NeedsHuman[] = [];
  const asked = (
    id: string,
    question: string,
    options: string[],
    brief: Pick<NeedsHuman, 'blockedOn' | 'context' | 'recommendation' | 'priority'>,
    about?: Thread,
  ): Item => {
    const item: Item = {
      ...base(id),
      kind: 'question',
      state: 'pending',
      text: question,
      request: { id, question: true, blocking: false, questions: [{ id, question, options }] },
    };
    needs.push({
      id: `decision:${chief.id}:${question}`,
      kind: 'decision',
      declaredKind: 'decision',
      dismissed: false,
      version: id,
      title: question,
      url: `thread:${(about ?? chief).id}`,
      threadId: chief.id,
      threadTitle: chief.title,
      since: item.at!,
      itemId: id,
      question: item,
      ...brief,
    });
    return item;
  };
  const answered: Item = {
    ...base('eve-cadence'),
    kind: 'question',
    state: 'resolved',
    text: 'Checkpoint every 15 minutes at 32 GPUs?',
    request: {
      id: 'eve-cadence',
      question: true,
      blocking: false,
      questions: [
        {
          id: 'eve-cadence',
          question: 'Checkpoint every 15 minutes at 32 GPUs?',
          options: ['Every 15 minutes', 'Keep 5 minutes'],
          answer: { selected: ['Every 15 minutes'], text: '' },
        },
      ],
    },
  };
  const items: Item[] = [
    from(
      'eve-forecast-report',
      forecast,
      'Captain → CoS: the 16-GPU dress rehearsal passed every check: 420 ms per step, save, eval and bit-exact restore.',
    ),
    said(
      'eve-forecast-reply',
      'The Forecast dress rehearsal passed at 16 GPUs: 420 ms per step, with save, eval and a bit-exact restore. The launch commit is ready.',
    ),
    answered,
    asked(
      'eve-forecast-reservation',
      'Create the Forecast reservation for 4 nodes now?',
      ['Create it now', 'Wait for a date'],
      {
        blockedOn: 'Say whether the reservation may be created.',
        context:
          'The run is ready and the nodes are free tonight. A reservation holds all 4 nodes from the moment it is created, so creating it before you pick a date keeps other jobs off the pool until then.',
        recommendation: 'Wait for a date',
        priority: 'p1',
      },
    ),
    from(
      'eve-research-report',
      research,
      'The consolidated archive plan is up: a1b2c3d4, rev 4, renamed "Rainfall archive: near-term scope".',
    ),
    said(
      'eve-research-reply',
      'The archive rescope is up as one plan. It replaces the earlier versions and the separate review of the pipeline. Nothing runs until you click Build.\n\n- **Next run:** the cleaned 12M-row slice at a 5% sample.\n- **Next 24 hours:** CPU only, about $40.\n- **Day 3, if the pilots pass:** the full backfill, about $400.',
    ),
    asked(
      'eve-pipeline',
      'Scale the rainfall-archive work up inside the existing pipeline?',
      ['Yes', 'No'],
      {
        blockedOn: 'Approve the approach.',
        context:
          'We would do the work in the pipeline that already processed the baseline archive, not build a second one beside it. 24 hours of CPU work: fix the per-task overhead, pin the station list, bucket to 15-minute intervals, and mask repeats.',
        recommendation: 'Yes',
        priority: 'p2',
      },
    ),
    asked(
      'eve-spend',
      'Spend $40 on the 24-hour CPU pilots now?',
      ['Approve $40 now; ask again before the $400', 'Approve both', 'Hold'],
      {
        blockedOn: 'Approve the spend.',
        context: 'No GPU. The full backfill is gated on the pilots passing.',
        recommendation: 'Approve $40 now; ask again before the $400',
        priority: 'p2',
      },
    ),
    asked(
      'eve-repeats',
      'Skip repeated readings within a station, and mask repeats across views?',
      ['Yes, as recommended', 'Other'],
      {
        blockedOn: 'Pick the repeat policy.',
        context:
          'About half of the bytes in one view are repeated readings within a station, and nothing removes repeats across the three views.',
        recommendation: 'Yes, as recommended',
        priority: 'p2',
      },
    ),
    asked(
      'eve-freeze',
      'Should the Research captain own the next data freeze, with the output landing beside the existing caches under a new suffix?',
      ['Research captain owns it; land as proposed', 'Other'],
      {
        blockedOn: 'Name the freeze owner and the output location.',
        context: 'The next run uses the only training-ready slice of this data that exists today.',
        recommendation: 'Research captain owns it; land as proposed',
        priority: 'p2',
      },
    ),
    user('eve-sitrep', 'in the meantime, sitrep plz'),
    said(
      'eve-sitrep-reply',
      '**Sitrep.**\n\n- **Forecast:** ready to launch, waiting on your date.\n- **Research:** the archive rescope is up; three decisions are yours.\n- **River Pilot:** plan chips are green and wait on your go.\n- **Stations:** quiet.',
    ),
    from('eve-river-pilot-report', riverPilot, 'Captain → CoS: #145 is green and approved.'),
    said(
      'eve-river-pilot-reply',
      'The plan-chips PR is green and approved. Its screenshots are in the description: dark mode, light mode, and the owning thread opened to its plan after a click.',
    ),
    asked(
      'eve-chips',
      'Merge the plan-chips PR?',
      ['Merge it', 'Hold'],
      {
        blockedOn: 'Your go to merge.',
        context: 'Green, approved, and it changes only how a plan link is drawn in a message.',
        recommendation: 'Merge it',
        priority: 'p3',
      },
      riverPilot,
    ),
    user('eve-share', 'what does the 5% share buy us over 2%?'),
    said(
      'eve-share-reply',
      'At a 5% share, the archive gives a small, clean gain on forecasts and about 13% on rainfall at stations the model never saw. At 2% the second effect was inside the noise.',
    ),
    from(
      'eve-stations-report',
      stations,
      'Captain → CoS: all 4 stations reporting, 8 sensors in range.',
    ),
    said('eve-stations-reply', 'The stations are healthy: 4 reporting, every sensor in range.'),
  ];
  return {
    page: {
      threadId: chief.id,
      items,
      related: [],
      before: null,
      latestReplyId: 'eve-stations-reply',
    },
    needs,
  };
}
