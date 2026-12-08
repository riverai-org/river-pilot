import { expect, it } from 'vitest';
import { shownNeed, withoutCitationMarkers } from '../src/citationMarkers';
import type { NeedsHuman } from '../src/types';

/** A citation as an OpenAI model writes it, before the provider resolves it. */
const marker = (reference: string) => `\uE200cite\uE202${reference}\uE201`;

// The cases of core's `hosted_search_tests`, which this rule mirrors.
it('drops unresolved citation markers and the space that led to each', () => {
  const text = [
    `Streaming makes that credible. ${marker('turn781453view0')}`,
    '',
    `It is unmeasured${marker('turn907371view0')} here. ${marker('turn907371view1\uE202turn907371search2')} ${marker('turn1view0')}`,
  ].join('\n');
  expect(withoutCitationMarkers(text)).toBe(
    'Streaming makes that credible.\n\nIt is unmeasured here.',
  );
  expect(withoutCitationMarkers(`Check ${marker('turn0view0')} the price`)).toBe('Check the price');
  expect(withoutCitationMarkers('No marker here.')).toBe('No marker here.');
});

it('keeps text that only resembles a marker', () => {
  for (const text of [
    // Icon fonts draw these characters.
    'Branch \uE200 main \uE201 ahead',
    '\uE200Cite\uE202turn0view0\uE201',
    '\uE200\uE202turn0view0\uE201',
    '\uE200cite turn0view0\uE201',
    // Never closed: the rest is the text's own.
    'An answer \uE200cite\uE202turn0view0 that goes on',
    '\uE200cite\uE202turn0\nview0\uE201',
    `\uE200cite\uE202${'x'.repeat(513)}\uE201`,
    // 512 characters, but 514 bytes as core counts a reference.
    `\uE200cite\uE202${'x'.repeat(510)}\uE202x\uE201`,
  ])
    expect(withoutCitationMarkers(text), JSON.stringify(text)).toBe(text);
  expect(withoutCitationMarkers(`An icon \uE200 then ${marker('turn0view0')}`)).toBe(
    'An icon \uE200 then',
  );
  // The longest reference a marker may carry: 512 bytes.
  expect(withoutCitationMarkers(`Kept. ${marker('x'.repeat(512))}`)).toBe('Kept.');
  expect(withoutCitationMarkers(`Kept. ${marker(`${'x'.repeat(509)}\uE202`)}`)).toBe('Kept.');
});

it('shows a need without its markers and leaves what finds it again as declared', () => {
  const need = {
    id: `action:owner::Check the price ${marker('turn0view0')}`,
    title: `Check the price ${marker('turn0view0')}`,
    body: `1. Open it ${marker('turn0view0')}\n2. Decide`,
    blockedOn: `Choose one. ${marker('turn0view0')}`,
    recommendation: `Option A ${marker('turn0view0')}`,
    recommendations: [
      `Option A ${marker('turn0view0')}`,
      `Option B ${marker('turn1view0')}`,
    ],
    url: '',
    version: 'v1',
  } as NeedsHuman;
  expect(shownNeed(need)).toEqual({
    ...need,
    title: 'Check the price',
    body: '1. Open it\n2. Decide',
    blockedOn: 'Choose one.',
    recommendation: 'Option A',
    recommendations: ['Option A', 'Option B'],
  });
  const plain = {
    ...need,
    title: 'Check the price',
    body: undefined,
    blockedOn: undefined,
    recommendation: 'Option A',
    recommendations: ['Option A', 'Option B'],
  };
  expect(shownNeed(plain)).toBe(plain);
});
