import type { Root } from 'hast';
import { unified } from 'unified';
import remarkParse from 'remark-parse';
import remarkGfm from 'remark-gfm';
import { remarkNextTask, remarkTaskInProgress } from './taskLists';
import { mathPlugins } from './mathPlugins';
import { remarkLocalTimes } from './localTimes';
import { remarkPlanIds } from './planIds';
import { remarkWebLinks } from './remarkWebLinks';
import { remarkWindowsPaths } from './remarkWindowsPaths';
import { WINDOWS_DRIVE_PATH } from './fileReference';
import { getUrlScheme } from './extensions';
import remarkRehype from 'remark-rehype';
import { visit } from 'unist-util-visit';

const processor = unified()
  .use(remarkParse)
  .use(remarkGfm)
  .use(remarkWindowsPaths)
  .use(remarkWebLinks)
  .use(remarkTaskInProgress)
  .use(remarkNextTask)
  .use(mathPlugins)
  .use(remarkPlanIds)
  .use(remarkLocalTimes)
  .use(remarkRehype, { allowDangerousHtml: true });

export function parseMarkdownTree(text: string): Root {
  const tree = processor.runSync(processor.parse(text), text);
  visit(tree, (node, index, parent) => {
    if (node.type !== 'element' || node.tagName !== 'code') delete node.position;
    if (node.type === 'raw' && parent && index !== undefined) {
      parent.children[index] = { type: 'text', value: node.value };
      return index;
    }
    if (node.type === 'element') {
      for (const key of ['href', 'src']) {
        const value = node.properties[key];
        if (value !== undefined) node.properties[key] = markdownUrl(String(value), key);
      }
    }
  });
  return tree;
}

const APP_SCHEME = getUrlScheme().replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
const ALLOWED_SCHEMES = new RegExp(
  `^(?:https?:\\/\\/|mailto:|tel:|file:\\/\\/|thread:|plan:|brief:|artifact:|${APP_SCHEME}:\\/\\/|warp:)`,
  'i',
);
const BLOCKED_SCHEMES = /^(?:javascript|vbscript|data):/i;
const DATA_IMAGE = /^data:image\/(?:png|jpeg|gif|webp|svg\+xml);base64,/i;
const SCHEME_PREFIX = /^[a-z][a-z\d+.-]*:/i;
const ROOT_FILE_LINE = /^[^/\\]+:\d+(?::\d+)?(?:#.*)?$/;

function hasControlChar(text: string): boolean {
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) return true;
  }
  return false;
}

/**
 * Explicit allowlist for Markdown `href` and `src` values. Allows web, contact, file, and
 * in-app schemes, root-level `file:line(:col)?` targets (like `README.md:1`), relative/
 * absolute/`~/` paths, and same-page `#` anchors, while blocking `javascript:`, `vbscript:`,
 * control characters, and non-image `data:` URIs.
 */
export function markdownUrl(url: string, key: string): string {
  const trimmed = url.trim().replace(/^(https?:\/\/)%5B([0-9a-f:.]+)%5D(?=[/:?#]|$)/i, '$1[$2]');
  if (!trimmed || hasControlChar(trimmed)) return '';
  if (ALLOWED_SCHEMES.test(trimmed)) return trimmed;
  if (key === 'src' && DATA_IMAGE.test(trimmed)) return trimmed;
  if (BLOCKED_SCHEMES.test(trimmed)) return '';
  if (WINDOWS_DRIVE_PATH.test(trimmed)) return trimmed;
  if (SCHEME_PREFIX.test(trimmed)) {
    return ROOT_FILE_LINE.test(trimmed) ? trimmed : '';
  }
  return trimmed;
}

const plain = unified().use(remarkParse).use(remarkGfm);

/** What Markdown reads as, without its markup: for a one-line preview. */
export function markdownText(text: string): string {
  const parts: string[] = [];
  visit(plain.parse(text), (node) => {
    if (node.type === 'text' || node.type === 'inlineCode') parts.push(node.value);
    else if (node.type === 'break' || node.type === 'paragraph') parts.push(' ');
  });
  return parts.join('').replace(/\s+/g, ' ').trim();
}
