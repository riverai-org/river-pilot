// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { QuestionCard, explainPrompt } from '../src/QuestionCard';
import { Actions, localActions } from '../src/hooks';
import { KeyConfig } from '../src/keys';
import { defaultConfig, type Item } from '../src/types';
import { readFileSync } from 'node:fs';

const { workflow } = vi.hoisted(() => ({ workflow: vi.fn() }));
vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (
    command: string,
    args: {
      answer: { threadId: string; question: string; answers: unknown };
      threadId: string;
      operation: string;
      input: object;
    },
  ) =>
    command === 'compose_answer'
      ? workflow(args.answer.threadId, 'answer_question', {
          id: args.answer.question,
          answers: args.answer.answers,
        })
      : command === 'workflow'
        ? workflow(args.threadId, args.operation, args.input)
        : Promise.resolve(null),
}));
let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const question = (id = 'q', multiple = false, options = ['First', 'Second', 'Third']): Item => ({
  id,
  threadId: 'thread',
  kind: 'question',
  state: 'pending',
  text: 'Choose an approach',
  request: {
    id,
    question: true,
    questions: [{ id, question: 'Choose an approach', multiple, options }],
  },
});

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.mocked(workflow).mockReset().mockResolvedValue(null);
  fail.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});
async function key(target: Element, key: string, modifiers: KeyboardEventInit = {}) {
  const event = new KeyboardEvent('keydown', {
    key,
    bubbles: true,
    cancelable: true,
    ...modifiers,
  });
  await act(async () => {
    target.dispatchEvent(event);
  });
  return event;
}
async function type(input: HTMLTextAreaElement, value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input,
      value,
    );
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it('starts each choice row with its mark and ends it with its letter under the full application stylesheet', async () => {
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  try {
    await act(async () => root.render(<QuestionCard item={question()} fail={fail} />));
    const choice = container.querySelector('.question-option')!;
    expect(getComputedStyle(choice).justifyContent).toBe('flex-start');
    expect(choice.firstElementChild!.matches('svg.question-option-mark')).toBe(true);
    expect(getComputedStyle(choice.querySelector('.markdown')!).flexGrow).toBe('1');
    expect(choice.lastElementChild!.matches('kbd')).toBe(true);
  } finally {
    style.remove();
  }
});

it('marks single-answer choices as radios and multi-select choices as counted checkboxes', async () => {
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} autoFocus />));
  const [single, multi] = container.querySelectorAll('fieldset');
  const marks = (field: Element) => [...field.querySelectorAll('.question-option-mark')];
  expect(
    marks(single).every((mark) => mark.querySelector('circle') && !mark.querySelector('rect')),
  ).toBe(true);
  expect(
    marks(multi).every((mark) => mark.querySelector('rect') && !mark.querySelector('circle')),
  ).toBe(true);
  expect(single.querySelector('.question-option-dot, path')).toBeNull();
  expect(multi.querySelector('.question-selection-count')).toBeNull();

  await key(single.querySelector('button')!, 'b');
  expect(marks(single).map((mark) => !!mark.querySelector('.question-option-dot'))).toEqual([
    false,
    true,
  ]);
  expect(single.querySelector('.question-selection-count')).toBeNull();

  await key(multi.querySelector('button')!, 'a');
  await key(document.activeElement!, 'c');
  expect(marks(multi).map((mark) => !!mark.querySelector('path'))).toEqual([true, false, true]);
  expect(multi.querySelector('.question-selection-count')!.textContent).toMatch(/\b2\b/);
  await key(document.activeElement!, 'a');
  expect(multi.querySelector('.question-selection-count')!.textContent).toMatch(/\b1\b/);
});

it.each([undefined, true, false])('shows queue status only for blocking=%s', async (blocking) => {
  const item = question();
  item.request!.blocking = blocking;
  await act(async () => root.render(<QuestionCard item={item} fail={fail} />));
  expect(container.querySelector('.question-paused') !== null).toBe(blocking !== false);
});

it('focuses choices, selects B, and submits on Enter without a mouse', async () => {
  await act(async () => root.render(<QuestionCard item={question()} fail={fail} autoFocus />));
  const choices = container.querySelectorAll<HTMLButtonElement>('.question-option');
  expect(document.activeElement).toBe(choices[0]);
  expect([...container.querySelectorAll('kbd')].map((element) => element.textContent)).toEqual([
    'A',
    'B',
    'C',
  ]);
  await key(choices[0], 'b');
  expect(choices[1].getAttribute('aria-pressed')).toBe('true');
  expect(document.activeElement).toBe(choices[1]);
  await key(choices[1], 'Enter');
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: ['Second'], text: '' } },
  });
  expect(localStorage.getItem('river-pilot:question:thread:q')).toBeNull();
});

it('selects an option by clicking its letter button without a separate radio control', async () => {
  await act(async () => root.render(<QuestionCard item={question()} fail={fail} autoFocus />));
  expect(container.querySelector('input')).toBeNull();
  const choice = container.querySelectorAll<HTMLButtonElement>('.question-option')[1];
  await act(async () => choice.querySelector('kbd')!.click());
  expect(choice.getAttribute('aria-pressed')).toBe('true');
  await key(choice, 'Enter');
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: ['Second'], text: '' } },
  });
});

it.each(['click', 'shortcut'] as const)(
  'deselects a single choice by %s, persists it, and allows a text-only answer',
  async (method) => {
    await act(async () => root.render(<QuestionCard item={question()} fail={fail} />));
    const choices = container.querySelectorAll<HTMLButtonElement>('.question-option');
    async function activate(index: number) {
      if (method === 'click') await act(async () => choices[index].click());
      else await key(choices[index], 'abc'[index]);
    }
    await activate(0);
    await activate(1);
    expect([...choices].map((choice) => choice.getAttribute('aria-pressed'))).toEqual([
      'false',
      'true',
      'false',
    ]);
    await activate(1);
    expect([...choices].every((choice) => choice.getAttribute('aria-pressed') === 'false')).toBe(
      true,
    );
    expect(container.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled).toBe(
      true,
    );
    await key(choices[1], 'Enter');
    expect(workflow).not.toHaveBeenCalled();
    expect(JSON.parse(localStorage.getItem('river-pilot:question:thread:q')!)).toEqual({
      selected: [],
      text: '',
    });

    await act(async () => root.unmount());
    root = createRoot(container);
    await act(async () => root.render(<QuestionCard item={question()} fail={fail} />));
    expect(container.querySelector('.question-option[aria-pressed="true"]')).toBeNull();
    const input = container.querySelector('textarea')!;
    await type(input, 'My own answer');
    const choice = container.querySelector<HTMLButtonElement>('.question-option')!;
    await act(async () => choice.click());
    await act(async () => choice.click());
    expect(input.value).toBe('My own answer');
    expect(choice.getAttribute('aria-pressed')).toBe('false');
    expect(container.querySelector<HTMLButtonElement>('button[type="submit"]')!.disabled).toBe(
      false,
    );
    await key(input, 'Enter');
    expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'answer_question', {
      id: 'q',
      answers: { q: { selected: [], text: 'My own answer' } },
    });
  },
);

it('toggles multiple choices without treating free text as choice shortcuts', async () => {
  await act(async () =>
    root.render(<QuestionCard item={question('q', true)} fail={fail} autoFocus />),
  );
  const choices = container.querySelectorAll<HTMLButtonElement>('.question-option');
  await key(choices[0], 'a');
  await key(choices[0], 'c');
  await key(choices[2], 'a');
  expect([...choices].map((input) => input.getAttribute('aria-pressed'))).toEqual([
    'false',
    'false',
    'true',
  ]);
  const input = container.querySelector('textarea')!;
  input.focus();
  expect((await key(input, 'b')).defaultPrevented).toBe(false);
  await type(input, 'Additional details');
  await key(input, 'Escape');
  expect(document.activeElement).toBe(choices[0]);
  await key(choices[0], 'Enter');
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: ['Third'], text: 'Additional details' } },
  });
});

it('keeps Shift+Enter for newlines, respects composition, and submits plain Enter', async () => {
  await act(async () =>
    root.render(<QuestionCard item={question('q', false, [])} fail={fail} autoFocus />),
  );
  const input = container.querySelector('textarea')!;
  expect(document.activeElement).toBe(input);
  await type(input, 'Before\nafter');
  expect((await key(input, 'Enter', { shiftKey: true })).defaultPrevented).toBe(false);
  expect((await key(input, 'Enter', { isComposing: true })).defaultPrevented).toBe(false);
  expect((await key(input, 'Enter', { keyCode: 229 })).defaultPrevented).toBe(false);
  await key(input, 'Enter', { repeat: true });
  expect(workflow).not.toHaveBeenCalled();
  await key(input, 'Enter');
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: [], text: 'Before\nafter' } },
  });
});

it('follows keybindings.toml: Enter adds a line and Cmd+Enter submits when rebound', async () => {
  vi.stubGlobal('navigator', { ...navigator, platform: 'MacIntel' });
  const keys = {
    ...defaultConfig,
    keybindings: {
      bindings: { send: ['mod+enter'], newline: ['enter', 'f2'] },
      errors: [],
    },
  };
  await act(async () =>
    root.render(
      <KeyConfig value={keys}>
        <QuestionCard item={question('q', false, [])} fail={fail} autoFocus />
      </KeyConfig>,
    ),
  );
  const input = container.querySelector('textarea')!;
  expect(container.querySelector('.question-key-hint')?.textContent).toBe(
    '⌘↵ to send · ↵ for a new line',
  );
  await type(input, 'Before after');
  expect((await key(input, 'Enter')).defaultPrevented).toBe(false);
  input.setSelectionRange(6, 7);
  await key(input, 'F2');
  expect(input.value).toBe('Before\nafter');
  expect(input.selectionStart).toBe(7);
  expect(workflow).not.toHaveBeenCalled();
  await key(input, 'Enter', { metaKey: true });
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: [], text: 'Before\nafter' } },
  });
});

it('keeps a newline spelled "?" from submitting beside a send spelled "/"', async () => {
  // A host from before the two spellings were one chord accepted both.
  const keys = {
    ...defaultConfig,
    keybindings: { bindings: { send: ['shift+/'], newline: ['shift+?'] }, errors: [] },
  };
  await act(async () =>
    root.render(
      <KeyConfig value={keys}>
        <QuestionCard item={question('q', false, [])} fail={fail} autoFocus />
      </KeyConfig>,
    ),
  );
  const input = container.querySelector('textarea')!;
  await type(input, 'Before after');
  input.setSelectionRange(6, 7);
  await key(input, '?', { shiftKey: true, code: 'Slash' });
  expect(input.value).toBe('Before\nafter');
  expect(workflow).not.toHaveBeenCalled();
  await key(input, '/', { shiftKey: true, code: 'Slash' });
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: [], text: 'Before\nafter' } },
  });
});

it('lets a send spelled "/" yield to an app action spelled "?"', async () => {
  // A host from before the two spellings were one chord accepted both.
  const keys = {
    ...defaultConfig,
    keybindings: {
      bindings: { cycle_favorite_model: [], send: ['mod+shift+/'], open_daily: ['mod+shift+?'] },
      errors: [],
    },
  };
  await act(async () =>
    root.render(
      <KeyConfig value={keys}>
        <QuestionCard item={question('q', false, [])} fail={fail} autoFocus />
      </KeyConfig>,
    ),
  );
  const input = container.querySelector('textarea')!;
  await type(input, 'Answer');
  const other = await key(input, '?', { metaKey: true, shiftKey: true, code: 'Slash' });
  expect(other.defaultPrevented).toBe(false);
  expect(workflow).not.toHaveBeenCalled();
  await key(input, '/', { metaKey: true, shiftKey: true, code: 'Slash' });
  expect(workflow).toHaveBeenCalledWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: [], text: 'Answer' } },
  });
});

it('focuses the next pending question after the first answer', async () => {
  const first = question('first');
  const second = question('second');
  await act(async () =>
    root.render(
      <>
        <QuestionCard item={first} fail={fail} autoFocus />
        <QuestionCard item={second} fail={fail} />
      </>,
    ),
  );
  const cards = container.querySelectorAll('details');
  await key(cards[0].querySelector('.question-option')!, 'a');
  await key(cards[0].querySelector('.question-option')!, 'Enter');
  await act(async () =>
    root.render(
      <>
        <QuestionCard item={{ ...first, state: 'resolved' }} fail={fail} />
        <QuestionCard item={second} fail={fail} autoFocus />
      </>,
    ),
  );
  expect(document.activeElement).toBe(container.querySelector('details .question-option'));
});

function batch(): Item {
  return {
    ...question('batch'),
    request: {
      id: 'batch',
      question: true,
      questions: [
        { id: 'single', question: 'Choose one approach', options: ['First', 'Second'] },
        {
          id: 'multi',
          question: 'Choose capabilities',
          options: ['First', 'Second', 'Third'],
          multiple: true,
        },
        { id: 'text', question: 'Add context' },
      ],
    },
  };
}

it('scopes shortcuts to each question and submits all mixed answers together', async () => {
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} autoFocus />));
  const fields = container.querySelectorAll('fieldset');
  const submit = container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  expect(fields).toHaveLength(3);
  expect(submit.disabled).toBe(true);
  expect(container.querySelectorAll('.question-selection-hint')).toHaveLength(2);
  await key(fields[0].querySelector('button')!, 'a');
  await key(document.activeElement!, 'b');
  await key(document.activeElement!, 'Enter');
  expect(workflow).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(fields[1].querySelector('button'));
  await key(document.activeElement!, 'a');
  await key(document.activeElement!, 'c');
  expect(
    [...fields[1].querySelectorAll('.question-option')].map((button) =>
      button.getAttribute('aria-pressed'),
    ),
  ).toEqual(['true', 'false', 'true']);
  await key(document.activeElement!, 'Enter');
  expect(document.activeElement).toBe(fields[2].querySelector('textarea'));
  expect(submit.disabled).toBe(true);
  await type(fields[2].querySelector('textarea')!, 'Additional context');
  expect(submit.disabled).toBe(false);
  await act(async () => submit.click());
  expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'answer_question', {
    id: 'batch',
    answers: {
      single: { selected: ['Second'], text: '' },
      multi: { selected: ['First', 'Third'], text: '' },
      text: { selected: [], text: 'Additional context' },
    },
  });
  for (const id of ['single', 'multi', 'text']) {
    expect(localStorage.getItem(`river-pilot:question:thread:${id}`)).toBeNull();
  }
});

it('restores every draft after remount and retains all answers through a failed submission', async () => {
  vi.mocked(workflow).mockRejectedValueOnce(new Error('Offline'));
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} />));
  for (const [index, input] of container.querySelectorAll('textarea').entries()) {
    await type(input, `Answer ${index}`);
  }
  await act(async () => root.unmount());
  root = createRoot(container);
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} />));
  expect([...container.querySelectorAll('textarea')].map((input) => input.value)).toEqual([
    'Answer 0',
    'Answer 1',
    'Answer 2',
  ]);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(),
  );
  expect(fail).toHaveBeenCalledOnce();
  expect([...container.querySelectorAll('fieldset')].every((field) => !field.disabled)).toBe(true);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('button[type="submit"]')!.click(),
  );
  expect(workflow).toHaveBeenCalledTimes(2);
  expect(vi.mocked(workflow).mock.calls[0]).toEqual(vi.mocked(workflow).mock.calls[1]);
});

it('reads as answered on submit, submits once, and brings the form back on refusal', async () => {
  let finish!: () => void;
  vi.mocked(workflow).mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
  );
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} />));
  for (const input of container.querySelectorAll('textarea')) await type(input, 'Answer');
  const form = container.querySelector('form')!;
  await act(async () => {
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  expect(workflow).toHaveBeenCalledOnce();
  // No "Sending…": the answered card shows on the same frame, with the answers.
  expect(container.querySelector('form')).toBeNull();
  expect(container.querySelector('.question-answered')?.textContent).toContain('Answer');
  await act(async () => finish());
  expect(container.querySelector('.question-answered')).not.toBeNull();

  vi.mocked(workflow).mockRejectedValueOnce(new Error('Thread is no longer waiting'));
  await act(async () => root.render(<QuestionCard key="again" item={batch()} fail={fail} />));
  for (const input of container.querySelectorAll('textarea')) await type(input, 'Answer');
  await act(async () => {
    container
      .querySelector('form')!
      .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
  });
  expect(fail).toHaveBeenCalledWith(
    expect.objectContaining({ message: 'Thread is no longer waiting' }),
  );
  expect(container.querySelector('form')).not.toBeNull();
});

it('shows a resolved question as one compact card with each prompt, choice and text', async () => {
  const item = batch();
  item.state = 'resolved';
  item.request!.questions!.forEach((question, index) => {
    question.answer = { selected: index === 1 ? ['First', 'Third'] : [], text: `Answer ${index}` };
  });
  await act(async () => root.render(<QuestionCard item={item} fail={fail} />));
  const card = container.querySelector('.question-answered')!;
  expect(card.querySelector('.question-heading')?.textContent).toBe('Answered');
  expect(
    [...card.querySelectorAll('.question-answered-question')].map((prompt) => prompt.textContent),
  ).toEqual(item.request!.questions!.map((question) => question.question));
  expect(
    [...card.querySelectorAll('.question-answered-value')].map((value) => value.textContent),
  ).toEqual(['Answer 0', 'First · Third · Answer 1', 'Answer 2']);
  expect(container.querySelector('form')).toBeNull();
  expect(container.children).toHaveLength(1);
});

it('retains the answer and restores focus when submission fails', async () => {
  vi.mocked(workflow).mockRejectedValueOnce(new Error('Offline'));
  await act(async () => root.render(<QuestionCard item={question()} fail={fail} autoFocus />));
  await key(container.querySelector('.question-option')!, 'b');
  await key(document.activeElement!, 'Enter');
  expect(fail).toHaveBeenCalled();
  expect(container.querySelector('fieldset')!.disabled).toBe(false);
  expect(JSON.parse(localStorage.getItem('river-pilot:question:thread:q')!).selected).toEqual([
    'Second',
  ]);
  await key(document.activeElement!, 'Enter');
  expect(workflow).toHaveBeenCalledTimes(2);
});

it('skips one question in a batch and submits it with the answered ones', async () => {
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} />));
  const fields = container.querySelectorAll('fieldset');
  const submit = container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
  expect([...fields].map((field) => field.querySelectorAll('.question-skip').length)).toEqual([
    1, 1, 1,
  ]);
  await act(async () => fields[0].querySelector<HTMLButtonElement>('.question-option')!.click());
  await act(async () => fields[1].querySelector<HTMLButtonElement>('.question-skip')!.click());
  await type(fields[2].querySelector('textarea')!, 'Draft');
  await act(async () => fields[2].querySelector<HTMLButtonElement>('.question-skip')!.click());
  expect(fields[2].querySelector('textarea')!.value).toBe('');
  expect(fields[1].querySelector('.question-skip')!.getAttribute('aria-pressed')).toBe('true');
  expect(submit.disabled).toBe(false);
  await act(async () => submit.click());
  expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'answer_question', {
    id: 'batch',
    answers: {
      single: { selected: ['First'], text: '' },
      multi: { selected: [], text: '', skipped: true },
      text: { selected: [], text: '', skipped: true },
    },
  });
});

it('unskips a question when an option is chosen after skipping it', async () => {
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} />));
  const field = container.querySelectorAll('fieldset')[0];
  const skip = field.querySelector<HTMLButtonElement>('.question-skip')!;
  await act(async () => skip.click());
  expect(skip.getAttribute('aria-pressed')).toBe('true');
  await act(async () => field.querySelector<HTMLButtonElement>('.question-option')!.click());
  expect(skip.getAttribute('aria-pressed')).toBe('false');
});

it('skips the whole card at once and offers no per-question skip for one question', async () => {
  await act(async () => root.render(<QuestionCard item={question()} fail={fail} />));
  expect(container.querySelector('.question-skip')).toBeNull();
  const skip = container.querySelector<HTMLButtonElement>('.question-skip-all')!;
  expect(skip.textContent).toBe('Ignore');
  await act(async () => skip.click());
  expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'answer_question', {
    id: 'q',
    answers: { q: { selected: [], text: '', skipped: true } },
  });

  vi.mocked(workflow).mockClear();
  await act(async () => root.render(<QuestionCard key="batch" item={batch()} fail={fail} />));
  const skipAll = container.querySelector<HTMLButtonElement>('.question-skip-all')!;
  expect(skipAll.textContent).toBe('Ignore');
  await act(async () => skipAll.click());
  expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'answer_question', {
    id: 'batch',
    answers: Object.fromEntries(
      ['single', 'multi', 'text'].map((id) => [id, { selected: [], text: '', skipped: true }]),
    ),
  });
});

it('shows skipped questions as Skipped in the answered card', async () => {
  const item = batch();
  item.state = 'resolved';
  item.request!.questions!.forEach((question, index) => {
    question.answer =
      index === 0 ? { selected: ['Second'], text: '' } : { selected: [], text: '', skipped: true };
  });
  await act(async () => root.render(<QuestionCard item={item} fail={fail} />));
  expect(
    [...container.querySelectorAll('.question-answered-question')].map((p) => p.textContent),
  ).toEqual(item.request!.questions!.map((question) => question.question));
  expect(
    [...container.querySelectorAll('.question-answered-value')].map((p) => p.textContent),
  ).toEqual(['Second', 'Skipped', 'Skipped']);
});

it('activates the focused skip control on Enter instead of submitting the draft', async () => {
  await act(async () => root.render(<QuestionCard item={batch()} fail={fail} />));
  const fields = container.querySelectorAll('fieldset');
  await act(async () => fields[0].querySelector<HTMLButtonElement>('.question-option')!.click());
  const skip = fields[1].querySelector<HTMLButtonElement>('.question-skip')!;
  skip.focus();
  await key(skip, 'Enter');
  expect(skip.getAttribute('aria-pressed')).toBe('true');
  expect(workflow).not.toHaveBeenCalled();
  const skipAll = container.querySelector<HTMLButtonElement>('.question-skip-all')!;
  skipAll.focus();
  await key(skipAll, 'Enter');
  expect(workflow).toHaveBeenCalledExactlyOnceWith('thread', 'answer_question', {
    id: 'batch',
    answers: Object.fromEntries(
      ['single', 'multi', 'text'].map((id) => [id, { selected: [], text: '', skipped: true }]),
    ),
  });
});

it('shows a dismissed batch as not answered, distinct from skipped or answered', async () => {
  const item = batch();
  item.state = 'resolved';
  item.request!.dismissed = true;
  await act(async () => root.render(<QuestionCard item={item} fail={fail} />));
  expect(container.querySelector('.question-card')).toBeNull();
  expect(container.querySelector('.question-heading')?.textContent).toBe('Not answered');
  expect(
    [...container.querySelectorAll('.question-answered-question')].map((row) => row.textContent),
  ).toEqual(item.request!.questions!.map((question) => question.question));
  expect(container.querySelector('.question-answered-value')).toBeNull();
});

it('asks the question’s thread for more context from Explain, without answering', async () => {
  const explain = vi.fn().mockResolvedValue(undefined);
  await act(async () =>
    root.render(
      <Actions.Provider value={{ ...localActions, explain }}>
        <QuestionCard item={question()} fail={fail} />
      </Actions.Provider>,
    ),
  );
  const button = container.querySelector<HTMLButtonElement>('.question-explain')!;
  expect(button.textContent).toBe('Explain');
  await act(async () => button.click());
  expect(explain).toHaveBeenCalledExactlyOnceWith('thread', explainPrompt(question()));
  expect(explainPrompt(question())).toBe(
    'Give me more context on this question, and ask it again if no longer open:\n\n> Choose an approach',
  );
  const decision = question();
  decision.request = { ...decision.request!, blocking: false };
  expect(explainPrompt(decision)).toBe(
    'Give me more context on this question, and ask it again if no longer open:\n\n> Choose an approach',
  );
  expect(explainPrompt(batch())).toBe(
    'Give me more context on these questions, and ask them again if no longer open:\n\n' +
      batch()
        .request!.questions!.map((each) => `> ${each.question}`)
        .join('\n\n'),
  );
  expect(button.textContent).toBe('Asked');
  expect(button.disabled).toBe(true);
  expect(container.querySelector('.question-card')).not.toBeNull();
  expect(workflow).not.toHaveBeenCalled();
});

it('marks a question that pauses its thread as blocking, and no other', async () => {
  await act(async () => root.render(<QuestionCard item={question()} fail={fail} />));
  expect(container.querySelector('.question-paused')?.textContent).toBe('Blocking');
  const decision = question();
  decision.request = { ...decision.request!, blocking: false };
  await act(async () => root.render(<QuestionCard key="decision" item={decision} fail={fail} />));
  expect(container.querySelector('.question-paused')).toBeNull();
});

it('keeps a draft typed in one card when another card of the same question re-renders, so reopening shows it', async () => {
  const show = (dock: boolean, needs: Item) =>
    act(async () =>
      root.render(
        <>
          {dock && (
            <div className="dock">
              <QuestionCard item={question()} fail={fail} alwaysOpen />
            </div>
          )}
          <div className="needs">
            <QuestionCard item={needs} fail={fail} alwaysOpen />
          </div>
        </>,
      ),
    );
  await show(true, question());
  await type(container.querySelector<HTMLTextAreaElement>('.dock textarea')!, 'Typed in the dock');
  await show(false, { ...question(), text: 'Choose an approach' });
  await show(true, question());
  expect(container.querySelector<HTMLTextAreaElement>('.dock textarea')!.value).toBe(
    'Typed in the dock',
  );
});
