import type { Skill } from './types';

/** Fallback row jump for PageUp / PageDown when the list has not laid out yet. */
export const COMPLETER_PAGE_SIZE = 8;

/** Case- and accent-insensitive comparison form. */
function fold(text: string): string {
  return text.normalize('NFD').replace(/\p{M}/gu, '').toLocaleLowerCase();
}

function hasWordPrefix(text: string, needle: string): boolean {
  let from = 0;
  while (from < text.length) {
    const idx = text.indexOf(needle, from);
    if (idx < 0) return false;
    if (idx === 0 || /[^\p{L}\p{N}]$/u.test(text.slice(0, idx))) return true;
    from = idx + 1;
  }
  return false;
}

/**
 * Skills matching `query`, ranked best first:
 * exact name, name prefix, name word/segment prefix, name substring,
 * description word prefix, then description substring.
 * Empty queries return all skills in their listed order; ties within a match
 * tier sort alphabetically by skill name.
 */
export function matchSkills(skills: readonly Skill[], query: string): Skill[] {
  const needle = fold(query.trim());
  if (!needle) return [...skills];
  const ranked = skills.flatMap((skill, index) => {
    const name = fold(skill.name);
    const description = fold(skill.description);
    const rank =
      name === needle
        ? 0
        : name.startsWith(needle)
          ? 1
          : hasWordPrefix(name, needle)
            ? 2
            : name.includes(needle)
              ? 3
              : hasWordPrefix(description, needle)
                ? 4
                : description.includes(needle)
                  ? 5
                  : -1;
    return rank < 0 ? [] : [{ skill, name, rank, index }];
  });
  ranked.sort((a, b) => a.rank - b.rank || a.name.localeCompare(b.name) || a.index - b.index);
  return ranked.map((entry) => entry.skill);
}

/** Status line for the composer skill completion list. */
export function skillCountLabel(matched: number, total: number, query: string): string {
  const unit = total === 1 ? 'skill' : 'skills';
  if (!query.trim()) return `${total} ${unit}`;
  return `${matched} of ${total} ${unit}`;
}

/** How many rows PageUp / PageDown moves in a scrollable completion list. */
export function completerPageStep(list: HTMLElement | null): number {
  if (!list || list.clientHeight <= 0) return COMPLETER_PAGE_SIZE;
  const row = list.querySelector<HTMLElement>('[role="option"]');
  const rowHeight = row?.offsetHeight ?? 0;
  if (rowHeight <= 0) return COMPLETER_PAGE_SIZE;
  return Math.max(1, Math.floor(list.clientHeight / rowHeight));
}
