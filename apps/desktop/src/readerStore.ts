import { useSyncExternalStore } from 'react';
import type { PrContext } from './githubRepositories';

export const OPEN_READER_DOCUMENT = 'river-pilot-open-reader-document';

/** A long or structured transcript reply opened in the workspace Document Reader. */
export interface ReaderDocument {
  threadId: string;
  itemId: string;
  title: string;
  text: string;
  at?: string;
  /** Calling thread ID when this reply answered a peer request. */
  recipientId?: string;
  cwd?: string;
  /** The host the reply's workspace lives on; `null` for this machine. */
  host: string | null;
  repoUrl?: string;
  repositories?: readonly string[];
  prs?: PrContext;
  listed?: readonly string[];
}

const MAX_READER_DOCUMENTS = 32;
const documents = new Map<string, ReaderDocument>();
const listeners = new Set<() => void>();

export function readerKey(threadId: string, itemId: string): string {
  return `${threadId}:${itemId}`;
}

export function getReaderDocument(threadId: string, itemId: string): ReaderDocument | undefined {
  return documents.get(readerKey(threadId, itemId));
}

export function hasReaderDocument(threadId: string, itemId: string): boolean {
  return documents.has(readerKey(threadId, itemId));
}

export function setReaderDocument(document: ReaderDocument): void {
  const key = readerKey(document.threadId, document.itemId);
  documents.delete(key);
  documents.set(key, document);
  while (documents.size > MAX_READER_DOCUMENTS) {
    const oldest = documents.keys().next().value;
    if (oldest === undefined) break;
    documents.delete(oldest);
  }
  listeners.forEach((listener) => listener());
}

export function deleteReaderDocument(threadId: string, itemId: string): void {
  if (!documents.delete(readerKey(threadId, itemId))) return;
  listeners.forEach((listener) => listener());
}

/** Opens `document` in the workspace pane's Document Reader tab. */
export function openInReader(document: ReaderDocument): void {
  setReaderDocument(document);
  if (typeof window !== 'undefined') {
    window.dispatchEvent(
      new CustomEvent<ReaderDocument>(OPEN_READER_DOCUMENT, { detail: document }),
    );
  }
}

export function useReaderDocument(threadId: string, itemId: string): ReaderDocument | undefined {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    () => documents.get(readerKey(threadId, itemId)),
  );
}

/** Strips fenced code blocks so `# comments` or pipe characters inside code do not trigger document heuristics. */
function stripFencedCode(text: string): string {
  return text.replace(/^[ \t]*(`{3,}|~{3,})[^\r\n]*\r?\n[\s\S]*?^[ \t]*\1[ \t]*\r?$/gm, '');
}

/** Structural check for whether a reply warrants an "Open in Reader" action. */
export function shouldOfferReader(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  if (trimmed.length >= 600) return true;
  const prose = stripFencedCode(trimmed);
  if (/^#{1,3}\s+\S/m.test(prose)) return true;
  if (/^\|.+\|\s*\n\|[\s:|-]+\|/m.test(prose)) return true;
  return false;
}

/** Extracts a concise tab/header title from the first Markdown heading, or falls back cleanly. */
export function readerTitle(text: string, fallback: string): string {
  const match = /^#{1,3}\s+(.+)$/m.exec(stripFencedCode(text));
  if (match) {
    const cleaned = match[1]
      .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
      .replace(/[*_`~]/g, '')
      .replace(/\s+#+\s*$/, '')
      .replace(/\s+/g, ' ')
      .trim();
    if (cleaned) return cleaned.length > 64 ? `${cleaned.slice(0, 63).trimEnd()}…` : cleaned;
  }
  const cleanFallback = fallback.trim();
  return cleanFallback || 'Reply';
}
