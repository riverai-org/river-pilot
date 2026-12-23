import { invoke } from '@tauri-apps/api/core';
import { message } from '@tauri-apps/plugin-dialog';
import type { MenuAction } from './ActionMenu';
import { briefFileHtml, briefHtmlSource, currentDocumentTheme, type BriefTheme } from './briefHtml';
import { fileHost, isHostOffline } from './hosts';
import { documentImage } from './imageReads';
import { loadedPlan, readPlan } from './planStore';
import { report } from './report';
import { saveFile } from './saveFile';
import { hideToast, keepToast, showToast } from './Toast';
import type { Artifact, PlanSummary, Thread } from './types';
import { workspacePath } from './workspace';

/** Longest title part of a download's file name, in UTF-8 bytes. */
const MAX_SLUG_BYTES = 80;

const utf8 = new TextEncoder();

/**
 * `title` as a file name part: lowercase letters, marks, and digits of any
 * script, with each run of anything else made one hyphen, cut at a whole
 * character to stay within `MAX_SLUG_BYTES`.
 */
export function briefSlug(title: string): string {
  const slug = title
    .normalize('NFC')
    .toLowerCase()
    .replace(/[^\p{L}\p{M}\p{N}]+/gu, '-')
    .replace(/^-+|-+$/g, '');
  let kept = '';
  let bytes = 0;
  for (const { segment } of new Intl.Segmenter(undefined, { granularity: 'grapheme' }).segment(
    slug,
  )) {
    bytes += utf8.encode(segment).length;
    if (bytes > MAX_SLUG_BYTES) break;
    kept += segment;
  }
  return kept.replace(/-+$/, '');
}

/** The local calendar date of `at` as `YYYY-MM-DD`, or `''` when `at` is not a time. */
function localDate(at: string): string {
  const date = new Date(at);
  if (Number.isNaN(date.getTime())) return '';
  const pad = (value: number) => String(value).padStart(2, '0');
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** The file name a brief downloads as: its date, then its title, such as `2026-12-17-weekly-report.md`. */
export function briefFileName(title: string, at: string, extension: 'md' | 'html' | 'pdf'): string {
  const name = [localDate(at), briefSlug(title)].filter(Boolean).join('-') || 'brief';
  return `${name}.${extension}`;
}

/**
 * What a brief saves as. A Markdown brief is its own Markdown. An HTML brief
 * is a static page that opens offline in any browser (`briefFileHtml`): its
 * markup and styles with the reader's base styles in `theme`, running no
 * script and loading nothing from outside the file.
 */
export async function briefFile(
  brief: Pick<Artifact, 'kind' | 'title' | 'at' | 'text' | 'html'>,
  theme: BriefTheme,
): Promise<{ name: string; content: string }> {
  const html = briefHtmlSource(brief);
  if (html !== undefined) {
    return {
      name: briefFileName(brief.title, brief.at, 'html'),
      content: await briefFileHtml(html, brief.title, theme),
    };
  }
  return { name: briefFileName(brief.title, brief.at, 'md'), content: brief.text };
}

/** Says `text` at `anchor` until `work` ends: a toast alone lasts only a moment. */
async function saying<T>(
  text: string,
  anchor: HTMLElement | null,
  work: () => Promise<T>,
): Promise<T> {
  const toast = showToast(text, anchor);
  const keep = setInterval(() => keepToast(toast), 1000);
  try {
    return await work();
  } finally {
    clearInterval(keep);
    hideToast(toast);
  }
}

/** `brief` with its body, read from its owner when only its summary is here. */
async function wholeBrief(
  brief: Artifact | PlanSummary,
  anchor: HTMLElement | null,
): Promise<Artifact> {
  const full =
    ('text' in brief ? brief : loadedPlan(brief)) ??
    (await saying('Loading…', anchor, () => readPlan(brief)));
  if (!full) throw new Error(`The brief “${brief.title}” no longer exists`);
  return full;
}

/**
 * Saves `brief` where the user chooses in the save dialog. When only its
 * summary is here and its body is not loaded, it reads the body from its
 * owner first, saying `Loading…` at `anchor` until the read ends. Confirms a
 * save with a toast at `anchor`; a cancelled dialog saves nothing and says
 * nothing.
 */
export async function downloadBrief(
  brief: Artifact | PlanSummary,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
): Promise<void> {
  try {
    const { name, content } = await briefFile(
      await wholeBrief(brief, anchor),
      currentDocumentTheme(),
    );
    if (await saveFile(name, content)) showToast('Saved', anchor);
  } catch (error) {
    fail(error);
  }
}

/** Where people print on Letter paper; everywhere else uses A4. */
const LETTER_REGIONS = new Set(['US', 'CA', 'MX', 'PH', 'CL', 'CO', 'VE', 'CR', 'GT', 'PA', 'PR']);

function paper(): 'letter' | 'a4' {
  // Not `Intl.Locale`: it throws on the `c` WebKitGTK reports where no language is set.
  const region = /[-_]([a-z]{2})\b/i.exec(navigator.language)?.[1].toUpperCase();
  return region && LETTER_REGIONS.has(region) ? 'letter' : 'a4';
}

/** The PDF of `brief`; `owner` is its thread, whose folder and computer its images are on. */
async function briefPdf(brief: Artifact, owner: Thread | undefined): Promise<Uint8Array> {
  // Loaded with the first export, to keep it off startup.
  const { briefPdfPage } = await import('./briefPdf');
  const host = fileHost(owner ?? brief) ?? null;
  const cwd = owner && workspacePath(owner);
  const page = await briefPdfPage(brief, async (src) => (await documentImage(src, cwd, host)).url);
  const pdf = await invoke<ArrayBuffer>('brief_pdf', new TextEncoder().encode(page), {
    headers: { 'x-paper': paper() },
  });
  return new Uint8Array(pdf);
}

/**
 * Saves `brief` as a PDF where the user chooses, as `downloadBrief` saves its
 * source. The user asked for a file and has none when this fails, so a
 * message says so and what to do; the error itself goes to `fail`.
 */
export async function downloadBriefPdf(
  brief: Artifact | PlanSummary,
  owner: Thread | undefined,
  anchor: HTMLElement | null,
  fail: (error: unknown) => void = report,
): Promise<void> {
  let made = false;
  try {
    const full = await wholeBrief(brief, anchor);
    const pdf = await saying('Making the PDF…', anchor, () => briefPdf(full, owner));
    made = true;
    if (await saveFile(briefFileName(full.title, full.at, 'pdf'), pdf)) showToast('Saved', anchor);
  } catch (error) {
    fail(error);
    const next = made
      ? 'It could not be written there. Choose another folder and try again.'
      : isHostOffline(fileHost(owner ?? brief) ?? null)
        ? 'The computer this brief is on is offline. Try again when it is back.'
        : 'Something went wrong while making it. Try again, or download the original file instead.';
    await message(next, { title: 'The PDF was not saved', kind: 'error' }).catch(fail);
  }
}

/** The ways to download `brief`, for a menu; each confirms at `anchor`. */
export function briefDownloads(
  brief: Artifact | PlanSummary,
  owner: Thread | undefined,
  anchor: HTMLElement | null,
  fail?: (error: unknown) => void,
): MenuAction[] {
  const loaded = 'text' in brief ? brief : loadedPlan(brief);
  const source = !loaded ? 'original file' : briefHtmlSource(loaded) ? 'HTML' : 'Markdown';
  return [
    { label: 'Download as PDF', run: () => void downloadBriefPdf(brief, owner, anchor, fail) },
    {
      label: `Download ${loaded ? 'as ' : ''}${source}`,
      run: () => void downloadBrief(brief, anchor, fail),
    },
  ];
}
