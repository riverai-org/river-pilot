import type { CollapsedSpan, TranscriptEntry } from './transcriptView';
import type { Item } from './types';

/** A `notify_user` message that answers what the user typed while the thread worked. */
export interface AnswerLink {
  answer: Item;
  /** The message it answers, when that is on screen. */
  question?: Item;
  /** Only folded work lies between them, so the answer needs no quote of the question. */
  adjacent: boolean;
}

/**
 * Pairs each answer on screen with the message it answers, from the rows the
 * transcript shows in order: by answer ID and by question ID.
 */
export function answerLinks(rows: readonly (TranscriptEntry | CollapsedSpan)[]) {
  const answers = new Map<string, AnswerLink>();
  const questions = new Map<string, AnswerLink>();
  const position = new Map<string, number>();
  rows.forEach((row, index) => {
    if (row.kind === 'user') position.set(row.id, index);
  });
  rows.forEach((row, index) => {
    if (row.kind !== 'assistant' || !row.answers) return;
    const at = position.get(row.answers);
    const question = at === undefined ? undefined : (rows[at] as Item);
    const adjacent =
      at !== undefined &&
      at < index &&
      rows.slice(at + 1, index).every((between) => folded.has(between.kind));
    const link = { answer: row, question, adjacent };
    answers.set(row.id, link);
    if (question && !questions.has(question.id)) questions.set(question.id, link);
  });
  return { answers, questions };
}

/** Rows that show only as a folded summary of work. */
const folded = new Set<string>(['work', 'collapsed']);
