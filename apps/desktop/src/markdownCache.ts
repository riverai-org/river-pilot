import type { Root, RootContent } from 'hast';
import type { PluggableList } from 'unified';
import remarkBreaks from 'remark-breaks';
import type { PrContext } from './githubRepositories';
import { remarkLocalTimes } from './localTimes';
import { createMarkdownParser, markdownPlugins, parseMarkdownTree } from './markdownTree';
import { remarkPlanIds } from './planIds';
import { remarkPrLinks } from './prLinks';

/** Maximum number of parsed chat Markdown HAST trees kept in the module LRU cache. */
export const MARKDOWN_CACHE_MAX_ENTRIES = 512;
/** Maximum estimated heap bytes retained by the chat Markdown HAST LRU cache. */
export const MARKDOWN_CACHE_MAX_BYTES = 8 * 1024 * 1024;
/** Largest single entry allowed into the cache so one huge message never flushes warm threads. */
export const MARKDOWN_CACHE_MAX_ENTRY_BYTES = 1 * 1024 * 1024;
/** Maximum number of compiled `remarkPrLinks` processors kept warm across active threads. */
export const PROCESSOR_CACHE_LIMIT = 128;

export interface MarkdownReferenceOptions {
  repoUrl?: string;
  repositories?: readonly string[];
  prs?: PrContext;
  listed?: readonly string[];
}

export interface ChatMarkdownParseOptions extends MarkdownReferenceOptions {
  breaks?: boolean;
}

export interface MarkdownCacheConfig {
  maxEntries?: number;
  maxBytes?: number;
  maxEntryBytes?: number;
  maxProcessors?: number;
}

export interface MarkdownCacheStats {
  entries: number;
  bytes: number;
  processors: number;
  hits: number;
  misses: number;
  processorBuilds: number;
}

/**
 * Fast conservative check for whether Markdown `text` contains any token `remarkPrLinks`
 * could link:
 * - PR/issue numbers (`#[1-9]\d*`, including `owner/repo#N` and `name #N`)
 * - Qualified commits (`owner/repo@<7-40 lowercase hex>`)
 * - Bare commit SHAs (7-40 lowercase hex with at least one digit and one a-f letter;
 *   underscores are allowed around the token because Markdown emphasis strips them)
 *
 * Messages without any of these produce an identical HAST tree regardless of `repoUrl`,
 * `repositories`, `prs`, or `listed`, so cold `useDetails` and repository-list arrivals
 * never invalidate or re-parse them.
 */
const REFERENCE_CANDIDATE =
  /#[1-9]|@[0-9a-f]{7}|(?<![\p{L}\p{N}/@:#\\.-])(?=[a-f]*\d)(?=\d*[a-f])[0-9a-f]{7,40}(?![\p{L}\p{N}/@#-]|\.[\p{L}\p{N}])/u;

export function mayContainGitHubReference(text: string): boolean {
  return REFERENCE_CANDIDATE.test(text);
}

const listSignatures = new WeakMap<readonly string[], string>();

function listSignature(list: readonly string[]): string {
  let signature = listSignatures.get(list);
  if (signature === undefined) {
    signature = JSON.stringify(list);
    listSignatures.set(list, signature);
  }
  return signature;
}

/**
 * Canonical, collision-free signature for the `remarkPrLinks` inputs. Distinguishes unknown PRs
 * (`undefined` / `{ known: false }`) from known empty PRs (`{ known: true, prs: [] }`) and
 * unread repository listings (`undefined`) from empty listings (`[]`).
 */
export function referenceSignature(options: MarkdownReferenceOptions): string {
  const { repoUrl, repositories, prs, listed } = options;
  if (!repoUrl) return '';
  const repoSig = repositories?.length ? listSignature(repositories) : '[]';
  const prsSig = prs?.known ? listSignature(prs.prs) : 'null';
  const listedSig = listed === undefined ? 'null' : listSignature(listed);
  return `${JSON.stringify(repoUrl)},${repoSig},${prsSig},${listedSig}`;
}

function estimatePropertyBytes(value: unknown): number {
  if (typeof value === 'string') return value.length * 2;
  if (Array.isArray(value)) {
    let total = 32;
    for (const item of value) total += estimatePropertyBytes(item);
    return total;
  }
  return 8;
}

function estimateNodeBytes(node: Root | RootContent): number {
  let bytes = 64;
  if ('position' in node && node.position) bytes += 96;
  if (node.type === 'text' || node.type === 'comment' || node.type === 'raw') {
    return bytes + node.value.length * 2;
  }
  if (node.type === 'element') {
    bytes += node.tagName.length * 2;
    if (node.properties) {
      for (const [k, v] of Object.entries(node.properties)) {
        bytes += k.length * 2 + estimatePropertyBytes(v);
      }
    }
    for (const child of node.children) bytes += estimateNodeBytes(child);
    return bytes;
  }
  if (node.type === 'root') {
    for (const child of node.children) bytes += estimateNodeBytes(child);
    return bytes;
  }
  return bytes;
}

export function estimateHastEntryBytes(key: string, tree: Root): number {
  return 64 + key.length * 2 + estimateNodeBytes(tree);
}

const parseMessageMarkdownTree = createMarkdownParser([
  ...markdownPlugins,
  remarkBreaks,
  remarkPlanIds,
  remarkLocalTimes,
]);

interface CachedProcessor {
  id: number;
  parse: (text: string) => Root;
}

interface CachedTree {
  tree: Root;
  bytes: number;
}

export function createChatMarkdownCache({
  maxEntries = MARKDOWN_CACHE_MAX_ENTRIES,
  maxBytes = MARKDOWN_CACHE_MAX_BYTES,
  maxEntryBytes = Math.min(maxBytes, MARKDOWN_CACHE_MAX_ENTRY_BYTES),
  maxProcessors = PROCESSOR_CACHE_LIMIT,
}: MarkdownCacheConfig = {}) {
  const processors = new Map<string, CachedProcessor>();
  const trees = new Map<string, CachedTree>();
  let totalBytes = 0;
  let nextProcessorId = 2;
  let hits = 0;
  let misses = 0;
  let processorBuilds = 0;

  function resolveProcessor(
    breaks: boolean,
    options: MarkdownReferenceOptions,
  ): { id: number; parse: (text: string) => Root } {
    if (!options.repoUrl) {
      return {
        id: breaks ? 1 : 0,
        parse: breaks ? parseMessageMarkdownTree : parseMarkdownTree,
      };
    }
    const refSig = referenceSignature(options);
    const procKey = `${breaks ? '1' : '0'}\0${refSig}`;
    let entry = processors.get(procKey);
    if (entry) {
      processors.delete(procKey);
      processors.set(procKey, entry);
      return entry;
    }
    const plugins: PluggableList = [...markdownPlugins];
    if (breaks) plugins.push(remarkBreaks);
    plugins.push([
      remarkPrLinks,
      {
        repoUrl: options.repoUrl,
        repositories: options.repositories,
        prs: options.prs,
        listed: options.listed,
      },
    ]);
    // Local times split text nodes, so they follow the plugins that read source positions.
    plugins.push(remarkPlanIds, remarkLocalTimes);
    entry = {
      id: nextProcessorId++,
      parse: createMarkdownParser(plugins),
    };
    processorBuilds += 1;
    if (maxProcessors > 0) {
      processors.set(procKey, entry);
      if (processors.size > maxProcessors) {
        const oldestKey = processors.keys().next().value;
        if (oldestKey !== undefined) processors.delete(oldestKey);
      }
    }
    return entry;
  }

  function parse(text: string, options: ChatMarkdownParseOptions = {}): Root {
    const breaks = Boolean(options.breaks);
    const hasRefs = Boolean(options.repoUrl && mayContainGitHubReference(text));
    const processor = resolveProcessor(breaks, hasRefs ? options : {});
    const cacheKey = `${processor.id}:${text}`;
    const cached = trees.get(cacheKey);
    if (cached) {
      trees.delete(cacheKey);
      trees.set(cacheKey, cached);
      hits += 1;
      return cached.tree;
    }
    misses += 1;
    const tree = processor.parse(text);
    const bytes = estimateHastEntryBytes(cacheKey, tree);
    if (bytes <= maxEntryBytes && bytes <= maxBytes && maxEntries > 0) {
      trees.set(cacheKey, { tree, bytes });
      totalBytes += bytes;
      while (trees.size > maxEntries || totalBytes > maxBytes) {
        const oldestKey = trees.keys().next().value;
        if (oldestKey === undefined) break;
        const oldest = trees.get(oldestKey)!;
        trees.delete(oldestKey);
        totalBytes -= oldest.bytes;
      }
    }
    return tree;
  }

  function stats(): MarkdownCacheStats {
    return {
      entries: trees.size,
      bytes: totalBytes,
      processors: processors.size,
      hits,
      misses,
      processorBuilds,
    };
  }

  function clear() {
    trees.clear();
    processors.clear();
    totalBytes = 0;
    nextProcessorId = 2;
    hits = 0;
    misses = 0;
    processorBuilds = 0;
  }

  return { parse, stats, clear };
}

const defaultCache = createChatMarkdownCache();

export function parseChatMarkdown(text: string, options?: ChatMarkdownParseOptions): Root {
  return defaultCache.parse(text, options);
}

export function getMarkdownCacheStats(): MarkdownCacheStats {
  return defaultCache.stats();
}

export function resetMarkdownCacheForTest() {
  defaultCache.clear();
}
