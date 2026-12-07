// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { approvalAsk, ApprovalPanel, grantLines, ThreadGrants } from '../src/Approval';
import { Actions } from '../src/hooks';
import type { Action, Item } from '../src/types';

const fail = vi.fn();
let container: HTMLDivElement;
let root: Root;
/** An approval as the host writes it: the tool's name, then its arguments as JSON. */
const approval = (id: string, tool: string, args: unknown): Item => ({
  id,
  threadId: 'thread',
  kind: 'approval',
  state: 'pending',
  text: `${tool}\n${JSON.stringify(args, null, 2)}`,
  request: { id: `request-${id}`, question: false },
});
const command = (id: string, text: string) => approval(id, 'bash', { command: text });

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  fail.mockClear();
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});
async function render(items: Item[], dispatch: (action: Action) => Promise<unknown>) {
  await act(async () =>
    root.render(
      <Actions.Provider value={{ act: dispatch, answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread" items={items} fail={fail} />
      </Actions.Provider>,
    ),
  );
}
const cards = () =>
  [...container.querySelectorAll<HTMLElement>('.approval-card')].map(
    (card) => card.dataset.approval,
  );
const buttons = () => [
  ...container.querySelectorAll<HTMLButtonElement>('.approval-actions button'),
];
const answered = () =>
  [...container.querySelectorAll('.approval-answered')].map((row) => row.textContent);

it('reads a shell request as its command and folder', () => {
  expect(
    approvalAsk(
      approval('a', 'bash', { command: 'npm test', description: 'Run tests', cwd: '/w' }),
    ),
  ).toEqual({ kind: 'command', command: 'npm test', description: 'Run tests', folder: '/w' });
});

it('reads every replacement of an edit request, and a write as a new file', () => {
  expect(
    approvalAsk(
      approval('a', 'edit_file', {
        path: 'a.js',
        old_string: 'one',
        new_string: 'two',
        edits: [{ path: 'b.js', old_string: 'x', new_string: 'y' }],
      }),
    ),
  ).toEqual({
    kind: 'edit',
    edits: [
      { path: 'a.js', before: 'one', after: 'two' },
      { path: 'b.js', before: 'x', after: 'y' },
    ],
  });
  expect(approvalAsk(approval('a', 'write_file', { path: 'c.js', content: 'new' }))).toEqual({
    kind: 'edit',
    edits: [{ path: 'c.js', before: '', after: 'new' }],
  });
});

it('falls back to the tool and its arguments, and to the text when no tool is named', () => {
  expect(approvalAsk(approval('a', 'deploy_site', { target: 'staging', force: true }))).toEqual({
    kind: 'tool',
    name: 'deploy site',
    fields: [
      ['target', 'staging'],
      ['force', 'true'],
    ],
  });
  const card = 'Send a reply\nNothing is sent until you allow it.\n\n> hello';
  expect(approvalAsk({ ...command('a', ''), text: card })).toEqual({ kind: 'text', text: card });
});

it('prefers the tool the item carries over its text', () => {
  expect(
    approvalAsk({
      ...command('a', 'from text'),
      tool: { name: 'bash', arguments: { command: 'from tool' } },
    }),
  ).toMatchObject({ kind: 'command', command: 'from tool' });
});

it('shows an edit as a diff, not as its arguments', async () => {
  await render(
    [approval('a', 'edit_file', { path: 'a.js', old_string: 'one\ntwo', new_string: 'one\n2' })],
    vi.fn(),
  );
  expect(
    [...container.querySelectorAll('.diff-line')].map((line) => line.className.split(' ')[1]),
  ).toEqual(['same', 'del', 'add']);
  expect(container.textContent).not.toContain('old_string');
});

it('opens one approval at a time, oldest first, and focuses Allow once', async () => {
  await render([command('a', 'one'), command('b', 'two'), command('c', 'three')], vi.fn());
  expect(cards()).toEqual(['a']);
  expect(container.querySelector('.approval-waiting')!.textContent).toMatch(/^2 /);
  expect(document.activeElement).toBe(buttons()[0]);
  // The key hint is drawn, so each button is named by its word alone.
  expect(buttons().map((button) => button.textContent)).toEqual(['Allow once', 'Decline']);
});

it('shows the choice before the host answers and opens the next approval', async () => {
  const sent: Action[] = [];
  const dispatch = (action: Action) => {
    sent.push(action);
    return new Promise(() => {});
  };
  await render([command('a', 'one'), command('b', 'two')], dispatch);
  await act(async () => buttons()[0].click());
  expect(sent).toEqual([
    { action: 'approve', id: 'thread', request: 'request-a', allow: true, answers: {} },
  ]);
  expect(cards()).toEqual(['b']);
  expect(answered()).toHaveLength(1);
  expect(container.querySelector('.approval-waiting')).toBeNull();
  await act(async () => buttons()[1].click());
  expect(sent[1]).toMatchObject({ request: 'request-b', allow: false });
  expect(cards()).toEqual([]);
  expect(answered()).toHaveLength(2);
});

it('opens the request again and reports the error when the host refuses the choice', async () => {
  let refuse!: (error: Error) => void;
  const dispatch = () => new Promise((_resolve, reject) => (refuse = reject));
  await render([command('a', 'one')], dispatch);
  await act(async () => buttons()[0].click());
  expect(cards()).toEqual([]);
  const error = new Error('offline');
  await act(async () => refuse(error));
  expect(cards()).toEqual(['a']);
  expect(answered()).toEqual([]);
  expect(fail).toHaveBeenCalledWith(error);
});

it('allows only on a fresh Return: not a held one, Space or Escape', async () => {
  const dispatch = vi.fn(() => new Promise(() => {}));
  await render([command('a', 'one'), command('b', 'two')], dispatch);
  const press = (type: string, init: KeyboardEventInit) =>
    new KeyboardEvent(type, { bubbles: true, cancelable: true, ...init });
  const held = press('keydown', { key: 'Enter', repeat: true });
  const spaceDown = press('keydown', { key: ' ' });
  const spaceUp = press('keyup', { key: ' ' });
  const fresh = press('keydown', { key: 'Enter' });
  await act(async () => {
    for (const event of [held, spaceDown, spaceUp, press('keydown', { key: 'Escape' }), fresh])
      buttons()[0].dispatchEvent(event);
  });
  expect([held, spaceDown, spaceUp].map((event) => event.defaultPrevented)).toEqual([
    true,
    true,
    true,
  ]);
  // A fresh Return is left to the button, which clicks itself.
  expect(fresh.defaultPrevented).toBe(false);
  expect(dispatch).not.toHaveBeenCalled();
  expect(cards()).toEqual(['a']);
});

it("never takes the composer's place, and leaves the focus alone mid-draft", async () => {
  await render([command('a', 'one')], vi.fn());
  const panel = () => container.querySelector('.approval-panel')!;
  expect(panel().hasAttribute('data-replaces-composer')).toBe(false);
  expect(panel().querySelector('[aria-label="Stop"]')).toBeNull();
  await act(async () => root.unmount());
  root = createRoot(container);
  const draft = document.createElement('textarea');
  draft.value = 'half a sentence';
  document.body.append(draft);
  draft.focus();
  await render([command('a', 'one')], vi.fn());
  expect(document.activeElement).toBe(draft);
  draft.remove();
});

it('leaves a draft begun after declining alone when the host refuses the decline', async () => {
  let refuse!: (error: Error) => void;
  const dispatch = () => new Promise((_resolve, reject) => (refuse = reject));
  await render([command('a', 'one')], dispatch);
  expect(document.activeElement).toBe(buttons()[0]);
  await act(async () => buttons()[1].click());
  // The user starts a message while the decline is on its way.
  const draft = document.createElement('textarea');
  document.body.append(draft);
  draft.focus();
  draft.value = 'actually, wait';
  await act(async () => refuse(new Error('offline')));
  expect(cards()).toEqual(['a']);
  expect(document.activeElement).toBe(draft);
  draft.remove();
});

/** `item` as a daemon that gives its reason writes it. */
const because = (item: Item, reason: string): Item => ({
  ...item,
  request: { ...item.request!, reason },
});
async function renderFor(
  items: Item[],
  dispatch: (action: Action) => Promise<unknown>,
  forThread: boolean,
) {
  await act(async () =>
    root.render(
      <Actions.Provider value={{ act: dispatch, answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread" items={items} fail={fail} forThread={forThread} />
      </Actions.Provider>,
    ),
  );
}
const reason = () => container.querySelector('.approval-reason');

it('gives a reason only for a rule it knows', async () => {
  await renderFor([because(command('a', 'one'), 'shell')], vi.fn(), true);
  const shell = reason()?.textContent;
  expect(shell).toBeTruthy();
  await renderFor([because(command('a', 'one'), 'edits')], vi.fn(), true);
  expect(reason()?.textContent).toBeTruthy();
  expect(reason()?.textContent).not.toBe(shell);
  // An older daemon gives none; a newer one may name a rule this window does not know.
  await renderFor([command('a', 'one')], vi.fn(), true);
  expect(reason()).toBeNull();
  await renderFor([because(command('a', 'one'), 'toString')], vi.fn(), true);
  expect(reason()).toBeNull();
  expect(buttons()).toHaveLength(2);
});

it('offers the thread only where the daemon can keep it and the rule allows it', async () => {
  // An older daemon would drop the field and allow once.
  await renderFor([because(command('a', 'one'), 'shell')], vi.fn(), false);
  expect(buttons()).toHaveLength(2);
  await renderFor([because(command('a', 'one'), 'shell')], vi.fn(), true);
  expect(buttons()).toHaveLength(3);
  // Return still allows once, and Decline is still last.
  expect(document.activeElement).toBe(buttons()[0]);
});

it('sends for_thread only from the thread button', async () => {
  const sent: Action[] = [];
  const dispatch = (action: Action) => {
    sent.push(action);
    return new Promise(() => {});
  };
  const items = ['a', 'b', 'c'].map((id) => because(command(id, id), 'shell'));
  await renderFor(items, dispatch, true);
  await act(async () => buttons()[0].click());
  await act(async () => buttons()[1].click());
  await act(async () => buttons()[2].click());
  expect(sent).toEqual([
    { action: 'approve', id: 'thread', request: 'request-a', allow: true, answers: {} },
    {
      action: 'approve',
      id: 'thread',
      request: 'request-b',
      allow: true,
      answers: {},
      for_thread: true,
    },
    { action: 'approve', id: 'thread', request: 'request-c', allow: false, answers: {} },
  ]);
  const rows = answered();
  expect(new Set(rows.map((row) => row?.replace(/[abc]$/, ''))).size).toBe(3);
});

async function renderGrants(allowed: string[], dispatch: (action: Action) => Promise<unknown>) {
  await act(async () =>
    root.render(
      <Actions.Provider value={{ act: dispatch, answer: vi.fn(), explain: vi.fn() }}>
        <ThreadGrants threadId="thread" allowed={allowed} fail={fail} />
      </Actions.Provider>,
    ),
  );
}
const grants = () =>
  [...container.querySelectorAll<HTMLElement>('.thread-grants li')].map((row) => row.dataset.rule);

it('shows what a thread holds and takes one back on the click', async () => {
  let refuse!: (error: Error) => void;
  const sent: Action[] = [];
  const dispatch = (action: Action) => {
    sent.push(action);
    return new Promise((_resolve, reject) => (refuse = reject));
  };
  // A rule this window does not know has no line.
  await renderGrants(['shell', 'network', 'edits'], dispatch);
  expect(grants()).toEqual(['shell', 'edits']);
  expect(grantLines(['shell', 'network', 'edits'])).toHaveLength(2);
  expect(grantLines(undefined)).toEqual([]);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-rule=edits] button')!.click(),
  );
  expect(sent).toEqual([{ action: 'revoke_grant', id: 'thread', rule: 'edits' }]);
  expect(grants()).toEqual(['shell']);
  // A refusal puts the line back and reports the error.
  const error = new Error('offline');
  await act(async () => refuse(error));
  expect(grants()).toEqual(['shell', 'edits']);
  expect(fail).toHaveBeenCalledWith(error);
});

it('shows a rule again when the thread is allowed it after a take-back', async () => {
  await renderGrants(['shell'], () => Promise.resolve(null));
  await act(async () =>
    container.querySelector<HTMLButtonElement>('.thread-grants button')!.click(),
  );
  expect(grants()).toEqual([]);
  await renderGrants([], vi.fn());
  expect(container.querySelector('.thread-grants')).toBeNull();
  await renderGrants(['shell'], vi.fn());
  expect(grants()).toEqual(['shell']);
});

it('renders simulator_device as one-time consent and simulator_action as thread-grantable', async () => {
  const sent: Action[] = [];
  const dispatch = (action: Action) => {
    sent.push(action);
    return Promise.resolve(null);
  };
  const deviceCard: Item = {
    id: 'sim-dev',
    threadId: 'thread',
    kind: 'approval',
    text: 'Allow agents to control and screenshot iPhone 18 Pro (IOS-1)?',
    state: 'pending',
    request: { id: 'sim-dev', question: false, reason: 'simulator_device' },
  };
  await act(async () =>
    root.render(
      <Actions.Provider value={{ act: dispatch, answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread" items={[deviceCard]} fail={fail} forThread />
      </Actions.Provider>,
    ),
  );
  expect(container.querySelector('.approval-reason')?.textContent).toContain(
    'First time an agent accesses this simulator',
  );
  // Per-device consent is persisted globally per UDID, never offered as a per-thread grant.
  expect(
    [...container.querySelectorAll('button')].map((button) => button.textContent),
  ).toEqual(['Allow once', 'Decline']);
  expect(grantLines(['simulator_device'])).toEqual([]);

  const actionCard: Item = {
    id: 'sim-act',
    threadId: 'thread',
    kind: 'approval',
    text: 'simulator\n{"action":"launch","udid":"IOS-1","bundle_id":"ai.example.app"}',
    state: 'pending',
    request: { id: 'sim-act', question: false, reason: 'simulator_action' },
  };
  await act(async () =>
    root.render(
      <Actions.Provider value={{ act: dispatch, answer: vi.fn(), explain: vi.fn() }}>
        <ApprovalPanel threadId="thread" items={[actionCard]} fail={fail} forThread />
      </Actions.Provider>,
    ),
  );
  expect(container.querySelector('.approval-reason')?.textContent).toContain(
    'Installing apps, launching apps, or opening URLs',
  );
  const alwaysBtn = [...container.querySelectorAll('button')].find((button) =>
    button.textContent?.includes('Always allow simulator app/URL actions in this thread'),
  );
  expect(alwaysBtn).toBeDefined();
  await act(async () => alwaysBtn!.click());
  expect(sent).toEqual([
    { action: 'approve', id: 'thread', request: 'sim-act', allow: true, answers: {}, for_thread: true },
  ]);

  expect(grantLines(['simulator_action'])).toEqual([
    'This thread installs/launches apps and opens URLs on simulators without asking.',
  ]);
  await renderGrants(['simulator_action'], dispatch);
  expect(grants()).toEqual(['simulator_action']);
  await act(async () =>
    container.querySelector<HTMLButtonElement>('[data-rule=simulator_action] button')!.click(),
  );
  expect(sent.at(-1)).toEqual({ action: 'revoke_grant', id: 'thread', rule: 'simulator_action' });
});

it('renders restricted_edit, external, remote_spawn, and sensitive_read as one-time approvals', async () => {
  for (const [rule, snippet, path] of [
    [
      'restricted_edit',
      'inside .git, to River Pilot configuration, data, state, or credential directories',
      '.git/hooks/pre-commit',
    ],
    ['external', 'Writing outside the workspace and thread scratch directory', '/tmp/scratch.txt'],
    ['remote_spawn', 'Spawning a thread on another host', '/tmp/scratch.txt'],
    ['sensitive_read', 'Reading outside the workspace or in sensitive directories', '/etc/hosts'],
  ] as const) {
    await renderFor(
      [because(approval(rule, 'write_file', { path, content: '' }), rule)],
      vi.fn(),
      true,
    );
    expect(reason()?.textContent).toContain(snippet);
    expect(buttons().map((button) => button.textContent)).toEqual(['Allow once', 'Decline']);
    expect(grantLines([rule])).toEqual([]);
  }
});

it('says why for what the call does, not every action its rule covers', async () => {
  const write = approval('w', 'write_file', { path: '/tmp/placeholder', content: '' });
  await renderFor([because(write, 'external')], vi.fn(), true);
  const writing = reason()?.textContent;
  expect(writing).toContain('Writing outside the workspace');
  expect(writing).not.toContain('merging pull requests');

  await renderFor([because(approval('c', 'commit', { message: 'm' }), 'external')], vi.fn(), true);
  const committing = reason()?.textContent;
  expect(committing).toContain('Committing');
  expect(committing).not.toContain('Writing');

  const open = approval('s', 'switch_workspace', { cwd: '/repo/.git' });
  await renderFor([because(open, 'restricted_edit')], vi.fn(), true);
  expect(reason()?.textContent).toContain('Opening a workspace inside .git');
});
