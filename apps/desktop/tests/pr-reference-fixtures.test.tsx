// @vitest-environment jsdom
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it } from 'vitest';
import { knownPrs } from '../src/githubRepositories';
import { Markdown } from '../src/Markdown';
import { pullRequestUrl } from '../src/prPreviews';
import shared from './fixtures/pr-references.json';

interface Case {
  name: string;
  text: string;
  prs: string[] | null;
  listed: string[] | null;
  expected: string[];
}

/** The cases `the_shared_reference_fixtures_name_what_the_chat_links` in
 * `crates/core/src/pr_report_tests.rs` holds the daemon's status lines to. */
const fixtures = shared as { workspace: string; cases: Case[] };

it.each(fixtures.cases)('links what the daemon names: $name', ({ text, prs, listed, expected }) => {
  const container = document.createElement('div');
  container.innerHTML = renderToStaticMarkup(
    <Markdown
      text={text}
      repoUrl={fixtures.workspace}
      prs={prs ? knownPrs(prs) : undefined}
      listed={listed?.map((path) => `https://github.com/${path}`)}
    />,
  );
  const named = [...container.querySelectorAll('a')].flatMap((link) => {
    const url = pullRequestUrl(link.getAttribute('href') ?? undefined);
    return url ? [url] : [];
  });
  expect([...new Set(named)]).toEqual(expected);
});
