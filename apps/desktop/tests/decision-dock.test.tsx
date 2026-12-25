// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { DecisionBrief } from '../src/DecisionBrief';
import { DecisionDock } from '../src/DecisionDock';
import { openDecisions, type DockDecision } from '../src/dockDecisions';
import { Actions, localActions, recommendedOptions, type ThreadActions } from '../src/hooks';
import type { Item, NeedsHuman, Warp } from '../src/types';

vi.mock('../src/Markdown', () => ({ Markdown: ({ text }: { text: string }) => <p>{text}</p> }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(async () => null) }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock('../src/api', () => ({
  act: vi.fn(async () => ({})),
  workflow: vi.fn(async () => null),
}));

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
    removeItem: (key: string) => storage.delete(key),
  });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  vi.stubGlobal('CSS', { escape: (value: string) => value });
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

const research: Warp = { id: 'w-research', name: 'Research', color: 0 };

const decision = (id: string, warp?: Warp): DockDecision => ({
  warp,
  item: {
    id,
    threadId: 'chief',
    kind: 'question',
    state: 'pending',
    text: id,
    request: {
      id,
      question: true,
      blocking: false,
      questions: [{ id, question: `${id}?`, options: ['Yes', 'No'] }],
    },
  } as Item,
});

const show = (decisions: DockDecision[], reveal?: string) =>
  act(async () =>
    root.render(
      <DecisionDock
        threadId="chief"
        decisions={decisions}
        reveal={reveal}
        fail={(error) => {
          throw error;
        }}
      />,
    ),
  );
/** As a thread switch does: the dock is made anew. */
const remount = async () => {
  await act(async () => root.unmount());
  root = createRoot(container);
};
const press = (element: Element | null) =>
  act(async () =>
    (element as HTMLElement).dispatchEvent(new MouseEvent('click', { bubbles: true })),
  );
const type = (area: HTMLTextAreaElement, text: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(area, text);
    area.dispatchEvent(new Event('input', { bubbles: true }));
  });
const row = (id: string) => container.querySelector(`[data-decision="${id}"]`)!;
const draft = (id: string) => row(id).querySelector('textarea');

it('keeps a lone decision open, with what was typed in it, when more decisions arrive', async () => {
  await show([decision('racks')]);
  const area = draft('racks')!;
  await type(area, 'a long answer about racks');
  area.focus();

  await show([decision('racks'), decision('queue'), decision('evict')]);

  expect(row('racks').hasAttribute('data-open')).toBe(true);
  expect(draft('racks')).toBe(area);
  expect(area.value).toBe('a long answer about racks');
  expect(document.activeElement).toBe(area);
  expect(row('queue').hasAttribute('data-open')).toBe(false);
});

it('keeps what was typed in a row the reader closes and opens again', async () => {
  await show([decision('racks'), decision('queue')]);
  await press(container.querySelector('.dock-heading'));
  await press(row('racks').querySelector('.dock-question'));
  await type(draft('racks')!, 'half an answer');
  await press(row('racks').querySelector('.dock-question'));
  expect(draft('racks')).toBeNull();
  await press(row('racks').querySelector('.dock-question'));
  expect(draft('racks')!.value).toBe('half an answer');
});

it('opens a decision a link asked for and gives it the keyboard', async () => {
  const both = [decision('racks'), decision('queue')];
  await show(both);
  expect(container.querySelector('.dock-body')).toBeNull();
  await show(both, 'queue');
  expect(row('queue').hasAttribute('data-open')).toBe(true);
  expect(row('queue').contains(document.activeElement)).toBe(true);
  expect(document.activeElement?.closest('.question-card')).not.toBeNull();
});

it('opens and focuses the same decision again when its link is followed a second time', async () => {
  const both = [decision('racks'), decision('queue')];
  await show(both, 'queue');
  await press(row('queue').querySelector('.dock-question'));
  expect(row('queue').hasAttribute('data-open')).toBe(false);
  await show(both);
  (document.activeElement as HTMLElement | null)?.blur();
  await show(both, 'queue');
  expect(row('queue').hasAttribute('data-open')).toBe(true);
  expect(row('queue').contains(document.activeElement)).toBe(true);
});

it('shows a lone decision open, and several as the heading alone', async () => {
  await show([decision('lone-open')]);
  expect(container.querySelector('.dock-heading')!.getAttribute('aria-expanded')).toBe('true');
  expect(row('lone-open').hasAttribute('data-open')).toBe(true);
  expect(draft('lone-open')).not.toBeNull();

  await remount();
  await show([decision('two-a'), decision('two-b')]);
  expect(container.querySelector('.dock-heading')!.getAttribute('aria-expanded')).toBe('false');
  expect(container.querySelector('.dock-body')).toBeNull();
});

it('keeps a lone decision the reader folded folded, also when its thread is shown again', async () => {
  await show([decision('folded')]);
  await press(container.querySelector('.dock-heading'));
  expect(container.querySelector('.dock-body')).toBeNull();

  await show([decision('folded')]);
  expect(container.querySelector('.dock-body')).toBeNull();
  await remount();
  await show([decision('folded')]);
  expect(container.querySelector('.dock-body')).toBeNull();

  // Another decision alone opens; one the reader opened again stays open.
  await remount();
  await show([decision('another')]);
  expect(row('another').hasAttribute('data-open')).toBe(true);
  await remount();
  await show([decision('folded')]);
  await press(container.querySelector('.dock-heading'));
  await remount();
  await show([decision('folded')]);
  expect(row('folded').hasAttribute('data-open')).toBe(true);
});

it('stays folded over the one decision left of several the reader folded', async () => {
  await show([decision('left-a'), decision('left-b')]);
  await press(container.querySelector('.dock-heading'));
  await press(container.querySelector('.dock-heading'));
  await show([decision('left-b')]);
  expect(container.querySelector('.dock-body')).toBeNull();
});

it('opens a lone decision that arrives without taking the keyboard or what is typed', async () => {
  const composer = document.createElement('textarea');
  document.body.append(composer);
  composer.value = 'a draft';
  composer.focus();
  composer.setSelectionRange(3, 3);

  await show([]);
  await show([decision('arrives')]);
  expect(row('arrives').hasAttribute('data-open')).toBe(true);
  expect(document.activeElement).toBe(composer);
  expect(composer.value).toBe('a draft');
  expect(composer.selectionStart).toBe(3);

  // The next one alone, after that one is answered, opens the same way.
  await show([]);
  expect(container.querySelector('.decision-dock')).toBeNull();
  await show([decision('next')]);
  expect(row('next').hasAttribute('data-open')).toBe(true);
  expect(document.activeElement).toBe(composer);
  composer.remove();
});

it('names a warp only on a decision that names a thread in one', async () => {
  await show([decision('racks', research), decision('queue')]);
  await press(container.querySelector('.dock-heading'));
  expect(row('racks').querySelector('.warp-tag')?.textContent).toBe('Research');
  expect(row('queue').querySelector('.warp-tag')).toBeNull();
});

it('reads a decision’s warp from the thread its brief names, never from the asking thread', () => {
  const brief = (id: string, url: string) =>
    [id, { threadId: 'chief', url, question: decision(id).item } as NeedsHuman] as const;
  const open = openDecisions(
    'chief',
    [decision('unnamed').item],
    new Map([
      brief('named', 'thread:research-captain'),
      brief('own', 'thread:chief'),
      brief('loose', 'thread:no-warp'),
    ]),
    new Set(),
    { warps: [research], warpOf: { 'research-captain': research.id, chief: research.id } },
  );
  expect(Object.fromEntries(open.map((each) => [each.item.id, each.warp?.id]))).toEqual({
    named: research.id,
    own: undefined,
    loose: undefined,
    unnamed: undefined,
  });
});

it('lists a thread’s decisions by priority, then in the order they were asked', () => {
  const asked = ['first', 'second', 'third', 'fourth', 'fifth'].map((id, seq) => ({
    ...decision(id).item,
    seq,
  }));
  const brief = (id: string, priority?: NeedsHuman['priority']) =>
    [
      id,
      {
        threadId: 'chief',
        url: 'thread:chief',
        priority,
        question: decision(id).item,
      } as NeedsHuman,
    ] as const;
  const order = (briefs: ReturnType<typeof brief>[]) =>
    openDecisions('chief', [...asked].reverse(), new Map(briefs), new Set(), {
      warps: [],
      warpOf: {},
    }).map((each) => each.item.id);
  // `fifth` has no card on Needs you yet: it ranks with the decisions that have no priority.
  expect(
    order([brief('first'), brief('second', 'p2'), brief('third', 'p0'), brief('fourth', 'p2')]),
  ).toEqual(['third', 'second', 'fourth', 'first', 'fifth']);
  // A board update raising `fourth` to p0 puts it among the p0 decisions, after `third`, asked first.
  expect(
    order([brief('first'), brief('second', 'p2'), brief('third', 'p0'), brief('fourth', 'p0')]),
  ).toEqual(['third', 'fourth', 'second', 'first', 'fifth']);
});

it('fits the list to its first four rows again when the same decisions reorder', async () => {
  // Rows lie one under the other, `tall` twice as high as the rest.
  const height = (element: Element) => (element.getAttribute('data-decision') === 'tall' ? 60 : 30);
  const jsdomOffsetTop = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetTop');
  Object.defineProperty(HTMLElement.prototype, 'offsetTop', {
    configurable: true,
    get(this: HTMLElement) {
      let top = 0;
      for (let above = this.previousElementSibling; above; above = above.previousElementSibling)
        top += height(above);
      return top;
    },
  });
  try {
    await show(['a', 'tall', 'c', 'd', 'e'].map((id) => decision(id)));
    await press(container.querySelector('.dock-heading'));
    const body = () => container.querySelector<HTMLUListElement>('.dock-body')!;
    expect(body().style.maxHeight).toBe('150px');
    // A priority change moves `tall` last: the first four rows are shorter now.
    await show(['a', 'c', 'd', 'e', 'tall'].map((id) => decision(id)));
    expect(body().style.maxHeight).toBe('120px');
  } finally {
    if (jsdomOffsetTop) Object.defineProperty(HTMLElement.prototype, 'offsetTop', jsdomOffsetTop);
    else delete (HTMLElement.prototype as { offsetTop?: number }).offsetTop;
  }
});

describe('the decision the dock has open', () => {
  const ASKED = ['first', 'port', 'other', 'urgent', 'newest'];
  // The dock's rows as the thread lists them, from each open decision's priority.
  const listed = (priorities: Record<string, NeedsHuman['priority']>) =>
    openDecisions(
      'chief',
      Object.keys(priorities).map((id) => ({ ...decision(id).item, seq: ASKED.indexOf(id) })),
      new Map(
        Object.entries(priorities).map(([id, priority]) => [
          id,
          {
            threadId: 'chief',
            url: 'thread:chief',
            priority,
            question: decision(id).item,
          } as NeedsHuman,
        ]),
      ),
      new Set(),
      { warps: [], warpOf: {} },
    );
  const open = () =>
    [...container.querySelectorAll<HTMLElement>('.dock-row[data-open]')].map(
      (each) => each.dataset.decision,
    );

  // Each case changes the rows around `port`, open with an answer being typed, then a board update
  // raises a row above it and a new p0 decision arrives; it stays open with what was typed.
  it.each([
    { when: 'as the reader opened it', start: { port: 'p2', other: 'p3' }, change: {} },
    {
      when: 'after a priority change sorts a row above it',
      start: { port: 'p2', other: 'p3' },
      change: { other: 'p1' },
    },
    {
      when: 'after a more urgent decision arrives above it',
      start: { port: 'p2', other: 'p3' },
      change: { urgent: 'p0' },
    },
    {
      when: 'after a row above it leaves',
      start: { first: 'p1', port: 'p2', other: 'p3' },
      change: { first: undefined },
    },
  ] as const)('keeps it open $when', async ({ start, change }) => {
    await show(listed(start));
    await press(container.querySelector('.dock-heading'));
    await press(row('port').querySelector('.dock-question'));
    const field = draft('port')!;
    await type(field, 'Half an answer');
    field.focus();
    const held = Object.fromEntries(
      Object.entries({ ...start, ...change }).filter(([, priority]) => priority),
    ) as Record<string, NeedsHuman['priority']>;
    await show(listed(held));
    await show(listed({ ...held, other: 'p0', newest: 'p0' }));
    const ids = [...container.querySelectorAll<HTMLElement>('.dock-row')].map(
      (each) => each.dataset.decision,
    );
    expect(ids.indexOf('port')).toBeGreaterThan(0);
    expect(open()).toEqual(['port']);
    expect(draft('port')).toBe(field);
    expect(field.value).toBe('Half an answer');
    expect(document.activeElement).toBe(field);
  });

  it('opens no other decision when the open one leaves, unless one alone is left', async () => {
    await show(listed({ port: 'p2', other: 'p3', first: 'p1' }));
    await press(container.querySelector('.dock-heading'));
    await press(row('port').querySelector('.dock-question'));
    await show(listed({ urgent: 'p0', other: 'p3', first: 'p1' }));
    expect(open()).toEqual([]);
    await show(listed({ other: 'p3' }));
    expect(open()).toEqual(['other']);
  });
});

it('tags every recommended option on a multiple=true decision and falls back to single recommendation', async () => {
  const options = ['File note A', 'File note B', 'File note C'];
  const multi: DockDecision = {
    item: {
      id: 'notes',
      threadId: 'chief',
      kind: 'question',
      state: 'pending',
      text: 'Which notes should we file?',
      request: {
        id: 'notes',
        question: true,
        blocking: false,
        questions: [
          { id: 'notes', question: 'Which notes should we file?', options, multiple: true },
        ],
      },
    } as Item,
    need: {
      id: 'decision:chief:Which notes should we file?',
      kind: 'decision',
      declaredKind: 'decision',
      dismissed: false,
      version: 'notes',
      title: 'Which notes should we file?',
      url: 'thread:chief',
      threadId: 'chief',
      threadTitle: 'Chief',
      since: '2026-11-21T08:00:00Z',
      recommendation: 'File note A',
      recommendations: options,
    },
  };
  await show([multi], 'notes');
  const buttons = [...row('notes').querySelectorAll('.question-option')];
  expect(buttons).toHaveLength(3);
  expect(buttons.map((button) => button.hasAttribute('data-recommended'))).toEqual([
    true,
    true,
    true,
  ]);
  expect(
    buttons.map((button) => button.querySelector('.question-option-recommended')?.textContent),
  ).toEqual(['Recommended', 'Recommended', 'Recommended']);

  // Older remote daemon sending only `recommendation` (no `recommendations` array) still tags it.
  const legacy: DockDecision = {
    item: multi.item,
    need: { ...multi.need!, recommendations: undefined, recommendation: 'File note B' },
  };
  await show([legacy], 'notes');
  const legacyButtons = [...row('notes').querySelectorAll('.question-option')];
  expect(legacyButtons.map((button) => button.hasAttribute('data-recommended'))).toEqual([
    false,
    true,
    false,
  ]);

  // Question-level recommendations also work when no brief need is attached.
  const questionOnly: DockDecision = {
    item: {
      ...multi.item,
      request: {
        ...multi.item.request!,
        questions: [
          {
            id: 'notes',
            question: 'Which notes should we file?',
            options,
            multiple: true,
            recommendation: 'File note A',
            recommendations: ['File note A', 'File note C'],
          },
        ],
      },
    } as Item,
  };
  await show([questionOnly], 'notes');
  const questionButtons = [...row('notes').querySelectorAll('.question-option')];
  expect(questionButtons.map((button) => button.hasAttribute('data-recommended'))).toEqual([
    true,
    false,
    true,
  ]);

  // Citation markers on recommendations still match plain options, and recommendedOptions keeps
  // referential stability across renders.
  const marker = '\uE200cite\uE202turn0view0\uE201';
  const markedNeed: NeedsHuman = {
    ...multi.need!,
    recommendation: `File note A ${marker}`,
    recommendations: [`File note A ${marker}`, `File note C ${marker}`],
  };
  await show([{ item: multi.item, need: markedNeed }], 'notes');
  const markedButtons = [...row('notes').querySelectorAll('.question-option')];
  expect(markedButtons.map((button) => button.hasAttribute('data-recommended'))).toEqual([
    true,
    false,
    true,
  ]);
  expect(recommendedOptions(undefined)).toBe(recommendedOptions({}));
  const legacySource = { recommendation: 'File note B' };
  expect(recommendedOptions(legacySource)).toBe(recommendedOptions(legacySource));

  // Free-text decision (no options) shows all recommendations in DecisionBrief.
  await act(async () =>
    root.render(
      <DecisionBrief
        need={{
          ...multi.need!,
          question: undefined,
          recommendation: 'File note A',
          recommendations: ['File note A', 'File note B'],
        }}
        references={{}}
      />,
    ),
  );
  expect(container.querySelector('.decision-recommendation')?.textContent).toBe(
    'Recommended: File note A, File note B',
  );
});

it('keeps the scroll cue scoped to the open decision form, scrolls to it without overshooting, and makes overflowing context keyboard-focusable', async () => {
  const listeners: (() => void)[] = [];
  vi.stubGlobal(
    'ResizeObserver',
    class {
      constructor(cb: () => void) {
        listeners.push(cb);
      }
      observe() {}
      disconnect() {}
    },
  );
  const longDecision: DockDecision = {
    ...decision('adopt'),
    need: {
      id: 'decision:chief:Adopt these standing orders?',
      kind: 'decision',
      declaredKind: 'decision',
      dismissed: false,
      version: 'adopt',
      title: 'Adopt these standing orders?',
      url: 'thread:chief',
      threadId: 'chief',
      threadTitle: 'Chief',
      since: '2026-12-22T06:00:00Z',
      context: 'Long standing orders context',
    },
  };
  await show([longDecision, decision('later-1'), decision('later-2')], 'adopt');
  const body = container.querySelector<HTMLUListElement>('.dock-body')!;
  const form = row('adopt').querySelector<HTMLElement>('.dock-form')!;
  const context = container.querySelector<HTMLDivElement>('.dock-context')!;
  let bodyScrollTop = 0;
  Object.defineProperties(body, {
    clientHeight: { value: 240, configurable: true },
    scrollHeight: { value: 740, configurable: true },
    scrollTop: {
      get: () => bodyScrollTop,
      set: (v: number) => {
        bodyScrollTop = v;
      },
      configurable: true,
    },
  });
  body.getBoundingClientRect = () =>
    ({ top: 100, bottom: 340, height: 240, left: 0, right: 400, width: 400 }) as DOMRect;
  // Form starts at y=280 (relative to list top=100, minus bodyScrollTop) and is 150px tall.
  form.getBoundingClientRect = () =>
    ({
      top: 280 - bodyScrollTop,
      bottom: 430 - bodyScrollTop,
      height: 150,
      left: 0,
      right: 400,
      width: 400,
    }) as DOMRect;

  let contextScrollTop = 0;
  Object.defineProperties(context, {
    clientHeight: { value: 180, configurable: true },
    scrollHeight: { value: 420, configurable: true },
    scrollTop: {
      get: () => contextScrollTop,
      set: (v: number) => {
        contextScrollTop = v;
      },
      configurable: true,
    },
  });
  await act(async () => {
    for (const cb of listeners) cb();
  });
  // Overflowing context is a keyboard-focusable named region and retains focusability at the bottom.
  expect(context.getAttribute('tabindex')).toBe('0');
  expect(context.getAttribute('role')).toBe('region');
  expect(context.getAttribute('aria-label')).toBe('Decision context');
  expect(context.hasAttribute('data-more-below')).toBe(true);

  expect(body.hasAttribute('data-more-below')).toBe(true);
  const hint = container.querySelector<HTMLButtonElement>('.dock-scroll-hint')!;
  expect(hint).not.toBeNull();
  expect(hint.textContent).toBe('Scroll down to answer');
  // The scroll cue sits in the dock header above the list, never overlaying answer controls.
  expect(hint.closest('.dock-header')).not.toBeNull();
  expect(body.contains(hint)).toBe(false);

  // Clicking scrolls just enough to reveal the open form's bottom above the 24px fade mask
  // (430 - 340 + 24 = 114), rather than overshooting to maxScroll (500) past the open decision.
  await act(async () => {
    hint.click();
  });
  expect(bodyScrollTop).toBe(114);

  // Once scrolled so the open form fits in view, later decisions still below switch the cue label.
  await act(async () => {
    body.dispatchEvent(new Event('scroll'));
  });
  expect(container.querySelector('.dock-scroll-hint')?.textContent).toBe('More decisions below');

  // Scrolling the context to the bottom clears its fade mask while keeping tabIndex=0.
  await act(async () => {
    contextScrollTop = 240;
    context.dispatchEvent(new Event('scroll'));
  });
  expect(context.hasAttribute('data-more-below')).toBe(false);
  expect(context.getAttribute('tabindex')).toBe('0');

  // Reaching the bottom of the dock clears both the fade attribute and the cue button.
  await act(async () => {
    bodyScrollTop = 500;
    body.dispatchEvent(new Event('scroll'));
  });
  expect(body.hasAttribute('data-more-below')).toBe(false);
  expect(container.querySelector('.dock-scroll-hint')).toBeNull();
});

it('names a form by its title and still shows the question of a one-question form', async () => {
  const form = decision('one-form');
  form.item.request!.form = { title: 'Plan the team offsite' };
  form.item.text = 'Plan the team offsite';
  await show([form]);
  expect(row('one-form').querySelector('.dock-question-text')?.textContent).toContain(
    'Plan the team offsite',
  );
  // The row names the form, so the form's own question stays in view.
  expect(row('one-form').querySelector('.dock-form')?.hasAttribute('data-single')).toBe(false);
  expect(row('one-form').querySelector('.question-prompt')?.textContent).toBe('one-form?');
});

it('Ignore on a folded form row sends the note typed in its card', async () => {
  const answer = vi.fn<ThreadActions['answer']>(async () => null);
  const form = decision('form-note');
  form.item.request!.form = { title: 'Plan the team offsite' };
  form.item.text = 'Plan the team offsite';
  await act(async () =>
    root.render(
      <Actions value={{ ...localActions, answer }}>
        <DecisionDock
          threadId="chief"
          decisions={[form, decision('other')]}
          fail={(error) => {
            throw error;
          }}
        />
      </Actions>,
    ),
  );
  // Open the dock and the form, type a note, and fold the form again.
  await press(container.querySelector('.dock-heading'));
  await press(row('form-note').querySelector('.dock-question'));
  await type(row('form-note').querySelector('.question-note textarea')!, 'Book early');
  await press(row('form-note').querySelector('.dock-question'));
  await press(row('form-note').querySelector('.dock-ignore'));
  expect(answer).toHaveBeenCalledWith(
    'chief',
    'form-note',
    { 'form-note': { selected: [], text: '', skipped: true } },
    'Book early',
  );
});

it('Ignore on a folded form row sends the note of an answer the host refused', async () => {
  const { setComposeHosts } = await import('../src/composerDrafts');
  const { loadOutbox } = await import('../src/outbox');
  setComposeHosts(['local']);
  loadOutbox(
    [],
    [
      {
        id: 'refused-form',
        host: 'local',
        threadId: 'chief',
        question: 'form-refused',
        answers: { 'form-refused': { selected: ['Yes'], text: '' } },
        note: 'Book early',
        createdAt: '2026-11-03T04:00:00Z',
        failed: 'Restore this thread before answering its question',
      },
    ],
  );
  const answer = vi.fn<ThreadActions['answer']>(async () => null);
  const form = decision('form-refused');
  form.item.request!.form = { title: 'Plan the team offsite' };
  await act(async () =>
    root.render(
      <Actions value={{ ...localActions, answer }}>
        <DecisionDock
          threadId="chief"
          decisions={[form, decision('other')]}
          fail={(error) => {
            throw error;
          }}
        />
      </Actions>,
    ),
  );
  await press(container.querySelector('.dock-heading'));
  await press(row('form-refused').querySelector('.dock-ignore'));
  expect(answer).toHaveBeenCalledWith(
    'chief',
    'form-refused',
    { 'form-refused': { selected: [], text: '', skipped: true } },
    'Book early',
  );
  loadOutbox([], []);
});

it("keeps a form note when the host refuses the dock's Ignore before its save returns", async () => {
  const { formNoteKey } = await import('../src/formNotes');
  const { setComposeHosts } = await import('../src/composerDrafts');
  const { loadOutbox } = await import('../src/outbox');
  setComposeHosts(['local']);
  const form = decision('form-early');
  form.item.request!.form = { title: 'Plan the team offsite' };
  localStorage.setItem(formNoteKey(form.item), 'Book early');
  // The refusal lands while the save is on its way.
  const answer = vi.fn<ThreadActions['answer']>(async () => {
    loadOutbox(
      [],
      [
        {
          id: 'early-refusal',
          host: 'local',
          threadId: 'chief',
          question: 'form-early',
          answers: { 'form-early': { selected: [], text: '', skipped: true } },
          note: 'Book early',
          createdAt: '2026-11-03T04:00:00Z',
          failed: 'Restore this thread before answering its question',
        },
      ],
    );
    return 'early-refusal';
  });
  await act(async () =>
    root.render(
      <Actions value={{ ...localActions, answer }}>
        <DecisionDock
          threadId="chief"
          decisions={[form, decision('other')]}
          fail={(error) => {
            throw error;
          }}
        />
      </Actions>,
    ),
  );
  await press(container.querySelector('.dock-heading'));
  await press(row('form-early').querySelector('.dock-ignore'));
  expect(answer).toHaveBeenCalledTimes(1);
  expect(localStorage.getItem(formNoteKey(form.item))).toBe('Book early');
  loadOutbox([], []);
});

it('never brings back a refused note the user cleared, also after a restart', async () => {
  const { forgetAnswerUploads } = await import('../src/answerUploads');
  const { setComposeHosts } = await import('../src/composerDrafts');
  const { loadOutbox } = await import('../src/outbox');
  setComposeHosts(['local']);
  loadOutbox(
    [],
    [
      {
        id: 'refused-cleared',
        host: 'local',
        threadId: 'chief',
        question: 'form-cleared',
        answers: { 'form-cleared': { selected: ['Yes'], text: '' } },
        note: 'Book early',
        createdAt: '2026-11-03T04:00:00Z',
        failed: 'Restore this thread before answering its question',
      },
    ],
  );
  const answer = vi.fn<ThreadActions['answer']>(async () => null);
  const form = decision('form-cleared');
  form.item.request!.form = { title: 'Plan the team offsite' };
  const dock = () =>
    act(async () =>
      root.render(
        <Actions value={{ ...localActions, answer }}>
          <DecisionDock
            threadId="chief"
            decisions={[form, decision('other')]}
            fail={(error) => {
              throw error;
            }}
          />
        </Actions>,
      ),
    );
  await dock();
  await press(container.querySelector('.dock-heading'));
  await press(row('form-cleared').querySelector('.dock-question'));
  const box = () =>
    row('form-cleared').querySelector<HTMLTextAreaElement>('.question-note textarea')!;
  expect(box().value).toBe('Book early');
  await type(box(), '');
  await press(row('form-cleared').querySelector('.dock-question'));
  // A restart forgets which refusals were brought back; the outbox still holds this one.
  forgetAnswerUploads();
  await remount();
  await dock();
  await press(container.querySelector('.dock-heading'));
  await press(row('form-cleared').querySelector('.dock-ignore'));
  expect(answer.mock.calls).toEqual([
    ['chief', 'form-cleared', { 'form-cleared': { selected: [], text: '', skipped: true } }],
  ]);
  loadOutbox([], []);
});
