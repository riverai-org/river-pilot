// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { diffstatLabel, formatCompactCount, hasPrDiffstat, PrDiffstat } from '../src/PrDiffstat';

describe('PrDiffstat', () => {
  let container: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  });

  it('formats compact counts cleanly across scale boundaries', () => {
    expect(formatCompactCount(0)).toBe('0');
    expect(formatCompactCount(2)).toBe('2');
    expect(formatCompactCount(999)).toBe('999');
    expect(formatCompactCount(1_000)).toBe('1k');
    expect(formatCompactCount(1_482)).toBe('1.5k');
    expect(formatCompactCount(2_000)).toBe('2k');
    expect(formatCompactCount(18_450)).toBe('18.5k');
    expect(formatCompactCount(42_810)).toBe('42.8k');
    expect(formatCompactCount(99_949)).toBe('99.9k');
    expect(formatCompactCount(99_950)).toBe('100k');
    expect(formatCompactCount(999_499)).toBe('999k');
    expect(formatCompactCount(999_500)).toBe('1M');
    expect(formatCompactCount(1_250_000)).toBe('1.3M');
  });

  it('builds singular/plural accessible labels including binary/rename diffs', () => {
    expect(diffstatLabel(1, 1, 1)).toBe('1 addition, 1 deletion across 1 file');
    expect(diffstatLabel(1_482, 319, 24)).toBe(
      `${(1_482).toLocaleString()} additions, 319 deletions across 24 files`,
    );
    expect(diffstatLabel(0, 0, 3)).toBe(
      '0 additions, 0 deletions across 3 files (binary, rename, or mode changes)',
    );
    expect(diffstatLabel(12, 4)).toBe('12 additions, 4 deletions');
  });

  it('renders nothing when diffstat counts are absent or empty with no changed files', async () => {
    expect(hasPrDiffstat(undefined)).toBe(false);
    expect(hasPrDiffstat({})).toBe(false);
    expect(hasPrDiffstat({ additions: 10 })).toBe(false);
    expect(hasPrDiffstat({ additions: 0, deletions: 0, changedFiles: 0 })).toBe(false);
    expect(hasPrDiffstat({ additions: -1, deletions: 5 })).toBe(false);

    await act(async () => {
      root.render(<PrDiffstat />);
    });
    expect(container.querySelector('.pr-diffstat')).toBeNull();

    await act(async () => {
      root.render(<PrDiffstat additions={0} deletions={0} changedFiles={0} />);
    });
    expect(container.querySelector('.pr-diffstat')).toBeNull();
  });

  it('renders mixed counts with compact row formatting and exact inspector formatting', async () => {
    await act(async () => {
      root.render(<PrDiffstat additions={1_482} deletions={319} changedFiles={24} compact />);
    });
    const row = container.querySelector('.pr-diffstat')!;
    expect(row.querySelector('.pr-diffstat-add')?.textContent).toBe('+1.5k');
    expect(row.querySelector('.pr-diffstat-del')?.textContent).toBe('\u2212319');
    expect(row.querySelector('.pr-diffstat-files')).toBeNull();
    expect(row.getAttribute('role')).toBe('img');
    expect(row.getAttribute('title')).toBe(
      `${(1_482).toLocaleString()} additions, 319 deletions across 24 files`,
    );
    expect(row.getAttribute('aria-label')).toBe(row.getAttribute('title'));
    for (const child of row.children) {
      expect(child.getAttribute('aria-hidden')).toBe('true');
    }

    await act(async () => {
      root.render(
        <PrDiffstat additions={42_810} deletions={18_450} changedFiles={186} showFiles />,
      );
    });
    const insp = container.querySelector('.pr-diffstat')!;
    expect(insp.querySelector('.pr-diffstat-add')?.textContent).toBe(
      `+${(42_810).toLocaleString()}`,
    );
    expect(insp.querySelector('.pr-diffstat-del')?.textContent).toBe(
      `\u2212${(18_450).toLocaleString()}`,
    );
    expect(insp.querySelector('.pr-diffstat-files')?.textContent).toBe('· 186 files');
  });

  it('hides the zero side on pure-addition and pure-deletion PRs', async () => {
    await act(async () => {
      root.render(<PrDiffstat additions={84} deletions={0} changedFiles={4} compact />);
    });
    const addOnly = container.querySelector('.pr-diffstat')!;
    expect(addOnly.querySelector('.pr-diffstat-add')?.textContent).toBe('+84');
    expect(addOnly.querySelector('.pr-diffstat-del')).toBeNull();
    expect(addOnly.querySelector('.pr-diffstat-zero')).toBeNull();
    expect(addOnly.getAttribute('aria-label')).toBe('84 additions, 0 deletions across 4 files');

    await act(async () => {
      root.render(<PrDiffstat additions={0} deletions={312} changedFiles={6} compact />);
    });
    const delOnly = container.querySelector('.pr-diffstat')!;
    expect(delOnly.querySelector('.pr-diffstat-add')).toBeNull();
    expect(delOnly.querySelector('.pr-diffstat-del')?.textContent).toBe('\u2212312');
    expect(delOnly.querySelector('.pr-diffstat-zero')).toBeNull();
  });

  it('shows muted +0 −0 with file count for binary or rename-only PRs', async () => {
    expect(hasPrDiffstat({ additions: 0, deletions: 0, changedFiles: 3 })).toBe(true);

    await act(async () => {
      root.render(<PrDiffstat additions={0} deletions={0} changedFiles={3} compact shortFiles />);
    });
    const row = container.querySelector('.pr-diffstat')!;
    const zeros = [...row.querySelectorAll('.pr-diffstat-zero')].map((el) => el.textContent);
    expect(zeros).toEqual(['+0', '\u22120']);
    expect(row.querySelector('.pr-diffstat-files')?.textContent).toBe('3f');
    expect(row.getAttribute('title')).toContain('binary, rename, or mode changes');

    await act(async () => {
      root.render(<PrDiffstat additions={0} deletions={0} changedFiles={1} showFiles />);
    });
    const insp = container.querySelector('.pr-diffstat')!;
    expect(insp.querySelector('.pr-diffstat-files')?.textContent).toBe('· 1 file');
  });
});
