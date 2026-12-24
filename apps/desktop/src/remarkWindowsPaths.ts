import type { Definition, Image, Link, Root } from 'mdast';
import type { Plugin } from 'unified';
import { visit } from 'unist-util-visit';

/**
 * CommonMark treats `\` before ASCII punctuation as an escape inside link and
 * image destinations, which strips path separators in unescaped Windows paths
 * whose segments begin with punctuation (such as `C:\Users\ada\.config\_tmp\shot.png`
 * turning into `C:\Users\ada.config_tmp\shot.png`).
 *
 * Only single-backslash Windows paths (`C:\...`, `.\...`, `..\...`, or one from
 * a thread's own temporary folder, `$env:TMPDIR\...`, excluding
 * already double-escaped `C:\\...`) are restored, and only when CommonMark
 * unescaping the extracted raw destination reproduces `node.url`.
 */
const SINGLE_BACKSLASH_WINDOWS_PATH =
  /^(?:[a-z]:|\.{1,2}|~|\$(?:env:)?TMPDIR|\$\{(?:env:)?TMPDIR\})\\(?!\\)/i;
const COMMONMARK_ESCAPE = /\\([!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~])/g;

interface ExtractedDestination {
  raw: string;
  angled: boolean;
}

function isAsciiWhitespace(ch: string): boolean {
  return ch === ' ' || ch === '\t' || ch === '\n' || ch === '\r' || ch === '\f' || ch === '\v';
}

function skipWhitespace(source: string, index: number): number {
  let i = index;
  while (i < source.length && isAsciiWhitespace(source[i])) i++;
  return i;
}

function extractDestinationAt(source: string, start: number): ExtractedDestination | undefined {
  const i = skipWhitespace(source, start);
  if (i >= source.length) return undefined;
  if (source[i] === '<') {
    let j = i + 1;
    while (j < source.length) {
      const ch = source[j];
      if (ch === '\\' && j + 1 < source.length) {
        j += 2;
        continue;
      }
      if (ch === '\n' || ch === '\r' || ch === '<') return undefined;
      if (ch === '>') return { raw: source.slice(i + 1, j), angled: true };
      j++;
    }
    return undefined;
  }
  let j = i;
  let parens = 0;
  while (j < source.length) {
    const ch = source[j];
    if (ch === '\\' && j + 1 < source.length) {
      j += 2;
      continue;
    }
    const code = ch.charCodeAt(0);
    if (code <= 0x20 || code === 0x7f) break;
    if (ch === '(') {
      parens++;
      j++;
    } else if (ch === ')') {
      if (parens === 0) break;
      parens--;
      j++;
    } else {
      j++;
    }
  }
  return j > i ? { raw: source.slice(i, j), angled: false } : undefined;
}

/** Finds the closing `]` of a CommonMark inline link/image label starting after `[`. */
function findLabelEnd(slice: string, start: number): number {
  let i = start;
  let depth = 0;
  while (i < slice.length) {
    const ch = slice[i];
    if (ch === '\\' && i + 1 < slice.length) {
      i += 2;
      continue;
    }
    if (ch === '`') {
      let ticks = 0;
      while (i + ticks < slice.length && slice[i + ticks] === '`') ticks++;
      let j = i + ticks;
      let closed = -1;
      while (j < slice.length) {
        if (slice[j] === '`') {
          let run = 0;
          while (j + run < slice.length && slice[j + run] === '`') run++;
          if (run === ticks) {
            closed = j + run;
            break;
          }
          j += run;
        } else {
          j++;
        }
      }
      i = closed >= 0 ? closed : i + ticks;
      continue;
    }
    if (ch === '[') {
      depth++;
      i++;
    } else if (ch === ']') {
      if (depth === 0) return i;
      depth--;
      i++;
    } else {
      i++;
    }
  }
  return -1;
}

function extractNodeDestination(
  node: Image | Link | Definition,
  source: string,
): ExtractedDestination | undefined {
  const start = node.position?.start.offset;
  const end = node.position?.end.offset;
  if (start === undefined || end === undefined || start < 0 || end > source.length || end <= start)
    return undefined;
  const slice = source.slice(start, end);
  if (node.type === 'definition') {
    if (!slice.startsWith('[')) return undefined;
    let i = 1;
    while (i < slice.length) {
      if (slice[i] === '\\' && i + 1 < slice.length) {
        i += 2;
        continue;
      }
      if (slice[i] === ']') break;
      i++;
    }
    if (i >= slice.length || slice[i + 1] !== ':') return undefined;
    return extractDestinationAt(slice, i + 2);
  }
  const openLen = node.type === 'image' ? 2 : 1;
  if (node.type === 'image' ? !slice.startsWith('![') : !slice.startsWith('[')) return undefined;
  const labelEnd = findLabelEnd(slice, openLen);
  if (labelEnd < 0 || slice[labelEnd + 1] !== '(') return undefined;
  return extractDestinationAt(slice, labelEnd + 2);
}

/**
 * Preserves literal backslashes in single-backslash Windows paths inside
 * Markdown image, link, and link-definition destinations.
 */
export const remarkWindowsPaths: Plugin<[], Root> = () => (tree, file) => {
  const source = typeof file.value === 'string' ? file.value : undefined;
  if (!source) return;
  visit(tree, (node) => {
    if (node.type !== 'image' && node.type !== 'link' && node.type !== 'definition') return;
    const dest = extractNodeDestination(node, source);
    if (!dest || !SINGLE_BACKSLASH_WINDOWS_PATH.test(dest.raw)) return;
    if (dest.raw.replace(COMMONMARK_ESCAPE, '$1') !== node.url) return;
    node.url = dest.angled
      ? dest.raw.replace(/\\([<>])/g, '$1')
      : dest.raw.replace(/\\([()])/g, '$1');
  });
};
