import type { Link, Root, RootContent, Text } from 'mdast';
import type { Plugin } from 'unified';

const UUID = '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}';
// Scheme-less bare words in prose stay strict (exact 8-char prefix or full UUID, lower-case)
// so ordinary words or commit SHAs are not over-matched.
const BARE_PLAN_ID = '[0-9a-f]{8}(?:-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?';
// Explicit `brief:` / `plan:` / `artifact:` references accept a full UUID, a hyphenated UUID
// prefix of at least 8 hex characters, or any >=8-character hex prefix.
const EXPLICIT_PLAN_ID =
  '[0-9a-f]{8}(?:-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{1,12}|-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{1,4}|-[0-9a-f]{4}-[0-9a-f]{1,4}|-[0-9a-f]{1,4}|[0-9a-f]*)';

const BOUNDARY_BEFORE = '(?<![\\p{L}\\p{N}_/@:#\\\\.-])';
const BOUNDARY_AFTER = '(?![\\p{L}\\p{N}_/@#-]|\\.[\\p{L}\\p{N}])';

// Explicit in-app URIs written bare in prose: `brief:<id>`, `plan:<id>`, `artifact:<id>`, `thread:<uuid>`.
const explicitUris = new RegExp(
  `${BOUNDARY_BEFORE}(?:(brief|plan|artifact):(${EXPLICIT_PLAN_ID})|thread:(${UUID}))${BOUNDARY_AFTER}`,
  'giu',
);

// A whole word: no part of a longer word, number, path, URL, reference or UUID.
const bareIds = new RegExp(`${BOUNDARY_BEFORE}${BARE_PLAN_ID}${BOUNDARY_AFTER}`, 'gu');

const PLAN_REFERENCE = new RegExp(`^(?:plan|brief|artifact):(${EXPLICIT_PLAN_ID})$`, 'i');

/** The plan or brief a `plan:<id>`, `brief:<id>`, or `artifact:<id>` link names: a UUID or >=8-character hex/UUID prefix. */
export function planReference(href: string | undefined): string | undefined {
  const match = href && PLAN_REFERENCE.exec(href);
  return match ? match[1].toLowerCase() : undefined;
}

/**
 * Links explicit bare in-app URIs (`brief:<id>`, `plan:<id>`, `artifact:<id>`, `thread:<uuid>`)
 * and scheme-less bare words in prose that could be a plan/brief ID or its 8-character prefix.
 * Most scheme-less words are not plans, so `PlanReference` shows a chip only for a word that names
 * exactly one known plan and the plain word otherwise. Code, links and images are left alone.
 */
export const remarkPlanIds: Plugin<[], Root> = () => (tree) => {
  function walk(node: Root | RootContent) {
    if (
      !('children' in node) ||
      ['link', 'linkReference', 'image', 'imageReference'].includes(node.type)
    )
      return;
    node.children = node.children.flatMap((child) => {
      if (child.type === 'text') return split(child);
      walk(child);
      return [child];
    }) as typeof node.children;
  }
  walk(tree);
};

function split(text: Text): RootContent[] {
  const found: Array<{ start: number; end: number; link: Link }> = [];
  for (const match of text.value.matchAll(explicitUris)) {
    const start = match.index;
    const end = start + match[0].length;
    const planScheme = match[1];
    const planId = match[2];
    const threadId = match[3];
    const link: Link =
      planScheme && planId
        ? {
            type: 'link',
            url: `${planScheme.toLowerCase()}:${planId.toLowerCase()}`,
            children: [{ type: 'text', value: match[0] }],
          }
        : {
            type: 'link',
            url: `thread:${threadId!.toLowerCase()}`,
            children: [{ type: 'text', value: match[0] }],
            data: { hProperties: { dataBareThreadUri: '' } },
          };
    found.push({ start, end, link });
  }
  for (const match of text.value.matchAll(bareIds)) {
    const start = match.index;
    const end = start + match[0].length;
    if (found.some((other) => other.start < end && start < other.end)) continue;
    found.push({
      start,
      end,
      link: {
        type: 'link',
        url: `plan:${match[0]}`,
        children: [{ type: 'text', value: match[0] }],
        data: { hProperties: { dataBarePlanId: '' } },
      },
    });
  }
  if (!found.length) return [text];
  found.sort((a, b) => a.start - b.start);
  const parts: RootContent[] = [];
  let last = 0;
  for (const { start, end, link } of found) {
    if (start > last) parts.push({ type: 'text', value: text.value.slice(last, start) });
    parts.push(link);
    last = end;
  }
  if (last < text.value.length) parts.push({ type: 'text', value: text.value.slice(last) });
  return parts;
}
