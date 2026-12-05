// @vitest-environment jsdom
import { readdirSync, readFileSync } from 'node:fs';
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it } from 'vitest';
import { markPreset, ProviderIcon } from '../src/ProviderIcon';
import type { ProviderPreset } from '../src/types';

const PRESETS = `${import.meta.dirname}/../../../crates/core/presets`;

/** A preset file's top-level string field, as the file writes it. */
const field = (text: string, key: string) => new RegExp(`^${key} = "(.*)"$`, 'm').exec(text)?.[1];

/** Every preset file River Pilot ships, whatever a build compiles in. */
const shipped = readdirSync(PRESETS)
  .filter((file) => file.endsWith('.toml'))
  .map((file) => {
    const text = readFileSync(`${PRESETS}/${file}`, 'utf8');
    return {
      id: field(text, 'id')!,
      name: field(text, 'name')!,
      connect: field(text, 'connect') as ProviderPreset['connect'],
      icon: field(text, 'icon'),
    };
  });

function tile(markup: string) {
  const root = document.createElement('div');
  root.innerHTML = markup;
  return root.querySelector('.provider-icon')!;
}

it('shows every shipped preset’s own mark, the custom one a server, and none a letter', () => {
  expect(shipped.length).toBeGreaterThan(15);
  for (const preset of shipped) {
    const icon = tile(renderToStaticMarkup(<ProviderIcon preset={preset} name={preset.name} />));
    expect(icon.textContent, preset.id).toBe('');
    const svg = icon.querySelector('svg')!;
    if (preset.connect === 'custom') {
      expect(preset.icon, preset.id).toBeUndefined();
      expect(svg.classList.contains('provider-icon-outline')).toBe(true);
      continue;
    }
    expect(preset.icon, `${preset.id} has no icon`).toBeTruthy();
    // One path on the 24-unit grid, drawn in the text's color, whose SVG
    // parses as a document of its own.
    expect(svg.getAttribute('viewBox')).toBe('0 0 24 24');
    expect([...svg.children].map((child) => child.tagName)).toEqual(['path']);
    expect(svg.querySelector('path')!.getAttribute('d')).toBe(preset.icon);
    const parsed = new DOMParser().parseFromString(
      svg.outerHTML.replace('<svg', '<svg xmlns="http://www.w3.org/2000/svg"'),
      'image/svg+xml',
    );
    expect(parsed.getElementsByTagName('parsererror'), preset.id).toHaveLength(0);
    expect(parsed.documentElement.querySelector('path')!.getAttribute('d')).toBe(preset.icon);
  }
});

it('shows a provider’s first letter only when no preset’s mark is its own', () => {
  const presets = shipped.map((preset) => ({
    ...preset,
    description: '',
    default: false,
    order: 0,
    providers: [
      {
        id: preset.id,
        api: 'chat' as const,
        baseUrl:
          { openai: 'https://api.openai.com/v1', custom: 'https://example.com/v1' }[preset.id] ??
          `https://${preset.id}.example/v1`,
        credential: 'none',
      },
    ],
  })) as ProviderPreset[];
  const openai = presets.find((preset) => preset.id === 'openai');
  const custom = presets.find((preset) => preset.id === 'custom');
  // The preset that made it, whatever its URL.
  expect(markPreset({ preset: 'custom', baseUrl: 'https://api.openai.com/v1' }, presets)).toBe(
    custom,
  );
  // Written by hand, or by a preset this host lacks: the preset it points at.
  expect(markPreset({ baseUrl: 'https://API.openai.com/v1/' }, presets)).toBe(openai);
  expect(markPreset({ preset: 'newer', baseUrl: 'https://api.openai.com/v1' }, presets)).toBe(
    openai,
  );
  // Never the custom preset's placeholder, and nothing for a server of one's own.
  expect(markPreset({ baseUrl: 'https://example.com/v1' }, presets)).toBeUndefined();
  expect(markPreset({ baseUrl: 'http://10.0.0.5:8000/v1' }, presets)).toBeUndefined();
  expect(markPreset({ baseUrl: 'https://api.openai.com/v1' }, undefined)).toBeUndefined();
  const letter = tile(renderToStaticMarkup(<ProviderIcon preset={undefined} name=" lab box" />));
  expect(letter.textContent).toBe('L');
  expect(letter.querySelector('svg')).toBeNull();
  expect(tile(renderToStaticMarkup(<ProviderIcon preset={undefined} name="" />)).textContent).toBe(
    '?',
  );
});
