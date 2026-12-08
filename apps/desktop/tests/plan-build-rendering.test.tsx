// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { elementRichHtml, messageMarkdownBody } from '../src/richCopy';
import { UserMessage } from '../src/ThreadChat';
import type { Item, PlanTask } from '../src/types';
import { parsePlanBuildMessage, userMessageText } from '../src/userMessage';

vi.mock('../src/api', () => ({ act: vi.fn() }));

afterEach(() => {
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

async function renderUserMessage(item: Item) {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', { getItem: () => null, setItem: () => {} });
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  await act(async () => createRoot(container).render(<UserMessage item={item} fail={vi.fn()} />));
  return container;
}

function userItem(text: string, withStructuredMessage = true): Item {
  return {
    id: 'u1',
    threadId: 't',
    kind: 'user',
    state: 'complete',
    text,
    ...(withStructuredMessage ? { message: { type: 'text', text } } : {}),
  } as unknown as Item;
}

const sampleTasks: PlanTask[] = [
  {
    id: 'app-model',
    content: 'Update _views_ and *models* with ```json fence support',
    status: 'pending',
  },
  {
    id: 'wip',
    content: 'Migrate Keychain storage',
    status: 'in_progress',
  },
  {
    id: 'tests',
    content: 'Run unit and e2e tests',
    status: 'completed',
  },
  {
    id: 'drop',
    content: 'Old workaround',
    status: 'cancelled',
  },
];

const sampleTodosJson = JSON.stringify(sampleTasks, null, 2);

const planHeader =
  'Implement this reviewed plan. Keep its task statuses current with update_plan (plan ID plan-1, reviewed revision 2). Read the latest revision before each update. Do not create a replacement plan.\n\n# Plan title\n\nSummary.\n\nNotes mentioning:\n\nTasks:\nKeep this prose section untouched.';

function assertTaskChecklist(container: HTMLElement) {
  expect(container.querySelector('.markdown-code-block pre code.language-json')).toBeNull();
  expect(container.textContent).not.toContain('"app-model"');
  expect(container.textContent).not.toContain('"status"');
  expect(container.textContent).toContain('Keep this prose section untouched.');

  const heading = container.querySelector('.plan-tasks .plan-task-heading');
  expect(heading?.textContent).toBe('Tasks1 / 4');

  const rows = [...container.querySelectorAll('.plan-tasks .plan-task')];
  expect(rows).toHaveLength(4);
  expect(rows.map((row) => row.querySelector('span')?.textContent)).toEqual(
    sampleTasks.map((task) => task.content),
  );
  expect(rows.map((row) => row.className)).toEqual([
    'plan-task pending',
    'plan-task in_progress',
    'plan-task completed',
    'plan-task cancelled',
  ]);
  const checkboxes = rows.map(
    (row) => row.querySelector('input[type="checkbox"]') as HTMLInputElement,
  );
  expect(checkboxes.map((box) => box.checked)).toEqual([false, false, true, false]);
  expect(rows[1]?.querySelector('small')?.textContent).toBe('In progress');
}

it('renders fenced Build-plan task JSON as a PlanTasks checklist matching the Plans pane', async () => {
  const prompt = `${planHeader}\n\nTasks:\n\n\`\`\`\`json\n${sampleTodosJson}\n\`\`\`\``;
  const item = userItem(prompt);
  const container = await renderUserMessage(item);
  assertTaskChecklist(container);
  const copyText = userMessageText(item);
  expect(copyText).not.toContain('"status"');
  expect(copyText).toContain('- [x] Run unit and e2e tests');
  expect(copyText).toContain('- [/] Migrate Keychain storage');

  const article = container.querySelector('article.message');
  const markdownBody = article ? messageMarkdownBody(article) : null;
  expect(markdownBody).not.toBeNull();
  const richHtml = elementRichHtml(markdownBody!);
  expect(richHtml).toBeDefined();
  expect(richHtml).toContain('<h3>Tasks 1 / 4</h3>');
  expect(richHtml).toContain(
    '<ul><li>☐ Update _views_ and *models* with ```json fence support</li><li>☐ Migrate Keychain storage (In progress)</li><li>☑ <del>Run unit and e2e tests</del></li><li>☐ <del>Old workaround</del> (cancelled)</li></ul>',
  );
  expect(richHtml).not.toContain('Tasks1 / 4');
});

it('renders legacy unfenced persisted Build-plan task JSON as a PlanTasks checklist', async () => {
  const legacyPrompt = `${planHeader}\n\nTasks:\n${sampleTodosJson}`;
  for (const withStructuredMessage of [true, false]) {
    const container = await renderUserMessage(userItem(legacyPrompt, withStructuredMessage));
    assertTaskChecklist(container);
    container.remove();
  }
});

it('omits the Tasks section when a Build-plan message has an empty task array', async () => {
  const prompt = `${planHeader}\n\nTasks:\n\n\`\`\`json\n[]\n\`\`\``;
  const container = await renderUserMessage(userItem(prompt));
  expect(container.querySelector('.plan-tasks')).toBeNull();
  expect(container.querySelector('.markdown-code-block')).toBeNull();
  expect(container.textContent).not.toContain('[]');
});

it('leaves ordinary user messages containing Tasks JSON untouched', async () => {
  const ordinary = `Please inspect this snippet.\n\nTasks:\n${sampleTodosJson}`;
  expect(parsePlanBuildMessage(ordinary)).toBeNull();
  const container = await renderUserMessage(userItem(ordinary));
  expect(container.querySelector('.plan-tasks')).toBeNull();
});
