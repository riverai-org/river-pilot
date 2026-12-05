import type { Root, RootContent, Text } from 'mdast';
import type { Plugin } from 'unified';

const PLAN_ID = '[0-9a-f]{8}(?:-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?';
// A whole word: no part of a longer word, number, path, URL, reference or UUID.
const bareIds = new RegExp(
  `(?<![\\p{L}\\p{N}_/@:#\\\\.-])${PLAN_ID}(?![\\p{L}\\p{N}_/@#-]|\\.[\\p{L}\\p{N}])`,
  'gu',
);

/** The plan or brief a `plan:<id>`, `brief:<id>`, or `artifact:<id>` link names: an ID or its first 8 characters. */
export function planReference(href: string | undefined): string | undefined {
  const match = href && new RegExp(`^(?:plan|brief|artifact):(${PLAN_ID})$`, 'i').exec(href);
  return match ? match[1].toLowerCase() : undefined;
}

/**
 * Links every word in prose that could be a plan ID or its 8-character prefix as `plan:<word>`.
 * Most such words are not plans, so `PlanReference` shows a chip only for a word that names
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
  const parts: RootContent[] = [];
  let last = 0;
  for (const match of text.value.matchAll(bareIds)) {
    if (match.index > last)
      parts.push({ type: 'text', value: text.value.slice(last, match.index) });
    parts.push({
      type: 'link',
      url: `plan:${match[0]}`,
      children: [{ type: 'text', value: match[0] }],
      data: { hProperties: { dataBarePlanId: '' } },
    });
    last = match.index + match[0].length;
  }
  if (!parts.length) return [text];
  if (last < text.value.length) parts.push({ type: 'text', value: text.value.slice(last) });
  return parts;
}
