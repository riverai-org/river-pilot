// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { backend } from '../src/api';
import {
  holdEffortPreview,
  releaseEffortPreview,
  setEffortPreview,
  useEffortPreview,
} from '../src/effortPreview';
import { DaemonCapabilities } from '../src/hooks';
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
      { id: 'claude-opus-4-5-20251101', provider: 'anthropic', api: 'messages' },
      {
        id: 'openrouter/vendor/model:free',
        model: 'vendor/model:free',
        provider: 'openrouter',
        api: 'chat',
        defaultContextWindow: 32_768,
        images: true,
        tools: false,
        efforts: ['low', 'high'],
      },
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
  return [...container.querySelectorAll<HTMLElement>('[role="option"]')].find(
    (option) =>
      option.querySelector('strong')?.title.includes(model) || option.textContent?.includes(model),
  )!;
}
async function search(value: string) {
  await act(async () => {
    const input = container.querySelector('input')!;
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
}

it('collapses superseded versions and finds them directly in search', async () => {
  expect(option('claude-opus-5')).toBeDefined();
  expect(option('20251101')).toBeUndefined();
  await act(async () => button('Older models (1)').click());
  expect(option('20251101')).toBeDefined();
  await act(async () => button('Hide older models').click());
  expect(option('20251101')).toBeUndefined();
  await search('20251101');
  expect(option('claude-opus-4-5-20251101')).toBeDefined();
});

it('lists recently used models first, checks the current one and switches with one click', async () => {
  await act(async () =>
    root.render(
      <Palette
        key="quick"
        config={{ ...defaultConfig, defaultModel: 'gpt-5.5' }}
        current="gpt-5.5"
        currentEffort="xhigh"
        currentWindow={400_000}
        recent={['gpt-5.5']}
        anchor={new DOMRect()}
        used={['claude-opus-5', 'gpt-5.5', 'claude-opus-5']}
        choose={choose}
        close={close}
      />,
    ),
  );
  // The footer is the effort slider alone.
  expect(container.querySelector('.quick-summary')?.textContent).toBe('lowmediumhighExtra High');
  expect(container.querySelector('.palette-search .quick-all')?.textContent).toBe('All');
  // A provider is named only to tell two rows apart.
  expect(container.querySelector('.quick-model [role="option"] small')).toBeNull();
  expect(container.querySelectorAll('.quick-model [role="option"]').length).toBeLessThanOrEqual(5);
  expect(container.querySelector('.quick-model .active')).toBeNull();
  expect(option('gpt-5.5').querySelector('.quick-check')).not.toBeNull();
  expect(container.querySelectorAll('.quick-check')).toHaveLength(1);
  expect(container.querySelector('[role="listbox"]')).not.toBeNull();
  expect(document.activeElement).toBe(container.querySelector('input'));
  // The thread's own model leads, then the other threads' by recency; the latest fill the rest.
  const names = () =>
    [...container.querySelectorAll('.quick-model [role="option"] strong')].map((row) =>
      row.getAttribute('title'),
    );
  expect(names().slice(0, 2)).toEqual(['gpt-5.5', 'claude-opus-5']);
  expect(names()).toHaveLength(5);
  expect(option('20251101')).toBeUndefined();
  expect(option('claude-opus-5').querySelector('button')).toBeNull();
  await act(async () => option('claude-opus-5').click());
  expect(choose.mock.calls[0][0]).toBe('claude-opus-5');
  // The list stays open after a choice, for the effort to follow, with the keys in its search.
  expect(close).not.toHaveBeenCalled();
  expect(document.activeElement).toBe(container.querySelector('input'));
  // It closes as a press lands outside it, or the window gives up the keys.
  await act(async () => {
    container
      .querySelector('.quick-model')!
      .dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
  });
  expect(close).not.toHaveBeenCalled();
  await act(async () => {
    container
      .querySelector('.quick-model-backdrop')!
      .dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
  });
  expect(close).toHaveBeenCalledTimes(1);
  // Not on a blur the window answers with its focus at once, only once it has given the keys up.
  const focused = vi.spyOn(document, 'hasFocus');
  focused.mockReturnValue(true);
  await act(async () => {
    window.dispatchEvent(new Event('blur'));
    await new Promise((resolve) => setTimeout(resolve));
  });
  expect(close).toHaveBeenCalledTimes(1);
  focused.mockReturnValue(false);
  await act(async () => {
    window.dispatchEvent(new Event('blur'));
    await new Promise((resolve) => setTimeout(resolve));
  });
  focused.mockRestore();
  expect(close).toHaveBeenCalledTimes(2);
  // Focus that returns to the thread closes nothing; another dialog taking the keys does, as
  // Settings opened from the menu bar.
  const composer = document.createElement('textarea');
  const dialog = document.createElement('div');
  dialog.setAttribute('role', 'dialog');
  const field = document.createElement('input');
  dialog.append(field);
  document.body.append(composer, dialog);
  await act(async () => composer.focus());
  expect(close).toHaveBeenCalledTimes(2);
  await act(async () => field.focus());
  composer.remove();
  dialog.remove();
  expect(close).toHaveBeenCalledTimes(3);
  // The model left is remembered: reopened on the new one, it is still offered, second.
  await act(async () =>
    root.render(
      <Palette
        key="reopened"
        config={defaultConfig}
        current="claude-opus-5"
        currentEffort="high"
        currentWindow={null}
        recent={['claude-opus-5']}
        anchor={new DOMRect()}
        used={['claude-opus-5']}
        choose={choose}
        close={close}
      />,
    ),
  );
  expect(names().slice(0, 2)).toEqual(['claude-opus-5', 'gpt-5.5']);
});

it('keeps the composer’s list below the title bar and above the composer at every window size', () => {
  const bar = document.createElement('div');
  bar.className = 'title-bar';
  bar.getBoundingClientRect = () => new DOMRect(0, 0, 420, 36);
  document.body.append(bar);
  /** A CSS length in px, in a window `height` tall. */
  const px = (length: string, height: number) =>
    Function(
      'min',
      'max',
      'clamp',
      `return ${length.replaceAll('100vh', String(height)).replaceAll('px', '')}`,
    )(Math.min, Math.max, (low: number, value: number, high: number) =>
      Math.max(low, Math.min(value, high)),
    ) as number;
  // The window's height, and how far down it the composer starts.
  for (const [height, composer] of [
    [1200, 980],
    [800, 600],
    [620, 419],
    [400, 199],
    [320, 120],
  ]) {
    // The markup, since jsdom's styles drop the lengths it cannot parse.
    const markup = renderToStaticMarkup(
      <Palette
        config={defaultConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        anchor={new DOMRect(40, composer, 340, 140)}
        choose={choose}
        close={close}
      />,
    );
    const style = (name: string) => markup.match(new RegExp(`[";]${name}:([^;"]+)`))![1];
    const foot = height - px(style('bottom'), height);
    const room = px(style('max-height'), height);
    expect(foot - room).toBeGreaterThanOrEqual(36);
    expect(foot).toBeLessThanOrEqual(height);
    // It stands clear of the composer while there is room, and is never too short to use.
    expect(room).toBeGreaterThanOrEqual(164);
    if (composer > 260) expect(foot).toBeLessThanOrEqual(composer);
  }
  bar.remove();
});

it('keeps an exact quick-search match selectable past eight matching favorites', async () => {
  const favorites = Array.from({ length: 8 }, (_, i) => `gpt-5-variant-${i}`);
  localStorage.setItem('river-pilot-favorite-models', JSON.stringify(favorites));
  vi.mocked(backend).mockResolvedValue({
    models: [...favorites, 'gpt-5'].map((id) => ({ id, provider: 'openai', api: 'responses' })),
    errors: [],
  });
  await act(async () =>
    root.render(
      <Palette
        key="quick-exact"
        config={{ ...defaultConfig, models: {} }}
        current="gpt-5-variant-0"
        currentEffort="high"
        currentWindow={null}
        recent={[]}
        anchor={new DOMRect()}
        choose={choose}
        close={close}
      />,
    ),
  );
  await search('gpt-5');
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(8);
  await act(async () => {
    container
      .querySelector('input')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
  expect(choose.mock.calls[0][0]).toBe('gpt-5');
});

it('offers an older model used last, and none before it is used', async () => {
  const open = (key: string) =>
    act(async () =>
      root.render(
        <Palette
          key={key}
          config={defaultConfig}
          current="gpt-5.5"
          currentEffort="high"
          currentWindow={null}
          recent={['gpt-5.5']}
          anchor={new DOMRect()}
          choose={choose}
          close={close}
        />,
      ),
    );
  await open('fresh');
  expect(option('20251101')).toBeUndefined();
  localStorage.setItem('river-pilot-recent-models', JSON.stringify(['claude-opus-4-5-20251101']));
  await open('used');
  expect(
    [...container.querySelectorAll('.quick-model [role="option"] strong')].map((row) =>
      row.getAttribute('title'),
    )[1],
  ).toBe('claude-opus-4-5-20251101');
});

it('shows the effort a drag of the slider is over in the composer, not beside the slider', async () => {
  const Chip = () => <output>{useEffortPreview('thread-1') ?? 'saved'}</output>;
  await act(async () =>
    root.render(
      <>
        <Chip />
        <Palette
          key="preview"
          config={defaultConfig}
          current="gpt-5.5"
          currentEffort="high"
          currentWindow={400_000}
          recent={['gpt-5.5']}
          anchor={new DOMRect()}
          onPreviewEffort={(level, chosen) => {
            if (!chosen) setEffortPreview('thread-1', level);
            else if (level) holdEffortPreview('thread-1', level);
            else releaseEffortPreview('thread-1');
          }}
          choose={choose}
          close={close}
        />
      </>,
    ),
  );
  const chip = () => container.querySelector('output')!.textContent;
  expect(chip()).toBe('saved');
  const track = container.querySelector<HTMLElement>('.quick-summary [role="radiogroup"]')!;
  track.getBoundingClientRect = () => new DOMRect(0, 0, 320, 20);
  track.hasPointerCapture = () => true;
  const move = (type: string, clientX: number) =>
    act(async () => {
      track.dispatchEvent(new MouseEvent(type, { bubbles: true, buttons: 1, clientX }));
    });
  await move('pointerdown', 310);
  await move('pointermove', 10);
  expect(chip()).toBe('low');
  expect(choose).not.toHaveBeenCalled();
  // Released, the composer keeps the new level while it saves, never the old one again,
  // even once the picker has closed; the thread's own effort then takes over.
  await move('pointerup', 10);
  expect(choose.mock.calls[0][1]).toBe('low');
  expect(chip()).toBe('low');
  await act(async () => root.render(<Chip />));
  expect(chip()).toBe('low');
  await act(async () => releaseEffortPreview('thread-1'));
  expect(chip()).toBe('saved');
});

it('ignores a second effort while the first saves, and never shows one it did not send', async () => {
  let saved!: () => void;
  choose.mockReturnValueOnce(new Promise<void>((resolve) => (saved = resolve)));
  await act(async () =>
    root.render(
      <Palette
        key="pending"
        config={defaultConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={['gpt-5.5']}
        anchor={new DOMRect()}
        choose={choose}
        close={close}
      />,
    ),
  );
  const checked = () =>
    container.querySelector('.quick-summary [aria-checked="true"]')?.textContent;
  await act(async () => button('low').click());
  expect(checked()).toBe('low');
  await act(async () => button('medium').click());
  expect(checked()).toBe('low');
  expect(choose).toHaveBeenCalledTimes(1);
  expect(choose.mock.calls[0][1]).toBe('low');
  await act(async () => saved());
  expect(checked()).toBe('low');
});

it('closes behind a dialog that took the keys while a choice saved, and leaves them there', async () => {
  let saved!: () => void;
  choose.mockReturnValueOnce(new Promise<void>((resolve) => (saved = resolve)));
  await act(async () =>
    root.render(
      <Palette
        key="handoff"
        config={defaultConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={['gpt-5.5']}
        anchor={new DOMRect()}
        choose={choose}
        close={close}
      />,
    ),
  );
  await act(async () => button('low').click());
  const dialog = document.createElement('div');
  dialog.setAttribute('role', 'dialog');
  const field = document.createElement('input');
  dialog.append(field);
  document.body.append(dialog);
  await act(async () => field.focus());
  // Still saving: it stays until the choice has gone.
  expect(close).not.toHaveBeenCalled();
  await act(async () => saved());
  expect(close).toHaveBeenCalledOnce();
  expect(document.activeElement).toBe(field);
  dialog.remove();
});

it('closes behind a dialog that took the keys even when the choice then fails', async () => {
  let failed!: (error: Error) => void;
  choose.mockReturnValueOnce(new Promise<void>((_, reject) => (failed = reject)));
  await act(async () =>
    root.render(
      <Palette
        key="handoff-failed"
        config={defaultConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={null}
        recent={['gpt-5.5']}
        anchor={new DOMRect()}
        choose={choose}
        close={close}
      />,
    ),
  );
  await act(async () => button('low').click());
  const dialog = document.createElement('div');
  dialog.setAttribute('role', 'dialog');
  const field = document.createElement('input');
  dialog.append(field);
  document.body.append(dialog);
  await act(async () => field.focus());
  expect(close).not.toHaveBeenCalled();
  await act(async () => failed(new Error('refused')));
  expect(close).toHaveBeenCalledOnce();
  expect(document.activeElement).toBe(field);
  dialog.remove();
});

async function openQuickWithWindow() {
  await act(async () =>
    root.render(
      <Palette
        key="quick-window"
        config={defaultConfig}
        current="gpt-5.5"
        currentEffort="high"
        currentWindow={1_000_000}
        recent={[]}
        anchor={new DOMRect()}
        choose={choose}
        close={close}
      />,
    ),
  );
  await search(':free');
}

it('targets the acknowledged model and window before updated thread props arrive', async () => {
  await openQuickWithWindow();
  await act(async () => option('vendor/model:free').click());
  await act(async () => button('low').click());
  expect(choose).toHaveBeenLastCalledWith(
    'openrouter/vendor/model:free',
    'low',
    null,
    expect.anything(),
  );
});

it('keeps the saved window when browsing the quick list before opening All', async () => {
  await openQuickWithWindow();
  await search('');
  await act(async () => button('All').click());
  await act(async () => button('low').click());
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith('gpt-5.5', 'low', 1_000_000, expect.anything());
});

it('the slider stays on the current model while searching', async () => {
  await act(async () =>
    root.render(
      <Palette
        config={defaultConfig}
        current="openrouter/vendor/model:free"
        currentEffort="high"
        currentWindow={32768}
        recent={[]}
        anchor={new DOMRect()}
        choose={choose}
        close={close}
      />,
    ),
  );
  const slider = button('low');
  await search('gemini');
  expect(button('low')).toBe(slider);
  expect(button('medium')).toBeUndefined();
  expect(button('high').getAttribute('aria-checked')).toBe('true');
  await act(async () => button('low').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(
    'openrouter/vendor/model:free',
    'low',
    32768,
    expect.anything(),
  );
  expect(close).not.toHaveBeenCalled();
});

it('searches slashed ids and applies a listed default without saving it as a fixed tier', async () => {
  await search(':free');
  await act(async () => option('vendor/model:free').click());
  expect(container.querySelector('.palette-side')?.textContent).toContain(
    'Image input · No tool calls',
  );
  expect(defaultWindow().textContent).toContain('33K');
  expect(button('1M')).toBeUndefined();
  expect(button('Extra High')).toBeUndefined();
  await act(async () => button('low').click());
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(
    'openrouter/vendor/model:free',
    'low',
    null,
    expect.anything(),
  );
});

it.each([false, true])('keeps a saved tier on an effort edit unless reset: %s', async (reset) => {
  const model = 'openrouter/vendor/model:free';
  await act(async () => {
    root.render(
      <Palette
        key={model}
        config={defaultConfig}
        current={model}
        currentEffort="high"
        currentWindow={200_000}
        recent={[]}
        choose={choose}
        close={close}
      />,
    );
  });
  expect(button('200K').getAttribute('aria-checked')).toBe('true');
  expect(button('1M')).toBeUndefined();
  await act(async () => button('low').click());
  if (reset) await act(async () => defaultWindow().click());
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(
    model,
    'low',
    reset ? null : 200_000,
    expect.anything(),
  );
});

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
  expect(container.querySelector('[role="option"] strong')?.textContent).toBe('Claude Opus 5');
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

it('offers the listed model only once when searching by its full served ID', async () => {
  await search('vendor/model:free');
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(1);
  expect(defaultWindow().textContent).toBe('Default · 33K');
  expect(button('Extra High')).toBeUndefined();
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(
    'openrouter/vendor/model:free',
    'high',
    null,
    expect.anything(),
  );
});

it.each([undefined, 'legacy-host'])(
  'keeps a typed provider reference if another provider may serve it unlisted (host: %s)',
  async (host) => {
    await act(async () => {
      root.render(
        <DaemonCapabilities.Provider value={['host_models']}>
          <Palette
            host={host}
            config={
              host
                ? defaultConfig
                : { ...defaultConfig, providers: [{ ...defaultConfig.providers[0], id: 'vendor' }] }
            }
            current="gpt-5.5"
            currentEffort="high"
            currentWindow={null}
            recent={[]}
            choose={choose}
            close={close}
          />
        </DaemonCapabilities.Provider>,
      );
    });
    await search('vendor/model:free');
    expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
    await act(async () => option('use as typed').click());
    await act(async () => button('Apply').click());
    expect(choose).toHaveBeenCalledExactlyOnceWith(
      'vendor/model:free',
      'high',
      null,
      expect.anything(),
    );
  },
);

it('uses provider order for a pasted ID even when the other match is more recent', async () => {
  const model = 'vendor/model:free';
  vi.mocked(backend).mockResolvedValue({
    providers: ['first', 'other'],
    models: ['other', 'first'].map((provider) => ({
      id: `${provider}/${model}`,
      model,
      provider,
      api: 'chat',
      defaultContextWindow: provider === 'first' ? 32_768 : 64_000,
    })),
    errors: [],
  });
  await act(async () => {
    root.render(
      <DaemonCapabilities.Provider value={['host_models']}>
        <Palette
          host="two-providers"
          config={defaultConfig}
          current="gpt-5.5"
          currentEffort="high"
          currentWindow={null}
          recent={['other/vendor/model:free']}
          choose={choose}
          close={close}
        />
      </DaemonCapabilities.Provider>,
    );
  });
  await search(model);
  expect(container.querySelectorAll('[role="option"]')).toHaveLength(2);
  expect(defaultWindow().textContent).toBe('Default · 33K');
  await act(async () => button('Apply').click());
  expect(choose).toHaveBeenCalledExactlyOnceWith(`first/${model}`, 'high', null, expect.anything());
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
  expect(JSON.parse(localStorage.getItem('river-pilot-favorite-models')!)).toEqual([
    'claude-opus-5',
  ]);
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
  expect(efforts()).toEqual(['low', 'medium', 'high', 'Extra High']);
  await act(async () => button('Extra High').click());
  await act(async () => option('gemini-4-carbon').click());
  expect(efforts()).toEqual(['low', 'medium', 'high']);
  expect(button('high').getAttribute('aria-checked')).toBe('true');
  // The choice holds for a model that takes it.
  await act(async () => option('gemini-4-neon').click());
  expect(button('Extra High').getAttribute('aria-checked')).toBe('true');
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

it('stays open on the Escape that drops a half-typed word in an input method', async () => {
  await act(async () => {
    document
      .querySelector('input')!
      .dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', keyCode: 229, bubbles: true }));
  });
  expect(close).not.toHaveBeenCalled();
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
