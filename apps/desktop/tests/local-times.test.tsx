// @vitest-environment jsdom
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { knownPrs, type PrContext } from '../src/githubRepositories';
import { Markdown } from '../src/Markdown';
import { writtenInstant } from '../src/localTimes';
import { parseMarkdownTree } from '../src/markdownTree';

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllEnvs();
});

function render(
  text: string,
  props: {
    at?: string;
    breaks?: boolean;
    repoUrl?: string;
    prs?: PrContext;
    listed?: string[];
  } = {},
) {
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(<Markdown text={text} {...props} />);
  return container;
}
const marked = (container: Element) =>
  [...container.querySelectorAll('time.local-time')].map((time) => [
    time.textContent,
    time.getAttribute('datetime'),
  ]);

describe('written times', () => {
  const written = '2026-11-06T18:23:00Z';
  it.each([
    ['18:53 UTC', '2026-11-06T18:53:00.000Z'],
    ['18:53Z', '2026-11-06T18:53:00.000Z'],
    ['18:53:07 GMT', '2026-11-06T18:53:07.000Z'],
    ['6:53 PM UTC', '2026-11-06T18:53:00.000Z'],
    ['12:05am UTC', '2026-11-07T00:05:00.000Z'],
    ['18:53 UTC+2', '2026-11-06T16:53:00.000Z'],
    ['18:53 UTC\u221205:30', '2026-11-07T00:23:00.000Z'],
    ['2026-11-06T18:53:00Z', '2026-11-06T18:53:00.000Z'],
    ['2026-11-05T18:53:00.250+02:00', '2026-11-05T16:53:00.250Z'],
    ['2026-01-02 03:04 UTC', '2026-01-02T03:04:00.000Z'],
  ])('reads %s', (text, instant) => {
    expect(new Date(writtenInstant(text, Date.parse(written))!).toISOString()).toBe(instant);
  });

  it.each([
    ['2026-11-06T23:50:00Z', '00:20 UTC', '2026-11-07T00:20:00.000Z'],
    ['2026-11-07T00:10:00Z', '23:55 UTC', '2026-11-06T23:55:00.000Z'],
    ['2026-11-06T12:00:00Z', '11:00 UTC', '2026-11-06T11:00:00.000Z'],
  ])('places a time of day written at %s nearest to then: %s', (at, text, instant) => {
    expect(new Date(writtenInstant(text, Date.parse(at))!).toISOString()).toBe(instant);
  });

  it.each([
    '25:00 UTC',
    '18:60 UTC',
    '13:00 PM UTC',
    '2026-02-30T10:00Z',
    '18:53 UTC+15',
    '2026-11-06T18:53:00+02:000',
    '18:53 UTC+020000',
  ])('rejects the impossible time %s', (text) => {
    expect(writtenInstant(text, Date.parse(written))).toBeUndefined();
    expect(marked(render(`At ${text}.`, { at: written }))).toEqual([]);
  });
});

describe('local time tooltips in Markdown', () => {
  const at = '2026-11-06T18:23:00Z';
  const text =
    'The 30-minute observation window ends at 18:53 UTC. Then I will read the dashboard.';

  it('marks the written time without changing the text', () => {
    const body = render(text, { at });
    expect(body.textContent).toBe(text);
    expect(marked(body)).toEqual([['18:53 UTC', '2026-11-06T18:53:00.000Z']]);
  });

  it.each(['America/Los_Angeles', 'Asia/Tokyo', 'UTC'])(
    'shows the reader the instant in their own zone: %s',
    (zone) => {
      vi.stubEnv('TZ', zone);
      vi.useFakeTimers();
      vi.setSystemTime(new Date(at));
      const tooltip = render(text, { at }).querySelector('time')?.dataset.tooltip;
      expect(tooltip).toBe(
        new Date('2026-11-06T18:53:00Z').toLocaleString(undefined, {
          timeZone: zone,
          weekday: 'short',
          month: 'short',
          day: 'numeric',
          hour: 'numeric',
          minute: '2-digit',
          timeZoneName: 'short',
        }),
      );
    },
  );

  it('places a time of day by when its message was written, not when it is read', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2027-03-01T09:00:00Z'));
    expect(marked(render('Done by 18:53 UTC.', { at }))).toEqual([
      ['18:53 UTC', '2026-11-06T18:53:00.000Z'],
    ]);
    expect(marked(render('Done by 18:53 UTC.'))).toEqual([
      ['18:53 UTC', '2027-03-01T18:53:00.000Z'],
    ]);
  });

  it('keeps a cached document parse current: a time of day is placed when it renders', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-11-06T18:23:00Z'));
    const text = 'Done by 18:53 UTC, deployed 2026-11-05T10:00:00Z.';
    const tree = parseMarkdownTree(text);
    vi.setSystemTime(new Date('2026-11-09T09:00:00Z'));
    const cached = document.createElement('div');
    cached.innerHTML = renderToStaticMarkup(<Markdown text={text} tree={tree} />);
    expect(marked(cached)).toEqual(marked(render(text)));
    expect(marked(cached)).toEqual([
      ['18:53 UTC', '2026-11-09T18:53:00.000Z'],
      ['2026-11-05T10:00:00Z', '2026-11-05T10:00:00.000Z'],
    ]);
  });

  it('marks every zoned time in prose, emphasis, lists, tables and line-broken messages', () => {
    const body = render(
      [
        'From 10:00-11:00 UTC, then **2026-11-06T20:00:00Z**.',
        '- *7:15 PM GMT*',
        '| Start |\n| --- |\n| 2026-11-06 21:30 UTC |',
        'Ends at\n22:45Z',
      ].join('\n\n'),
      { at, breaks: true },
    );
    expect(marked(body)).toEqual([
      ['11:00 UTC', '2026-11-06T11:00:00.000Z'],
      ['2026-11-06T20:00:00Z', '2026-11-06T20:00:00.000Z'],
      ['7:15 PM GMT', '2026-11-06T19:15:00.000Z'],
      ['2026-11-06 21:30 UTC', '2026-11-06T21:30:00.000Z'],
      ['22:45Z', '2026-11-06T22:45:00.000Z'],
    ]);
    expect(body.querySelector('strong time')).not.toBeNull();
    expect(body.querySelector('td time')).not.toBeNull();
  });

  it('leaves code, links, unzoned times and times inside other tokens alone', () => {
    const body = render(
      [
        '`18:53 UTC` and [18:53 UTC](https://example.com)',
        '```\n18:53 UTC\n```',
        'Local 18:53, naive 2026-11-06T18:53:00, ratio 3:45, build v1.18:53Z, x18:53 UTC',
        '18:53 UTCX and 18:53Zulu',
      ].join('\n\n'),
      { at },
    );
    expect(marked(body)).toEqual([]);
  });

  it('keeps pull request links working alongside times', () => {
    const repoUrl = 'https://github.com/acme/app';
    const body = render('#12 lands at 18:53 UTC, after #13.', {
      at,
      repoUrl,
      prs: knownPrs([]),
      listed: [],
    });
    expect([...body.querySelectorAll('a')].map((link) => link.getAttribute('href'))).toEqual([
      `${repoUrl}/pull/12`,
      `${repoUrl}/pull/13`,
    ]);
    expect(marked(body)).toEqual([['18:53 UTC', '2026-11-06T18:53:00.000Z']]);
  });
});
