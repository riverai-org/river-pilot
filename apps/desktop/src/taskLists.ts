import type { List, ListItem, Root } from 'mdast';
import { visit } from 'unist-util-visit';

/**
 * Task lists in three states. GitHub's syntax has two, `[ ]` and `[x]`; an
 * item written `[/]` is the one under way, as several Markdown tools read
 * it. It becomes an open task that says so in structure, so the renderer can
 * draw a spinner without reading the item's words.
 */
export function remarkTaskInProgress() {
  return (tree: Root) => {
    visit(tree, 'listItem', (item: ListItem) => {
      if (item.checked !== null && item.checked !== undefined) return;
      const [first] = item.children;
      if (first?.type !== 'paragraph') return;
      const [lead] = first.children;
      if (lead?.type !== 'text') return;
      const marker = /^\[\/\][ \t]+/.exec(lead.value);
      if (!marker) return;
      lead.value = lead.value.slice(marker[0].length);
      if (!lead.value) first.children.shift();
      item.checked = false;
      item.data = {
        ...item.data,
        hProperties: { ...item.data?.hProperties, dataState: 'in_progress' },
      };
    });
  };
}

/**
 * Marks each task list's first open task, when none is marked under way:
 * the step a running thread is on. Only the window knows whether the thread
 * is running, so this marks the item and the stylesheet decides.
 */
export function remarkNextTask() {
  return (tree: Root) => {
    visit(tree, 'list', (list: List) => {
      const tasks = list.children.filter((item) => typeof item.checked === 'boolean');
      if (!tasks.length) return;
      if (tasks.some((item) => item.data?.hProperties?.dataState === 'in_progress')) return;
      const next = tasks.find((item) => item.checked === false);
      if (!next) return;
      next.data = { ...next.data, hProperties: { ...next.data?.hProperties, dataNext: '' } };
    });
  };
}

/** Whether `text` holds a Markdown task list item. */
export const hasTaskList = (text: string) =>
  /^[ \t]*(?:[-*+]|\d+[.)])[ \t]+\[[ xX/]\][ \t]/m.test(text);
