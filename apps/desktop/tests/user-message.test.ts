import { describe, expect, it } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { UserMessage } from '../src/ThreadChat';
import { questionCopyText, questionReplies, userMessageText } from '../src/userMessage';
import type { Item } from '../src/types';

const question: Item = {
  id: 'question-id',
  threadId: 'thread',
  kind: 'question',
  state: 'resolved',
  text: 'どちらにしますか？',
  request: {
    id: 'question-id',
    question: true,
    questions: [
      {
        id: 'question-id',
        question: 'どちらにしますか？',
        answer: { selected: ['最初'], text: '追加の説明' },
      },
    ],
  },
};
const message: Item = {
  id: 'message-id',
  threadId: 'thread',
  kind: 'user',
  state: 'complete',
  text: 'ordinary input',
};

describe('user message presentation', () => {
  it('renders answer and attachment labels without transport IDs or stored paths', () => {
    const attachment = {
      path: '/saved/opaque-internal-id.png',
      name: '画面.png',
      mediaType: 'image/png',
    };
    const item = {
      ...message,
      answerTo: question.id,
      text: JSON.stringify({ id: question.id }),
      attachments: [attachment],
    };
    const html = renderToStaticMarkup(
      createElement(UserMessage, {
        item,
        question,
        fail: (error) => {
          throw error;
        },
      }),
    );
    expect(html).not.toContain(question.id);
    expect(html).not.toContain(attachment.path);
    expect(html).toContain(attachment.name);
    // The picture shows as a thumbnail, read from the host by its path, which the markup never names.
    expect(html).toContain('image-preview-attachment');
    for (const choice of question.request!.questions![0].answer!.selected)
      expect(html).toContain(choice);
  });
  it('uses the structured answer without showing the transport prompt', () => {
    const item = { ...message, answerTo: question.id };
    const original = questionReplies([question]).get(item.answerTo);
    expect(original).toBe(question);
    const answer = question.request!.questions![0].answer!;
    expect(userMessageText(item, original)).toBe([...answer.selected, answer.text].join('\n\n'));
  });
  it('links existing answer messages by their generated ID, not English prose', () => {
    const item = { ...message, id: `answer-${question.id}` };
    const original = questionReplies([message, question]).get(item.id);
    expect(original).toBe(question);
    expect(userMessageText(item, original)).toBe(
      userMessageText({ ...item, answerTo: question.id }, question),
    );
    expect(questionReplies([message]).size).toBe(0);
  });
  it('shows skipped answers as skipped instead of an empty reply', () => {
    const skipped = {
      ...question,
      request: {
        ...question.request!,
        questions: [
          { ...question.request!.questions![0], answer: { selected: [], text: '', skipped: true } },
        ],
      },
    };
    expect(userMessageText({ ...message, answerTo: skipped.id }, skipped)).toBe('Skipped');
  });
  it('pairs every batch answer with its question in the visible user message', () => {
    const questions = [
      ...question.request!.questions!,
      {
        id: 'second-question',
        question: 'Quelles options ?',
        answer: { selected: ['Un', 'Deux'], text: 'Détails' },
      },
    ];
    const original = { ...question, request: { ...question.request!, questions } };
    const text = userMessageText({ ...message, answerTo: original.id }, original);
    expect(text.split('\n\n')).toEqual(
      questions.flatMap((entry) => [entry.question, ...entry.answer!.selected, entry.answer!.text]),
    );
    expect(text).not.toContain(message.text);
    expect(text).not.toContain(questions[1].id);
  });
  it('preserves ordinary user text and hides transport data for unavailable questions', () => {
    expect(userMessageText(message)).toBe(message.text);
    expect(userMessageText({ ...message, answerTo: 'unavailable' })).toHaveLength(0);
  });
  it('does not add empty paragraphs to choice-only or free-text answers', () => {
    for (const answer of [
      { selected: ['一', '二'], text: '' },
      { selected: [], text: '追加の説明' },
    ]) {
      const original = {
        ...question,
        request: {
          ...question.request!,
          questions: [{ ...question.request!.questions![0], answer }],
        },
      };
      expect(userMessageText(message, original)).toBe(
        [...answer.selected, answer.text].filter(Boolean).join('\n\n'),
      );
    }
  });
  it('copies a question row as each question with the answer it shows', () => {
    expect(questionCopyText(question)).toBe('どちらにしますか？\n最初 · 追加の説明');
    const open = {
      ...question,
      request: { ...question.request!, questions: [{ id: 'q', question: 'Which?' }] },
    };
    expect(questionCopyText(open)).toBe(question.text);
  });
});
