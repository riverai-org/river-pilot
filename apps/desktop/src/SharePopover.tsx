import { invoke } from '@tauri-apps/api/core';
import {
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from 'react';
import { createPortal } from 'react-dom';
import * as api from './api';
import { focusPopup } from './inputModality';
import {
  createArtifactShare,
  displayAudienceLabel,
  forgetRemovedProviderShares,
  isPrivateThread,
  PEER_ARTIFACT_SHARES_CAPABILITY,
  providerAudiences,
  refreshShareProviders,
  remoteHostDisplayName,
  requestShareOpen,
  revokeArtifactShare,
  setArtifactShareLiveSync,
  shareHostMode,
  shareTargetKey,
  updateArtifactShare,
  useAllArtifactShares,
  useArtifactShare,
  usePendingShare,
  useShareProviders,
  type ArtifactShare,
  type ShareAudienceKind,
  type ShareHostMode,
  type ShareProviderInfo,
  type ShareTargetKind,
} from './artifactShares';
import { copyText } from './clipboard';
import {
  DaemonCapabilities,
  OpenBrowserTab,
  OpenSettings,
  SharedClient,
  useDismiss,
} from './hooks';
import { hostEpoch, useHosts, type HostLink } from './hosts';
import { KeyConfig } from './keys';
import { openWebUrl, safeWebUrl } from './openLink';
import { errorText, reportUnscoped } from './report';
import {
  imageChoices,
  LeftOutImages,
  PersonalPaths,
  ShareImagePicker,
  useSharePreview,
} from './ShareImages';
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
  const sharedClient = useContext(SharedClient);
  const hubCapabilities = useContext(DaemonCapabilities);
  const hosts = useHosts();
  const hostMode = shareHostMode(host, hubCapabilities, hosts);
  const canForward = hostMode.kind === 'local' || hostMode.kind === 'remote_supported';
  const resolvedHost = hostMode.kind === 'local' ? host : hostMode.host;
  const epoch = hostMode.kind === 'remote_supported' ? hostEpoch(hostMode.host) : 0;
  const privateThread = isPrivateThread(threadFlags);
  const blocked = Boolean(threadFlags?.length) || Boolean(disabledReason);
  const openRequested = usePendingShare(shareTargetKey(targetKind, targetRef, cwd));
  const targetIdentity = `${resolvedHost ?? ''}:${threadId ?? ''}:${targetKind}:${targetRef}:${cwd ?? ''}`;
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
    error: shareError,
    liveSyncPending,
    refresh: refreshShare,
  } = useArtifactShare({
    host: resolvedHost,
    threadId,
    targetKind,
    targetRef,
    resolvedTargetRef,
    cwd,
    epoch,
    enabled: !sharedClient && canForward && !blocked,
  });

  const close = useCallback((restoreFocus = true) => {
    setOpenPortal(null);
    if (restoreFocus) triggerRef.current?.focus({ preventScroll: true });
  }, []);

  useEffect(() => {
    if (!openRequested) return;
    const button = triggerRef.current;
    if (button?.closest('[hidden]')) return;
    requestShareOpen(null);
    if (
      sharedClient ||
      blocked ||
      !canForward ||
      !button ||
      button.closest('.app[data-right="hidden"]')
    )
      return;
    setOpenPortal(
      (current) => current ?? button.closest('dialog[open], .modal-backdrop') ?? document.body,
    );
  }, [blocked, canForward, openRequested, sharedClient]);

  if (sharedClient) return null;

  if (blocked) {
    const className = buttonClassName
      ? `${buttonClassName} share-trigger-button`
      : 'share-trigger-button';
    return (
      <span className="share-trigger-group">
        <button
          ref={triggerRef}
          type="button"
          className={className}
          disabled
          data-share-disabled={privateThread ? 'private' : 'unavailable'}
          aria-label="Share"
          title={
            privateThread
              ? 'Private threads cannot be shared'
              : (disabledReason ?? 'Restricted threads cannot be shared')
          }
        >
          <ShareIcon />
          <span>Share</span>
        </button>
      </span>
    );
  }

  const isActive = canForward && activeShare?.state === 'active';
  const isPendingPublish = canForward && activeShare?.state === 'pending_publish';
  const isPendingRevoke = canForward && activeShare?.state === 'pending_revoke';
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
        ? 'Shared (Live sync on) — copy or manage'
        : isActive
          ? 'Shared link — copy or manage'
          : `Share ${targetKind} link`;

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
        <span>Share</span>
      </button>
      {openPortal && (
        <SharePopover
          anchorRef={triggerRef}
          livePillRef={livePillRef}
          portalTarget={openPortal}
          host={resolvedHost}
          hostMode={hostMode}
          hostEpoch={epoch}
          threadId={threadId}
          targetKind={targetKind}
          targetRef={targetRef}
          cwd={cwd}
          title={title}
          activeShare={canForward ? activeShare : undefined}
          shareLoaded={canForward ? shareLoaded : true}
          shareLoading={canForward ? shareLoading : false}
          shareError={canForward ? shareError : ''}
          liveSyncPending={liveSyncPending}
          onRefreshShare={canForward ? refreshShare : undefined}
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
  hostMode?: ShareHostMode;
  hostEpoch?: number;
  remoteHost?: boolean;
  threadId?: string;
  targetKind: ShareTargetKind;
  targetRef: string;
  cwd?: string;
  title: string;
  activeShare: ArtifactShare | undefined;
  shareLoaded: boolean;
  shareLoading: boolean;
  shareError?: string;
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
  hostMode,
  hostEpoch = 0,
  remoteHost,
  threadId,
  targetKind,
  targetRef,
  cwd,
  title,
  activeShare,
  shareLoaded,
  shareLoading,
  shareError = '',
  liveSyncPending = false,
  onRefreshShare,
  onClose,
  onOpenSettings,
}: SharePopoverProps) {
  const popoverRef = useRef<HTMLDivElement>(null);
  const config = useContext(KeyConfig);
  const hubCapabilities = useContext(DaemonCapabilities);
  const hosts = useHosts();
  const contextOpenSettings = useContext(OpenSettings);
  const openBrowserTab = useContext(OpenBrowserTab);
  const openSettings = onOpenSettings ?? contextOpenSettings;

  const resolvedMode: ShareHostMode =
    hostMode ??
    (remoteHost
      ? { kind: 'remote_legacy', host: host ?? '', name: remoteHostDisplayName(host) }
      : shareHostMode(host, hubCapabilities, hosts));
  const canForward = resolvedMode.kind === 'local' || resolvedMode.kind === 'remote_supported';
  const isRemoteSupported = resolvedMode.kind === 'remote_supported';
  const scopedHost = isRemoteSupported ? resolvedMode.host : host;
  const remoteHostName = resolvedMode.kind === 'local' ? '' : resolvedMode.name;

  const {
    providers,
    loaded: providersLoaded,
    loading: providersLoading,
    error: providersError,
  } = useShareProviders({ host: scopedHost, threadId, epoch: hostEpoch, enabled: canForward });

  // Refresh the target's share status on every popover open so snapshot edits
  // immediately surface "Update link" without waiting for an event.
  useEffect(() => {
    if (!canForward || !onRefreshShare) return;
    void onRefreshShare().catch((err) => reportUnscoped(err));
  }, [canForward, hostEpoch, onRefreshShare]);

  const [selectedProviderId, setSelectedProviderId] = useState<string | null>(null);
  const [selectedAudienceKind, setSelectedAudienceKind] = useState<ShareAudienceKind | null>(null);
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
    focusPopup(dialog, focusable);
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
  const effectiveAudiences = effectiveProvider ? providerAudiences(effectiveProvider) : [];
  const effectiveAudience =
    effectiveAudiences.find((a) => a.kind === selectedAudienceKind) ??
    effectiveAudiences.find((a) => a.kind === effectiveProvider?.audienceKind) ??
    effectiveAudiences[0];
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

  const isBehind =
    activeShare?.state === 'active' &&
    Boolean(activeShare.liveSync ? activeShare.liveSyncError : activeShare.localChanged);
  // One that failed to be made is none: what was picked for it is for the next try.
  const link = activeShare?.state === 'active' ? activeShare : undefined;
  const previewState = useSharePreview(
    canForward &&
      !coldLoading &&
      (activeShare ? activeShare.state === 'active' : effectiveProvider?.status.kind === 'ready'),
    {
      host: scopedHost,
      threadId,
      provider: activeShare?.provider ?? effectiveProvider?.id,
      targetKind,
      targetRef,
      cwd,
      title: activeShare?.title ?? title,
      shareId: link?.id,
    },
    link?.revision,
    activeShare &&
      JSON.stringify([activeShare.sha256, activeShare.localChanged, activeShare.liveSyncError]),
  );
  const {
    supported: previewSupported,
    preview,
    error: previewError,
    included,
    retry: retryPreview,
  } = previewState;
  const isChecking = previewSupported && !preview && !previewError;
  const paths = preview?.paths ?? [];
  const images = preview?.images ?? [];
  const newImages = images.filter((image) => image.isNew).length;
  const repicked = images.some((image) => image.picked !== included.has(image.sha256));
  const needsUpdate =
    activeShare?.state === 'active' &&
    (isBehind || newImages > 0 || repicked || Boolean(preview?.isBehind));
  const asks = needsUpdate && paths.length > 0;
  const canUpdate = !isRemoteSupported || previewSupported;

  const previewAlert = previewError && (
    <div className="share-update-row" role="alert">
      <span>{previewError}</span>
      <button type="button" onClick={retryPreview}>
        Try again
      </button>
    </div>
  );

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

  const handleOpenHostsSettings = () => {
    onClose(false);
    openSettings?.({ page: 'hosts' });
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
    const audienceKind = effectiveAudience?.kind ?? effectiveProvider.audienceKind;
    const audienceEmails =
      audienceKind === 'emails' && effectiveProvider.capabilities.supportsEmailAcl
        ? emailsDraft
            .split(/[,;\s]+/)
            .map((entry) => entry.trim())
            .filter(Boolean)
        : undefined;
    if (audienceKind === 'emails' && !audienceEmails?.length) {
      setError('Enter at least one recipient email address.');
      return;
    }
    setError('');
    setRevokedNotice(false);
    setCreating(true);
    const liveSync = effectiveProvider.capabilities.liveUpdates ? liveSyncDraft : false;
    void createArtifactShare({
      host: scopedHost,
      threadId,
      provider: effectiveProvider.id,
      targetKind,
      targetRef,
      cwd,
      title,
      liveSync,
      audienceKind,
      audienceEmails,
      confirmedPaths: paths,
      images: imageChoices(previewState),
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
        // The document may have changed since it was read.
        retryPreview();
      });
  };

  const handleUpdate = () => {
    if (!activeShare || activeShare.state !== 'active' || updating) return;
    setError('');
    setUpdating(true);
    void updateArtifactShare(activeShare, threadId, paths, imageChoices(previewState))
      .then(() => {
        if (mountedRef.current) setUpdating(false);
      })
      .catch((err: unknown) => {
        if (!mountedRef.current) return;
        setUpdating(false);
        setError(errorText(err));
        // The document may have changed since it was read.
        retryPreview();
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
    void refreshShareProviders(scopedHost, threadId ?? '').catch((err: unknown) => {
      if (mountedRef.current) setError(errorText(err));
    });
    if (onRefreshShare) {
      void onRefreshShare().catch((err: unknown) => {
        if (mountedRef.current) setError(errorText(err));
      });
    }
  };

  const isRevoking = activeShare?.state === 'pending_revoke';
  const isPublishing = activeShare?.state === 'pending_publish';
  const isBusyState = isRevoking || isPublishing;
  const showActiveLive = activeShare?.state === 'active' && activeShare.liveSync;
  const safeActiveUrl = activeShare ? safeWebUrl(activeShare.url) : undefined;
  const loadError =
    providersError && !providersLoaded
      ? providersError
      : shareError && !shareLoaded
        ? shareError
        : '';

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
          {!canForward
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

      {!canForward ? (
        <div className="share-setup-card">
          <p className="share-setup-hint">
            {resolvedMode.kind === 'remote_shared'
              ? "Sharing isn't available for shared computers."
              : resolvedMode.kind === 'remote_offline'
                ? `${remoteHostName} is offline. Reconnect it to share this.`
                : `Ask the agent on ${remoteHostName} to share this`}
          </p>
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

          {activeShare.state === 'active' && previewAlert}

          {activeShare.state === 'active' && images.length > 0 && (
            <details className="share-link-images" open={newImages > 0}>
              <summary>Images in this link</summary>
              <ShareImagePicker state={previewState} disabled={updating} isLink />
            </details>
          )}
          {activeShare.state === 'active' && <LeftOutImages images={preview?.leftOut ?? []} />}

          {asks && (
            <>
              <PersonalPaths paths={paths} />
              <div className="share-update-row">
                <span>The latest changes aren’t in this link yet.</span>
                <button type="button" disabled={updating} onClick={handleUpdate}>
                  {updating ? 'Updating…' : 'Update link anyway'}
                </button>
              </div>
            </>
          )}

          {!asks && needsUpdate && (newImages > 0 || !isBehind) && (
            <div className="share-update-row">
              <span>
                {newImages === 0 && repicked
                  ? 'The images you picked aren’t in this link yet.'
                  : newImages === 0
                    ? images.length > 0
                      ? 'The latest images aren’t in this link yet.'
                      : 'This link may be out of date.'
                    : newImages === 1
                      ? '1 image is new to this link. Look at it, then update the link.'
                      : `${newImages} images are new to this link. Look at them, then update the link.`}
              </span>
              <button type="button" disabled={updating} onClick={handleUpdate}>
                {updating ? 'Updating…' : 'Update link'}
              </button>
            </div>
          )}

          {!asks && isBehind && newImages === 0 && !previewError && activeShare.liveSync && (
            <div className="share-update-row share-paused-row" role="status">
              <span>
                {canUpdate
                  ? `Live sync paused: ${activeShare.liveSyncError}`
                  : `Live sync paused on ${remoteHostName}: ${activeShare.liveSyncError}. Ask the agent on ${remoteHostName} to retry sync.`}
              </span>
              {canUpdate && (
                <button type="button" disabled={updating || isChecking} onClick={handleUpdate}>
                  {updating ? 'Retrying…' : isChecking ? 'Checking document…' : 'Retry sync'}
                </button>
              )}
            </div>
          )}

          {!asks && isBehind && newImages === 0 && !previewError && !activeShare.liveSync && (
            <div className="share-update-row">
              <span>
                {!isRemoteSupported
                  ? 'Local changes aren’t in this link yet.'
                  : canUpdate
                    ? `Changes on ${remoteHostName} aren’t in this link yet.`
                    : `Changes on ${remoteHostName} aren’t in this link yet. Ask the agent on ${remoteHostName} to update this link.`}
              </span>
              {canUpdate && (
                <button type="button" disabled={updating || isChecking} onClick={handleUpdate}>
                  {updating ? 'Updating…' : isChecking ? 'Checking document…' : 'Update link'}
                </button>
              )}
            </div>
          )}

          {activeSupportsLiveUpdates &&
            (isRemoteSupported ? (
              !isBusyState && (
                <p className="share-status-note">
                  {activeShare.liveSync
                    ? `Live sync is on. Ask the agent on ${remoteHostName} to turn it off.`
                    : `Snapshot link. Ask the agent on ${remoteHostName} to turn live sync on.`}
                </p>
              )
            ) : (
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
            ))}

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
            {matchingProvider?.historyNote && (
              <p className="share-revoke-note">{matchingProvider.historyNote}</p>
            )}
            <p className="share-revoke-note">{matchingProvider?.revokeNote ?? REVOKE_NOTE}</p>
          </div>
        </>
      ) : loadError ? (
        <div className="share-setup-card">
          <p className="share-error" role="alert">
            {loadError}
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
              {isRemoteSupported
                ? `No sharing providers are configured on ${remoteHostName} yet. Configure a provider on ${remoteHostName} to share its artifacts.`
                : 'No sharing providers are configured yet. Configure a provider to share artifacts.'}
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
          {isRemoteSupported ? (
            <p className="share-status-note">Providers are configured on {remoteHostName}.</p>
          ) : (
            <div className="share-actions">
              <button type="button" onClick={handleOpenSettings}>
                Settings → Active Shares
              </button>
            </div>
          )}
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
                disabled={creating}
                onChange={(event) => {
                  setSelectedProviderId(event.target.value);
                  setSelectedAudienceKind(null);
                  setEmailsDraft('');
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
              {isRemoteSupported ? (
                <p className="share-status-note">Providers are configured on {remoteHostName}.</p>
              ) : (
                <div className="share-actions">
                  <button type="button" onClick={handleOpenSettings}>
                    Settings → Active Shares
                  </button>
                </div>
              )}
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
              {isRemoteSupported ? (
                <div className="share-setup-card">
                  <p className="share-setup-hint">
                    Sign {remoteHostName} in to {effectiveProvider.status.label} in Settings → Hosts
                    to share with {effectiveProvider.label}.
                  </p>
                  {openSettings && (
                    <div className="share-actions">
                      <button type="button" onClick={handleOpenHostsSettings}>
                        Settings → Hosts
                      </button>
                    </div>
                  )}
                </div>
              ) : (
                <>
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
            </>
          )}

          {effectiveProvider && effectiveProvider.status.kind === 'ready' && effectiveAudience && (
            <>
              <div className="share-meta-row">
                <span className="share-provider-name">{effectiveProvider.label}</span>
                <AudienceBadge
                  audienceKind={effectiveAudience.kind}
                  audienceLabel={effectiveAudience.label}
                />
              </div>
              {effectiveAudiences.length > 1 && (
                <label className="share-field">
                  <span>Audience</span>
                  <select
                    aria-label="Share audience"
                    value={effectiveAudience.kind}
                    disabled={creating}
                    onChange={(event) => {
                      setSelectedAudienceKind(event.target.value as ShareAudienceKind);
                      setError('');
                    }}
                  >
                    {effectiveAudiences.map((audience) => (
                      <option key={audience.kind} value={audience.kind}>
                        {displayAudienceLabel(audience.kind, audience.label)}
                      </option>
                    ))}
                  </select>
                </label>
              )}
              {effectiveAudience.kind === 'anyone_with_link' && (
                <p className="share-audience-note">
                  Anyone with the link can view this artifact without signing in.
                </p>
              )}

              {effectiveAudience.kind === 'emails' &&
                effectiveProvider.capabilities.supportsEmailAcl && (
                  <label className="share-field">
                    <span>Recipient emails</span>
                    <input
                      type="text"
                      placeholder="name@example.com, …"
                      value={emailsDraft}
                      disabled={creating}
                      onChange={(event) => {
                        setEmailsDraft(event.target.value);
                        if (error) setError('');
                      }}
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

              {!previewSupported ? (
                <p className="share-status-note">
                  {isRemoteSupported
                    ? `Images stored on ${remoteHostName} won’t show in the link. Update River Pilot here and there to see which ones.`
                    : 'Images stored on this computer won’t show in the link. Update River Pilot to see which ones.'}
                </p>
              ) : previewAlert ? (
                previewAlert
              ) : (
                <>
                  <ShareImagePicker state={previewState} disabled={creating} />
                  {previewState.included.size > 0 && effectiveProvider?.historyNote && (
                    <p className="share-revoke-note">{effectiveProvider.historyNote}</p>
                  )}
                  <LeftOutImages images={preview?.leftOut ?? []} />
                  <PersonalPaths paths={paths} />
                </>
              )}

              <div className="share-actions">
                <button
                  type="button"
                  className="primary"
                  disabled={creating || (previewSupported && !preview)}
                  onClick={handleCreate}
                >
                  {creating
                    ? 'Creating link…'
                    : isChecking
                      ? 'Checking document…'
                      : paths.length > 0
                        ? 'Create link anyway'
                        : 'Create link'}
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

interface ActiveShareRowActions {
  copyingId: string | null;
  copiedId: string | null;
  retryingId?: string | null;
  onCopy(share: ArtifactShare): void;
  onRetrySync?(share: ArtifactShare): void;
  onRevoke(share: ArtifactShare): void;
}

function HostSharesBody({
  shares,
  loaded,
  loading,
  error,
  loadingLabel,
  emptyLabel,
  listLabel,
  remoteComputerName,
  actions,
  onRetry,
  children,
}: {
  shares: readonly ArtifactShare[];
  loaded: boolean;
  loading: boolean;
  error: string;
  loadingLabel: string;
  emptyLabel: string;
  listLabel: string;
  remoteComputerName?: string;
  actions: ActiveShareRowActions;
  onRetry(): void;
  children?: ReactNode;
}) {
  const errorBanner = error ? (
    <div className="active-shares-host-error">
      <p className="share-error" role="alert">
        {remoteComputerName && shares.length === 0
          ? `Couldn't load shared links from ${remoteComputerName}: ${error}`
          : error}
      </p>
      <button type="button" onClick={onRetry}>
        Retry
      </button>
    </div>
  ) : null;
  const noteOf = (share: ArtifactShare) => share.revokeNote ?? REVOKE_NOTE;
  // Whose links each is about, unless it is about them all.
  const isOne = new Set(shares.map(noteOf)).size === 1;
  const revokeNotes = new Map(
    shares.map((share) => [isOne ? '' : share.providerLabel, noteOf(share)]),
  );
  if (!loaded && loading) {
    return (
      <div className="share-loading" role="status">
        <span className="share-spinner" aria-hidden="true" />
        <span>{loadingLabel}</span>
      </div>
    );
  }
  if (error && shares.length === 0) return errorBanner;
  if (shares.length === 0) return <p className="muted">{emptyLabel}</p>;
  return (
    <>
      <ul className="active-shares-list" aria-label={listLabel}>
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
                    <span>
                      {remoteComputerName
                        ? `Live sync paused: ${share.liveSyncError} — ask the agent on ${remoteComputerName} to retry sync.`
                        : `Live sync paused: ${share.liveSyncError}`}
                    </span>
                    {!remoteComputerName && actions.onRetrySync && (
                      <button
                        type="button"
                        disabled={actions.retryingId === share.id}
                        onClick={() => actions.onRetrySync?.(share)}
                      >
                        {actions.retryingId === share.id ? 'Retrying…' : 'Retry sync'}
                      </button>
                    )}
                  </div>
                )}
                {remoteComputerName && share.providerMissing && (
                  <p className="share-status-note">
                    Provider removed on {remoteComputerName} — forget its shares directly on{' '}
                    {remoteComputerName}.
                  </p>
                )}
              </div>
              <div className="active-share-actions">
                <button
                  type="button"
                  disabled={busy || !share.url || actions.copyingId === share.id}
                  onClick={() => actions.onCopy(share)}
                >
                  {actions.copyingId === share.id
                    ? 'Copying…'
                    : actions.copiedId === share.id
                      ? 'Copied'
                      : 'Copy link'}
                </button>
                <button
                  type="button"
                  className="share-revoke-button"
                  disabled={busy}
                  onClick={() => actions.onRevoke(share)}
                >
                  {revoking ? 'Revoking…' : 'Revoke'}
                </button>
              </div>
            </li>
          );
        })}
      </ul>
      {[...revokeNotes].map(([label, note]) => (
        <p key={label} className="share-revoke-note">
          {label && `${label}: `}
          {note}
        </p>
      ))}
      {errorBanner}
      {children}
    </>
  );
}

function RemoteHostActiveShares({
  link,
  hubCapabilities,
  actions,
}: {
  link: HostLink;
  hubCapabilities: readonly string[];
  actions: ActiveShareRowActions;
}) {
  const hosts = useHosts();
  const hostId = link.id ?? link.name ?? '';
  const mode = shareHostMode(hostId, hubCapabilities, hosts);
  const supported = mode.kind === 'remote_supported';
  const epoch = supported ? hostEpoch(mode.host) : 0;
  const computerName = mode.kind === 'local' ? link.name || hostId : mode.name;
  const { shares, loaded, loading, error, refresh } = useAllArtifactShares(
    supported,
    supported ? mode.host : undefined,
    epoch,
  );
  const localMissing = !hubCapabilities.includes(PEER_ARTIFACT_SHARES_CAPABILITY);

  return (
    <div className="active-shares-host-group" data-share-host={hostId}>
      <h4 className="active-shares-host-heading">{computerName}</h4>
      {mode.kind === 'remote_offline' ? (
        <p className="muted">Offline — unavailable until {computerName} reconnects.</p>
      ) : mode.kind === 'remote_legacy' ? (
        <p className="muted">
          {localMissing
            ? `Unavailable — update River Pilot on this computer to manage shared links on ${computerName}.`
            : `Unavailable — update River Pilot on ${computerName} to view and manage its shared links here.`}
        </p>
      ) : mode.kind === 'remote_shared' ? (
        <p className="muted">Sharing isn&apos;t available for shared computers.</p>
      ) : (
        <HostSharesBody
          shares={shares}
          loaded={loaded}
          loading={loading}
          error={error}
          loadingLabel={`Loading shared links on ${computerName}…`}
          emptyLabel={`No active shared links on ${computerName}.`}
          listLabel={`Active shares on ${computerName}`}
          remoteComputerName={computerName}
          actions={actions}
          onRetry={() => void refresh().catch(reportUnscoped)}
        />
      )}
    </div>
  );
}

/** Settings → Sharing → Active Shares section. */
export function ActiveSharesSettings({
  fail,
  hiddenProviderIds,
}: {
  fail(error: unknown): void;
  hiddenProviderIds?: ReadonlySet<string>;
}) {
  const config = useContext(KeyConfig);
  const hubCapabilities = useContext(DaemonCapabilities);
  const hosts = useHosts();
  const {
    shares,
    loaded,
    loading,
    error: localLoadError,
    refresh: refreshLocalShares,
  } = useAllArtifactShares(true);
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

  const personalPeers = useMemo(
    () =>
      hosts.hosts
        .filter((entry) => !entry.shared && !entry.daemon?.shared && entry.id !== hosts.self.id)
        .sort((a, b) => (a.name || a.id || '').localeCompare(b.name || b.id || '')),
    [hosts.hosts, hosts.self.id],
  );
  const localComputerName = hosts.self.name || 'This computer';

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

  const visibleProviders = hiddenProviderIds?.size
    ? providers.filter((provider) => !hiddenProviderIds.has(provider.id))
    : providers;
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
      {visibleProviders.length > 0 && (
        <div className="active-shares-providers">
          {visibleProviders.map((provider) => (
            <div
              key={provider.id}
              className="active-shares-provider-row"
              data-share-provider={provider.id}
            >
              <div className="active-shares-provider-info">
                <span className="share-setup-label">{provider.label}</span>
                <div className="active-share-meta">
                  {providerAudiences(provider).map((audience) => (
                    <AudienceBadge
                      key={audience.kind}
                      audienceKind={audience.kind}
                      audienceLabel={audience.label}
                    />
                  ))}
                </div>
                {provider.status.kind === 'unconfigured' && (
                  <p className="share-setup-hint">{provider.status.hint}</p>
                )}
                {provider.status.kind === 'sign_in_required' && (
                  <p className="share-setup-hint">
                    Sign in to share artifacts with {provider.label}.
                  </p>
                )}
              </div>
              {provider.status.kind === 'ready' && <span className="share-status-note">Ready</span>}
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

      <div className="active-shares-host-group" data-share-host={hosts.self.id || 'local'}>
        {personalPeers.length > 0 && (
          <h4 className="active-shares-host-heading">{localComputerName}</h4>
        )}
        <HostSharesBody
          shares={shares}
          loaded={loaded}
          loading={loading}
          error={localLoadError}
          loadingLabel="Loading active shares…"
          emptyLabel="No active shared links. Use Share on any brief, plan, or file to create one."
          listLabel="Active shares"
          actions={{
            copyingId,
            copiedId,
            retryingId,
            onCopy: handleCopy,
            onRetrySync: handleRetrySync,
            onRevoke: handleRevoke,
          }}
          onRetry={() => void refreshLocalShares().catch(reportUnscoped)}
        >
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
        </HostSharesBody>
      </div>

      {personalPeers.map((link, index) => (
        <RemoteHostActiveShares
          key={link.id || link.name || String(index)}
          link={link}
          hubCapabilities={hubCapabilities}
          actions={{ copyingId, copiedId, onCopy: handleCopy, onRevoke: handleRevoke }}
        />
      ))}

      {error && (
        <p className="share-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
