const MINUS = '\u2212';

function isNonNegativeInt(value: unknown): value is number {
  return typeof value === 'number' && Number.isSafeInteger(value) && value >= 0;
}

/** Compact count for dense list rows: exact below 1,000, one-decimal k/M above. */
export function formatCompactCount(value: number): string {
  const n = Math.trunc(value);
  if (n < 1_000) return String(n);
  if (n < 99_950) {
    return `${(Math.round(n / 100) / 10).toFixed(1).replace(/\.0$/, '')}k`;
  }
  if (n < 999_500) {
    return `${Math.round(n / 1_000)}k`;
  }
  return `${(Math.round(n / 100_000) / 10).toFixed(1).replace(/\.0$/, '')}M`;
}

/** Accessible full description used for both native tooltip (`title`) and `aria-label`. */
export function diffstatLabel(additions: number, deletions: number, changedFiles?: number): string {
  const addText = `${additions.toLocaleString()} ${additions === 1 ? 'addition' : 'additions'}`;
  const delText = `${deletions.toLocaleString()} ${deletions === 1 ? 'deletion' : 'deletions'}`;
  if (isNonNegativeInt(changedFiles)) {
    const fileText = `${changedFiles.toLocaleString()} ${changedFiles === 1 ? 'file' : 'files'}`;
    if (additions === 0 && deletions === 0 && changedFiles > 0) {
      return `${addText}, ${delText} across ${fileText} (binary, rename, or mode changes)`;
    }
    return `${addText}, ${delText} across ${fileText}`;
  }
  return `${addText}, ${delText}`;
}

/** Whether a PR carries diffstat counts that render in the UI. */
export function hasPrDiffstat(pr?: {
  additions?: number;
  deletions?: number;
  changedFiles?: number;
}): boolean {
  if (!pr || !isNonNegativeInt(pr.additions) || !isNonNegativeInt(pr.deletions)) return false;
  if (pr.additions === 0 && pr.deletions === 0) {
    return isNonNegativeInt(pr.changedFiles) && pr.changedFiles > 0;
  }
  return true;
}

/**
 * Compact inline PR diffstat (`+123 −45`) in green/red monospace tabular figures.
 * Hides the zero side on pure-addition or pure-deletion PRs (matching the Changes tab),
 * shows muted `+0 −0` with file count for binary/rename-only PRs, and renders nothing
 * when diffstat fields are absent (older daemons / pre-upgrade cache).
 */
export function PrDiffstat({
  additions,
  deletions,
  changedFiles,
  compact = false,
  showFiles = false,
  shortFiles = false,
  className,
}: {
  additions?: number;
  deletions?: number;
  changedFiles?: number;
  compact?: boolean;
  showFiles?: boolean;
  shortFiles?: boolean;
  className?: string;
}) {
  if (!isNonNegativeInt(additions) || !isNonNegativeInt(deletions)) return null;
  const files = isNonNegativeInt(changedFiles) ? changedFiles : undefined;
  const isZeroDiff = additions === 0 && deletions === 0;
  if (isZeroDiff && (!files || files === 0)) return null;

  const fmt = compact ? formatCompactCount : (n: number) => n.toLocaleString();
  const label = diffstatLabel(additions, deletions, files);
  const showFileCount = (showFiles || isZeroDiff) && files !== undefined;

  return (
    <span
      role="img"
      className={className ? `pr-diffstat ${className}` : 'pr-diffstat'}
      title={label}
      aria-label={label}
    >
      {isZeroDiff ? (
        <>
          <span className="pr-diffstat-zero" aria-hidden="true">
            +0
          </span>
          <span className="pr-diffstat-zero" aria-hidden="true">
            {MINUS}0
          </span>
        </>
      ) : (
        <>
          {additions > 0 && (
            <span className="pr-diffstat-add" aria-hidden="true">
              +{fmt(additions)}
            </span>
          )}
          {deletions > 0 && (
            <span className="pr-diffstat-del" aria-hidden="true">
              {MINUS}
              {fmt(deletions)}
            </span>
          )}
        </>
      )}
      {showFileCount && (
        <span className="pr-diffstat-files" aria-hidden="true">
          {shortFiles
            ? `${formatCompactCount(files)}f`
            : `· ${files.toLocaleString()} ${files === 1 ? 'file' : 'files'}`}
        </span>
      )}
    </span>
  );
}
