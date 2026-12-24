// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { UsagePrompt } from '../src/UsagePrompt';
import { promptUsage } from '../src/usage';

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
});

const prompt = () => container.querySelector('.usage-prompt');
const box = () => container.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
const proceed = () => container.querySelector<HTMLButtonElement>('.usage-prompt button')!.click();

it('offers usage analytics only in a build that reports them until answered', () => {
  expect(promptUsage({ available: true, on: true, asked: false })).toBe(true);
  expect(promptUsage({ available: true, on: true, asked: true })).toBeUndefined();
  expect(promptUsage({ available: false, on: false, asked: false })).toBeUndefined();
  expect(promptUsage(undefined)).toBeUndefined();
});

it('shows nothing where there is nothing to ask', async () => {
  await act(async () => root.render(<UsagePrompt answer={vi.fn(async () => {})} />));
  expect(prompt()).toBeNull();
});

it('asks about usage analytics alone, already checked, and saves the choice', async () => {
  const answer = vi.fn(async () => {});
  await act(async () => root.render(<UsagePrompt usage={true} answer={answer} />));
  expect(prompt()!.getAttribute('aria-label')).toBe('Usage analytics');
  expect(container.querySelector('label.check span')!.textContent).toBe('Share usage analytics');
  expect(box().checked).toBe(true);
  expect(prompt()!.querySelector('button')?.textContent).toBe('OK');
  expect(prompt()!.textContent).toContain('which features you use');
  expect(prompt()!.textContent).not.toMatch(/update/i);

  await act(async () => proceed());
  expect(answer).toHaveBeenCalledWith(true);
  expect(prompt()).toBeNull();
});

it('saves a cleared box as off, and comes back with the choice kept if saving fails', async () => {
  const answer = vi.fn(async () => {
    throw new Error('no host');
  });
  await act(async () => root.render(<UsagePrompt usage={true} answer={answer} />));
  await act(async () => box().click());
  await act(async () => proceed());
  expect(answer).toHaveBeenCalledWith(false);
  expect(prompt()).not.toBeNull();
  expect(box().checked).toBe(false);
});
