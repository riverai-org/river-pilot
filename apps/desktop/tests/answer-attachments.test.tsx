// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { ANSWER_ATTACHMENTS, QuestionCard } from '../src/QuestionCard';
import { Actions, DaemonCapabilities, FileHost, FileThread, localActions } from '../src/hooks';
import { setHostsForTest } from '../src/hosts';
import {
  answerPictures,
  forgetAnswerUploads,
  forgetResolvedAnswer,
  restoreAnswerPictures,
  setAnswerPictures,
} from '../src/answerUploads';
import { saveAttachment } from '../src/attachments';
import type { Attachment, Item } from '../src/types';

const { answered, launch, refusedEarly } = vi.hoisted(() => ({
  answered: vi.fn(),
  /** Answers the host refused before their save returned. */
  refusedEarly: new Set<string>(),
  /** Resolves once this launch is committed, as `launchCommitted` does. */
  launch: { committed: Promise.resolve() },
}));
vi.mock('../src/compose', () => ({ launchCommitted: () => launch.committed }));
vi.mock('../src/attachments', () => ({ saveAttachment: vi.fn() }));
vi.mock('../src/outbox', async (original) => ({
  ...(await original<typeof import('../src/outbox')>()),
  answerRefused: (id: string) => refusedEarly.has(id),
}));
vi.mock('@tauri-apps/api/core', () => ({
  invoke: (command: string, args: { answer?: { question: string; answers: unknown } }) =>
    command === 'compose_answer'
      ? answered(args.answer!.question, args.answer!.answers)
      : // A picture a tile reads back from its host never arrives here.
        new Promise(() => {}),
}));

let container: HTMLDivElement;
let root: Root;
const fail = vi.fn();
const question = (id = 'q'): Item => ({
  id,
  threadId: 'thread',
  kind: 'question',
  state: 'pending',
  text: 'Which one?',
  request: {
    id,
    question: true,
    questions: [{ id, question: 'Which one?', options: ['First', 'Second'] }],
  },
});
const saved = (name: string): Attachment => ({
  path: `/data/attachments/${name}`,
  name,
  mediaType: 'image/png',
});
const picture = (name: string) => new File(['pixels'], name, { type: 'image/png' });

/** The card as a thread's own surface shows it, on a daemon that lists `capabilities`. */
function card(
  item: Item,
  { capabilities = [ANSWER_ATTACHMENTS], host = null as string | null, files = 'thread' } = {},
) {
  return (
    <DaemonCapabilities value={capabilities}>
      <FileHost value={host}>
        <FileThread value={files}>
          <QuestionCard item={item} fail={fail} />
        </FileThread>
      </FileHost>
    </DaemonCapabilities>
  );
}

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  setHostsForTest({ self: { id: 'here', name: 'Here' }, hosts: [] });
  forgetAnswerUploads();
  launch.committed = Promise.resolve();
  refusedEarly.clear();
  answered.mockReset().mockResolvedValue(null);
  vi.mocked(saveAttachment).mockReset();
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

const input = () => container.querySelector<HTMLTextAreaElement>('textarea')!;
const send = () => container.querySelector<HTMLButtonElement>('button[type="submit"]')!;
const attachButton = () => container.querySelector<HTMLButtonElement>('.question-attach');
const tiles = () => [...container.querySelectorAll('.tray .attachment-tile')];
const names = () =>
  tiles().map((tile) =>
    (
      tile.getAttribute('aria-label') ??
      tile.querySelector('.attachment-remove')?.getAttribute('aria-label') ??
      ''
    ).replace(/^(Uploading|Remove attachment) /, ''),
  );

async function paste(files: File[]) {
  const event = new Event('paste', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', { value: { files, getData: () => '' } });
  await act(async () => {
    input().dispatchEvent(event);
  });
  return event;
}
async function type(value: string) {
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      input(),
      value,
    );
    input().dispatchEvent(new Event('input', { bubbles: true }));
  });
}
async function click(element: Element) {
  await act(async () => {
    element.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
}
/** Waits until every picture given has landed or failed: a picture is read before it lands. */
async function landed() {
  await vi.waitFor(async () => {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(container.querySelector('.tray [aria-busy="true"]')).toBeNull();
  });
}
/** A save the test settles when it chooses. */
function held() {
  let land!: (attachment: Attachment) => void;
  let refuse!: (error: Error) => void;
  const promise = new Promise<Attachment>((resolve, reject) => {
    land = resolve;
    refuse = reject;
  });
  return { promise, land, refuse };
}

it('offers pictures only where the card knows the thread’s host and that host takes them', async () => {
  await act(async () => root.render(card(question())));
  expect(attachButton()).not.toBeNull();

  // An owner from before answers carried pictures would record the answer without them.
  await act(async () => root.render(card(question(), { capabilities: [] })));
  expect(attachButton()).toBeNull();
  vi.mocked(saveAttachment).mockResolvedValue(saved('a.png'));
  const pasted = await paste([picture('a.png')]);
  expect(pasted.defaultPrevented).toBe(false);
  expect(saveAttachment).not.toHaveBeenCalled();

  // A card whose surrounding files are another thread's does not know where to save one.
  await act(async () => root.render(card(question(), { files: 'another' })));
  expect(attachButton()).toBeNull();

  // A thread on a linked host needs both ends: that host keeps the picture and reads the
  // answer, and this window's daemon carries the answer to it.
  const linked = (capabilities: string[]) =>
    setHostsForTest({
      self: { id: 'here', name: 'Here' },
      hosts: [{ id: 'vm', name: 'vm', state: 'connected', daemon: { capabilities } }],
    });
  linked([]);
  await act(async () => root.render(card(question(), { host: 'vm' })));
  expect(attachButton()).toBeNull();
  await act(async () => linked([ANSWER_ATTACHMENTS]));
  expect(attachButton()).not.toBeNull();
  await act(async () => root.render(card(question(), { host: 'vm', capabilities: [] })));
  expect(attachButton()).toBeNull();
  await act(async () => root.render(card(question(), { host: 'vm' })));
  expect(attachButton()).not.toBeNull();
  await paste([picture('a.png')]);
  expect(saveAttachment).toHaveBeenCalledWith(expect.any(File), { host: 'vm' });
  await landed();
});

it('shows a pasted picture at once, holds Send until it is saved, and sends it as the answer', async () => {
  const save = held();
  vi.mocked(saveAttachment).mockReturnValue(save.promise);
  await act(async () => root.render(card(question())));
  expect(send().disabled).toBe(true);

  const pasted = await paste([picture('shot.png')]);
  expect(pasted.defaultPrevented).toBe(true);
  expect(saveAttachment).toHaveBeenCalledWith(expect.any(File), { host: undefined });
  expect(tiles()).toHaveLength(1);
  expect(tiles()[0].getAttribute('aria-busy')).toBe('true');
  // An answer typed meanwhile is complete, but its picture is not there yet.
  await type('As pictured');
  expect(send().disabled).toBe(true);

  await act(async () => save.land(saved('shot.png')));
  await landed();
  expect(names()).toEqual(['shot.png']);
  expect(send().disabled).toBe(false);

  await click(send());
  expect(answered).toHaveBeenCalledWith('q', {
    q: { selected: [], text: 'As pictured', attachments: [saved('shot.png')] },
  });
});

it('takes a picture alone as an answer, keeps pictures through other edits, and drops the field with the last one', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await paste([picture('one.png')]);
  await landed();
  expect(send().disabled).toBe(false);

  await click(container.querySelector('.question-option')!);
  await type('with a note');
  expect(names()).toEqual(['one.png']);

  await click(container.querySelector('.attachment-remove')!);
  expect(tiles()).toHaveLength(0);
  await click(send());
  expect(answered).toHaveBeenCalledWith('q', { q: { selected: ['First'], text: 'with a note' } });
});

it('keeps pictures in the order given, however their saves finish', async () => {
  const first = held();
  const second = held();
  vi.mocked(saveAttachment).mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
  await act(async () => root.render(card(question())));
  await paste([picture('first.png'), picture('second.png')]);
  expect(names()).toEqual(['first.png', 'second.png']);
  // Both are read, so only the order of the saves is left to decide where each lands.
  await vi.waitFor(async () => {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    expect(container.querySelectorAll('.tray [aria-busy="true"] img')).toHaveLength(2);
  });

  await act(async () => {
    second.land(saved('second.png'));
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
  // The second waits for the first, so the answer never holds them out of order.
  expect(container.querySelectorAll('.tray [aria-busy="true"]')).toHaveLength(2);
  await act(async () => first.land(saved('first.png')));
  await landed();
  await click(send());
  expect(answered).toHaveBeenCalledWith('q', {
    q: { selected: [], text: '', attachments: [saved('first.png'), saved('second.png')] },
  });
});

it('says why a file was not added, in the form, and adds the pictures given with it', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) =>
    file.name === 'broken.png'
      ? Promise.reject(new Error('Attachment exceeds 20 MiB'))
      : Promise.resolve(saved(file.name)),
  );
  await act(async () => root.render(card(question())));
  await paste([
    new File(['text'], 'notes.txt', { type: 'text/plain' }),
    // A model reads no SVG as an image.
    new File(['<svg/>'], 'drawing.svg', { type: 'image/svg+xml' }),
    picture('ok.png'),
  ]);
  await landed();
  expect(saveAttachment).toHaveBeenCalledTimes(1);
  expect(names()).toEqual(['ok.png']);
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'Only PNG, JPEG, GIF and WebP pictures can be added to an answer.',
  );

  await paste([picture('broken.png')]);
  await landed();
  expect(names()).toEqual(['ok.png']);
  expect(container.querySelector('[role="alert"]')?.textContent).toBe(
    'broken.png could not be added: Attachment exceeds 20 MiB',
  );
  expect(send().disabled).toBe(false);
  expect(fail).not.toHaveBeenCalled();
});

it('keeps an unsent answer’s pictures across a remount, and shows them once it is sent', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await paste([picture('kept.png')]);
  await landed();
  await act(async () => root.unmount());

  root = createRoot(container);
  await act(async () => root.render(card(question())));
  expect(names()).toEqual(['kept.png']);

  await click(send());
  const answer = container.querySelector('.question-answered')!;
  expect(answer.querySelector('.message-attachments')).not.toBeNull();
  expect(answer.querySelectorAll('.message-attachments > *')).toHaveLength(1);
});

it('keeps a picture that is still being saved when its card folds away and comes back', async () => {
  const save = held();
  vi.mocked(saveAttachment).mockReturnValue(save.promise);
  await act(async () => root.render(card(question())));
  await paste([picture('slow.png')]);
  await type('As pictured');
  // The decision dock unmounts a card it folds.
  await act(async () => root.unmount());

  root = createRoot(container);
  await act(async () => root.render(card(question())));
  expect(tiles()).toHaveLength(1);
  expect(tiles()[0].getAttribute('aria-busy')).toBe('true');
  expect(send().disabled).toBe(true);

  await act(async () => save.land(saved('slow.png')));
  await landed();
  expect(names()).toEqual(['slow.png']);
  await click(send());
  expect(answered).toHaveBeenCalledWith('q', {
    q: { selected: [], text: 'As pictured', attachments: [saved('slow.png')] },
  });
});

it('adds a picture that lands while no card shows its question to the answer the next card opens', async () => {
  const save = held();
  vi.mocked(saveAttachment).mockReturnValue(save.promise);
  await act(async () => root.render(card(question())));
  await click(container.querySelector('.question-option')!);
  await paste([picture('late.png')]);
  await act(async () => root.unmount());
  await act(async () => {
    save.land(saved('late.png'));
    // The picture is read, then lands.
    await vi.waitFor(() =>
      expect(localStorage.getItem('river-pilot:question:thread:q:pictures')).toContain('late.png'),
    );
  });

  root = createRoot(container);
  await act(async () => root.render(card(question())));
  expect(names()).toEqual(['late.png']);
  await click(send());
  expect(answered).toHaveBeenCalledWith('q', {
    q: { selected: ['First'], text: '', attachments: [saved('late.png')] },
  });
});

it('acts on a picture or the paperclip with Enter, and does not send the answer', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await click(container.querySelector('.question-option')!);
  await paste([picture('one.png')]);
  await landed();
  const enter = async (target: Element) => {
    const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
    await act(async () => {
      target.dispatchEvent(event);
    });
    return event;
  };

  const picked = vi.fn();
  container.querySelector('input[type="file"]')!.addEventListener('click', picked);
  expect((await enter(attachButton()!)).defaultPrevented).toBe(true);
  expect(picked).toHaveBeenCalledTimes(1);
  expect(answered).not.toHaveBeenCalled();

  await enter(container.querySelector('.attachment-remove')!);
  expect(tiles()).toHaveLength(0);
  expect(answered).not.toHaveBeenCalled();

  // Enter in the answer box still sends.
  await enter(input());
  expect(answered).toHaveBeenCalledWith('q', { q: { selected: ['First'], text: '' } });
});

it('does not send an answer whose pictures its thread’s host no longer takes until they are taken out', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await type('As pictured');
  await paste([picture('kept.png')]);
  await landed();
  await act(async () => root.unmount());

  // The same answer, on a daemon from before answers carried pictures.
  root = createRoot(container);
  await act(async () => root.render(card(question(), { capabilities: [] })));
  expect(names()).toEqual(['kept.png']);
  expect(attachButton()).toBeNull();
  expect(send().disabled).toBe(true);
  expect(container.querySelector('[role="alert"]')?.textContent).toMatch(/Take them out/);
  const event = new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true });
  await act(async () => {
    input().dispatchEvent(event);
  });
  expect(answered).not.toHaveBeenCalled();

  await click(container.querySelector('.attachment-remove')!);
  expect(container.querySelector('[role="alert"]')).toBeNull();
  await click(send());
  expect(answered).toHaveBeenCalledWith('q', { q: { selected: [], text: 'As pictured' } });
});

it('leaves a question skipped when a picture given before the skip lands after it', async () => {
  const save = held();
  vi.mocked(saveAttachment).mockReturnValue(save.promise);
  const batch: Item = {
    ...question('batch'),
    request: {
      id: 'batch',
      question: true,
      questions: [
        { id: 'first', question: 'First?', options: ['Yes', 'No'] },
        { id: 'second', question: 'Second?', options: ['Yes', 'No'] },
      ],
    },
  };
  await act(async () => root.render(card(batch)));
  await paste([picture('early.png')]);
  expect(tiles()).toHaveLength(1);
  await click(container.querySelector('.question-skip')!);
  // The skip takes the picture back: nothing is on its way, and nothing holds Send.
  expect(tiles()).toHaveLength(0);

  await act(async () => {
    save.land(saved('early.png'));
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
  expect(tiles()).toHaveLength(0);
  expect(container.querySelector('.question-skip')!.getAttribute('aria-pressed')).toBe('true');
  expect(localStorage.getItem('river-pilot:question:thread:first:pictures')).toBeNull();

  await click(container.querySelectorAll('fieldset')[1].querySelector('.question-option')!);
  await click(send());
  expect(answered).toHaveBeenCalledWith('batch', {
    first: { selected: [], text: '', skipped: true },
    second: { selected: ['Yes'], text: '' },
  });
});

it('keeps what one card holds when a picture lands while another card shows the same question', async () => {
  const save = held();
  vi.mocked(saveAttachment).mockReturnValue(save.promise);
  // The same question in its thread's dock and under Needs you.
  const other = document.createElement('div');
  document.body.append(other);
  const second = createRoot(other);
  try {
    await act(async () => root.render(card(question())));
    await act(async () => second.render(card(question())));
    await click(container.querySelector('.question-option')!);
    await type('Typed in the first card');
    await paste([picture('shared.png')]);
    await act(async () => save.land(saved('shared.png')));
    await landed();

    // Both show the picture; only the first holds the text and the choice.
    expect(names()).toEqual(['shared.png']);
    expect(other.querySelectorAll('.tray .attachment-remove')).toHaveLength(1);
    expect(other.querySelector('textarea')!.value).toBe('');
    expect(JSON.parse(localStorage.getItem('river-pilot:question:thread:q:draft')!)).toEqual({
      selected: ['First'],
      text: 'Typed in the first card',
    });
    expect(JSON.parse(localStorage.getItem('river-pilot:question:thread:q:pictures')!)).toEqual([
      saved('shared.png'),
    ]);

    // Taken out in one card, it is gone from both, and the answer is an ordinary one again.
    await click(other.querySelector('.attachment-remove')!);
    expect(tiles()).toHaveLength(0);
    expect(JSON.parse(localStorage.getItem('river-pilot:question:thread:q')!)).toEqual({
      selected: ['First'],
      text: 'Typed in the first card',
    });
    expect(localStorage.getItem('river-pilot:question:thread:q:draft')).toBeNull();
    await paste([picture('shared.png')]);
    await landed();

    await act(async () => root.unmount());
    root = createRoot(container);
    await act(async () => root.render(card(question())));
    expect(input().value).toBe('Typed in the first card');
    expect(names()).toEqual(['shared.png']);
  } finally {
    await act(async () => second.unmount());
    other.remove();
  }
});

it('shows a build from before no part of an unsent answer with pictures, and drops it once answered there', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await type('As pictured');
  await paste([picture('kept.png')]);
  await landed();
  await type('As pictured, and more');
  await act(async () => root.unmount());

  // That build reads the answer under the question's own key: nothing is there, so it
  // shows an empty form, never this answer without its pictures.
  expect(localStorage.getItem('river-pilot:question:thread:q')).toBeNull();
  expect(JSON.parse(localStorage.getItem('river-pilot:question:thread:q:draft')!)).toEqual({
    selected: [],
    text: 'As pictured, and more',
  });

  // That build saves the empty form it shows under the question's own key.
  localStorage.setItem('river-pilot:question:thread:q', JSON.stringify({ selected: [], text: '' }));

  // Back on this build with the question still open, the whole answer is there.
  forgetAnswerUploads();
  root = createRoot(container);
  await act(async () => root.render(card(question())));
  expect(input().value).toBe('As pictured, and more');
  expect(names()).toEqual(['kept.png']);
  // Another picture leaves the answer as it was, not as the earlier build left its form.
  await paste([picture('more.png')]);
  await landed();
  await act(async () => root.unmount());
  forgetAnswerUploads();
  root = createRoot(container);
  await act(async () => root.render(card(question())));
  expect(input().value).toBe('As pictured, and more');
  expect(names()).toEqual(['kept.png', 'more.png']);
  expect(localStorage.getItem('river-pilot:question:thread:q')).toBeNull();

  // Answered from that build meanwhile, the answer left here can never be sent, and goes.
  await act(async () => root.render(card({ ...question(), state: 'resolved' })));
  for (const key of ['q', 'q:draft', 'q:pictures'])
    expect(localStorage.getItem(`river-pilot:question:thread:${key}`)).toBeNull();
});

it('keeps the pictures of an answer its host refused before the save returned', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  refusedEarly.add('refused-early');
  const answer = vi.fn().mockResolvedValue('refused-early');
  const asked = { ...question(), at: '2026-12-01T00:00:00.000Z' };
  await act(async () =>
    root.render(
      <Actions.Provider value={{ ...localActions, answer }}>{card(asked)}</Actions.Provider>,
    ),
  );
  await type('As pictured');
  await paste([picture('kept.png')]);
  await landed();
  await click(send());
  expect(answer).toHaveBeenCalledWith('thread', 'q', {
    q: { selected: [], text: 'As pictured', attachments: [saved('kept.png')] },
  });
  // The refusal brought the answer back to the form: its pictures are still there to send again.
  expect(names()).toEqual(['kept.png']);
  expect(localStorage.getItem('river-pilot:question:thread:q:pictures')).toContain('kept.png');
});

it('takes a picture added in another card as the answer to a question this card had skipped', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  const batch: Item = {
    ...question('batch'),
    request: {
      id: 'batch',
      question: true,
      questions: [
        { id: 'first', question: 'First?', options: ['Yes', 'No'] },
        { id: 'second', question: 'Second?', options: ['Yes', 'No'] },
      ],
    },
  };
  const other = document.createElement('div');
  document.body.append(other);
  const second = createRoot(other);
  try {
    await act(async () => root.render(card(batch)));
    await act(async () => second.render(card(batch)));
    await click(container.querySelector('.question-skip')!);
    expect(container.querySelector('.question-skip')!.getAttribute('aria-pressed')).toBe('true');

    // In the other card, a picture answers the same question.
    const event = new Event('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', {
      value: { files: [picture('there.png')], getData: () => '' },
    });
    await act(async () => {
      other.querySelector('textarea')!.dispatchEvent(event);
    });
    await landed();
    await vi.waitFor(() => expect(other.querySelector('.tray [aria-busy="true"]')).toBeNull());

    expect(names()).toEqual(['there.png']);
    expect(container.querySelector('.question-skip')!.getAttribute('aria-pressed')).toBe('false');
    await click(container.querySelectorAll('fieldset')[1].querySelector('.question-option')!);
    await click(send());
    expect(answered).toHaveBeenCalledWith('batch', {
      first: { selected: [], text: '', attachments: [saved('there.png')] },
      second: { selected: ['Yes'], text: '' },
    });
  } finally {
    await act(async () => second.unmount());
    other.remove();
  }
});

it('skips a question and its pictures together, and a picture given to a skipped question answers it', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  const batch: Item = {
    ...question('batch'),
    request: {
      id: 'batch',
      question: true,
      questions: [
        { id: 'first', question: 'First?', options: ['Yes', 'No'] },
        { id: 'second', question: 'Second?', options: ['Yes', 'No'] },
      ],
    },
  };
  await act(async () => root.render(card(batch)));
  await paste([picture('one.png')]);
  await landed();
  await click(container.querySelector('.question-skip')!);
  expect(tiles()).toHaveLength(0);
  expect(localStorage.getItem('river-pilot:question:thread:first:pictures')).toBeNull();

  await paste([picture('two.png')]);
  await landed();
  expect(container.querySelector('.question-skip')!.getAttribute('aria-pressed')).toBe('false');
  await click(container.querySelectorAll('fieldset')[1].querySelector('.question-option')!);
  await click(send());
  expect(answered).toHaveBeenCalledWith('batch', {
    first: { selected: [], text: '', attachments: [saved('two.png')] },
    second: { selected: ['Yes'], text: '' },
  });
  expect(localStorage.getItem('river-pilot:question:thread:first:pictures')).toBeNull();
});

it('saves no picture until the launch is committed, as with a message’s files', async () => {
  let commit!: () => void;
  launch.committed = new Promise<void>((resolve) => {
    commit = resolve;
  });
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await paste([picture('early.png')]);
  await act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
  expect(saveAttachment).not.toHaveBeenCalled();
  expect(tiles()[0].getAttribute('aria-busy')).toBe('true');
  expect(localStorage.getItem('river-pilot:question:thread:q:pictures')).toBeNull();

  await act(async () => commit());
  await landed();
  expect(names()).toEqual(['early.png']);
});

it('brings a refused answer’s pictures back once, and keeps what the user does with them after', async () => {
  const key = 'river-pilot:question:thread:q';
  // The first card to show the refusal brings the pictures back.
  restoreAnswerPictures('refusal', key, [saved('one.png'), saved('two.png')]);
  expect(answerPictures(key)).toEqual([saved('one.png'), saved('two.png')]);
  // The user takes one out and adds another; a card that mounts later changes nothing.
  setAnswerPictures(key, [saved('two.png'), saved('three.png')]);
  restoreAnswerPictures('refusal', key, [saved('one.png'), saved('two.png')]);
  expect(answerPictures(key)).toEqual([saved('two.png'), saved('three.png')]);
  // Taken out altogether, they stay out.
  setAnswerPictures(key, []);
  restoreAnswerPictures('refusal', key, [saved('one.png'), saved('two.png')]);
  expect(answerPictures(key)).toEqual([]);
  // A window opened since holds what the user left, and brings back only into an answer with none.
  setAnswerPictures(key, [saved('three.png')]);
  forgetAnswerUploads();
  restoreAnswerPictures('refusal', key, [saved('one.png')]);
  expect(answerPictures(key)).toEqual([saved('three.png')]);
  // Another refusal of an answer with none brings its own back.
  setAnswerPictures(key, []);
  restoreAnswerPictures('later refusal', key, [saved('one.png')]);
  expect(answerPictures(key)).toEqual([saved('one.png')]);
});

it('lands a picture given after a skip without waiting for the one the skip took back', async () => {
  const slow = held();
  vi.mocked(saveAttachment)
    .mockReturnValueOnce(slow.promise)
    .mockImplementation((file) => Promise.resolve(saved(file.name)));
  const batch: Item = {
    ...question('batch'),
    request: {
      id: 'batch',
      question: true,
      questions: [
        { id: 'first', question: 'First?', options: ['Yes', 'No'] },
        { id: 'second', question: 'Second?', options: ['Yes', 'No'] },
      ],
    },
  };
  await act(async () => root.render(card(batch)));
  await paste([picture('slow.png')]);
  await click(container.querySelector('.question-skip')!);
  await paste([picture('replacement.png')]);
  // The first save never finishes; the replacement lands all the same.
  await landed();
  expect(names()).toEqual(['replacement.png']);
  await act(async () => slow.land(saved('slow.png')));
  await landed();
  expect(names()).toEqual(['replacement.png']);
});

it('lets go of an unsent answer once its question is resolved, with no card on screen', async () => {
  const save = held();
  vi.mocked(saveAttachment)
    .mockImplementationOnce((file) => Promise.resolve(saved(file.name)))
    .mockReturnValue(save.promise);
  await act(async () => root.render(card(question())));
  await type('As pictured');
  await paste([picture('landed.png')]);
  await landed();
  await paste([picture('late.png')]);
  // The dock folds the card away; the question is then answered elsewhere, or ignored.
  await act(async () => root.unmount());
  root = createRoot(container);
  // An item that is still open, or is no question, changes nothing.
  forgetResolvedAnswer(question());
  forgetResolvedAnswer({ ...question(), kind: 'user', state: 'complete' });
  expect(localStorage.getItem('river-pilot:question:thread:q:pictures')).toContain('landed.png');

  forgetResolvedAnswer({ ...question(), state: 'resolved' });
  for (const key of ['q', 'q:draft', 'q:pictures'])
    expect(localStorage.getItem(`river-pilot:question:thread:${key}`)).toBeNull();
  // The picture still being saved lands nowhere.
  await act(async () => {
    save.land(saved('late.png'));
    await new Promise((resolve) => setTimeout(resolve, 20));
  });
  expect(localStorage.getItem('river-pilot:question:thread:q:pictures')).toBeNull();
});

it('accepts pasted pictures whose File.type is empty or a legacy Windows MIME alias', async () => {
  vi.mocked(saveAttachment).mockImplementation((file) => Promise.resolve(saved(file.name)));
  await act(async () => root.render(card(question())));
  await paste([
    new File(['webp'], 'clip.webp', { type: '' }),
    new File(['png'], 'legacy.png', { type: 'image/x-png' }),
  ]);
  await landed();
  expect(names()).toEqual(['clip.webp', 'legacy.png']);
  expect(container.querySelector('.question-attach-declined')).toBeNull();
});
