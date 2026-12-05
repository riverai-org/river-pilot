// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { Markdown } from '../src/Markdown';
import { hasTaskList } from '../src/taskLists';

let container: HTMLElement;
let root: Root;
beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  container = document.body.appendChild(document.createElement('div'));
  root = createRoot(container);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

test('a task list has a mark per task: done, under way and open, and no checkboxes', async () => {
  const text = ['- [x] Find the bug', '- [/] Fix it and add tests', '- [ ] Open the PR'].join('\n');
  await act(async () => root.render(<Markdown text={text} />));
  const items = [...container.querySelectorAll('.task-list-item')];
  expect(
    items.map((item) => [
      item.textContent?.trim(),
      item.getAttribute('data-state'),
      item.querySelector('.task-mark')?.getAttribute('aria-label'),
    ]),
  ).toEqual([
    ['Find the bug', null, 'Done'],
    ['Fix it and add tests', 'in_progress', 'Not done'],
    ['Open the PR', null, 'Not done'],
  ]);
  expect(container.querySelector('input')).toBeNull();
  expect(container.querySelector('ul')?.classList.contains('contains-task-list')).toBe(true);
});

test('a bracket in an ordinary list item, or later in a task, is text', async () => {
  await act(async () =>
    root.render(<Markdown text={'- see [/] here\n- [ ] keep [/] as written'} />),
  );
  expect(container.querySelectorAll('[data-state]')).toHaveLength(0);
  expect(container.textContent).toContain('see [/] here');
  expect(container.textContent).toContain('keep [/] as written');
});

test('each list marks its first open task, unless one is written as under way', async () => {
  const marked = async (text: string) => {
    await act(async () => root.render(<Markdown text={text} />));
    return [...container.querySelectorAll('[data-next]')].map((item) => item.textContent?.trim());
  };
  expect(await marked('- [x] Merge\n- [ ] Build\n- [ ] Release')).toEqual(['Build']);
  expect(await marked('- [x] Merge\n- [/] Build\n- [ ] Release')).toEqual([]);
  expect(await marked('- [x] Merge\n- [x] Build')).toEqual([]);
  expect(await marked('- one\n- two')).toEqual([]);
});

test('hasTaskList finds a task list item and nothing else', () => {
  expect(hasTaskList('Where things stand:\n\n- [x] Merge\n- [ ] Build')).toBe(true);
  expect(hasTaskList('1. [/] Build')).toBe(true);
  expect(hasTaskList('- a list\n- [link](https://example.com)')).toBe(false);
});

test('a step keeps its text, a bold lead-in included, whatever its state', async () => {
  await act(async () =>
    root.render(
      <Markdown
        text={
          '- [x] **Merge:** done\n- [ ] **Security:** rotate the credentials\n- [ ] **Release** to staging'
        }
      />,
    ),
  );
  expect(
    [...container.querySelectorAll('.task-list-item')].map((item) => item.textContent?.trim()),
  ).toEqual(['Merge: done', 'Security: rotate the credentials', 'Release to staging']);
  await act(async () => root.render(<Markdown text={'- [/] **Building:** the bot'} />));
  expect(container.querySelector('.task-list-item')?.textContent?.trim()).toBe('Building: the bot');
});
