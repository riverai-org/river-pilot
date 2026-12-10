import type { Link, Root, RootContent, Text } from 'mdast';
import type { Plugin } from 'unified';
import type { PrContext } from './githubRepositories';

interface Repository {
  url: string;
  /** `owner/repo`, lower case. */
  path: string;
  /** `repo`, lower case. */
  name: string;
}

/**
 * `owner/repo#N` links to that repository, and `name #N` to the one known repository called
 * `name` (the workspace's, a repository in `repositories`, or one the message links to or names
 * as `owner/repo`) once the thread's PRs are known (`PrContext`). While the thread's PRs are not
 * known, another owner's repository with the same short name could be attached, so both bare `#N`
 * and short `name #N` / `name#N` stay plain. A `name#N` whose name resolves to no single
 * repository stays plain. A bare `#N` links to the thread's own PR with that number (`prs`) when
 * one repository has one, and stays plain when several do, or while the thread's PRs are not
 * known (`PrContext`); with none, it links to the workspace repository only when the message
 * names no other repository, because then the number could belong to either. No repository is
 * guessed: an unlinked number is better than a link to the wrong pull request.
 *
 * `listed` holds the repositories GitHub lists for the owners of the known ones. Many of their
 * names are common words, so a listed repository is only a target of `name #N` when no known
 * repository has that name, and only such a reference makes a message's bare numbers ambiguous.
 * Until it is read (`undefined`), any word before a number may be a repository's name, so such a
 * number stays plain.
 *
 * A word of 7 to 40 lower-case hex digits with both a digit and a letter, in prose or alone in
 * inline code, links to that commit of the workspace repository, and `owner/repo@sha` to that
 * commit of that repository. Such a word may be an id or a hash rather than a commit, so the link
 * carries `data-commit` and shows only once GitHub confirms the commit (`src/githubCommits.ts`).
 * A bare SHA's link also carries `data-repositories`: up to `COMMIT_FALLBACKS` other repositories
 * the message names or `repositories` holds, asked in turn when the workspace has no such commit.
 */
export const remarkPrLinks: Plugin<
  [
    {
      repoUrl?: string;
      repositories?: readonly string[];
      prs?: PrContext;
      listed?: readonly string[];
    },
  ],
  Root
> = ({ repoUrl, repositories = [], prs, listed }) => {
  const workspace = githubRepository(repoUrl);
  // The repositories of the thread's PRs with each number.
  const prsByNumber = new Map<string, Repository[]>();
  for (const url of prs?.known ? prs.prs : []) {
    const match = pullRequest.exec(url);
    const found = match && repository(match[1], match[2]);
    if (!found) continue;
    const owners = prsByNumber.get(match[3]) ?? [];
    if (!owners.some((other) => other.path === found.path)) owners.push(found);
    prsByNumber.set(match[3], owners);
  }
  const listedByName = new Map<string, Repository[]>();
  for (const found of (listed ?? []).map(githubRepository)) {
    if (!found) continue;
    const named = listedByName.get(found.name) ?? [];
    if (!named.some((other) => other.path === found.path)) named.push(found);
    listedByName.set(found.name, named);
  }
  return (tree, file) => {
    if (!workspace) return;
    const source = String(file);
    // Repositories are named in prose only: code and a link's text name none (`proseOf`).
    const prose = proseOf(tree);
    const known = new Map<string, Repository[]>();
    for (const found of [
      workspace,
      ...repositories.map(githubRepository),
      ...[...prsByNumber.values()].flat(),
      ...[...prose.matchAll(githubUrls)].map((match) => githubRepository(match[0])),
      ...[...prose.matchAll(references)].map(
        ([, ownerName, repoName]) => ownerName && repository(ownerName, repoName),
      ),
    ]) {
      if (!found) continue;
      const named = known.get(found.name) ?? [];
      if (!named.some((other) => other.path === found.path)) named.push(found);
      known.set(found.name, named);
    }
    // A plain `owner/repo` may be a file path, so it never becomes a link target, but a
    // repository it could name makes that short name ambiguous.
    const named = new Map<string, Set<string>>();
    for (const found of [
      ...[...known.values()].flat(),
      ...[...prose.matchAll(qualified)].map(([, ownerName, repoName]) =>
        repository(ownerName, repoName),
      ),
    ]) {
      if (found) named.set(found.name, (named.get(found.name) ?? new Set()).add(found.path));
    }
    const uuidPrefixes = new Set<string>();
    for (const [, prefix] of source.matchAll(uuids)) uuidPrefixes.add(prefix.toLowerCase());
    for (const [, prefix] of source.matchAll(threadRefPrefixes))
      uuidPrefixes.add(prefix.toLowerCase());
    const context: Context = {
      source,
      workspace: workspace!,
      known,
      named,
      listed: listedByName,
      listing: !!listed,
      prsKnown: prs?.known === true,
      prs: prsByNumber,
      ambiguous: false,
      fallbacks: '',
      uuidPrefixes,
    };
    // A repository named anywhere in the message, not only beside a number, may be the one a
    // bare number means.
    context.ambiguous = namesOtherRepository(prose, context);
    // A SHA the workspace lacks may be a commit of a repository the message names, then of one
    // the thread works with; never of every repository its owner has.
    const fallbacks = new Map<string, Repository>();
    for (const found of [
      ...[...source.matchAll(githubUrls)].map((match) => githubRepository(match[0])),
      ...[...source.matchAll(references)].map(([, ownerName, repoName]) =>
        ownerName
          ? repository(ownerName, repoName)
          : repoName && shortNameTarget(repoName, context),
      ),
      ...[...source.matchAll(qualifiedCommits)].map(([, ownerName, repoName]) =>
        repository(ownerName, repoName),
      ),
      ...repositories.map(githubRepository),
      ...[...prsByNumber.values()].flat(),
    ]) {
      if (found && found.path !== workspace.path && !fallbacks.has(found.path))
        fallbacks.set(found.path, found);
    }
    context.fallbacks = [...fallbacks.values()]
      .slice(0, COMMIT_FALLBACKS)
      .map(githubPath)
      .join(' ');
    function walk(node: Root | RootContent) {
      if (
        !('children' in node) ||
        ['link', 'linkReference', 'image', 'imageReference', 'heading'].includes(node.type)
      )
        return;
      node.children = node.children.flatMap((child) => {
        if (child.type === 'text') return links(child, context);
        if (
          child.type === 'inlineCode' &&
          isCommitSha(child.value) &&
          !context.uuidPrefixes.has(child.value)
        )
          return [commitLink(context.workspace, child.value, [child], context.fallbacks)];
        walk(child);
        return [child];
      }) as typeof node.children;
    }
    walk(tree);
  };
};

/**
 * The message's prose, as the text a reader sees outside code and links' text, with the GitHub
 * targets of its links and definitions: where it names repositories. A path in code, such as
 * `src/main.rs`, or a link's words are not a repository it names.
 */
function proseOf(tree: Root): string {
  const parts: string[] = [];
  const visit = (node: Root | RootContent) => {
    if (node.type === 'text') parts.push(node.value);
    if (node.type === 'link' || node.type === 'definition') {
      if (githubRepositoryOf(node.url)) parts.push(node.url);
      return;
    }
    if (
      ['code', 'inlineCode', 'html', 'image', 'imageReference', 'linkReference'].includes(node.type)
    )
      return;
    if ('children' in node) node.children.forEach(visit);
  };
  visit(tree);
  return parts.join('\n');
}

/** Whether `url` is on github.com, under an owner and a repository. */
function githubRepositoryOf(url: string) {
  return new RegExp(`^https://github\\.com/${owner}/${proseRepo}`, 'i').test(url);
}

interface Context {
  source: string;
  workspace: Repository;
  known: Map<string, Repository[]>;
  /** Every repository path a short name could mean, including plain `owner/repo` mentions. */
  named: Map<string, Set<string>>;
  /** Repositories GitHub lists for the known owners, by lower-case name. */
  listed: Map<string, Repository[]>;
  /** GitHub's list has been read: until then any word before a number may name a repository. */
  listing: boolean;
  /** The thread's PRs are known: until then a bare number may be any of them, and stays plain. */
  prsKnown: boolean;
  /** The repositories of the thread's PRs, by PR number. */
  prs: Map<string, Repository[]>;
  /** The message names a repository other than the workspace's. */
  ambiguous: boolean;
  /** The repositories, as space-separated `owner/repo`, to ask for a SHA the workspace lacks. */
  fallbacks: string;
  /** Lower-case hex prefixes of UUIDs or `thread:` references present in `source`. */
  uuidPrefixes: ReadonlySet<string>;
}

/** The most repositories besides the workspace's asked about one SHA, one after another. */
const COMMIT_FALLBACKS = 4;

const owner = '[a-z\\d](?:[a-z\\d-]*[a-z\\d])?';
const repo = '[a-z\\d._-]+';
// In prose a trailing period ends the sentence, as in GFM autolinks; elsewhere it is part of the name.
const proseRepo = '[a-z\\d._-]*[a-z\\d_-]';
const githubUrls = new RegExp(`https://github\\.com/${owner}/${proseRepo}`, 'gi');
const pullRequest = new RegExp(`^https://github\\.com/(${owner})/(${repo})/pull/([1-9]\\d*)$`, 'i');
const qualified = new RegExp(
  `(?<![\\p{L}\\p{N}_/.-])(${owner})/(${proseRepo})(?![\\p{L}\\p{N}_/])`,
  'giu',
);
const references = new RegExp(
  `(?<![\\p{L}\\p{N}_/#\\\\])(?:(?:(${owner})/)?(${proseRepo})( ?))?#([1-9]\\d*)(?![\\p{L}\\p{N}_/-])`,
  'giu',
);

// A commit SHA: no part of a longer word, number, path, URL, reference or `sha256:` digest.
const commitShas =
  /(?<![\p{L}\p{N}_/@:#\\.-])(?=[a-f]*\d)(?=\d*[a-f])[0-9a-f]{7,40}(?![\p{L}\p{N}_/@#-]|\.[\p{L}\p{N}])/gu;

const uuids = /\b([0-9a-f]{8})-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
const threadRefPrefixes = /\b(?:thread|brief|plan|artifact):([0-9a-f]{7,40})\b/gi;

// `owner/repo@sha`, a commit of that repository.
const qualifiedCommits = new RegExp(
  `(?<![\\p{L}\\p{N}_/.@-])(${owner})/(${proseRepo})@([0-9a-f]{7,40})(?![\\p{L}\\p{N}_/@#-]|\\.[\\p{L}\\p{N}])`,
  'giu',
);

function isCommitSha(value: string) {
  return new RegExp(`^(?:${commitShas.source})$`, 'u').test(value);
}

function commitLink(
  target: Repository,
  sha: string,
  children: Link['children'],
  fallbacks = '',
): Link {
  return {
    type: 'link',
    url: `${target.url}/commit/${sha}`,
    data: {
      hProperties: fallbacks
        ? { dataCommit: sha, dataRepositories: fallbacks }
        : { dataCommit: sha },
    },
    children,
  };
}

/** `found` as `owner/repo`, as written. */
function githubPath(found: Repository) {
  return found.url.slice('https://github.com/'.length);
}

function githubRepository(value?: string): Repository | undefined {
  const match =
    value && new RegExp(`^https://github\\.com/(${owner})/(${repo})/?$`, 'i').exec(value);
  if (!match) return;
  return repository(match[1], match[2]);
}

function repository(ownerName: string, repoName: string): Repository | undefined {
  if (['.', '..'].includes(repoName)) return;
  const url = `https://github.com/${ownerName}/${repoName}`;
  return { url, path: `${ownerName}/${repoName}`.toLowerCase(), name: repoName.toLowerCase() };
}

function raw(
  node: { position?: { start: { offset?: number }; end: { offset?: number } } },
  source: string,
) {
  const start = node.position?.start.offset;
  const end = node.position?.end.offset;
  return start === undefined || end === undefined ? undefined : source.slice(start, end);
}

function namesOtherRepository(text: string, context: Context): boolean {
  const { workspace, known } = context;
  for (const match of text.matchAll(githubUrls)) {
    if (githubRepository(match[0])?.path !== workspace.path) return true;
  }
  for (const pattern of [references, qualified]) {
    for (const match of text.matchAll(pattern)) {
      if (match[1] && repository(match[1], match[2])?.path !== workspace.path) return true;
    }
  }
  for (const [, ownerName, repoName] of text.matchAll(references)) {
    if (ownerName || !repoName) continue;
    if (listedTargets(repoName, context)?.some((found) => found.path !== workspace.path))
      return true;
  }
  for (const [name, repositories] of known) {
    if (repositories.every((repository) => repository.path === workspace.path)) continue;
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    if (new RegExp(`(?<![\\p{L}\\p{N}_/.-])${escaped}(?![\\p{L}\\p{N}_/-])`, 'iu').test(text))
      return true;
  }
  return false;
}

/**
 * The repository a bare `#N` names: the thread's PR with that number when one repository has
 * one, none when several do; otherwise the workspace's, unless the message names another.
 */
function bareTarget(number: string, context: Context): Repository | undefined {
  const owners = context.prs.get(number);
  if (owners) return owners.length === 1 ? owners[0] : undefined;
  return context.ambiguous || !context.prsKnown ? undefined : context.workspace;
}

/** The listed repositories `name #N` could mean; none when a known repository has the name. */
function listedTargets(repoName: string, { named, listed }: Context) {
  const name = repoName.toLowerCase();
  return named.has(name) ? undefined : listed.get(name);
}

/**
 * The one repository `name #N` means, known or else listed; none when it is not unique or while
 * the thread's PRs are not known (an unretrieved attached PR under another owner could share
 * `name`, making the short name ambiguous).
 */
function shortNameTarget(repoName: string, context: Context): Repository | undefined {
  if (!context.prsKnown) return undefined;
  const name = repoName.toLowerCase();
  if (context.named.get(name)?.size === 1) return context.known.get(name)?.[0];
  const listed = listedTargets(repoName, context);
  return listed?.length === 1 ? listed[0] : undefined;
}

function links(node: Text, context: Context): RootContent[] {
  const source = raw(node, context.source);
  if (source === undefined) return [node];
  const escaped = new Set<number>();
  let removed = 0;
  const decoded = source.replace(
    /\\([!-/:-@[-`{-~])/g,
    (match: string, char: string, offset: number) => {
      if (char === '#') escaped.add(offset - removed);
      removed += match.length - char.length;
      return char;
    },
  );
  if (decoded !== node.value) return [node];
  const found: { start: number; end: number; link: Link }[] = [];
  for (const match of node.value.matchAll(references)) {
    const [text, ownerName, repoName, space, number] = match;
    const end = match.index + text.length;
    const hash = end - number.length - 1;
    if (escaped.has(hash) || !Number.isSafeInteger(Number(number))) continue;
    let start = match.index;
    let target = ownerName ? repository(ownerName, repoName) : undefined;
    if (!ownerName && repoName) {
      target = shortNameTarget(repoName, context);
      const named = context.named.has(repoName.toLowerCase());
      // A repository name that is not a unique target leaves its number unlinked, as does any
      // word before it until GitHub's list shows the word is no repository's name.
      if (!target && (named || listedTargets(repoName, context) || !space || !context.listing))
        continue;
      if (!target) start = hash;
    }
    if (!target && !ownerName) target = bareTarget(number, context);
    if (!target) continue;
    found.push({
      start,
      end,
      link: {
        type: 'link',
        url: `${target.url}/pull/${number}`,
        children: [{ type: 'text', value: node.value.slice(start, end) }],
      },
    });
  }
  for (const match of node.value.matchAll(qualifiedCommits)) {
    const [text, ownerName, repoName, sha] = match;
    // Only a lower-case SHA names a commit, as with a bare one.
    const target = /^[\da-f]+$/.test(sha) ? repository(ownerName, repoName) : undefined;
    const end = match.index + text.length;
    if (!target) continue;
    found.push({
      start: match.index,
      end,
      link: commitLink(target, sha, [{ type: 'text', value: text }]),
    });
  }
  for (const match of node.value.matchAll(commitShas)) {
    const [sha] = match;
    if (context.uuidPrefixes.has(sha)) continue;
    const end = match.index + sha.length;
    if (found.some((other) => other.start < end && match.index < other.end)) continue;
    found.push({
      start: match.index,
      end,
      link: commitLink(context.workspace, sha, [{ type: 'text', value: sha }], context.fallbacks),
    });
  }
  const children: RootContent[] = [];
  let offset = 0;
  for (const { start, end, link } of found.sort((a, b) => a.start - b.start)) {
    if (start > offset) children.push({ type: 'text', value: node.value.slice(offset, start) });
    children.push(link);
    offset = end;
  }
  if (!offset) return [node];
  if (offset < node.value.length) children.push({ type: 'text', value: node.value.slice(offset) });
  return children;
}
