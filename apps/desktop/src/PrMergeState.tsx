import { Fragment, useId } from 'react';
import { ThreadTooltip } from './ThreadTooltip';
import { prCheckPreview, prMergeTokens } from './prMergeTokens';
import { openUrl } from '@tauri-apps/plugin-opener';
import type { PullRequest } from './types';

export function PrMergeState({ pr, fail }: { pr: PullRequest; fail(error: unknown): void }) {
  const prefix = useId();
  const tokens = prMergeTokens(pr);
  const checksUrl = `${pr.url}/checks`;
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
            {token.checks ? (
              <a
                className={`pr-status-token ${token.kind}`}
                href={checksUrl}
                aria-describedby={hasTooltip ? tooltipId : undefined}
                onClick={(event) => {
                  event.preventDefault();
                  void openUrl(checksUrl).catch(fail);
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
                {preview.checks.map((check, index) => (
                  <a
                    className="pr-check-link"
                    key={`${check.name}:${index}`}
                    href={check.link || checksUrl}
                    onClick={(event) => {
                      event.preventDefault();
                      void openUrl(check.link || checksUrl).catch(fail);
                    }}
                  >
                    {check.name}
                  </a>
                ))}
                {preview.more && <div>{preview.more}</div>}
              </ThreadTooltip>
            )}
          </Fragment>
        );
      })}
    </div>
  );
}
