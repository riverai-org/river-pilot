import { describe, expect, it } from 'vitest';
import { fileSearch } from '../src/fileSearch';

const highlighted = ({ path, positions }: { path: string; positions: number[] }) =>
  positions.map((index) => path[index]).join('');

describe('fuzzy file search', () => {
  const paths = [
    'docs/file-editor.md',
    'src/FileEditor.tsx',
    'src/other.ts',
    '日本語/設定.json',
    'skills/chief-of-staff/getting-started.md',
    'getting_started.md',
    'Getting Started.md',
    'GETTING-STARTED',
    'docs/started/getting.txt',
    'docs/getting.md',
  ];
  const search = fileSearch(paths);
  const found = (query: string) => search(query).map(({ path }) => path);

  it('requires every space-separated term in any order across the whole path', () => {
    expect(found('getting started').sort()).toEqual([
      'GETTING-STARTED',
      'Getting Started.md',
      'docs/started/getting.txt',
      'getting_started.md',
      'skills/chief-of-staff/getting-started.md',
    ]);
    expect(found('started getting').sort()).toEqual(found('getting started').sort());
    expect(found('getting chief')).toEqual(['skills/chief-of-staff/getting-started.md']);
  });

  it('rejects paths missing a term', () => {
    expect(found('getting finished')).toEqual([]);
    expect(found('zzzzz')).toEqual([]);
  });

  it('matches fuzzy subsequences per term', () => {
    const [match] = search('fedt');
    expect(highlighted(match).toLowerCase()).toBe('fedt');
    expect(found('gtstd')).toContain('getting_started.md');
  });

  it('uses smart case', () => {
    expect(found('Getting')).toEqual(['Getting Started.md']);
    expect(found('GETTING')).toEqual(['GETTING-STARTED']);
    expect(found('getting')).toHaveLength(6);
  });

  it('prefers contiguous, boundary and shorter matches', () => {
    expect(found('getting started')[0]).toBe('GETTING-STARTED');
    const contiguous = fileSearch(['src/e_d_i_t_o_r.ts', 'docs/guides/the-editor.ts']);
    expect(contiguous('editor').map(({ path }) => path)[0]).toBe('docs/guides/the-editor.ts');
    const boundary = fileSearch(['src/bobcat.ts', 'src/bob_cat.ts']);
    expect(boundary('cat').map(({ path }) => path)[0]).toBe('src/bob_cat.ts');
    const shorter = fileSearch(['docs/guides/getting-started.md', 'getting-started.md']);
    expect(shorter('getting started').map(({ path }) => path)[0]).toBe('getting-started.md');
  });

  it('matches paths and multilingual filenames', () => {
    expect(found('src/fe')[0]).toBe('src/FileEditor.tsx');
    expect(found('設定')).toEqual(['日本語/設定.json']);
  });

  it('bounds results', () => {
    expect(fileSearch(paths, 2)('')).toHaveLength(2);
    expect(fileSearch(paths, 2)('e')).toHaveLength(2);
  });
});
