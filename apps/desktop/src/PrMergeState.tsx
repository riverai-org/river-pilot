import { Fragment, useId } from 'react';
import { openWebUrl, safeWebUrl } from './openLink';
import { ThreadTooltip } from './ThreadTooltip';
import { prCheckPreview, prMergeTokens } from './prMergeTokens';
import type { PullRequest } from './types';

function checksTabUrl(prUrl: string | undefined): string | undefined {
  if (!prUrl) return undefined;
  const parsed = new URL(prUrl);
  parsed.pathname = `${parsed.pathname.replace(/\/+$/, '')}/checks`;
  parsed.search = '';
  parsed.hash = '';
  return parsed.href;
}

export function PrMergeState({ pr, fail }: { pr: PullRequest; fail(error: unknown): void }) {
  const prefix = useId();
  const tokens = prMergeTokens(pr);
  const checksUrl = checksTabUrl(safeWebUrl(pr.url));
  if (!tokens.length) return null;
  return (
    <div className={`pr-merge-state ${pr.readyToMerge ? 'ready' : 'blocked'}`}>
      {tokens.map((token, index) => {
        const tooltipId = `${prefix}-${token.kind}`;
        const hasTooltip = Boolean(token.checks?.length || token.detail);
        const preview = prCheckPreview(token.checks ?? []);
        return (
          <Fragment key={token.kind}>
            {index > 0 && ' · '}
            {token.checks && checksUrl ? (
              <a
                className={`pr-status-token ${token.kind}`}
                href={checksUrl}
                rel="noopener noreferrer"
                title={hasTooltip ? undefined : checksUrl}
                aria-describedby={hasTooltip ? tooltipId : undefined}
                onClick={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  void openWebUrl(checksUrl).catch(fail);
                }}
              >
                {token.label}
              </a>
            ) : (
              <span
                className="pr-status-token"
                aria-describedby={hasTooltip ? tooltipId : undefined}
                tabIndex={hasTooltip ? 0 : undefined}
              >
                {token.label}
              </span>
            )}
            {hasTooltip && (
              <ThreadTooltip id={tooltipId}>
                <strong>{token.label}</strong>
                {token.detail}
                {preview.checks.map((check, index) => {
                  const targetUrl = safeWebUrl(check.link) ?? checksUrl;
                  return targetUrl ? (
                    <a
                      className="pr-check-link"
                      key={`${check.name}:${index}`}
                      href={targetUrl}
                      rel="noopener noreferrer"
                      title={targetUrl}
                      onClick={(event) => {
                        event.preventDefault();
                        event.stopPropagation();
                        void openWebUrl(targetUrl).catch(fail);
                      }}
                    >
                      {check.name}
                    </a>
                  ) : (
                    <span className="pr-check-link" key={`${check.name}:${index}`}>
                      {check.name}
                    </span>
                  );
                })}
                {preview.more && <div>{preview.more}</div>}
              </ThreadTooltip>
            )}
          </Fragment>
        );
      })}
    </div>
  );
}
