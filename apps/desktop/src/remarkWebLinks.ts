import type { Link, Root, RootContent, Text } from 'mdast';
import type { Plugin } from 'unified';

/**
 * Explicit `http(s)://` URLs that GFM's autolink-literal extension misses in prose:
 * - IPv6 bracketed hosts (`http://[::1]:3000/status`, `https://[2001:db8::1]/path`)
 * - Hostnames containing underscores (`http://my_service:8080/health`)
 *
 * Bare scheme-less domains (`rust.rs/bla`, `example.com`, `go/pilot`) are intentionally left
 * untouched as plain text, matching CommonMark/GFM.
 */
const MISSED_EXPLICIT_URL =
  /(?<![\p{L}\p{N}_/])https?:\/\/(?:\[[0-9a-fA-F:.]+\](?::\d{1,5})?|[a-zA-Z0-9-]+(?:_[a-zA-Z0-9-]+)+(?:[.:][a-zA-Z0-9._-]+)*(?::\d{1,5})?)(?:[/?#][^\s<>]*)?/gu;

const SKIP_PARENTS = new Set([
  'link',
  'linkReference',
  'image',
  'imageReference',
  'code',
  'inlineCode',
]);

function trimTrailing(raw: string): string {
  let end = raw.length;
  while (end > 0) {
    const ch = raw[end - 1];
    if ('.,;:!?\'"'.includes(ch)) {
      end--;
      continue;
    }
    if (ch === ')' || ch === ']' || ch === '}') {
      const open = ch === ')' ? '(' : ch === ']' ? '[' : '{';
      let depth = 0;
      for (let i = 0; i < end; i++) {
        if (raw[i] === open) depth++;
        else if (raw[i] === ch) depth--;
      }
      if (depth < 0) {
        end--;
        continue;
      }
    }
    break;
  }
  return raw.slice(0, end);
}

function splitMissedUrls(node: Text): RootContent[] {
  const parts: RootContent[] = [];
  let last = 0;
  for (const match of node.value.matchAll(MISSED_EXPLICIT_URL)) {
    const url = trimTrailing(match[0]);
    if (!url || !URL.canParse(url)) continue;
    const start = match.index;
    if (start > last) parts.push({ type: 'text', value: node.value.slice(last, start) });
    parts.push({
      type: 'link',
      url,
      children: [{ type: 'text', value: url }],
    });
    last = start + url.length;
  }
  if (!parts.length) return [node];
  if (last < node.value.length) parts.push({ type: 'text', value: node.value.slice(last) });
  return parts;
}

function upgradeWwwAutolink(link: Link, source: string | undefined) {
  if (!link.url.startsWith('http://www.')) return;
  if (link.children.length !== 1) return;
  const only = link.children[0];
  if (only.type !== 'text' || !/^www\./i.test(only.value)) return;
  const start = link.position?.start.offset;
  const end = link.position?.end.offset;
  const childStart = only.position?.start.offset;
  const childEnd = only.position?.end.offset;
  // A GFM `www.*` autolink literal spans exactly its bare text in the source (never `[...](...)`
  // or a reference link), so explicitly authored `[www.example.com](http://www.example.com)` stays `http://`.
  if (start === undefined || end === undefined || childStart !== start || childEnd !== end) {
    return;
  }
  if (source !== undefined && !/^www\./i.test(source.slice(start, end))) return;
  link.url = `https://${link.url.slice('http://'.length)}`;
}

/**
 * Runs after `remarkGfm`:
 * 1. Upgrades GFM `www.*` autolinks from `http://` to `https://` (leaving explicit `[text](http://www.*)` alone).
 * 2. Autolinks explicit `https?://` URLs that GFM drops (IPv6 bracketed hosts and underscore hostnames).
 */
export const remarkWebLinks: Plugin<[], Root> = () => (tree, file) => {
  const source = typeof file.value === 'string' ? file.value : undefined;
  function walk(node: Root | RootContent) {
    if (node.type === 'link') {
      upgradeWwwAutolink(node, source);
      return;
    }
    if (!('children' in node) || SKIP_PARENTS.has(node.type)) return;
    node.children = node.children.flatMap((child) => {
      if (child.type === 'text') return splitMissedUrls(child);
      walk(child);
      return [child];
    }) as typeof node.children;
  }
  walk(tree);
};
