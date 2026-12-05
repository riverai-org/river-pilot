// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, expect, it, vi } from 'vitest';
import { openUrl } from '@tauri-apps/plugin-opener';
import { Markdown } from '../src/Markdown';
import { parseMarkdownTree } from '../src/markdownTree';
import { ThreadRepositories } from '../src/githubRepositories';
import { Transcript } from '../src/ThreadChat';
import type { Item } from '../src/types';

vi.mock('@tauri-apps/plugin-opener', () => ({ openUrl: vi.fn().mockResolvedValue(undefined) }));
const repoUrl = 'https://github.com/acme/webapp';
function markdown(text: string, repository: string | undefined = repoUrl) {
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(<Markdown text={text} repoUrl={repository} />);
  return container;
}
const links = (container: Element) =>
  [...container.querySelectorAll('a')].map((link) => [link.textContent, link.getAttribute('href')]);
afterEach(() => {
  vi.clearAllMocks();
  vi.unstubAllGlobals();
});

it('links bare PR references in prose, emphasis, lists and quotations without changing text', () => {
  const body = markdown('Ready #1234, **#55** and *#76*.\n\n- (#88)\n\n> 見て #999');
  expect(links(body)).toEqual(
    ['1234', '55', '76', '88', '999'].map((number) => [`#${number}`, `${repoUrl}/pull/${number}`]),
  );
  expect(body.querySelector('strong a')?.textContent).toBe('#55');
  expect(body.querySelector('blockquote')?.textContent).toContain('見て #999');
});

it('leaves inline/fenced/indented code, headings, links, images and escaped references alone', () => {
  const body = markdown(
    [
      '# Heading #101',
      'Setext #102\n---',
      '`#103`',
      '```\n#104\n```',
      '    #105',
      '[#106](https://example.com) and [#107][ref]',
      '[ref]: https://example.org',
      '![#108](image.png)',
      '\\#109 and #110',
      '<div>#111</div>',
    ].join('\n\n'),
  );
  expect(links(body)).toEqual([
    ['#106', 'https://example.com'],
    ['#107', 'https://example.org'],
    ['#110', `${repoUrl}/pull/110`],
  ]);
  expect(body.querySelectorAll('code a, h1 a, h2 a, a a')).toHaveLength(0);
  expect(body.querySelector('script')).toBeNull();
});

it.each([
  '#0 #0123 #123abc word#123 ##123 /#123 #123/path #123-branch #9007199254740992',
  '&#35;123 &num;456 \\#789',
  '<script>#123</script>',
])('does not link malformed, encoded or unsafe patterns: %s', (text) => {
  expect(links(markdown(text))).toEqual([]);
});

it.each([
  '',
  'javascript:alert(1)',
  'https://evil.example/org/repo',
  'https://github.com.evil.example/org/repo',
  'https://user@github.com/org/repo',
  'https://github.com/org/repo?redirect=evil',
  'https://github.com/org/repo#fragment',
  'https://github.com/org/repo/pull/1',
  'https://github.com/org/..',
  'https://github.com/org/%2e%2e',
  'https://github.com/org/repo" onclick="alert(1)',
])('does not create links from an unsafe or missing repository URL: %s', (repository) => {
  expect(links(markdown('Ready #1234', repository))).toEqual([]);
});

it('links cross-repository references to their repository, not the workspace', () => {
  const infra = 'https://github.com/acme/infra';
  expect(
    links(
      markdown(
        [
          `Merged infra [#42](${infra}/pull/42) and #108.`,
          '- On hold: infra #43 and #44.',
          '- Next: #109.',
          '- See acme/charts#7 and other-org/webapp #8.',
        ].join('\n\n'),
      ),
    ),
  ).toEqual([
    ['#42', `${infra}/pull/42`],
    ['infra #43', `${infra}/pull/43`],
    ['#109', `${repoUrl}/pull/109`],
    ['acme/charts#7', 'https://github.com/acme/charts/pull/7'],
    ['other-org/webapp #8', 'https://github.com/other-org/webapp/pull/8'],
  ]);
});

it('resolves repository names from the thread repositories and leaves ambiguous numbers plain', () => {
  const render = (text: string, repositories: string[]) => {
    const container = document.createElement('div');
    container.innerHTML = renderToStaticMarkup(
      <Markdown text={text} repoUrl={repoUrl} repositories={repositories} />,
    );
    return links(container);
  };
  const text = 'Infra#51 and webapp #12, then #13.\n\nPR #14 in runtime tooling.\n\nPR #15.';
  expect(render(text, ['https://github.com/acme/infra'])).toEqual([
    ['Infra#51', 'https://github.com/acme/infra/pull/51'],
    ['webapp #12', `${repoUrl}/pull/12`],
    ['#14', `${repoUrl}/pull/14`],
    ['#15', `${repoUrl}/pull/15`],
  ]);
  expect(
    render(text, [
      'https://github.com/acme/infra',
      'https://github.com/other/infra',
      'https://github.com/acme/runtime',
    ]),
  ).toEqual([
    ['webapp #12', `${repoUrl}/pull/12`],
    ['#15', `${repoUrl}/pull/15`],
  ]);
});

it('resolves a name only GitHub lists, without letting listed names that are words block bare numbers', () => {
  const render = (text: string, repositories: string[], listed: string[]) => {
    const container = document.createElement('div');
    container.innerHTML = renderToStaticMarkup(
      <Markdown text={text} repoUrl={repoUrl} repositories={repositories} listed={listed} />,
    );
    return links(container);
  };
  const org = 'https://github.com/acme-lab';
  const listed = [`${org}/fleet`, `${org}/provisioner`, 'https://github.com/acme/health'];
  const text = [
    '| PR | State |\n|---|---|\n| **provisioner #7** | Open |\n| **webapp #214** | Draft |',
    '1. provisioner #7 merges, then #8.',
    'Service health is fine; merge #214.',
    'fleet #2 and provisioner#3.',
  ].join('\n\n');
  expect(render(text, [`${org}/fleet`], listed)).toEqual([
    ['provisioner #7', `${org}/provisioner/pull/7`],
    ['webapp #214', `${repoUrl}/pull/214`],
    ['provisioner #7', `${org}/provisioner/pull/7`],
    ['#214', `${repoUrl}/pull/214`],
    ['fleet #2', `${org}/fleet/pull/2`],
    ['provisioner#3', `${org}/provisioner/pull/3`],
  ]);
  // Without the list the name is prose, as before; with two owners listing it, it stays plain.
  expect(render('provisioner #7', [], [])).toEqual([['#7', `${repoUrl}/pull/7`]]);
  expect(
    render('provisioner #7', [], [`${org}/provisioner`, 'https://github.com/other/provisioner']),
  ).toEqual([]);
  // A known repository keeps its name even when another owner lists the same one.
  expect(render('fleet #2', [`${org}/fleet`], ['https://github.com/other/fleet'])).toEqual([
    ['fleet #2', `${org}/fleet/pull/2`],
  ]);
});

it('keeps an explicit link over a reference in its text, and resolves an owner-less name in the owner', () => {
  const hardware = 'https://github.com/acme/hardware';
  const render = (text: string, listed?: string[]) => {
    const container = document.createElement('div');
    container.innerHTML = renderToStaticMarkup(
      <Markdown text={text} repoUrl={repoUrl} listed={listed} />,
    );
    return links(container);
  };
  // An explicit link, an autolinked URL and inline code stay as written.
  expect(
    render(
      [
        `The PR is up as [hardware#12](${hardware}/pull/12): ready.`,
        `[#12](${hardware}/pull/12), ${hardware}/pull/12 and \`hardware#12\``,
      ].join('\n\n'),
    ),
  ).toEqual([
    ['hardware#12', `${hardware}/pull/12`],
    ['#12', `${hardware}/pull/12`],
    [`${hardware}/pull/12`, `${hardware}/pull/12`],
  ]);
  // Once GitHub lists the workspace owner's repositories, the name resolves there.
  const text = 'hardware#12 and hardware #13.\n\nThen #15.';
  expect(render(text, [repoUrl, hardware])).toEqual([
    ['hardware#12', `${hardware}/pull/12`],
    ['hardware #13', `${hardware}/pull/13`],
    ['#15', `${repoUrl}/pull/15`],
  ]);
  // Until then, or when the owner has no such repository, the name is prose.
  for (const listed of [undefined, [repoUrl]])
    expect(render(text, listed)).toEqual([
      ['#13', `${repoUrl}/pull/13`],
      ['#15', `${repoUrl}/pull/15`],
    ]);
  expect(render('acme/hardware#14')).toEqual([['acme/hardware#14', `${hardware}/pull/14`]]);
});

it('accepts repository names that end in a hyphen or period', () => {
  expect(
    links(markdown('Ready #12.\n\nSee acme/tools-#3.', 'https://github.com/acme/service-')),
  ).toEqual([
    ['#12', 'https://github.com/acme/service-/pull/12'],
    ['acme/tools-#3', 'https://github.com/acme/tools-/pull/3'],
  ]);
  expect(links(markdown('Ready #12', 'https://github.com/acme/service.'))).toEqual([
    ['#12', 'https://github.com/acme/service./pull/12'],
  ]);
  expect(links(markdown('See https://github.com/acme/service-. Then service- #4 and #5.'))).toEqual(
    [
      ['https://github.com/acme/service-', 'https://github.com/acme/service-'],
      ['service- #4', 'https://github.com/acme/service-/pull/4'],
    ],
  );
});

it('leaves a short name unlinked when a qualified reference makes it ambiguous', () => {
  expect(links(markdown('other-org/webapp#7 and webapp#8'))).toEqual([
    ['other-org/webapp#7', 'https://github.com/other-org/webapp/pull/7'],
  ]);
  expect(links(markdown('Working in other-org/webapp: webapp#8 is ready.'))).toEqual([]);
  expect(links(markdown('Working in other-org/webapp: webapp #8 is ready.'))).toEqual([]);
  expect(links(markdown('Working in other-org/webapp: #8 is ready.\n\nNext: #9.'))).toEqual([
    ['#9', `${repoUrl}/pull/9`],
  ]);
  // A path-like `owner/repo` never becomes a link target; its name stays ambiguous.
  expect(links(markdown('Edited apps/river-pilot, see river-pilot #9.'))).toEqual([]);
});

it('uses updated cached repo URLs even when a precomputed tree was supplied', () => {
  const text = 'Ready #1234';
  const tree = parseMarkdownTree(text);
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <Markdown text={text} tree={tree} repoUrl="https://github.com/org/new-repo/" />,
  );
  expect(links(container)).toEqual([['#1234', 'https://github.com/org/new-repo/pull/1234']]);
});

it("links references in River Pilot's and the agent's words, never in a person's", () => {
  const items: Item[] = [
    {
      id: 'final',
      threadId: 'thread',
      kind: 'assistant',
      state: 'complete',
      text: '#101',
      reply: true,
    },
    {
      id: 'notify',
      threadId: 'thread',
      kind: 'assistant',
      state: 'complete',
      text: '#102',
      notification: true,
    },
    { id: 'progress', threadId: 'thread', kind: 'assistant', state: 'complete', text: '#103' },
    { id: 'system', threadId: 'thread', kind: 'system', state: 'complete', text: '#104' },
    { id: 'user', threadId: 'thread', kind: 'user', state: 'complete', text: '#105' },
  ];
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <ThreadRepositories value={{ repoUrl }}>
      <Transcript
        items={items}
        cwd="/repo"
        threadId="thread"
        status="idle"
        openDocument={vi.fn()}
        fail={vi.fn()}
        fork={undefined}
      />
    </ThreadRepositories>,
  );
  expect(links(container)).toEqual(
    ['101', '102', '103', '104'].map((number) => [`#${number}`, `${repoUrl}/pull/${number}`]),
  );
});

it('opens a generated PR URL externally only after a click', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  const container = document.createElement('div');
  const root = createRoot(container);
  try {
    await act(async () => root.render(<Markdown text="Ready #1234" repoUrl={repoUrl} />));
    expect(openUrl).not.toHaveBeenCalled();
    await act(async () => container.querySelector<HTMLAnchorElement>('a')!.click());
    expect(openUrl).toHaveBeenCalledWith(`${repoUrl}/pull/1234`);
  } finally {
    await act(async () => root.unmount());
  }
});
