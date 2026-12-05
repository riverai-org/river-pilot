import type { TranscriptPage } from '../../transcripts';
import type { Item, NeedsHuman, Thread } from '../../types';

/**
 * A Chief of Staff's morning, written by hand: the user asks what needs
 * them, and the reply moves through four projects, posting a decision for
 * each that needs the user. Each decision is a question that does not pause
 * the thread, with its context, a recommendation and a priority on Needs
 * you, as `ask_question` posts them from a thread that acts for the user.
 * Not recorded from a host.
 */
export function chiefMorning(
  chief: Thread,
  threads: Thread[],
): { page: TranscriptPage; needs: NeedsHuman[] } {
  const titled = (title: string) => threads.find((thread) => thread.title === title) ?? chief;
  let seq = 100_000;
  const at = (minute: number) => `2026-11-21T08:${String(minute).padStart(2, '0')}:00.000Z`;
  const base = (id: string, minute: number) => ({
    id,
    threadId: chief.id,
    at: at(minute),
    seq: ++seq,
    state: 'complete' as const,
    display: 'reply' as const,
  });
  const user = (id: string, minute: number, text: string): Item => ({
    ...base(id, minute),
    kind: 'user',
    text,
    message: { type: 'text', text },
  });
  const said = (id: string, minute: number, text: string): Item => ({
    ...base(id, minute),
    kind: 'assistant',
    text,
  });
  const needs: NeedsHuman[] = [];
  const asked = (
    id: string,
    minute: number,
    about: Thread,
    question: string,
    options: string[],
    brief: Pick<NeedsHuman, 'blockedOn' | 'context' | 'recommendation' | 'priority'>,
  ): Item => {
    const item: Item = {
      ...base(id, minute),
      kind: 'question',
      state: 'pending',
      text: question,
      request: {
        id,
        question: true,
        blocking: false,
        questions: [{ id, question, options }],
      },
    };
    needs.push({
      id: `decision:${chief.id}:${question}`,
      kind: 'decision',
      declaredKind: 'decision',
      dismissed: false,
      version: id,
      title: question,
      url: `thread:${about.id}`,
      threadId: chief.id,
      threadTitle: chief.title,
      since: item.at!,
      itemId: id,
      question: item,
      ...brief,
    });
    return item;
  };
  const items: Item[] = [
    user('cos-morning', 40, 'Morning. What needs me?'),
    said(
      'cos-overview',
      41,
      'Four projects moved overnight. Three things need you; everything else is running.\n\n**Payments.** The webhook retry worker finished the backoff change and its PR is green. One call is yours, below.',
    ),
    asked(
      'cos-retry-window',
      41,
      titled('Review billing webhook retries'),
      'Retry failed billing webhooks for 72 hours or 24?',
      ['72 hours', '24 hours'],
      {
        blockedOn: 'Pick the retry window before the PR merges.',
        context:
          'Stripe retries for 72 hours on its side. Ours retried for 24, so a payment that failed on a Friday night was never reconciled; that was 41 invoices last month. 72 hours closes the gap but holds up to 3× more rows in the retry table.',
        recommendation: '72 hours',
        priority: 'p0',
      },
    ),
    said(
      'cos-search',
      42,
      '**Search.** The index migration is 60% through and on schedule for Monday. Splitting the service is ready to start, but it touches the same tables.',
    ),
    asked(
      'cos-split-timing',
      42,
      titled('Split the search service'),
      'Start splitting the search service now, or after the index migration?',
      ['Start now', 'After the migration'],
      {
        blockedOn: 'Say when the split may start.',
        context:
          'Starting now saves about three days but means two workers editing `search_documents` at once; I would have to serialize their migrations by hand. After Monday the split runs alone.',
        recommendation: 'After the migration',
        priority: 'p1',
      },
    ),
    said(
      'cos-mobile',
      43,
      '**Mobile app.** 4.2 passed review. The crash rate on the beta is 0.4%, all in one Android camera path that the fix in flight removes.',
    ),
    asked(
      'cos-rollout',
      43,
      titled('Triage the flaky checkout e2e'),
      'Roll out 4.2 to 10% now, or hold for the camera fix?',
      ['Roll out to 10%', 'Hold for the fix'],
      {
        blockedOn: 'Approve or hold the staged rollout.',
        context:
          'The camera fix lands tomorrow. Rolling out now gets the new checkout to 10% of users a day early; about 1 in 250 Android users on that path would see the crash until the fix ships.',
        recommendation: 'Hold for the fix',
        priority: 'p2',
      },
    ),
    said(
      'cos-infra',
      44,
      '**Infra.** Nothing needs you. The flaky e2e is quarantined and its worker is bisecting.',
    ),
  ];
  return {
    page: { threadId: chief.id, items, related: [], before: null, latestReplyId: 'cos-infra' },
    needs,
  };
}
