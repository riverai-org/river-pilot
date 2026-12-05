import { describe, expect, it } from 'vitest';
import type { Thread, Warp } from '../src/types';
import { threadStyleProperties, warpAccent, warpStyleProperties } from '../src/warpStyle';

const warp = (style?: Warp['style']): Warp => ({ id: 'w', name: 'Build', color: 3, style });
const supportsAll = () => true;

describe('warp style properties', () => {
  it('sets only the palette accent for an unstyled warp', () => {
    expect(warpStyleProperties(warp(), supportsAll)).toEqual({ '--warp': 'var(--warp-3)' });
    expect(warpAccent(warp(), supportsAll)).toBe('var(--warp-3)');
  });

  it('maps every styled property to its custom property', () => {
    expect(
      warpStyleProperties(
        warp({
          nameFont: 'Avenir Next, sans-serif',
          nameSize: 14,
          nameColor: '#123456',
          threadFont: 'Menlo, monospace',
          threadSize: 12.5,
          threadColor: 'rebeccapurple',
          background: 'oklch(0.6 0.12 250 / 12%)',
          outline: 'rgb(10 20 30)',
          accent: 'hsl(30 80% 50%)',
        }),
        supportsAll,
      ),
    ).toEqual({
      '--warp': 'hsl(30 80% 50%)',
      '--warp-name-font': 'Avenir Next, sans-serif',
      '--warp-name-size': '14px',
      '--warp-name-color': '#123456',
      '--warp-thread-font': 'Menlo, monospace',
      '--warp-thread-size': '12.5px',
      '--warp-thread-color': 'rebeccapurple',
      '--warp-background': 'oklch(0.6 0.12 250 / 12%)',
      '--warp-outline': 'rgb(10 20 30)',
    });
  });

  it('drops values the browser cannot render and out-of-range sizes', () => {
    const supports = (_property: string, value: string) => !value.includes('nope');
    const style = { accent: 'nope', background: 'nopecolor', threadFont: 'nope', nameSize: 64 };
    expect(warpStyleProperties(warp(style), supports)).toEqual({ '--warp': 'var(--warp-3)' });
    expect(warpAccent(warp(style), supports)).toBe('var(--warp-3)');
  });
});

describe('thread style properties', () => {
  const thread = (style?: Thread['style']) => ({ id: 't', style }) as Thread;

  it('renders no style attribute for an unstyled thread', () => {
    expect(threadStyleProperties(thread(), undefined, supportsAll)).toBeUndefined();
    expect(threadStyleProperties(thread({}), warp(), supportsAll)).toBeUndefined();
  });

  it('maps a thread style to row properties and drops unusable values', () => {
    expect(
      threadStyleProperties(
        thread({ color: '#39ff14', font: 'Menlo, monospace', size: 15, background: 'pink' }),
        undefined,
        supportsAll,
      ),
    ).toEqual({
      '--thread-name-color': '#39ff14',
      '--thread-name-font': 'Menlo, monospace',
      '--thread-name-size': '15px',
      '--thread-background': 'pink',
    });
    expect(
      threadStyleProperties(
        thread({ color: 'nope', size: 4 }),
        undefined,
        (_property, value) => !value.includes('nope'),
      ),
    ).toBeUndefined();
  });

  it('carries the warp thread defaults on compact rows outside the warp section', () => {
    const styled = warp({
      threadColor: 'red',
      threadFont: 'Menlo',
      threadSize: 16,
      accent: 'blue',
    });
    expect(threadStyleProperties(thread(), styled, supportsAll)).toEqual({
      '--warp-thread-color': 'red',
      '--warp-thread-font': 'Menlo',
      '--warp-thread-size': '16px',
    });
    expect(threadStyleProperties(thread({ color: 'green' }), styled, supportsAll)).toEqual({
      '--warp-thread-color': 'red',
      '--warp-thread-font': 'Menlo',
      '--warp-thread-size': '16px',
      '--thread-name-color': 'green',
    });
  });
});
