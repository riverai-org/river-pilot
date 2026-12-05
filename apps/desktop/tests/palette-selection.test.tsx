// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import { Palette } from '../src/Palette';
import { defaultConfig } from '../src/types';

vi.mock('../src/api', () => ({ backend: vi.fn() }));
const choose = vi.fn();
const close = vi.fn();
let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  Element.prototype.scrollIntoView = vi.fn();
  const stored = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: vi.fn((key: string) => stored.get(key) ?? null),
    setItem: vi.fn((key: string, value: string) => stored.set(key, value)),
  });
  vi.mocked(backend).mockResolvedValue({
    models: [
      { id: 'gpt-5.5', provider: 'openai', api: 'responses' },
      { id: 'claude-opus-5', provider: 'anthropic', api: 'messages' },
      {
        id: 'muse-wonder-1.0',
        provider: 'meta',
        api: 'responses',
        efforts: ['minimal', 'low', 'medium', 'high', 'xhigh', 'max'],
      },
      // Gemini's thinking levels, as the host lists them per model.
      {
        id: 'gemini-4-neon',
        provider: 'google',
        api: 'interactions',
        efforts: ['low', 'medium', 'high', 'xhigh'],
      },
      {
        id: 'gemini-4-carbon',
        provider: 'google',
        api: 'interactions',
        efforts: ['low', 'medium', 'high'],
      },
    ],
    errors: [],
  });
  choose.mockResolvedValue(undefined);
  container = document.createElement('div');
  document.body.append(container);
  root = createRoot(container);
  await act(async () => {
    root.render(
      <Palette
        config={defaultConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={400_000}
        recent={[]}
        choose={choose}
        close={close}
      />,
    );
  });
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

function button(text: string) {
  return [...container.querySelectorAll('button')].find((button) => button.textContent === text)!;
}
/** The model's own context window, chosen as its default. */
function defaultWindow() {
  return [...container.querySelectorAll('button')].find((button) =>
    button.textContent?.startsWith('Default · '),
  )!;
}
function option(model: string) {
  return [...container.querySelectorAll<HTMLElement>('[role="option"]')].find((option) =>
    option.textContent?.includes(model),
  )!;
}
async function search(value: string) {
  await act(async () => {
    const input = container.querySelector('input')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it('keeps model and settings stable on hover, then applies a clicked selection together', async () => {
  await act(async () => {
    option('claude-opus-5').dispatchEvent(new MouseEvent('mouseover', { bubbles: true }));
  });
  expect(option('gpt-5.5').getAttribute('aria-selected')).toBe('true');
  await act(async () => button('low').click());
  await act(async () => option('claude-opus-5').click());
  expect(choose).not.toHaveBeenCalled();
  expect(close).not.toHaveBeenCalled();
  expect(button('low').getAttribute('aria-checked')).toBe('true');
  expect(button('400K')).toBeUndefined();
  expect(defaultWindow().getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('claude-opus-5', 'low', null, expect.anything());
  expect(close).toHaveBeenCalledOnce();
});

it('toggles favorites immediately without selecting, applying, or closing the model', async () => {
  const star = option('claude-opus-5').querySelector('button')!;
  expect(star.getAttribute('aria-pressed')).toBe('false');
  await act(async () => star.click());
  expect(star.getAttribute('aria-pressed')).toBe('true');
  expect(container.querySelector('.palette-group')?.textContent).toBe('Favorites');
  expect(container.querySelector('[role="option"] strong')?.textContent).toBe('claude-opus-5');
  expect(option('gpt-5.5').getAttribute('aria-selected')).toBe('true');
  expect(choose).not.toHaveBeenCalled();
  expect(close).not.toHaveBeenCalled();
  await search('claude');
  expect(option('claude-opus-5').querySelector('button')!.getAttribute('aria-pressed')).toBe(
    'true',
  );
  await act(async () => option('claude-opus-5').querySelector('button')!.click());
  await search('');
  expect(container.querySelector('.palette-group')?.textContent).not.toBe('Favorites');
  expect(JSON.parse(localStorage.getItem('river-pilot-favorite-models')!)).toEqual([]);
});

it('preserves the fallback selection and settings when favorites reorder after clearing search', async () => {
  await search('claude');
  await search('');
  await act(async () => button('1M').click());
  await act(async () => button('low').click());
  expect(option('gpt-5.5').getAttribute('aria-selected')).toBe('true');
  await act(async () => option('claude-opus-5').querySelector('button')!.click());
  expect(option('gpt-5.5').getAttribute('aria-selected')).toBe('true');
  expect(button('1M').getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('gpt-5.5', 'low', 1_000_000, expect.anything());
});

it('requires typed nicknames to be applied before their resolved model can be starred', async () => {
  await search('opus');
  // Find the typed row rather than the catalog match containing the nickname.
  const typed = [...container.querySelectorAll<HTMLLIElement>('[role="option"]')].find(
    (row) => row.querySelector('strong')?.textContent === 'opus',
  )!;
  expect(typed.querySelector('button')!.disabled).toBe(true);
  await act(async () => typed.querySelector('button')!.click());
  expect(localStorage.setItem).not.toHaveBeenCalled();
  await act(async () => typed.click());
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('opus', 'high', null, expect.anything());
  await act(async () =>
    root.render(
      <Palette
        key="resolved"
        config={defaultConfig}
        current="claude-opus-5"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={close}
      />,
    ),
  );
  await act(async () => option('claude-opus-5').querySelector('button')!.click());
  expect(JSON.parse(localStorage.getItem('river-pilot-favorite-models')!)).toEqual(['claude-opus-5']);
});

it.each(['', 'custom'])(
  'keeps a selected custom model after unfavoriting with query "%s"',
  async (query) => {
    localStorage.setItem('river-pilot-favorite-models', JSON.stringify(['custom-model']));
    await act(async () =>
      root.render(
        <Palette
          key="custom"
          config={defaultConfig}
          current="gpt-5.5"
          currentEffort="high"
          currentWindow={null}
          recent={[]}
          choose={choose}
          close={close}
        />,
      ),
    );
    await search(query);
    await act(async () => option('custom-model').click());
    await act(async () => option('custom-model').querySelector('button')!.click());
    expect(option('custom-model').getAttribute('aria-selected')).toBe('true');
    expect(JSON.parse(localStorage.getItem('river-pilot-favorite-models')!)).toEqual([]);
    await act(async () => button('Apply').click());
    expect(choose).toHaveBeenCalledExactlyOnceWith('custom-model', 'high', null, expect.anything());
  },
);

it('reports a failed favorite save without changing the star', async () => {
  vi.mocked(localStorage.setItem).mockImplementationOnce(() => {
    throw new Error('Storage full');
  });
  await act(async () => option('claude-opus-5').querySelector('button')!.click());
  expect(option('claude-opus-5').querySelector('button')!.getAttribute('aria-pressed')).toBe(
    'false',
  );
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('Storage full');
});

it('keeps an explicit tier when the new model also supports it', async () => {
  await act(async () => button('1M').click());
  await act(async () => option('claude-opus-5').click());
  // 1M is that model's own window: its default pill, checked.
  expect(defaultWindow().textContent).toBe('Default · 1M');
  expect(defaultWindow().getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(
    'claude-opus-5',
    'high',
    1_000_000,
    expect.anything(),
  );
});

it('applies Wonder max effort and its native context window', async () => {
  await act(async () => option('muse-wonder-1.0').click());
  expect(button('minimal')).toBeDefined();
  await act(async () => button('max').click());
  await act(async () => defaultWindow().click());
  expect(defaultWindow().textContent).toBe('Default · 1.048576M');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('muse-wonder-1.0', 'max', null, expect.anything());
});

it('does not carry unsupported Wonder effort to another provider', async () => {
  await act(async () => option('muse-wonder-1.0').click());
  await act(async () => button('max').click());
  await act(async () => option('gpt-5.5').click());
  expect(button('max')).toBeUndefined();
  expect(button('high').getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('gpt-5.5', 'high', null, expect.anything());
});

/** The efforts the palette offers for the highlighted model. */
function efforts() {
  return [
    ...container.querySelectorAll('[role="radiogroup"][aria-label="Reasoning effort"] button'),
  ].map((button) => button.textContent);
}

it('offers xhigh only on the Gemini models that take it', async () => {
  await act(async () => option('gemini-4-neon').click());
  expect(efforts()).toEqual(['low', 'medium', 'high', 'xhigh']);
  await act(async () => button('xhigh').click());
  await act(async () => option('gemini-4-carbon').click());
  expect(efforts()).toEqual(['low', 'medium', 'high']);
  expect(button('high').getAttribute('aria-checked')).toBe('true');
  // The choice holds for a model that takes it.
  await act(async () => option('gemini-4-neon').click());
  expect(button('xhigh').getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('gemini-4-neon', 'xhigh', null, expect.anything());
});

it('opens a thread saved at xhigh on Carbon at high, and applies high', async () => {
  await act(async () =>
    root.render(
      <Palette
        key="carbon"
        config={defaultConfig}
        current="gemini-4-carbon"
        currentEffort="xhigh"
        currentWindow={null}
        recent={[]}
        choose={choose}
        close={close}
      />,
    ),
  );
  expect(efforts()).toEqual(['low', 'medium', 'high']);
  expect(button('high').getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(
    'gemini-4-carbon',
    'high',
    null,
    expect.anything(),
  );
});

it('offers only the highlighted model tiers and resets an unsupported size', async () => {
  await act(async () =>
    root.render(
      <Palette
        config={{
          ...defaultConfig,
          models: {
            'gpt-5.5': { contextWindows: [400_000, 1_000_000], windows: {} },
            'claude-opus-5': { contextWindows: [300_000, 200_000], windows: {} },
          },
        }}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={400_000}
        recent={[]}
        choose={choose}
        close={close}
      />,
    ),
  );
  expect(button('Default · 300K')).toBeUndefined();
  await act(async () => option('claude-opus-5').click());
  expect(button('Default · 300K')).toBeDefined();
  expect(button('400K')).toBeUndefined();
  expect(defaultWindow().getAttribute('aria-checked')).toBe('true');
  expect(choose).not.toHaveBeenCalled();
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('claude-opus-5', 'high', null, expect.anything());
});

it('preserves settings through search and leaves Tab and arrow keys for text navigation', async () => {
  await act(async () => button('low').click());
  await search('claude');
  const input = container.querySelector('input')!;
  for (const key of ['Tab', 'ArrowLeft', 'ArrowRight']) {
    const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
    await act(async () => input.dispatchEvent(event));
    expect(event.defaultPrevented).toBe(false);
    expect(button('low').getAttribute('aria-checked')).toBe('true');
  }
  await act(async () => {
    input.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
  expect(choose).toHaveBeenCalledExactlyOnceWith('claude-opus-5', 'low', null, expect.anything());
});

it.each(['Cancel', 'Escape'])('discards edits with %s without saving preferences', async (exit) => {
  await act(async () => button('low').click());
  await act(async () => option('claude-opus-5').click());
  await act(async () => {
    if (exit === 'Cancel') button('Cancel').click();
    else
      button('low').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
  });
  expect(choose).not.toHaveBeenCalled();
  expect(localStorage.setItem).not.toHaveBeenCalled();
  expect(close).toHaveBeenCalledOnce();
});

it('shows pending and failed saves, retains the draft, and lets the user retry', async () => {
  let reject!: (error: Error) => void;
  choose.mockReturnValueOnce(
    new Promise<void>((_resolve, rejectPromise) => {
      reject = rejectPromise;
    }),
  );
  await act(async () => button('low').click());
  await act(async () => button('Apply').click());
  expect(button('Applying…').disabled).toBe(true);
  expect(close).not.toHaveBeenCalled();
  await act(async () => reject(new Error('Connection lost')));
  expect(container.querySelector('[role="alert"]')?.textContent).toContain('Connection lost');
  expect(button('low').getAttribute('aria-checked')).toBe('true');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenLastCalledWith('gpt-5.5', 'low', 400_000, expect.anything());
  expect(close).toHaveBeenCalledOnce();
});
