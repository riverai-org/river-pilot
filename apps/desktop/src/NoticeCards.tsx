import { act } from './api';
import { PageLink } from './PageLink';
import { SharingReview, SignInAgain } from './ProviderSharing';
import { ContinueWithWalletCta } from './ProviderWallet';
import { useProviderSharing } from './sharingOffers';
import type { Config, NeedsYouNotice } from './types';

/**
 * Needs-you cards for things only the user can do, each with its fix. A
 * provider's data sharing is asked in the model menu, where a model needs
 * it (`ModelSharingAsk`), not here.
 */
/** Where a card the app raised, rather than its daemon, has its id. */
const APP_NOTICE = 'app:';

/** A card the app raised (`river-pilot-app-notice`, `app_notices`). */
export interface AppRaised {
  title: string;
  text: string;
}

/** The card for what the app raised, under an id only the window holds. */
export function appNotice({ title, text }: AppRaised): NeedsYouNotice {
  return { id: `${APP_NOTICE}${title}`, title, text };
}

/** `shown` with a card for what the app raised; one card per title. */
export function addAppNotice(shown: NeedsYouNotice[], raised: AppRaised): NeedsYouNotice[] {
  if (shown.some((notice) => notice.title === raised.title)) return shown;
  return [...shown, appNotice(raised)];
}

/** The card for entries keybindings.toml could not apply, raised while any remain. */
export const SHORTCUTS_NOT_APPLIED = {
  title: 'Shortcuts not applied',
  text: 'Some entries in keybindings.toml were not applied, and those actions keep their defaults. Settings → Keyboard lists each one with its file and line.',
};

/**
 * The title of the card the daemon shows while its store's disk is nearly full, which is also
 * how the daemon knows the card (`NOTICE` in crates/core/src/low_disk.rs).
 */
export const LOW_DISK_NOTICE = 'Disk almost full';

/**
 * The cards. The setup wizard (`settingUp`) shows no disk-space card: a new user has nothing
 * of River Pilot's to free yet, and the card is there again once setup is over, for as long as the
 * daemon keeps it.
 */
export function NoticeCards({
  notices,
  fail,
  dismissApp,
  settingUp = false,
  openProviders,
  openHosts,
  checkUpdate,
  config,
}: {
  notices: NeedsYouNotice[];
  fail(error: unknown): void;
  /** Dismisses a card the app raised (`addAppNotice`), which only the window holds. */
  dismissApp?(id: string): void;
  settingUp?: boolean;
  /** Opens Settings → Providers from a notice whose fix is adding or switching providers. */
  openProviders?(): void;
  openHosts?(): void;
  /** Checks for a River Pilot update when the updater is available in this build. */
  checkUpdate?(): void;
  /** Current host config, used by overflow actions such as continuing with wallet credits. */
  config?: Config;
}) {
  // Keeps the providers' data sharing read while the window shows, for the
  // model menu to ask what a model needs and the refusals' fixes to show it.
  useProviderSharing();
  const shown = settingUp ? notices.filter((notice) => notice.title !== LOW_DISK_NOTICE) : notices;
  if (!shown.length) return null;
  return (
    <section className="notice-cards" aria-label="Needs you">
      {shown.map((notice) => (
        <article key={notice.id} className="notice-card" aria-label={notice.title}>
          <header className="notice-heading">
            <h2>{notice.title}</h2>
            <span aria-hidden="true">Needs you</span>
            <button
              type="button"
              title="Dismiss"
              aria-label={`Dismiss: ${notice.title}`}
              onClick={() => {
                if (notice.id.startsWith(APP_NOTICE)) dismissApp?.(notice.id);
                else void act({ action: 'dismiss_notice', notice: notice.id }).catch(fail);
              }}
            >
              ×
            </button>
          </header>
          <p>{notice.text}</p>
          {notice.url && !notice.urlLabel && (
            <p>
              <PageLink url={notice.url} />
            </p>
          )}
          <div className="notice-actions">
            {notice.overflowTarget?.threadId && (
              <ContinueWithWalletCta
                model={notice.overflowTarget.model}
                threadId={notice.overflowTarget.threadId}
                targetPreset={notice.overflowTarget.preset}
                config={config}
                openProviders={openProviders}
                fail={fail}
              />
            )}
            {notice.sharing && <SharingReview account={notice.sharing} />}
            {notice.signIn && <SignInAgain account={notice.signIn} />}
            {notice.openUpdate && checkUpdate && (
              <button
                type="button"
                className="primary"
                onClick={() => {
                  checkUpdate();
                }}
              >
                Check for updates
              </button>
            )}
            {notice.openHosts && openHosts && (
              <button type="button" className="primary" onClick={openHosts}>
                Open Hosts
              </button>
            )}
            {notice.openProviders && openProviders && (
              <button
                type="button"
                className={notice.overflowTarget?.threadId ? undefined : 'primary'}
                onClick={() => {
                  openProviders();
                }}
              >
                Open Providers
              </button>
            )}
            {notice.url && notice.urlLabel && <PageLink url={notice.url} label={notice.urlLabel} />}
          </div>
        </article>
      ))}
    </section>
  );
}
