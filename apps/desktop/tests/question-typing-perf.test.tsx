// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { Actions, localActions, type ThreadActions } from '../src/hooks';
import { setComposeHosts } from '../src/composerDrafts';
import { DecisionDock } from '../src/DecisionDock';
import { Inbox } from '../src/Inbox';
import { loadOutbox } from '../src/outbox';
import { QuestionCard } from '../src/QuestionCard';
import type { Item, NeedsHuman, Thread, Warp } from '../src/types';

const {
  markdownRenders,
  markdownLabelRenders,
  attachmentsRenders,
  markdownTextCalls,
  fitTextHeightSpy,
  questionCardRenders,
  decisionDockRenders,
  invokeSpy,
} = vi.hoisted(() => ({
  markdownRenders: vi.fn(),
  markdownLabelRenders: vi.fn(),
  attachmentsRenders: vi.fn(),
  markdownTextCalls: vi.fn(),
  fitTextHeightSpy: vi.fn(),
  questionCardRenders: vi.fn(),
  decisionDockRenders: vi.fn(),
  invokeSpy: vi.fn<(...args: unknown[]) => Promise<unknown>>(async () => null),
}));

vi.mock('../src/compose', () => ({ launchCommitted: () => Promise.resolve() }));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (...args: unknown[]) => invokeSpy(...args),
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
}));
vi.mock('../src/Markdown', async (original) => {
  const actual = await original<typeof import('../src/Markdown')>();
  return {
    ...actual,
    Markdown: (props: { text: string }) => {
      markdownRenders(props.text);
      return <p>{props.text}</p>;
    },
  };
});
vi.mock('../src/MarkdownLabel', () => ({
  MarkdownLabel: ({ text }: { text: string }) => {
    markdownLabelRenders(text);
    return <span>{text}</span>;
  },
}));
vi.mock('../src/ComposerAttachments', () => ({
  ComposerAttachments: () => {
    attachmentsRenders();
    return null;
  },
}));
vi.mock('../src/markdownTree', async (original) => {
  const actual = await original<typeof import('../src/markdownTree')>();
  return {
    ...actual,
    markdownText: (text: string) => {
      markdownTextCalls(text);
      return actual.markdownText(text);
    },
  };
});
vi.mock('../src/composerAssist', async (original) => {
  const actual = await original<typeof import('../src/composerAssist')>();
  return {
    ...actual,
    fitTextHeight: (element: HTMLTextAreaElement, extra?: number, measureHeight?: 'auto' | '0') => {
      fitTextHeightSpy(element.value);
      actual.fitTextHeight(element, extra, measureHeight);
    },
  };
});
vi.mock('../src/sendMessage', async (original) => {
  const actual = await original<typeof import('../src/sendMessage')>();
  return {
    ...actual,
    questionKeyHintParts: (...args: Parameters<typeof actual.questionKeyHintParts>) => {
      questionCardRenders();
      return actual.questionKeyHintParts(...args);
    },
  };
});
vi.mock('../src/warpStyle', async (original) => {
  const actual = await original<typeof import('../src/warpStyle')>();
  return {
    ...actual,
    warpAccent: (...args: Parameters<typeof actual.warpAccent>) => {
      decisionDockRenders();
      return actual.warpAccent(...args);
    },
  };
});

let container: HTMLDivElement;
let root: Root;
let storage: Map<string, string>;
let setItemSpy: ReturnType<typeof vi.fn>;
const fail = vi.fn();
const answer = vi.fn<ThreadActions['answer']>(async () => null);
const actions: ThreadActions = { ...localActions, answer };

function multiQuestionForm(id = 'form-1', threadId = 'thread-1'): Item {
  return {
    id,
    threadId,
    kind: 'question',
    state: 'pending',
    text: 'Choose release plan',
    request: {
      id,
      question: true,
      blocking: false,
      form: { title: 'Choose release plan' },
      questions: [
        {
          id: 'q1',
          question: 'Which **rollout** strategy?',
          options: ['Canary `10%`', 'Staged `50%`', 'Full `100%`'],
        },
        {
          id: 'q2',
          question: 'Which **checks** to run?',
          options: ['Unit', 'Integration', 'Soak'],
          multiple: true,
        },
        {
          id: 'q3',
          question: 'Any extra **constraints**?',
        },
      ],
    },
  };
}

function decisionNeed(item: Item): NeedsHuman {
  return {
    id: `decision:${item.threadId}:${item.id}`,
    kind: 'decision',
    declaredKind: 'decision',
    dismissed: false,
    version: item.id,
    title: item.text,
    url: `thread:${item.threadId}`,
    threadId: item.threadId,
    threadTitle: 'Release thread',
    since: '2026-12-24T18:30:00Z',
    context: 'Context paragraph with **Markdown** and `inline code`.',
    blockedOn: 'Choose a rollout strategy.',
    question: item,
  };
}

async function typeCharByChar(input: HTMLTextAreaElement, text: string) {
  let current = input.value;
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  for (const ch of text) {
    current += ch;
    await act(async () => {
      setter.call(input, current);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
  }
}

async function setTextareaValue(input: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
  await act(async () => {
    setter.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

async function pressKey(target: Element, key: string, modifiers: KeyboardEventInit = {}) {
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

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  storage = new Map<string, string>();
  setItemSpy = vi.fn((key: string, value: string) => storage.set(key, value));
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: setItemSpy,
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  markdownRenders.mockClear();
  markdownLabelRenders.mockClear();
  attachmentsRenders.mockClear();
  markdownTextCalls.mockClear();
  fitTextHeightSpy.mockClear();
  questionCardRenders.mockClear();
  decisionDockRenders.mockClear();
  invokeSpy.mockReset().mockResolvedValue(null);
  answer.mockReset().mockResolvedValue(null);
  fail.mockReset();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  vi.useRealTimers();
  await act(async () => root.unmount());
  container.remove();
  loadOutbox([], []);
  vi.unstubAllGlobals();
});

describe('QuestionCard typing performance isolation', () => {
  it('does not re-render Markdown, options, attachments, or parent DecisionDock on each keystroke', async () => {
    vi.useFakeTimers();
    const item = multiQuestionForm();
    const need = decisionNeed(item);
    const warp: Warp = { id: 'warp-1', name: 'Release', color: 0 };

    await act(async () =>
      root.render(
        <Actions value={actions}>
          <DecisionDock threadId={item.threadId} decisions={[{ item, need, warp }]} fail={fail} />
        </Actions>,
      ),
    );

    const textarea = container.querySelector<HTMLTextAreaElement>('fieldset textarea')!;
    expect(textarea).not.toBeNull();

    // Reset all counters after initial mount.
    markdownRenders.mockClear();
    markdownLabelRenders.mockClear();
    attachmentsRenders.mockClear();
    questionCardRenders.mockClear();
    decisionDockRenders.mockClear();
    setItemSpy.mockClear();

    // Type 20 characters one by one into Question 1's answer box.
    const typed = 'Ship canary first!! ';
    await typeCharByChar(textarea, typed);

    expect(textarea.value).toBe(typed);
    // Parent DecisionDock never re-renders; QuestionCard renders at most once (empty -> non-empty).
    expect(decisionDockRenders).not.toHaveBeenCalled();
    expect(questionCardRenders).toHaveBeenCalledTimes(1);
    // Zero re-renders of any Markdown prompt/context, MarkdownLabel option, or ComposerAttachments.
    expect(markdownRenders).not.toHaveBeenCalled();
    expect(markdownLabelRenders).not.toHaveBeenCalled();
    expect(attachmentsRenders).not.toHaveBeenCalled();
    // Draft persistence is debounced — not called synchronously on every keystroke.
    expect(setItemSpy).not.toHaveBeenCalled();

    // Advancing past the debounce window writes once with the latest value.
    await act(async () => {
      vi.advanceTimersByTime(300);
    });
    expect(setItemSpy).toHaveBeenCalledTimes(1);
    expect(JSON.parse(storage.get('river-pilot:question:thread-1:q1')!)).toEqual({
      selected: [],
      text: typed,
    });
  });

  it('re-renders QuestionCard once on empty -> non-empty transition and zero times on subsequent keystrokes', async () => {
    vi.useFakeTimers();
    const item = multiQuestionForm();
    // Pre-select options on q1 and q2 so typing into q3 toggles Send from disabled -> enabled on char 1.
    storage.set(
      'river-pilot:question:thread-1:q1',
      JSON.stringify({ selected: ['Canary `10%`'], text: '' }),
    );
    storage.set(
      'river-pilot:question:thread-1:q2',
      JSON.stringify({ selected: ['Unit'], text: '' }),
    );

    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const q3Input = container.querySelectorAll<HTMLTextAreaElement>('fieldset textarea')[2]!;
    const submitButton = () => container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    expect(submitButton().disabled).toBe(true);

    markdownRenders.mockClear();
    markdownLabelRenders.mockClear();
    attachmentsRenders.mockClear();
    questionCardRenders.mockClear();
    setItemSpy.mockClear();

    // First character flips Send from disabled -> enabled (1 QuestionCard render, 0 QuestionFields renders).
    await setTextareaValue(q3Input, 'N');
    expect(submitButton().disabled).toBe(false);
    expect(questionCardRenders).toHaveBeenCalledTimes(1);
    expect(markdownRenders).not.toHaveBeenCalled();
    expect(markdownLabelRenders).not.toHaveBeenCalled();
    expect(attachmentsRenders).not.toHaveBeenCalled();

    questionCardRenders.mockClear();

    // Next 19 characters cause 0 QuestionCard renders and 0 Markdown/option/attachment renders.
    await typeCharByChar(q3Input, 'o breaking changes.');
    expect(questionCardRenders).not.toHaveBeenCalled();
    expect(markdownRenders).not.toHaveBeenCalled();
    expect(markdownLabelRenders).not.toHaveBeenCalled();
    expect(attachmentsRenders).not.toHaveBeenCalled();
    expect(setItemSpy).not.toHaveBeenCalled();

    // Pressing Enter immediately submits the exact latest text BEFORE the debounce timer fires,
    // and cancels the pending timer so no stale draft is written after submit.
    await pressKey(q3Input, 'Enter');
    expect(answer).toHaveBeenCalledTimes(1);
    expect(answer.mock.calls[0][2].q3).toEqual({
      selected: [],
      text: 'No breaking changes.',
    });
    await act(async () => {
      vi.advanceTimersByTime(500);
    });
    expect(storage.get('river-pilot:question:thread-1:q3')).toBeUndefined();
  });

  it('does not re-render QuestionCard, QuestionFields, Markdown, or options when typing in the form note', async () => {
    const item = multiQuestionForm();
    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const noteInput = container.querySelector<HTMLTextAreaElement>('.question-note textarea')!;
    expect(noteInput).not.toBeNull();

    questionCardRenders.mockClear();
    markdownRenders.mockClear();
    markdownLabelRenders.mockClear();
    attachmentsRenders.mockClear();

    await typeCharByChar(noteInput, 'Apply to all environments');

    expect(noteInput.value).toBe('Apply to all environments');
    expect(questionCardRenders).not.toHaveBeenCalled();
    expect(markdownRenders).not.toHaveBeenCalled();
    expect(markdownLabelRenders).not.toHaveBeenCalled();
    expect(attachmentsRenders).not.toHaveBeenCalled();

    // Ignore still carries the typed note.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.question-skip-all')!.click();
    });
    expect(answer).toHaveBeenCalledTimes(1);
    expect(answer.mock.calls[0][3]).toBe('Apply to all environments');
  });

  it('skips fitTextHeight mirror reflow on same-line typing, min-height edits, and past max-height', async () => {
    const item: Item = {
      id: 'q-fit',
      threadId: 'thread-1',
      kind: 'question',
      state: 'pending',
      text: 'Explain',
      request: {
        id: 'q-fit',
        question: true,
        questions: [{ id: 'q-fit', question: 'Explain' }],
      },
    };

    let currentClientHeight = 30;
    let currentScrollHeight = 30;
    const origClientHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'clientHeight');
    const origScrollHeight = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'scrollHeight');
    Object.defineProperty(HTMLTextAreaElement.prototype, 'clientHeight', {
      configurable: true,
      get: () => currentClientHeight,
    });
    Object.defineProperty(HTMLTextAreaElement.prototype, 'scrollHeight', {
      configurable: true,
      get: () => currentScrollHeight,
    });
    const styleEl = document.createElement('style');
    styleEl.textContent = 'textarea { min-height: 30px; max-height: 120px; }';
    document.head.append(styleEl);

    try {
      await act(async () =>
        root.render(
          <Actions value={actions}>
            <QuestionCard item={item} fail={fail} alwaysOpen />
          </Actions>,
        ),
      );
      const input = container.querySelector<HTMLTextAreaElement>('textarea')!;
      // Initial mount fits once.
      expect(fitTextHeightSpy).toHaveBeenCalledTimes(1);
      fitTextHeightSpy.mockClear();

      // 1. Typing 11 characters on line 1 (fits in clientHeight): 0 fitTextHeight calls.
      await typeCharByChar(input, 'hello world');
      expect(fitTextHeightSpy).not.toHaveBeenCalled();

      // 2. Backspacing on line 1 while already at single-line min height: 0 fitTextHeight calls.
      await setTextareaValue(input, 'hello worl');
      await setTextareaValue(input, 'hello wor');
      expect(fitTextHeightSpy).not.toHaveBeenCalled();

      // 3. Wrapping to line 2 (scrollHeight > clientHeight): 1 fitTextHeight call.
      currentScrollHeight = 50;
      await setTextareaValue(input, 'hello wor\nline 2');
      expect(fitTextHeightSpy).toHaveBeenCalledTimes(1);
      currentClientHeight = 50;
      fitTextHeightSpy.mockClear();

      // 4. Appending more characters on line 2 (still fits): 0 fitTextHeight calls.
      await typeCharByChar(input, ' more');
      expect(fitTextHeightSpy).not.toHaveBeenCalled();

      // 5. Wrapping past max-height (120px): 1 fitTextHeight call to reach max-height.
      currentScrollHeight = 130;
      await setTextareaValue(input, 'hello wor\nline 2 more\n3\n4\n5\n6');
      expect(fitTextHeightSpy).toHaveBeenCalledTimes(1);
      currentClientHeight = 118;
      fitTextHeightSpy.mockClear();

      // 6. Typing AND backspacing while still overflowing max-height: 0 fitTextHeight calls.
      currentScrollHeight = 160;
      await typeCharByChar(input, ' overflow');
      currentScrollHeight = 150;
      await setTextareaValue(input, 'hello wor\nline 2 more\n3\n4\n5\n6 overfl');
      expect(fitTextHeightSpy).not.toHaveBeenCalled();

      // 7. Deleting back down below max-height: 1 fitTextHeight call to shrink.
      currentScrollHeight = 50;
      await setTextareaValue(input, 'short');
      expect(fitTextHeightSpy).toHaveBeenCalledTimes(1);
    } finally {
      styleEl.remove();
      if (origClientHeight) {
        Object.defineProperty(HTMLTextAreaElement.prototype, 'clientHeight', origClientHeight);
      } else {
        delete (HTMLTextAreaElement.prototype as { clientHeight?: number }).clientHeight;
      }
      if (origScrollHeight) {
        Object.defineProperty(HTMLTextAreaElement.prototype, 'scrollHeight', origScrollHeight);
      } else {
        delete (HTMLTextAreaElement.prototype as { scrollHeight?: number }).scrollHeight;
      }
    }
  });

  it('preserves draft flush on unmount, skip clearing text, and Escape returning focus to options', async () => {
    vi.useFakeTimers();
    const item = multiQuestionForm();
    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const firstInput = container.querySelector<HTMLTextAreaElement>('fieldset textarea')!;
    firstInput.focus();
    await typeCharByChar(firstInput, 'Draft before unmount');
    // Still debounced before unmount.
    expect(storage.get('river-pilot:question:thread-1:q1')).toBeUndefined();

    // Escape returns focus to the first option of that fieldset.
    await pressKey(firstInput, 'Escape');
    expect(document.activeElement).toBe(container.querySelector('.question-option'));

    // Unmount flushes the debounced draft immediately.
    await act(async () => root.unmount());
    expect(JSON.parse(storage.get('river-pilot:question:thread-1:q1')!)).toEqual({
      selected: [],
      text: 'Draft before unmount',
    });

    // Remount restores it; clicking Skip clears the textarea and persists skipped state.
    root = createRoot(container);
    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );
    const restoredInput = container.querySelector<HTMLTextAreaElement>('fieldset textarea')!;
    expect(restoredInput.value).toBe('Draft before unmount');
    await act(async () => {
      container.querySelector<HTMLButtonElement>('.question-skip')!.click();
    });
    expect(restoredInput.value).toBe('');
    expect(JSON.parse(storage.get('river-pilot:question:thread-1:q1')!)).toEqual({
      selected: [],
      text: '',
      skipped: true,
    });
  });

  it('keeps Inbox rows and NeedCard Markdown from re-rendering on unrelated thread updates or typing', async () => {
    const item1 = multiQuestionForm('form-a', 't1');
    const item2 = multiQuestionForm('form-b', 't2');
    const needs: NeedsHuman[] = [decisionNeed(item1), decisionNeed(item2)];
    const makeThread = (id: string, status: Thread['status']): Thread =>
      ({
        id,
        title: `Thread ${id}`,
        cwd: `/repo/${id}`,
        status,
      }) as Thread;
    const stableT1 = makeThread('t1', 'idle');
    const warps: Warp[] = [];
    const openThread = vi.fn();

    await act(async () =>
      root.render(
        <Actions value={actions}>
          <Inbox
            needs={needs}
            items={[]}
            threads={[stableT1, makeThread('t2', 'running')]}
            warps={warps}
            openThread={openThread}
            fail={fail}
          />
        </Actions>,
      ),
    );

    markdownRenders.mockClear();
    markdownLabelRenders.mockClear();
    markdownTextCalls.mockClear();

    // Unrelated thread t2 updates (simulating background streaming activity) while t1 is selected.
    await act(async () =>
      root.render(
        <Actions value={actions}>
          <Inbox
            needs={needs}
            items={[]}
            threads={[stableT1, makeThread('t2', 'idle')]}
            warps={warps}
            openThread={openThread}
            fail={fail}
          />
        </Actions>,
      ),
    );

    // Neither row re-parsed its Markdown context preview, and t1's NeedCard did not re-render.
    expect(markdownTextCalls).not.toHaveBeenCalled();
    expect(markdownRenders).not.toHaveBeenCalled();
    expect(markdownLabelRenders).not.toHaveBeenCalled();

    // Typing into t1's QuestionCard inside Inbox also triggers zero Markdown/option re-renders.
    const inboxTextarea = container.querySelector<HTMLTextAreaElement>('fieldset textarea')!;
    await typeCharByChar(inboxTextarea, 'Fast typing in Inbox');
    expect(inboxTextarea.value).toBe('Fast typing in Inbox');
    expect(markdownTextCalls).not.toHaveBeenCalled();
    expect(markdownRenders).not.toHaveBeenCalled();
    expect(markdownLabelRenders).not.toHaveBeenCalled();
  });

  it('keeps user edits to a restored refused answer across subsequent outbox snapshots', async () => {
    setComposeHosts(['local']);
    const item = multiQuestionForm();
    const refusedEntry = {
      id: 'refusal-1',
      host: 'local',
      threadId: item.threadId,
      question: item.id,
      answers: {
        q1: { selected: ['Canary `10%`'], text: 'Original refused text' },
        q2: { selected: ['Unit'], text: '' },
        q3: { selected: [], text: 'Constraint' },
      },
      createdAt: '2026-12-24T18:30:00Z',
      failed: 'Thread paused',
    };
    loadOutbox([], [refusedEntry]);

    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const q1Input = container.querySelectorAll<HTMLTextAreaElement>('fieldset textarea')[0]!;
    expect(q1Input.value).toBe('Original refused text');

    await setTextareaValue(q1Input, 'Updated after refusal');
    // Another outbox snapshot with the same refusal ID arrives while editing.
    await act(async () => {
      loadOutbox([], [{ ...refusedEntry }]);
    });

    await pressKey(q1Input, 'Enter');
    expect(answer).toHaveBeenCalledTimes(1);
    expect(answer.mock.calls[0][2].q1).toEqual({
      selected: ['Canary `10%`'],
      text: 'Updated after refusal',
    });
  });

  it('restores visible text and persists draft after a delayed failed save on the real outbox path', async () => {
    vi.useFakeTimers();
    setComposeHosts(['local']);
    const item: Item = {
      id: 'q-outbox-fail',
      threadId: 'thread-1',
      kind: 'question',
      state: 'pending',
      text: 'Explain the change',
      request: {
        id: 'q-outbox-fail',
        question: true,
        questions: [{ id: 'q-outbox-fail', question: 'Explain the change' }],
      },
    };
    let rejectSave!: (reason?: unknown) => void;
    invokeSpy.mockImplementationOnce(
      () =>
        new Promise((_resolve, reject) => {
          rejectSave = reject;
        }),
    );

    // Use real `localActions` (`submitAnswer`) so `saving` unmounts the form while in flight.
    await act(async () =>
      root.render(
        <Actions value={localActions}>
          <QuestionCard item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const textarea = container.querySelector<HTMLTextAreaElement>('textarea')!;
    await typeCharByChar(textarea, 'Typed right before Enter');
    // Still debounced before submitting.
    expect(storage.get('river-pilot:question:thread-1:q-outbox-fail')).toBeUndefined();

    // Immediately press Enter before the 250ms debounce fires.
    await pressKey(textarea, 'Enter');
    // While saving, `QuestionCard` shows `AnsweredQuestion` (unmounting the input).
    expect(container.querySelector('textarea')).toBeNull();
    expect(container.querySelector('.question-answered')).not.toBeNull();

    // Advance past the 250ms debounce window while `compose_answer` is still pending, then fail it.
    await act(async () => {
      vi.advanceTimersByTime(400);
    });
    const saveError = new Error('Disk full');
    await act(async () => {
      rejectSave(saveError);
      await Promise.resolve();
    });

    expect(fail).toHaveBeenCalledWith(saveError);
    // The form remounts with the exact typed text visible AND persisted in localStorage.
    const remounted = container.querySelector<HTMLTextAreaElement>('textarea')!;
    expect(remounted).not.toBeNull();
    expect(remounted.value).toBe('Typed right before Enter');
    expect(JSON.parse(storage.get('river-pilot:question:thread-1:q-outbox-fail')!)).toEqual({
      selected: [],
      text: 'Typed right before Enter',
    });

    // Retrying submit succeeds and drops the draft.
    invokeSpy.mockResolvedValueOnce(null);
    await pressKey(remounted, 'Enter');
    expect(invokeSpy).toHaveBeenCalledTimes(2);
    expect(invokeSpy.mock.calls[1][0]).toBe('compose_answer');
    expect(
      (
        invokeSpy.mock.calls[1][1] as {
          answer: { answers: Record<string, { text: string }> };
        }
      ).answer.answers['q-outbox-fail'].text,
    ).toBe('Typed right before Enter');
    expect(storage.get('river-pilot:question:thread-1:q-outbox-fail')).toBeUndefined();
  });

  it('hands live debounced text to a replacement card mounted in the same render before unmount cleanup', async () => {
    vi.useFakeTimers();
    const item = multiQuestionForm('form-nav', 'thread-1');
    storage.set(
      'river-pilot:question:thread-1:q1',
      JSON.stringify({ selected: ['Canary `10%`'], text: 'Older saved text' }),
    );

    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard key="thread-view" item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const originalInput = container.querySelector<HTMLTextAreaElement>('fieldset textarea')!;
    expect(originalInput.value).toBe('Older saved text');
    // Edit without blurring and before the 250 ms debounce expires.
    await setTextareaValue(originalInput, 'New edit before Cmd+[');
    expect(JSON.parse(storage.get('river-pilot:question:thread-1:q1')!).text).toBe(
      'Older saved text',
    );

    // Replace the card in a single render (same React commit: replacement initializes before old unmount cleanup).
    await act(async () =>
      root.render(
        <Actions value={actions}>
          <QuestionCard key="inbox-view" item={item} fail={fail} alwaysOpen />
        </Actions>,
      ),
    );

    const replacementInput = container.querySelector<HTMLTextAreaElement>('fieldset textarea')!;
    expect(replacementInput.value).toBe('New edit before Cmd+[');
    expect(JSON.parse(storage.get('river-pilot:question:thread-1:q1')!)).toEqual({
      selected: ['Canary `10%`'],
      text: 'New edit before Cmd+[',
    });
  });
});
