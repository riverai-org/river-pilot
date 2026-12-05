// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { workflow } from '../src/api';
import { PullRequests } from '../src/PullRequests';

vi.mock('../src/api', () => ({ workflow: vi.fn() }));

afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('hides attachment controls until requested, retains failures, and closes after success', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('localStorage', { getItem: () => null });
  vi.mocked(workflow).mockResolvedValue(undefined);
  const fail = vi.fn();
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const button = (text: string) =>
    [...container.querySelectorAll('button')].find((b) => b.textContent === text)!;
  try {
    await act(async () => root.render(<PullRequests id="thread" threads={[]} fail={fail} />));
    const toggle = button('Attach existing PR…');
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(container.querySelector('form')).toBeNull();
    expect(button('Find branch PRs')).toBeUndefined();
    expect(button('Refresh PRs')).toBeDefined();
    await act(async () => toggle.click());
    let input = container.querySelector<HTMLInputElement>('[aria-label="PR URL"]')!;
    expect(document.activeElement).toBe(input);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    const url = 'https://github.com/river-pilot/repo/pull/42';
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, url);
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => toggle.click());
    expect(container.querySelector('form')).toBeNull();
    await act(async () => toggle.click());
    input = container.querySelector<HTMLInputElement>('[aria-label="PR URL"]')!;
    expect(input.value).toBe(url);

    vi.mocked(workflow).mockRejectedValueOnce(new Error('Attachment failed'));
    await act(async () =>
      container
        .querySelector('form')!
        .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })),
    );
    expect(fail).toHaveBeenCalledOnce();
    expect(input.value).toBe(url);
    expect(toggle.getAttribute('aria-expanded')).toBe('true');
    vi.mocked(workflow).mockResolvedValueOnce({ url });
    await act(async () =>
      container
        .querySelector('form')!
        .dispatchEvent(new Event('submit', { bubbles: true, cancelable: true })),
    );
    expect(workflow).toHaveBeenLastCalledWith('thread', 'attach_pr', { url });
    expect(container.querySelector('form')).toBeNull();
    expect(document.activeElement).toBe(toggle);
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    expect(button('Refresh PRs')).toBeDefined();
    await act(async () => toggle.click());
    expect(container.querySelector<HTMLInputElement>('[aria-label="PR URL"]')!.value).toBe('');
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
