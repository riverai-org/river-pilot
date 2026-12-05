// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { ThreadIndicator } from '../src/ThreadIndicator';
import { ThreadLabel } from '../src/ThreadLabel';
import type { Thread } from '../src/types';

it.each([false, true])(
  'keeps glyph layers mounted through status changes with unread=%s',
  async (unread) => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const reference = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    reference.style.stroke = 'none';
    document.body.append(reference);
    const noStroke = getComputedStyle(reference).stroke;
    const container = document.createElement('div');
    const style = document.createElement('style');
    style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
    document.head.append(style);
    document.body.append(container);
    const root = createRoot(container);
    try {
      await act(async () => root.render(<ThreadIndicator status="running" unread={unread} />));
      const spinner = container.querySelector('[data-indicator="spinner"]')!;
      const idle = container.querySelector('[data-indicator="idle"]')!;
      const dot = container.querySelector('.thread-unread-center');
      expect(spinner.getAttribute('data-visible')).toBe('true');
      expect(idle.getAttribute('data-visible')).toBe('false');
      if (unread) expect(getComputedStyle(dot!).stroke).toBe(noStroke);
      await act(async () => root.render(<ThreadIndicator status="idle" unread={unread} />));
      expect(container.querySelector('[data-indicator="spinner"]')).toBe(spinner);
      expect(container.querySelector('[data-indicator="idle"]')).toBe(idle);
      expect(spinner.getAttribute('data-visible')).toBe('false');
      expect(idle.getAttribute('data-visible')).toBe('true');
      expect(container.querySelector('[role="img"]')?.getAttribute('aria-label')).toBe(
        unread ? 'Unread' : 'Idle',
      );
      expect(container.querySelector('.thread-unread-center')).toBe(dot);
      if (unread) expect(getComputedStyle(dot!).stroke).toBe(noStroke);
      await act(async () => root.render(<ThreadIndicator status="running" unread={unread} />));
      expect(container.querySelector('[data-indicator="spinner"]')).toBe(spinner);
      expect(spinner.getAttribute('data-visible')).toBe('true');
      expect(idle.getAttribute('data-visible')).toBe('false');
    } finally {
      await act(async () => root.unmount());
      container.remove();
      reference.remove();
      style.remove();
      vi.unstubAllGlobals();
    }
  },
);

it('changes the sidebar row and its status glyphs at once, with no transition', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const style = document.createElement('style');
  style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(style);
  const container = document.createElement('div');
  container.innerHTML =
    '<div class="thread-row"><button class="thread-select"><span class="thread-label"><strong>Chat</strong></span></button><span class="slot"></span></div>';
  document.body.append(container);
  const root = createRoot(container.querySelector('.slot')!);
  try {
    await act(async () => root.render(<ThreadIndicator status="running" unread={false} />));
    const moving = [
      ...container.querySelectorAll(
        '.thread-row, .thread-select, .thread-label strong, .thread-indicator, .thread-status-glyph',
      ),
    ].filter((element) => !['', 'none'].includes(getComputedStyle(element).transition));
    expect(moving.map((element) => element.getAttribute('class'))).toEqual([]);
    expect(container.querySelectorAll('.thread-status-glyph')).toHaveLength(2);
  } finally {
    await act(async () => root.unmount());
    container.remove();
    style.remove();
    vi.unstubAllGlobals();
  }
});

it.each([
  ['a sidebar row', 'thread-row', [{}, { 'data-status': 'running' }, { 'data-unread': 'true' }]],
  ['a split pill', 'split-pill', [{}, { 'data-unread': 'true' }]],
] as const)(
  'keeps the title weight, and so the trailing icons, still as %s changes status',
  async (_, className, states) => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    const style = document.createElement('style');
    style.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
    document.head.append(style);
    const row = document.createElement('div');
    row.className = className;
    row.dataset.status = 'idle';
    document.body.append(row);
    const root = createRoot(row);
    const thread = { id: 't', title: 'Chat', delegate: true, hold: 'review' } as Thread;
    try {
      await act(async () => root.render(<ThreadLabel thread={thread} />));
      const title = row.querySelector('.thread-label strong')!;
      const icon = row.querySelector('.thread-delegate')!;
      const weight = getComputedStyle(title).fontWeight;
      for (const state of states) {
        row.removeAttribute('data-unread');
        row.dataset.status = 'idle';
        for (const [name, value] of Object.entries(state)) row.setAttribute(name, value);
        await act(async () => root.render(<ThreadLabel thread={thread} />));
        expect(row.querySelector('.thread-label strong')).toBe(title);
        expect(row.querySelector('.thread-delegate')).toBe(icon);
        expect(getComputedStyle(title).fontWeight).toBe(weight);
      }
    } finally {
      await act(async () => root.unmount());
      row.remove();
      style.remove();
      vi.unstubAllGlobals();
    }
  },
);
