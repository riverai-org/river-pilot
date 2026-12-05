import { Fzf, byLengthAsc, extendedMatch } from 'fzf';

export interface FileMatch {
  path: string;
  score: number;
  positions: number[];
}

export function fileSearch(paths: string[], limit = 100): (query: string) => FileMatch[] {
  const fzf = new Fzf(paths, { limit, match: extendedMatch, tiebreakers: [byLengthAsc] });
  return (query) =>
    fzf.find(query.trim()).map(({ item, score, positions }) => ({
      path: item,
      score,
      positions: [...positions].sort((a, b) => a - b),
    }));
}
