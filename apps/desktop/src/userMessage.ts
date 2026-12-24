import type { Item, Message, PageReply, PlanTask } from './types';
import type { MachineFileRequest } from './workspace';

/**
 * Where a page reply's From chip opens its source: the file on the machine the
 * reply recorded (`null` for this one), whatever thread shows the chip; a
 * reply that names no machine, or no absolute path, in its thread's workspace.
 */
export function pageReplySource(
  page: PageReply,
  selfHost: string,
  threadId: string,
): { machine: MachineFileRequest } | { workspace: string } {
  if (page.host && page.path.startsWith('/'))
    return {
      machine: { path: page.path, host: page.host === selfHost ? null : page.host, threadId },
    };
  return { workspace: page.path };
}

/** A question row's text to copy: each question with the answer it shows, and a form's note. */
export function questionCopyText(item: Item): string {
  const questions = item.request?.questions ?? [];
  if (!questions.some((question) => question.answer)) return item.text;
  const note = item.request?.form?.note;
  return questions
    .map((question) => {
      const answer = question.answer;
      const value = answer?.skipped
        ? 'Skipped'
        : [...(answer?.selected ?? []), answer?.text ?? '']
            .filter((part) => part.trim())
            .join(' · ');
      return [question.question, value].filter(Boolean).join('\n');
    })
    .concat(note ? [noteLine(note)] : [])
    .join('\n\n');
}

export function questionReplies(items: readonly Item[]): Map<string, Item> {
  const questions = new Map<string, Item>();
  for (const item of items) {
    if (item.kind !== 'question') continue;
    questions.set(item.id, item);
    questions.set(`answer-${item.id}`, item);
  }
  return questions;
}

/**
 * What a user-side item is: its `message`, or for an item from a host that
 * predates it, what its flags say. Read flags only for that fallback.
 */
export function messageOf(item: Item): Message {
  if (item.message) return item.message;
  if (item.answerTo)
    return { type: 'answer', question: item.answerTo, questions: [], via: 'question' };
  if (item.interruptedAt)
    return { type: 'notice', notice: { kind: 'interrupted', since: item.interruptedAt } };
  if (item.from) return { type: 'request', from: item.from, text: item.text };
  if (item.scheduled) return { type: 'notice', notice: { kind: 'reminder', text: item.text } };
  return { type: 'text', text: item.text };
}

/** When the turn a resume message picks up was cut short, for a resume message. */
export function interruptedSince(item: Item): string | undefined {
  const message = messageOf(item);
  return message.type === 'notice' && message.notice.kind === 'interrupted'
    ? message.notice.since
    : undefined;
}

/**
 * The questions an answer message carries; for an item from a host that
 * predates messages, its question item's, or the copy on the item itself.
 */
export function answeredQuestions(item: Item, question?: Item) {
  const message = messageOf(item);
  const own = message.type === 'answer' ? message.questions : [];
  if (own.length) return own;
  return question?.request?.questions ?? item.request?.questions ?? [];
}

/** The note for the whole form an answer carries, when its questions were asked as one. */
export function answerNote(item: Item, question?: Item): string | undefined {
  const message = messageOf(item);
  return (
    (message.type === 'answer' ? message.form?.note : undefined) ??
    question?.request?.form?.note ??
    item.request?.form?.note
  );
}

/** How a form's note reads where its answers are copied. */
export const noteLine = (note: string) => `Note: ${note}`;

const PLAN_BUILD_PREFIX =
  'Implement this reviewed plan. Keep its task statuses current with update_plan (';
const PLAN_BUILD_TASKS_MARKER = '\n\nTasks:\n';
const PLAN_TASK_STATUSES = new Set<PlanTask['status']>([
  'pending',
  'in_progress',
  'completed',
  'cancelled',
]);

export interface PlanBuildMessage {
  /** Plan instructions, title, summary, and Markdown body before the `Tasks:` section. */
  body: string;
  /** Parsed task snapshot from the trailing `Tasks:` JSON array. */
  tasks: PlanTask[];
}

function isPlanTask(entry: unknown): entry is PlanTask {
  if (!entry || typeof entry !== 'object') return false;
  const candidate = entry as Record<string, unknown>;
  return (
    typeof candidate.id === 'string' &&
    typeof candidate.content === 'string' &&
    typeof candidate.status === 'string' &&
    PLAN_TASK_STATUSES.has(candidate.status as PlanTask['status'])
  );
}

/**
 * Splits a Build-plan prompt into its Markdown body and structured task list.
 * Accepts both the fenced ```` ```json ```` format emitted by current daemons
 * and the legacy unfenced `Tasks:\n[...]` format already persisted in SQLite.
 */
export function parsePlanBuildMessage(text: string): PlanBuildMessage | null {
  if (!text.startsWith(PLAN_BUILD_PREFIX)) return null;
  const markerAt = text.lastIndexOf(PLAN_BUILD_TASKS_MARKER);
  if (markerAt === -1) return null;
  const tail = text.slice(markerAt + PLAN_BUILD_TASKS_MARKER.length).trim();
  let jsonText: string;
  const fenced = /^(`{3,})(?:json)?\r?\n([\s\S]*?)\r?\n\1$/.exec(tail);
  if (fenced) {
    jsonText = fenced[2];
  } else if (tail.startsWith('[')) {
    jsonText = tail;
  } else {
    return null;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(jsonText);
  } catch {
    return null;
  }
  if (!Array.isArray(parsed) || !parsed.every(isPlanTask)) return null;
  return {
    body: text.slice(0, markerAt),
    tasks: parsed,
  };
}

/** Structured Build-plan data for a user message item, or `null` for ordinary messages. */
export function planBuildMessage(item: Item, question?: Item): PlanBuildMessage | null {
  const message = messageOf(item);
  if (message.type === 'answer' || question) return null;
  if (message.type !== 'text' || message.page) return null;
  return parsePlanBuildMessage(message.text);
}

/** Plain Markdown representation of a Build-plan message for clipboard copy. */
export function planBuildCopyText(planBuild: PlanBuildMessage): string {
  if (planBuild.tasks.length === 0) return planBuild.body;
  const lines = planBuild.tasks.map((task) => {
    switch (task.status) {
      case 'completed':
        return `- [x] ${task.content}`;
      case 'in_progress':
        return `- [/] ${task.content}`;
      case 'cancelled':
        return `- [ ] ~~${task.content}~~ (cancelled)`;
      default:
        return `- [ ] ${task.content}`;
    }
  });
  return `${planBuild.body}\n\nTasks:\n${lines.join('\n')}`;
}

/** What a user item shows; `question` is the question item an answer replies to. */
export function userMessageText(item: Item, question?: Item): string {
  const message = messageOf(item);
  if (message.type === 'answer' || question) {
    const questions = answeredQuestions(item, question);
    const note = answerNote(item, question);
    return questions
      .flatMap((question) => {
        if (!question.answer) return [];
        const parts = question.answer.skipped
          ? ['Skipped']
          : [...question.answer.selected, question.answer.text];
        if (questions.length > 1) parts.unshift(question.question);
        return parts.filter((part) => part.trim());
      })
      .concat(note ? [noteLine(note)] : [])
      .join('\n\n');
  }
  const built = planBuildMessage(item, question);
  if (built) return planBuildCopyText(built);
  if (!item.message) return item.text;
  if (message.type === 'notice')
    switch (message.notice.kind) {
      case 'tick':
        return `Tick · no event woke this thread for ${message.notice.minutes} min`;
      case 'reminder':
        return `Reminder: ${message.notice.text}`;
      case 'interrupted':
        return item.text;
      case 'restart':
        return message.notice.text;
    }
  if (message.type === 'text') return message.page ? message.page.text : message.text;
  if (message.type === 'request') return message.text;
  return item.text;
}
