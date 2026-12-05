#!/usr/bin/env node
import { readFileSync, renameSync, writeFileSync } from 'node:fs';
const path = process.env.RIVER_PILOT_TEST_FORGE;
const state = JSON.parse(readFileSync(path, 'utf8'));
const args = process.argv.slice(2);
const flag = (name) => {
  const index = args.indexOf(name);
  return index < 0 ? undefined : args[index + 1];
};
const fail = (message) => {
  process.stderr.write(message);
  process.exit(1);
};
const view = (pr) =>
  Object.fromEntries(
    Object.entries(pr).filter(
      ([key]) => !['reviews', 'comments', 'reviewThreads', 'autoMergeRequest'].includes(key),
    ),
  );

if (args[0] === 'repo' && args[1] === 'view') {
  process.stdout.write(JSON.stringify({ url: 'https://github.com/river-pilot/repo' }));
} else if (args[0] === 'repo' && args[1] === 'list') {
  // The owner's repositories, as `--jq .[].nameWithOwner` prints them.
  process.stdout.write(args[2] === 'river-pilot' ? 'river-pilot/repo\n' : '');
} else if (args[0] === 'pr' && args[1] === 'list') {
  process.stdout.write(
    JSON.stringify(Object.values(state).filter((p) => p.state === 'OPEN' && !p.error)),
  );
} else if (args[0] === 'pr' && args[1] === 'merge') {
  const pr = state[args[2]];
  if (!pr) fail('PR not found');
  if (pr.state !== 'OPEN') fail(`PR is ${pr.state}`);
  if (args.includes('--auto')) {
    pr.autoMergeRequest = {
      enabledAt: new Date().toISOString(),
      enabledBy: { login: 'river-pilot' },
      mergeMethod: 'SQUASH',
    };
  } else {
    pr.state = 'MERGED';
    pr.mergedAt = new Date().toISOString();
  }
  pr.mergedWith = args.slice(3);
  const pending = `${path}.${process.pid}.tmp`;
  writeFileSync(pending, JSON.stringify(state));
  renameSync(pending, path);
} else if (args[0] === 'api' && args[1] === 'graphql') {
  const rateLimit = {
    remaining: 4999,
    limit: 5000,
    resetAt: new Date(Date.now() + 3600_000).toISOString(),
  };
  const fields = Object.fromEntries(
    args
      .filter((_, i) => args[i - 1] === '-F' || args[i - 1] === '-f')
      .map((pair) => [pair.slice(0, pair.indexOf('=')), pair.slice(pair.indexOf('=') + 1)]),
  );
  const nodes = (items) => ({ nodes: items ?? [] });
  const repository = (owner, name, number) => {
    const pr = state[`https://github.com/${owner}/${name}/pull/${number}`];
    if (!pr || pr.error) fail(pr?.error ?? 'PR not found');
    const contexts = (pr.statusCheckRollup ?? []).map(({ workflowName, ...check }) =>
      workflowName
        ? { ...check, checkSuite: { workflowRun: { workflow: { name: workflowName } } } }
        : check,
    );
    return {
      pullRequest: {
        ...view(pr),
        statusCheckRollup: undefined,
        commits: nodes([{ commit: { statusCheckRollup: { contexts: nodes(contexts) } } }]),
        autoMergeRequest: pr.autoMergeRequest ?? null,
        reviews: nodes(pr.reviews),
        comments: nodes(pr.comments),
        reviewThreads: nodes(
          (pr.reviewThreads ?? []).map((thread) => ({
            ...thread,
            comments: nodes(thread.comments),
          })),
        ),
      },
    };
  };
  const data = { rateLimit };
  if ('c0' in fields) {
    // A commit lookup: `$c0`… name revisions in one repository. Commits come from the forge's
    // `commits` file, full SHA to headline, by `owner/name`.
    let commits = {};
    try {
      commits = JSON.parse(readFileSync(`${path}.commits`, 'utf8'))[
        `${fields.owner}/${fields.name}`
      ];
    } catch {
      // No commits file: no revision names a commit.
    }
    data.repository = {};
    for (let i = 0; `c${i}` in fields; i++) {
      const found = Object.keys(commits ?? {}).filter((oid) => oid.startsWith(fields[`c${i}`]));
      data.repository[`c${i}`] =
        found.length === 1 ? { oid: found[0], messageHeadline: commits[found[0]] } : null;
    }
    process.stdout.write(JSON.stringify({ data }));
    process.exit(0);
  }
  if (fields.owner) data.repository = repository(fields.owner, fields.name, fields.number);
  for (let i = 0; `o${i}` in fields; i++)
    data[`p${i}`] = repository(fields[`o${i}`], fields[`n${i}`], fields[`k${i}`]);
  process.stdout.write(JSON.stringify({ data }));
} else if (args[0] === 'api' && /^repos\/[^/]+\/[^/]+\/rules\/branches\//.test(args[1])) {
  process.stdout.write('[]');
} else if (args[0] === 'api' && /^repos\/[^/]+\/[^/]+\/branches\//.test(args[1])) {
  process.stdout.write(JSON.stringify({ protected: false }));
} else if (args[0] === 'run' && args[1] === 'view') {
  process.stdout.write(`job ${flag('--job')} failed steps\nerror: expected 3 retries, got 2\n`);
} else if (args[0] === 'auth' && args[1] === 'status') {
  process.stdout.write(
    JSON.stringify({
      hosts: { 'github.com': [{ active: true, state: 'success', login: 'river-pilot' }] },
    }),
  );
} else if (args[0] === 'auth' && args[1] === 'token') {
  process.stdout.write('fixture-gh-token\n');
} else fail(`Fixture does not support: gh ${args.join(' ')}`);
