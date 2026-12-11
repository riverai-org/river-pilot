import { invoke } from '@tauri-apps/api/core';
import {
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import * as api from './api';
import {
  createArtifactShare,
  displayAudienceLabel,
  forgetRemovedProviderShares,
  isPrivateThread,
  isRemoteShareHost,
  refreshShareProviders,
  remoteHostDisplayName,
  revokeArtifactShare,
  setArtifactShareLiveSync,
  updateArtifactShare,
  useAllArtifactShares,
  useArtifactShare,
  useShareProviders,
  type ArtifactShare,
  type ShareAudienceKind,
  type ShareProviderInfo,
  type ShareTargetKind,
} from './artifactShares';
import { copyText } from './clipboard';
import { OpenBrowserTab, OpenSettings, useDismiss } from './hooks';
import { KeyConfig } from './keys';
import { openWebUrl, safeWebUrl } from './openLink';
import { errorText, reportUnscoped } from './report';
import type { SettingTarget } from './settingsIndex';

const POPOVER_EDGE = 8;
const COPIED_RESET_MS = 2_000;
const REVOKE_NOTE = "Stops future access immediately; already-downloaded copies aren't affected.";
const PENDING_PUBLISH_NOTE = 'Publishing link…';
const PENDING_REVOKE_NOTE = 'Revoking… the link may stay reachable until this finishes.';
const FORGET_REMOVED_PROVIDER_WARNING =
  'Remote copies may still be online and must be deleted at the provider.';

async function beginProviderSignIn(
  account: string,
  configuredSignIns?: Readonly<Record<string, unknown>>,
): Promise<void> {
  if (!configuredSignIns?.[account]) {
    await api.backend('ensure_sign_in', { account });
  }
  await invoke('sign_in_begin', { account });
}

/** Visible pill shown whenever an artifact has an active live-synced share. */
export function LiveShareBadge({
  label = 'Live',
  title = 'Live sync is on — changes update the shared link automatically',
  onClick,
  buttonRef,
}: {
  label?: string;
  title?: string;
  onClick?(): void;
  buttonRef?: RefObject<HTMLButtonElement | null>;
}) {
  if (onClick) {
    return (
      <button
        ref={buttonRef}
        type="button"
        className="share-live-pill"
        data-live-share="true"
        title={title}
        aria-label="Live share active"
        onClick={onClick}
      >
        <span className="share-live-dot" aria-hidden="true" />
        <span>{label}</span>
      </button>
    );
  }
  return (
    <span className="share-live-pill" data-live-share="true" title={title}>
      <span className="share-live-dot" aria-hidden="true" />
      <span>{label}</span>
    </span>
  );
}

function AudienceBadge({
  audienceKind,
  audienceLabel,
  emails,
}: {
  audienceKind: ShareAudienceKind;
  audienceLabel: string;
  emails?: readonly string[];
}) {
  const warning = audienceKind === 'anyone_with_link';
  const text = displayAudienceLabel(audienceKind, audienceLabel);
  const title = emails && emails.length > 0 ? `${text}: ${emails.join(', ')}` : text;
  return (
    <span
      className={warning ? 'share-audience-badge share-audience-warning' : 'share-audience-badge'}
      data-audience={audienceKind}
      title={title}
    >
      {warning && (
        <svg viewBox="0 0 16 16" width="12" height="12" aria-hidden="true">
          <path
            d="M8 2.2 14 13H2L8 2.2Zm0 4v3.4m0 1.8h.01"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.4"
            strokeLinecap="round"
            strokeLinejoin="round"
          />
        </svg>
      )}
      <span>{text}</span>
    </span>
  );
}

function ShareIcon() {
  return (
    <svg viewBox="0 0 16 16" width="14" height="14" aria-hidden="true">
      <path
        d="M8 2.5v7M5.3 5.2 8 2.5l2.7 2.7M3.5 9.5v2.8a1.2 1.2 0 0 0 1.2 1.2h6.6a1.2 1.2 0 0 0 1.2-1.2V9.5"
        fill="none"
        stroke="currentColor"
        strokeWidth="1.4"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  );
}

function pickDefaultProvider(
  providers: readonly ShareProviderInfo[],
  selectedId: string | null,
): ShareProviderInfo | undefined {
  if (selectedId) {
    const chosen = providers.find((provider) => provider.id === selectedId);
    if (chosen) return chosen;
  }
  return (
    providers.find((provider) => provider.status.kind === 'ready') ??
    providers.find((provider) => provider.status.kind === 'sign_in_required') ??
    providers[0]
  );
}

export interface ShareTriggerProps {
  host?: string;
  threadId?: string;
  threadFlags?: readonly string[];
  /** When set, disables Share fail-closed with this tooltip and issues no sharing RPCs. */
  disabledReason?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  /** Resolved canonical path (for files) to match shares stored under normalized paths. */
  resolvedTargetRef?: string;
  cwd?: string;
  title: string;
  /** Optional class merged onto the Share icon button (e.g. `brief-bar-icon`). */
  buttonClassName?: string;
  /** Overrides `OpenSettings` context when navigating to Settings → Active Shares. */
  onOpenSettings?(target: SettingTarget): void;
}

/**
 * Action-bar Share trigger button plus visible `Live` indicator pill whenever the
 * artifact has an active live-synced share. Local host supports direct sharing;
 * linked remote hosts open a guidance popover pointing users to the remote agent.
 */
export function ShareTrigger({
  host,
  threadId,
  threadFlags,
  disabledReason,
  targetKind,
  targetRef,
  resolvedTargetRef,
  cwd,
  title,
  buttonClassName,
  onOpenSettings,
}: ShareTriggerProps) {
  const remoteHost = isRemoteShareHost(host);
  const privateThread = isPrivateThread(threadFlags);
  const blocked = privateThread || Boolean(disabledReason);
  const targetIdentity = `${host ?? ''}:${threadId ?? ''}:${targetKind}:${targetRef}:${cwd ?? ''}`;
  const [seenTarget, setSeenTarget] = useState(targetIdentity);
  const [openPortal, setOpenPortal] = useState<Element | null>(null);
  if (seenTarget !== targetIdentity) {
    setSeenTarget(targetIdentity);
    if (openPortal !== null) setOpenPortal(null);
  }
  const open = openPortal !== null;
  const triggerRef = useRef<HTMLButtonElement>(null);
  const livePillRef = useRef<HTMLButtonElement>(null);

  const {
    share: activeShare,
    loaded: shareLoaded,
    loading: shareLoading,
    liveSyncPending,
    refresh: refreshShare,
  } = useArtifactShare({
    host,
    threadId,
    targetKind,
    targetRef,
    resolvedTargetRef,
    cwd,
    enabled: !remoteHost && !blocked,
  });

  const close = useCallback((restoreFocus = true) => {
    setOpenPortal(null);
    if (restoreFocus) triggerRef.current?.focus({ preventScroll: true });
  }, []);

  if (blocked) {
    const className = buttonClassName
      ? `${buttonClassName} share-trigger-button`
      : 'share-trigger-button';
    return (
      <span className="share-trigger-group">
        <button
          type="button"
          className={className}
          disabled
          data-share-disabled={privateThread ? 'private' : 'unavailable'}
          aria-label="Share"
          title={privateThread ? 'Private threads cannot be shared' : disabledReason}
        >
          <ShareIcon />
        </button>
      </span>
    );
  }

  const isActive = !remoteHost && activeShare?.state === 'active';
  const isPendingPublish = !remoteHost && activeShare?.state === 'pending_publish';
  const isPendingRevoke = !remoteHost && activeShare?.state === 'pending_revoke';
  const isLive = isActive && activeShare.liveSync === true;
  const buttonClasses = [
    buttonClassName,
    'share-trigger-button',
    isActive || isPendingPublish || isPendingRevoke || open ? 'active' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const toggle = () => {
    if (openPortal) {
      close(true);
      return;
    }
    setOpenPortal(triggerRef.current?.closest('dialog[open], .modal-backdrop') ?? document.body);
  };

  const triggerTitle = isPendingRevoke
    ? 'Revoking shared link…'
    : isPendingPublish
      ? 'Publishing shared link…'
      : isLive
        ? 'Shared (Live sync on)'
        : isActive
          ? 'Shared link'
          : 'Share';

  return (
    <span className="share-trigger-group">
      {isLive && <LiveShareBadge buttonRef={livePillRef} onClick={toggle} />}
      <button
        ref={triggerRef}
        type="button"
        className={buttonClasses}
        aria-label="Share"
        aria-haspopup="dialog"
        aria-expanded={open}
        title={triggerTitle}
        onClick={toggle}
      >
        <ShareIcon />
      </button>
      {openPortal && (
        <SharePopover
          anchorRef={triggerRef}
          livePillRef={livePillRef}
          portalTarget={openPortal}
          host={host}
          remoteHost={remoteHost}
          threadId={threadId}
          targetKind={targetKind}
          targetRef={targetRef}
          cwd={cwd}
          title={title}
          activeShare={remoteHost ? undefined : activeShare}
          shareLoaded={remoteHost ? true : shareLoaded}
          shareLoading={remoteHost ? false : shareLoading}
          liveSyncPending={liveSyncPending}
          onRefreshShare={remoteHost ? undefined : refreshShare}
          onClose={close}
          onOpenSettings={onOpenSettings}
        />
      )}
    </span>
  );
}

export interface SharePopoverProps {
  anchorRef: RefObject<HTMLElement | null>;
  livePillRef?: RefObject<HTMLElement | null>;
  portalTarget?: Element;
  host?: string;
  remoteHost?: boolean;
  threadId?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  cwd?: string;
  title: string;
  activeShare: ArtifactShare | undefined;
  shareLoaded: boolean;
  shareLoading: boolean;
  liveSyncPending?: boolean;
  onRefreshShare?(): Promise<ArtifactShare[]>;
  onClose(restoreFocus?: boolean): void;
  onOpenSettings?(target: SettingTarget): void;
}

/** Popover for creating, copying, live-syncing, updating, and revoking an artifact share. */
export function SharePopover({
  anchorRef,
  livePillRef,
  portalTarget = document.body,
  host,
  remoteHost = isRemoteShareHost(host),
  threadId,
  targetKind,
  targetRef,
  cwd,
  title,
  activeShare,
  shareLoaded,
  shareLoading,
  liveSyncPending = false,
  onRefreshShare,
  onClose,
  onOpenSettings,
}: SharePopoverProps) {
  const popoverRef = useRef<HTMLDivElement>(null);
  const config = useContext(KeyConfig);
  const contextOpenSettings = useContext(OpenSettings);
  const openBrowserTab = useContext(OpenBrowserTab);
  const openSettings = onOpenSettings ?? contextOpenSettings;

  const {
    providers,
    loaded: providersLoaded,
    loading: providersLoading,
    error: providersError,
  } = useShareProviders({ host, threadId, enabled: !remoteHost });

  // Refresh the target's share status on every popover open so snapshot edits
  // immediately surface "Update link" without waiting for an event.
  useEffect(() => {
    if (remoteHost || !onRefreshShare) return;
    void onRefreshShare().catch((err) => reportUnscoped(err));
  }, [onRefreshShare, remoteHost]);

  const [selectedProviderId, setSelectedProviderId] = useState<string | null>(null);
  const [liveSyncDraft, setLiveSyncDraft] = useState(false);
  const [emailsDraft, setEmailsDraft] = useState('');
  const [creating, setCreating] = useState(false);
  const [updating, setUpdating] = useState(false);
  const [copying, setCopying] = useState(false);
  const [copied, setCopied] = useState(false);
  const [signingIn, setSigningIn] = useState(false);
  const [signInMessage, setSignInMessage] = useState('');
  const [revokedNotice, setRevokedNotice] = useState(false);
  const [error, setError] = useState('');

  const mountedRef = useRef(true);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const clearCopiedTimer = useCallback(() => {
    if (copiedTimerRef.current !== undefined) {
      clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = undefined;
    }
  }, []);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearCopiedTimer();
    };
  }, [clearCopiedTimer]);

  const dismiss = useCallback(() => onClose(true), [onClose]);
  const insideRefs = useMemo(
    () => (livePillRef ? [anchorRef, livePillRef, popoverRef] : [anchorRef, popoverRef]),
    [anchorRef, livePillRef],
  );
  useDismiss(true, insideRefs, dismiss);

  useEffect(() => {
    const dialog = popoverRef.current;
    if (!dialog) return;
    const focusable = dialog.querySelector<HTMLElement>(
      'button:not(:disabled), input:not(:disabled), select:not(:disabled), [tabindex]:not([tabindex="-1"])',
    );
    (focusable ?? dialog).focus({ preventScroll: true });
  }, []);

  useLayoutEffect(() => {
    const element = popoverRef.current;
    const anchor = anchorRef.current;
    if (!element || !anchor) return;
    const place = () => {
      const box = anchor.getBoundingClientRect();
      const { width, height } = element.getBoundingClientRect();
      const left = Math.max(
        POPOVER_EDGE,
        Math.min(box.right - width, window.innerWidth - width - POPOVER_EDGE),
      );
      const belowTop = box.bottom + 6;
      const top =
        belowTop + height <= window.innerHeight - POPOVER_EDGE
          ? belowTop
          : Math.max(POPOVER_EDGE, box.top - height - 6);
      element.style.left = `${left}px`;
      element.style.top = `${top}px`;
    };
    place();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(place);
    observer.observe(element);
    return () => observer.disconnect();
  }, [anchorRef]);

  const effectiveProvider = pickDefaultProvider(providers, selectedProviderId);
  const unconfiguredProviders = providers.filter(
    (provider) => provider.status.kind === 'unconfigured',
  );
  const allUnconfigured = providers.length > 0 && unconfiguredProviders.length === providers.length;
  const coldLoading =
    !activeShare && ((!providersLoaded && providersLoading) || (!shareLoaded && shareLoading));

  const matchingProvider = activeShare
    ? providers.find((provider) => provider.id === activeShare.provider)
    : undefined;
  const activeSupportsLiveUpdates = matchingProvider?.capabilities.liveUpdates ?? false;

  const copyLink = useCallback(
    (url: string) => {
      setError('');
      setCopying(true);
      clearCopiedTimer();
      void copyText(url)
        .then(() => {
          if (!mountedRef.current) return;
          setCopying(false);
          setCopied(true);
          copiedTimerRef.current = setTimeout(() => {
            if (mountedRef.current) setCopied(false);
          }, COPIED_RESET_MS);
        })
        .catch((err: unknown) => {
          if (!mountedRef.current) return;
          setCopying(false);
          setCopied(false);
          setError(errorText(err));
        });
    },
    [clearCopiedTimer],
  );

  const handleOpenLink = (url: string) => {
    const safe = safeWebUrl(url);
    if (!safe) return;
    const open = openBrowserTab ? () => openBrowserTab(safe) : () => openWebUrl(safe);
    void Promise.resolve(open()).catch((err: unknown) => {
      if (mountedRef.current) setError(errorText(err));
    });
  };

  const handleOpenSettings = () => {
    onClose(false);
    openSettings?.({ page: 'sharing', group: 'Active Shares' });
  };

  const handleSignIn = (account: string, label: string) => {
    if (signingIn) return;
    setError('');
    setSigningIn(true);
    setSignInMessage(`Finish signing in to ${label} in your browser…`);
    void beginProviderSignIn(account, config.signIns)
      .then(() => {
        if (mountedRef.current) setSigningIn(false);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setSigningIn(false);
        setSignInMessage('');
        setError(errorText(err));
      });
  };

  const handleCreate = () => {
    if (!effectiveProvider || effectiveProvider.status.kind !== 'ready' || creating) return;
    setError('');
    setRevokedNotice(false);
    setCreating(true);
    const audienceEmails =
      effectiveProvider.audienceKind === 'emails' && effectiveProvider.capabilities.supportsEmailAcl
        ? emailsDraft
            .split(/[,\s]+/)
            .map((entry) => entry.trim())
            .filter(Boolean)
        : undefined;
    const liveSync = effectiveProvider.capabilities.liveUpdates ? liveSyncDraft : false;
    void createArtifactShare({
      host,
      threadId,
      provider: effectiveProvider.id,
      targetKind,
      targetRef,
      cwd,
      title,
      liveSync,
      audienceKind: effectiveProvider.audienceKind,
      audienceEmails,
    })
      .then((created) => {
        if (!mountedRef.current) return;
        setCreating(false);
        copyLink(created.url);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setCreating(false);
        setError(errorText(err));
      });
  };

  const handleUpdate = () => {
    if (!activeShare || activeShare.state !== 'active' || updating) return;
    setError('');
    setUpdating(true);
    void updateArtifactShare(activeShare, threadId)
      .then(() => {
        if (mountedRef.current) setUpdating(false);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setUpdating(false);
        setError(errorText(err));
      });
  };

  const handleToggleLiveSync = (next: boolean) => {
    if (!activeShare || activeShare.state !== 'active' || liveSyncPending) return;
    setError('');
    void setArtifactShareLiveSync(activeShare, next, threadId).catch((err: unknown) => {
      if (mountedRef.current) setError(errorText(err));
    });
  };

  const handleRevoke = () => {
    if (!activeShare || activeShare.state !== 'active') return;
    setError('');
    void revokeArtifactShare(activeShare, threadId)
      .then((result) => {
        if (!mountedRef.current) return;
        if (result.state === 'revoked') {
          clearCopiedTimer();
          setCopied(false);
          setRevokedNotice(true);
        }
      })
      .catch((err: unknown) => {
        if (mountedRef.current) setError(errorText(err));
      });
  };

  const handleRetryProviders = () => {
    setError('');
    void refreshShareProviders(host, threadId ?? '').catch((err: unknown) => {
      if (mountedRef.current) setError(errorText(err));
    });
  };

  const isRevoking = activeShare?.state === 'pending_revoke';
  const isPublishing = activeShare?.state === 'pending_publish';
  const isBusyState = isRevoking || isPublishing;
  const showActiveLive = activeShare?.state === 'active' && activeShare.liveSync;
  const safeActiveUrl = activeShare ? safeWebUrl(activeShare.url) : undefined;
  const remoteHostName = remoteHost ? remoteHostDisplayName(host) : '';

  return createPortal(
    <div
      ref={popoverRef}
      className="share-popover"
      role="dialog"
      aria-label="Share artifact"
      tabIndex={-1}
    >
      <div className="share-popover-header">
        <h3 className="share-popover-title">
          {remoteHost
            ? 'Share'
            : isRevoking
              ? 'Revoking link'
              : isPublishing
                ? 'Publishing link'
                : activeShare
                  ? 'Shared link'
                  : 'Share'}
        </h3>
        {showActiveLive && <LiveShareBadge />}
      </div>

      {remoteHost ? (
        <div className="share-setup-card">
          <p className="share-setup-hint">Ask the agent on {remoteHostName} to share this</p>
        </div>
      ) : coldLoading ? (
        <div className="share-loading" role="status">
          <span className="share-spinner" aria-hidden="true" />
          <span>Checking sharing…</span>
        </div>
      ) : activeShare ? (
        <>
          <div className="share-meta-row">
            <span className="share-provider-name">
              {activeShare.providerLabel || activeShare.provider}
            </span>
            <AudienceBadge
              audienceKind={activeShare.audienceKind}
              audienceLabel={activeShare.audienceLabel}
              emails={activeShare.audienceEmails}
            />
          </div>

          {isPublishing && (
            <p className="share-status-note" role="status">
              {PENDING_PUBLISH_NOTE}
            </p>
          )}

          {isRevoking && (
            <p className="share-pending-revoke-note" role="status">
              {PENDING_REVOKE_NOTE}
            </p>
          )}

          <div className="share-url-row">
            <input
              type="text"
              className="share-url-input"
              readOnly
              aria-label="Share link"
              value={activeShare.url}
              onFocus={(event) => event.currentTarget.select()}
            />
            {safeActiveUrl && !isBusyState && (
              <button
                type="button"
                className="share-url-open"
                aria-label="Open shared link"
                title="Open shared link"
                onClick={() => handleOpenLink(activeShare.url)}
              >
                <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
                  <path
                    d="M9.5 2.5h4v4M13.3 2.7 7.8 8.2M12.5 8.8v3.7a1 1 0 0 1-1 1h-8a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1h3.7"
                    fill="none"
                    stroke="currentColor"
                    strokeWidth="1.4"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </button>
            )}
            <button
              type="button"
              className="primary"
              disabled={isBusyState || !activeShare.url || copying}
              onClick={() => copyLink(activeShare.url)}
            >
              {copying ? 'Copying…' : copied ? 'Copied' : 'Copy link'}
            </button>
          </div>

          {activeShare.state === 'active' && activeShare.liveSync && activeShare.liveSyncError && (
            <div className="share-update-row share-paused-row" role="status">
              <span>Live sync paused: {activeShare.liveSyncError}</span>
              <button type="button" disabled={updating} onClick={handleUpdate}>
                {updating ? 'Retrying…' : 'Retry sync'}
              </button>
            </div>
          )}

          {activeShare.state === 'active' && activeShare.localChanged && !activeShare.liveSync && (
            <div className="share-update-row">
              <span>Local changes aren’t in this link yet.</span>
              <button type="button" disabled={updating} onClick={handleUpdate}>
                {updating ? 'Updating…' : 'Update link'}
              </button>
            </div>
          )}

          {activeSupportsLiveUpdates && (
            <label className="share-toggle">
              <input
                type="checkbox"
                checked={!isBusyState && activeShare.liveSync}
                disabled={isBusyState || liveSyncPending}
                onChange={(event) => handleToggleLiveSync(event.target.checked)}
              />
              <span className="share-toggle-text">
                <span className="share-toggle-label">Live sync</span>
                <span className="share-toggle-hint">
                  {isRevoking
                    ? 'Disabled while revocation is in progress.'
                    : isPublishing
                      ? 'Available once publishing finishes.'
                      : activeShare.liveSync
                        ? 'Updates this link automatically as the artifact changes.'
                        : 'Snapshot — updates only when you click Update link.'}
                </span>
              </span>
            </label>
          )}

          <div className="share-revoke-section">
            <div className="share-revoke-row">
              <button
                type="button"
                className="share-revoke-button"
                disabled={isBusyState}
                onClick={handleRevoke}
              >
                {isRevoking ? 'Revoking…' : 'Revoke'}
              </button>
            </div>
            <p className="share-revoke-note">{REVOKE_NOTE}</p>
          </div>
        </>
      ) : providersError && !providersLoaded ? (
        <div className="share-setup-card">
          <p className="share-error" role="alert">
            {providersError}
          </p>
          <div className="share-actions">
            <button type="button" onClick={handleRetryProviders}>
              Retry
            </button>
          </div>
        </div>
      ) : providers.length === 0 || allUnconfigured ? (
        <div className="share-setup-card">
          {providers.length === 0 ? (
            <p className="share-setup-hint">
              No sharing providers are configured yet. Configure a provider to share artifacts.
            </p>
          ) : (
            <ul className="share-setup-list">
              {unconfiguredProviders.map((provider) => (
                <li key={provider.id} className="share-setup-item">
                  <span className="share-setup-label">{provider.label}</span>
                  <p className="share-setup-hint">
                    {provider.status.kind === 'unconfigured' ? provider.status.hint : ''}
                  </p>
                </li>
              ))}
            </ul>
          )}
          <div className="share-actions">
            <button type="button" onClick={handleOpenSettings}>
              Settings → Active Shares
            </button>
          </div>
        </div>
      ) : (
        <>
          {revokedNotice && (
            <p className="share-status-note" role="status">
              Link revoked.
            </p>
          )}

          {providers.length > 1 && effectiveProvider && (
            <label className="share-field">
              <span>Provider</span>
              <select
                aria-label="Share provider"
                value={effectiveProvider.id}
                onChange={(event) => {
                  setSelectedProviderId(event.target.value);
                  setError('');
                  setSignInMessage('');
                }}
              >
                {providers.map((provider) => (
                  <option key={provider.id} value={provider.id}>
                    {provider.label}
                  </option>
                ))}
              </select>
            </label>
          )}

          {effectiveProvider && effectiveProvider.status.kind === 'unconfigured' && (
            <div className="share-setup-card">
              <span className="share-setup-label">{effectiveProvider.label}</span>
              <p className="share-setup-hint">{effectiveProvider.status.hint}</p>
              <div className="share-actions">
                <button type="button" onClick={handleOpenSettings}>
                  Settings → Active Shares
                </button>
              </div>
            </div>
          )}

          {effectiveProvider && effectiveProvider.status.kind === 'sign_in_required' && (
            <>
              <div className="share-meta-row">
                <span className="share-provider-name">{effectiveProvider.label}</span>
                <AudienceBadge
                  audienceKind={effectiveProvider.audienceKind}
                  audienceLabel={effectiveProvider.audienceLabel}
                />
              </div>
              <div className="share-actions">
                <button
                  type="button"
                  className="primary"
                  disabled={signingIn}
                  onClick={() => {
                    if (effectiveProvider.status.kind === 'sign_in_required') {
                      handleSignIn(
                        effectiveProvider.status.account,
                        effectiveProvider.status.label,
                      );
                    }
                  }}
                >
                  {signingIn
                    ? `Opening ${effectiveProvider.status.label} sign-in…`
                    : `Sign in with ${effectiveProvider.status.label}`}
                </button>
              </div>
              {signInMessage && (
                <p className="share-status-note" role="status">
                  {signInMessage}
                </p>
              )}
            </>
          )}

          {effectiveProvider && effectiveProvider.status.kind === 'ready' && (
            <>
              <div className="share-meta-row">
                <span className="share-provider-name">{effectiveProvider.label}</span>
                <AudienceBadge
                  audienceKind={effectiveProvider.audienceKind}
                  audienceLabel={effectiveProvider.audienceLabel}
                />
              </div>
              {effectiveProvider.audienceKind === 'anyone_with_link' && (
                <p className="share-audience-note">
                  Anyone with the link can view this artifact without signing in.
                </p>
              )}

              {effectiveProvider.audienceKind === 'emails' &&
                effectiveProvider.capabilities.supportsEmailAcl && (
                  <label className="share-field">
                    <span>Recipient emails</span>
                    <input
                      type="text"
                      placeholder="name@example.com, …"
                      value={emailsDraft}
                      disabled={creating}
                      onChange={(event) => setEmailsDraft(event.target.value)}
                    />
                  </label>
                )}

              {effectiveProvider.capabilities.liveUpdates && (
                <label className="share-toggle">
                  <input
                    type="checkbox"
                    checked={liveSyncDraft}
                    disabled={creating}
                    onChange={(event) => setLiveSyncDraft(event.target.checked)}
                  />
                  <span className="share-toggle-text">
                    <span className="share-toggle-label">Live sync</span>
                    <span className="share-toggle-hint">
                      {liveSyncDraft
                        ? 'Updates the link automatically as this artifact changes.'
                        : 'Snapshot — shares this version only.'}
                    </span>
                  </span>
                </label>
              )}

              <div className="share-actions">
                <button
                  type="button"
                  className="primary"
                  disabled={creating}
                  onClick={handleCreate}
                >
                  {creating ? 'Creating link…' : 'Create link'}
                </button>
              </div>
            </>
          )}
        </>
      )}

      {error && (
        <p className="share-error" role="alert">
          {error}
        </p>
      )}
    </div>,
    portalTarget,
  );
}

/** Settings → Sharing → Active Shares section. */
export function ActiveSharesSettings({ fail }: { fail(error: unknown): void }) {
  const config = useContext(KeyConfig);
  const { shares, loaded, loading } = useAllArtifactShares(true);
  const { providers } = useShareProviders({ enabled: true });
  const [copyingId, setCopyingId] = useState<string | null>(null);
  const [copiedId, setCopiedId] = useState<string | null>(null);
  const [retryingId, setRetryingId] = useState<string | null>(null);
  const [signingInAccount, setSigningInAccount] = useState<string | null>(null);
  const [confirmingForget, setConfirmingForget] = useState(false);
  const [forgetting, setForgetting] = useState(false);
  const [error, setError] = useState('');
  const mountedRef = useRef(true);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);

  const clearCopiedTimer = useCallback(() => {
    if (copiedTimerRef.current !== undefined) {
      clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = undefined;
    }
  }, []);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      clearCopiedTimer();
    };
  }, [clearCopiedTimer]);

  const setupProviders = providers.filter((provider) => provider.status.kind !== 'ready');
  const removedProviderShares = shares.filter((share) => share.providerMissing === true);
  const removedProviderIds = [...new Set(removedProviderShares.map((share) => share.provider))];

  const handleConfirmForget = () => {
    if (forgetting || removedProviderIds.length === 0) return;
    setError('');
    setForgetting(true);
    void (async () => {
      for (const providerId of removedProviderIds) {
        await forgetRemovedProviderShares(providerId);
      }
    })()
      .then(() => {
        if (!mountedRef.current) return;
        setForgetting(false);
        setConfirmingForget(false);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setForgetting(false);
        setError(errorText(err));
        fail(err);
      });
  };

  const handleCopy = (share: ArtifactShare) => {
    if (share.state !== 'active') return;
    setError('');
    setCopyingId(share.id);
    clearCopiedTimer();
    void copyText(share.url)
      .then(() => {
        if (!mountedRef.current) return;
        setCopyingId(null);
        setCopiedId(share.id);
        copiedTimerRef.current = setTimeout(() => {
          if (mountedRef.current) setCopiedId(null);
        }, COPIED_RESET_MS);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        clearCopiedTimer();
        setCopyingId(null);
        setCopiedId(null);
        setError(errorText(err));
        fail(err);
      });
  };

  const handleRetrySync = (share: ArtifactShare) => {
    if (share.state !== 'active' || retryingId === share.id) return;
    setError('');
    setRetryingId(share.id);
    void updateArtifactShare(share)
      .then(() => {
        if (mountedRef.current) setRetryingId(null);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setRetryingId(null);
        setError(errorText(err));
        fail(err);
      });
  };

  const handleRevoke = (share: ArtifactShare) => {
    if (share.state !== 'active') return;
    setError('');
    void revokeArtifactShare(share).catch((err: unknown) => {
      if (mountedRef.current) setError(errorText(err));
      fail(err);
    });
  };

  const handleSignIn = (account: string) => {
    if (signingInAccount) return;
    setError('');
    setSigningInAccount(account);
    void beginProviderSignIn(account, config.signIns)
      .then(() => {
        if (mountedRef.current) setSigningInAccount(null);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setSigningInAccount(null);
        setError(errorText(err));
      });
  };

  return (
    <div className="active-shares-section" data-search="sharing shared links live sync revoke">
      {setupProviders.length > 0 && (
        <div className="active-shares-providers">
          {setupProviders.map((provider) => (
            <div key={provider.id} className="active-shares-provider-row">
              <div className="active-shares-provider-info">
                <span className="share-setup-label">{provider.label}</span>
                {provider.status.kind === 'unconfigured' && (
                  <p className="share-setup-hint">{provider.status.hint}</p>
                )}
                {provider.status.kind === 'sign_in_required' && (
                  <p className="share-setup-hint">
                    Sign in to share artifacts with {provider.label}.
                  </p>
                )}
              </div>
              {provider.status.kind === 'sign_in_required' && (
                <button
                  type="button"
                  disabled={signingInAccount === provider.status.account}
                  onClick={() => {
                    if (provider.status.kind === 'sign_in_required') {
                      handleSignIn(provider.status.account);
                    }
                  }}
                >
                  {signingInAccount === provider.status.account
                    ? 'Opening sign-in…'
                    : `Sign in with ${provider.status.label}`}
                </button>
              )}
            </div>
          ))}
        </div>
      )}

      {!loaded && loading ? (
        <div className="share-loading" role="status">
          <span className="share-spinner" aria-hidden="true" />
          <span>Loading active shares…</span>
        </div>
      ) : shares.length === 0 ? (
        <p className="muted">
          No active shared links. Use Share on any brief, plan, or file to create one.
        </p>
      ) : (
        <>
          <ul className="active-shares-list" aria-label="Active shares">
            {shares.map((share) => {
              const revoking = share.state === 'pending_revoke';
              const publishing = share.state === 'pending_publish';
              const busy = revoking || publishing;
              const isLive = share.state === 'active' && share.liveSync;
              return (
                <li
                  key={share.id}
                  className="active-share-row"
                  data-share-id={share.id}
                  data-share-state={share.state}
                >
                  <div className="active-share-main">
                    <div className="active-share-title-row">
                      <span className="active-share-title" title={share.title || share.targetRef}>
                        {share.title || share.targetRef}
                      </span>
                      {isLive && <LiveShareBadge />}
                    </div>
                    <div className="active-share-meta">
                      <span>{share.providerLabel || share.provider}</span>
                      <AudienceBadge
                        audienceKind={share.audienceKind}
                        audienceLabel={share.audienceLabel}
                        emails={share.audienceEmails}
                      />
                    </div>
                    {publishing && (
                      <p className="share-status-note" role="status">
                        {PENDING_PUBLISH_NOTE}
                      </p>
                    )}
                    {revoking && (
                      <p className="share-pending-revoke-note" role="status">
                        {PENDING_REVOKE_NOTE}
                      </p>
                    )}
                    {share.state === 'active' && share.liveSync && share.liveSyncError && (
                      <div className="share-update-row share-paused-row" role="status">
                        <span>Live sync paused: {share.liveSyncError}</span>
                        <button
                          type="button"
                          disabled={retryingId === share.id}
                          onClick={() => handleRetrySync(share)}
                        >
                          {retryingId === share.id ? 'Retrying…' : 'Retry sync'}
                        </button>
                      </div>
                    )}
                  </div>
                  <div className="active-share-actions">
                    <button
                      type="button"
                      disabled={busy || !share.url || copyingId === share.id}
                      onClick={() => handleCopy(share)}
                    >
                      {copyingId === share.id
                        ? 'Copying…'
                        : copiedId === share.id
                          ? 'Copied'
                          : 'Copy link'}
                    </button>
                    <button
                      type="button"
                      className="share-revoke-button"
                      disabled={busy}
                      onClick={() => handleRevoke(share)}
                    >
                      {revoking ? 'Revoking…' : 'Revoke'}
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>
          <p className="share-revoke-note">{REVOKE_NOTE}</p>
          {removedProviderShares.length > 0 && (
            <div className="active-shares-forget-box">
              {!confirmingForget ? (
                <button
                  type="button"
                  className="share-revoke-button"
                  onClick={() => {
                    setError('');
                    setConfirmingForget(true);
                  }}
                >
                  Forget shares from removed provider
                </button>
              ) : (
                <div
                  className="active-shares-forget-confirm"
                  role="alertdialog"
                  aria-label="Forget shares from removed provider"
                >
                  <p className="active-shares-forget-warning">{FORGET_REMOVED_PROVIDER_WARNING}</p>
                  <ul className="active-shares-forget-list">
                    {removedProviderShares.map((share) => (
                      <li key={share.id} className="active-shares-forget-item">
                        <span className="active-shares-forget-url">
                          {share.url || share.title || share.targetRef}
                        </span>
                        <AudienceBadge
                          audienceKind={share.audienceKind}
                          audienceLabel={share.audienceLabel}
                          emails={share.audienceEmails}
                        />
                      </li>
                    ))}
                  </ul>
                  <div className="active-shares-forget-actions">
                    <button
                      type="button"
                      disabled={forgetting}
                      onClick={() => setConfirmingForget(false)}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      className="share-revoke-button"
                      disabled={forgetting}
                      onClick={handleConfirmForget}
                    >
                      {forgetting ? 'Forgetting…' : 'Confirm forget'}
                    </button>
                  </div>
                </div>
              )}
            </div>
          )}
        </>
      )}

      {error && (
        <p className="share-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
