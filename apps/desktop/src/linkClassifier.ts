import { getUrlScheme } from './extensions';
import { fileReference, type FileReference } from './fileReference';
import { planReference } from './planIds';
import { threadReference } from './threadMentions';

export type ClassifiedLink =
  | { kind: 'thread'; id: string }
  | { kind: 'plan'; reference: string }
  | { kind: 'river-pilot'; url: string }
  | { kind: 'warp'; id: string }
  | { kind: 'web'; url: string; protocol: 'http:' | 'https:' }
  | { kind: 'contact'; url: string; protocol: 'mailto:' | 'tel:' }
  | { kind: 'file'; reference: FileReference }
  | { kind: 'anchor'; hash: string }
  | { kind: 'unsupported'; href: string };

function escapeRegex(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

const DEFAULT_SCHEME = getUrlScheme();
const DEFAULT_APP_SCHEME_RE = new RegExp(`^${escapeRegex(DEFAULT_SCHEME)}:\\/\\/`, 'i');

/**
 * Classifies a Markdown or document link destination using strict, deterministic rules:
 * - In-app links (`thread:`, `plan:`, `brief:`, `artifact:`, `river-pilot://`, `warp:`)
 * - Explicit web schemes (`https://`, `http://`) and contact schemes (`mailto:`, `tel:`)
 * - File references (`file://`, relative/absolute/`~/` paths, `file:line`, `file#L12C4`)
 * - Same-page `#anchor`
 *
 * No TLD heuristics are applied to scheme-less destinations; following CommonMark/GFM,
 * web URLs must include an explicit scheme.
 */
export function classifyLink(
  href: string | undefined,
  scheme: string = DEFAULT_SCHEME,
): ClassifiedLink {
  if (!href) return { kind: 'unsupported', href: '' };
  if (href.startsWith('#')) return { kind: 'anchor', hash: href };

  const thread = threadReference(href);
  if (thread) return { kind: 'thread', id: thread };

  const plan = planReference(href);
  if (plan) return { kind: 'plan', reference: plan };

  const appSchemeRe =
    scheme === DEFAULT_SCHEME
      ? DEFAULT_APP_SCHEME_RE
      : new RegExp(`^${escapeRegex(scheme)}:\\/\\/`, 'i');
  if (appSchemeRe.test(href)) return { kind: 'river-pilot', url: href };

  const warp = /^warp:([^\s]+)$/i.exec(href);
  if (warp) return { kind: 'warp', id: warp[1] };

  if (/^https?:\/\//i.test(href)) {
    if (!URL.canParse(href)) return { kind: 'unsupported', href };
    const parsed = new URL(href);
    const protocol = parsed.protocol === 'http:' ? 'http:' : 'https:';
    return { kind: 'web', url: parsed.href, protocol };
  }

  if (/^(?:mailto|tel):/i.test(href)) {
    if (!URL.canParse(href)) return { kind: 'unsupported', href };
    const parsed = new URL(href);
    const protocol = parsed.protocol === 'tel:' ? 'tel:' : 'mailto:';
    return { kind: 'contact', url: parsed.href, protocol };
  }

  const file = fileReference(href);
  if (file) return { kind: 'file', reference: file };

  return { kind: 'unsupported', href };
}

/**
 * Formats a compact, domain-preserving label for a web URL in a hover tooltip
 * (e.g. `https://docs.rs/tokio/latest/tokio/task/` → `docs.rs/tokio/latest/tokio/task`).
 */
export function formatWebDestination(raw: string, maxLength = 54): string {
  try {
    const parsed = new URL(raw);
    const host = parsed.host;
    const tail = `${parsed.pathname === '/' ? '' : parsed.pathname}${parsed.search}${parsed.hash}`;
    const full = `${host}${tail}`;
    if (full.length <= maxLength) return full;
    if (host.length + 2 >= maxLength) return `${host}…`;
    const budget = maxLength - host.length - 1;
    return `${host}${tail.slice(0, budget)}…`;
  } catch {
    return raw.length > maxLength ? `${raw.slice(0, maxLength - 1)}…` : raw;
  }
}

function normalizeContactLabel(text: string, isMailto: boolean): string {
  const stripped = text.trim().replace(/^(?:mailto|tel):/i, '');
  if (!isMailto) return stripped;
  const queryAt = stripped.indexOf('?');
  const address = queryAt < 0 ? stripped : stripped.slice(0, queryAt);
  const query = queryAt < 0 ? '' : stripped.slice(queryAt);
  const at = address.lastIndexOf('@');
  if (at < 0) return stripped;
  return `${address.slice(0, at + 1)}${address.slice(at + 1).toLowerCase()}${query}`;
}

function normalizeDestinationLabel(text: string): string {
  const trimmed = text.trim();
  if (!trimmed) return '';
  if (/^mailto:/i.test(trimmed)) return normalizeContactLabel(trimmed, true);
  if (/^tel:/i.test(trimmed)) return normalizeContactLabel(trimmed, false);
  const stripped = trimmed.replace(/^https?:\/\//i, '');
  const splitAt = stripped.search(/[/?#]/);
  const host = (splitAt < 0 ? stripped : stripped.slice(0, splitAt)).toLowerCase();
  const rest = splitAt < 0 ? '' : stripped.slice(splitAt);
  return `${host}${rest}`.replace(/\/+$/, '');
}

/**
 * Whether showing `formattedDest` in a hover tooltip would simply repeat the link's visible text
 * (e.g. `www.example.com/guide` upgraded to `https://www.example.com/guide`, or differing only in
 * host casing, explicit `http(s)://`/`mailto:`/`tel:` prefix, or trailing `/`). Keeps the tooltip
 * destination visible whenever explicit schemes disagree (`http:` vs `https:`, `tel:` vs `mailto:`)
 * or when case-sensitive paths/query parameters differ.
 */
export function isRedundantWebDestination(
  visible: string,
  url: string,
  formattedDest: string,
): boolean {
  const trimmed = visible.trim();
  if (!trimmed) return false;
  const visibleScheme = /^(https?|mailto|tel):/i.exec(trimmed)?.[1].toLowerCase();
  const urlScheme = /^(https?|mailto|tel):/i.exec(url)?.[1].toLowerCase();
  if (visibleScheme && urlScheme && visibleScheme !== urlScheme) return false;

  if (urlScheme === 'mailto' || urlScheme === 'tel') {
    const isMailto = urlScheme === 'mailto';
    const normalizedVisible = normalizeContactLabel(trimmed, isMailto);
    if (!normalizedVisible) return false;
    return (
      normalizedVisible === normalizeContactLabel(url, isMailto) ||
      normalizedVisible === normalizeContactLabel(formattedDest, isMailto)
    );
  }

  const normalizedVisible = normalizeDestinationLabel(trimmed);
  if (!normalizedVisible) return false;
  if (normalizedVisible === normalizeDestinationLabel(url)) return true;
  if (normalizedVisible === normalizeDestinationLabel(formattedDest)) return true;
  return false;
}
