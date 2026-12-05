export type UpdatePhase = 'idle' | 'checking' | 'downloading' | 'staging' | 'ready' | 'installing';

export type UpdateChannel = 'release' | 'main';
export type InstalledChannel = UpdateChannel | 'dev';

/** The update channel a window tracks: its configured channel, else the installed build's. */
export function activeUpdateChannel(status: UpdateStatus | null | undefined): UpdateChannel {
  if (status?.channel) return status.channel;
  return status?.installedChannel === 'main' ? 'main' : 'release';
}

export type UpdateStatus = {
  currentBuildId: string;
  development: boolean;
  clientOnly?: boolean;
  /** Display name of a renamed side-by-side instance (e.g. `"River Pilot Test"`), omitted for the default app. */
  instanceName?: string;
  /** True when running as a renamed side-by-side instance with updates disabled. */
  renamedInstance?: boolean;
  installedChannel?: InstalledChannel;
  channel?: UpdateChannel;
  available: {
    buildId: string;
    notes: string | null;
    channel?: UpdateChannel;
    /** When the update was staged on this machine, in seconds since the epoch. */
    stagedAt?: number | null;
    /** An older build the user confirmed going back to. */
    back?: boolean;
  } | null;
  /**
   * The selected channel's build, older than this one, which checks leave
   * alone: River Pilot stays on this build until the channel has a newer one,
   * unless the user goes back to it.
   */
  behind?: { buildId: string } | null;
  phase: UpdatePhase;
  received: number;
  total: number | null;
  error: string | null;
  /**
   * What `error` is about: the channel check, the download or staging of a
   * build it found, a restart into a build, or something the installer
   * recorded, such as a build that did not start and was rolled back.
   */
  failed?: 'check' | 'download' | 'restart' | 'install' | null;
};

/** The staged build a restart is for, by channel and build id; none in a development or renamed build. */
export function stagedKey(status: UpdateStatus | null) {
  const staged = status?.development || status?.renamedInstance ? null : status?.available;
  return staged ? `${staged.channel ?? 'release'} ${staged.buildId}` : null;
}

/** Whether `status` has a check under way on the host: checking, downloading or staging. */
export function hostRunning(status: UpdateStatus | null) {
  return (
    status?.phase === 'checking' || status?.phase === 'downloading' || status?.phase === 'staging'
  );
}

/** What failed, as `UpdateStatus.failed` says, in the words the status bar and the update dialog use. */
export const failureTitles = {
  check: 'Update check failed',
  download: 'Update download failed',
  restart: 'Restart failed',
  install: 'Update did not install',
} as const;

export async function installReviewedUpdate(
  status: UpdateStatus,
  actions: {
    flush(): Promise<void>;
    install(buildId: string, channel: UpdateChannel): Promise<void>;
  },
  signal?: AbortSignal,
) {
  if (status.clientOnly) throw new Error('Client-only windows do not install updates.');
  if (status.renamedInstance)
    throw new Error('Updates are disabled on renamed side-by-side instances.');
  if (status.development || status.installedChannel === 'dev')
    throw new Error('Development builds do not install updates.');
  if (status.phase !== 'ready' || !status.available)
    throw new Error('The update is not ready to restart.');
  const { buildId, channel = 'release' } = status.available;
  if (channel !== (status.channel ?? 'release'))
    throw new Error('The update channel changed. Check for updates again.');
  signal?.throwIfAborted();
  let cancel: (() => void) | undefined;
  try {
    await Promise.race([
      new Promise<never>((_resolve, reject) => {
        cancel = () => reject(signal?.reason);
        signal?.addEventListener('abort', cancel, { once: true });
      }),
      actions.flush(),
    ]);
  } finally {
    if (cancel) signal?.removeEventListener('abort', cancel);
  }
  signal?.throwIfAborted();
  await actions.install(buildId, channel);
}
