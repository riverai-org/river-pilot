// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { act as action, backend } from '../src/api';
import { WorktreeSettings } from '../src/WorktreeSettings';
import { defaultConfig, type Config } from '../src/types';

vi.mock('../src/api', () => ({ act: vi.fn(), backend: vi.fn() }));

afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

it('shows the resolved directory and autosaves all three modes, preserving failed custom input', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.mocked(backend).mockResolvedValue('/home/user/.local/share/river-pilot/worktrees');
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  const render = (current: Config['worktrees']) =>
    act(async () =>
      root.render(
        <WorktreeSettings key={`${current.location}:${current.directory}`} current={current} />,
      ),
    );
  const choose = (value: string) =>
    act(async () => {
      const select = container.querySelector('select')!;
      select.value = value;
      select.dispatchEvent(new Event('change', { bubbles: true }));
    });
  try {
    await render(defaultConfig.worktrees);
    const options = [...container.querySelectorAll('option')];
    expect(options).toHaveLength(3);
    expect(options[0].value).toBe('adjacent');
    expect(options[0].textContent).toBe('Next to the original project (default)');
    expect(options[1].textContent).toBe('/home/user/.local/share/river-pilot/worktrees');
    expect(container.querySelector('select')!.value).toBe('adjacent');
    expect(action).not.toHaveBeenCalled();
    await choose('managed');
    expect(action).toHaveBeenLastCalledWith({
      action: 'set_config',
      patch: { worktrees: { location: 'managed', directory: '' } },
    });
    await render({ ...defaultConfig.worktrees, location: 'managed' });
    vi.mocked(action).mockClear();
    await choose('custom');
    expect(action).not.toHaveBeenCalled();
    const input = container.querySelector('input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(
        input,
        '/work/trees',
      );
      input.dispatchEvent(new Event('input', { bubbles: true }));
    });
    expect(action).not.toHaveBeenCalled();
    vi.mocked(action).mockRejectedValueOnce(new Error('Directory unavailable'));
    await act(async () => input.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
    expect(container.querySelector('[role="alert"]')).not.toBeNull();
    expect(input.value).toBe('/work/trees');
    await act(async () => input.dispatchEvent(new FocusEvent('focusout', { bubbles: true })));
    expect(action).toHaveBeenLastCalledWith({
      action: 'set_config',
      patch: { worktrees: { location: 'custom', directory: '/work/trees' } },
    });
    expect(container.querySelector('[role="alert"]')).toBeNull();
    await render({ ...defaultConfig.worktrees, location: 'custom', directory: '/work/trees' });
    await choose('adjacent');
    expect(action).toHaveBeenLastCalledWith({
      action: 'set_config',
      patch: { worktrees: { location: 'adjacent', directory: '/work/trees' } },
    });
    expect(container.querySelector('button')).toBeNull();
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});
