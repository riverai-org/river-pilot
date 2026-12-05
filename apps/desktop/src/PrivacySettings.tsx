import { useState, type ReactNode } from 'react';
import { DeleteHistoryDialog } from './DeleteHistoryDialog';
import { SettingsGroup, SettingsMore } from './settingsSearch';
import type { SettingTarget } from './settingsIndex';
import { lookupInEffect, portMapped, relayHost } from './phoneText';
import type { ConnectionsConfig } from './types';

export const UPDATES_DISCLOSURE =
  'Soon after River Pilot starts and about every 15 minutes, it reads this project’s GitHub releases over HTTPS and downloads a new build, so GitHub sees your IP address and your app version (falling back to GH_TOKEN, GITHUB_TOKEN, or your gh sign-in only when GitHub won’t serve the release without one, such as for a private repository or when its anonymous limit is reached). Off, River Pilot checks only when you click Check for updates.';

/** Settings → Privacy. */
export function PrivacySettings({
  updates,
  selfUpdating,
  renamedInstance,
  configPath,
  archiveDirectory,
  archive,
  shared,
  check,
  deleteHistory,
  go,
  phones,
  phonesMoving,
}: {
  /** `updates.toml`; absent from an older daemon's config. */
  updates: { automatic: boolean } | undefined;
  /** This build installs updates itself (a signed release, not a source build). */
  selfUpdating: boolean;
  /** Display name of a renamed side-by-side instance where updates are disabled. */
  renamedInstance?: string;
  configPath: string;
  /** `archiveDirectory` from config.toml; empty for the data directory's own. */
  archiveDirectory: string;
  /** The archive folder's setting, among the data on this machine. */
  archive?: ReactNode;
  /** What signed-in providers offer to have shared with them, worded by each (`SharedWithProviders`). */
  shared?: ReactNode;
  /** A Settings checkbox for `path`, saved as it changes. */
  check(path: string[], current: boolean, label: string, badge?: string): ReactNode;
  /**
   * Deletes this computer's history ("Delete all local history"), or, for
   * `everything`, everything River Pilot keeps ("Full reset"); absent where this
   * host's River Pilot cannot. Rejects if it could not ask.
   */
  deleteHistory?: (scope: 'history' | 'everything') => Promise<unknown>;
  /** Opens another page or group of Settings. */
  go(target: SettingTarget): void;
  /**
   * `connections.toml`, as saved: which relay phones use while they are
   * allowed. Absent from a daemon from before Iroh, whose phones connect
   * straight to it.
   */
  phones?: ConnectionsConfig | null;
  /**
   * While the daemon has still to move phones from `wss://` to Iroh:
   * whether `phones.toml` lets them in meanwhile.
   */
  phonesMoving?: { on: boolean; address: string };
}) {
  const [deleting, setDeleting] = useState<'history' | 'everything'>();
  const configDirectory = configPath.replace(/\/[^/]*$/, '');
  const link = (label: string, target: SettingTarget) => (
    <button type="button" className="link" onClick={() => go(target)}>
      {label}
    </button>
  );
  return (
    <>
      {shared}
      <SettingsGroup title="Updates">
        {renamedInstance ? (
          <p className="muted">
            Updates are disabled on the renamed side-by-side instance “{renamedInstance}” so it
            cannot overwrite the main River Pilot installation.
          </p>
        ) : selfUpdating && updates ? (
          <>
            {check(['updates', 'automatic'], updates.automatic, 'Check for updates automatically')}
            <p className="muted">{UPDATES_DISCLOSURE}</p>
          </>
        ) : selfUpdating ? (
          <p className="muted">
            {UPDATES_DISCLOSURE} This host’s River Pilot daemon is too old to turn it off; update it
            first.
          </p>
        ) : (
          <p className="muted">
            This build of River Pilot does not update itself, so it checks for nothing.
          </p>
        )}
      </SettingsGroup>
      <SettingsGroup title="Where your data goes">
        <p className="muted">
          River Pilot sends your work only where you point it. The River Pilot window itself loads
          nothing from the internet.
        </p>
        <dl className="privacy-flows">
          <dt>{link('Providers', { page: 'endpoints', group: 'Providers' })}</dt>
          <dd>
            Each thread’s messages, the files you share with it and its tool output go to its
            model’s provider, under your key or sign-in. River Pilot also asks each provider you set
            up which models it serves, and checks that it answers.
          </dd>
          <dt>{link('Web search', { page: 'agent', group: 'Web search' })}</dt>
          <dd>
            Hosted search sends nothing beyond what the provider already receives; Serper gets
            search queries only when a Serper key is set.
          </dd>
          <dt>{link('Memory', { page: 'agent', group: 'Memory' })}</dt>
          <dd>
            When memory learns from conversations, it sends them to the memory thread’s model.
          </dd>
          <dt>{link('Hosts', { page: 'connections', group: 'Hosts' })}</dt>
          <dd>Threads on your other hosts are copied between them, over SSH.</dd>
          <dt>{link('Phones', { page: 'connections', group: 'Phones' })}</dt>
          <dd>{phonesFlow(phones, phonesMoving)}</dd>
          <dt>{link('Archive', { page: 'privacy', group: 'Data on this machine' })}</dt>
          <dd>
            A copy of every thread, which leaves this machine only if you point it at a synced
            folder.
          </dd>
          <dt>GitHub</dt>
          <dd>
            Pull requests that threads open or own are read and changed with your own gh sign-in.
          </dd>
        </dl>
      </SettingsGroup>
      <SettingsGroup title="Data on this machine">
        <p className="muted">
          Threads, their transcripts and tool output stay in River Pilot’s data directory until you
          delete them (a thread’s menu → Delete). Settings are in{' '}
          {configDirectory || 'its config folder'}.
        </p>
        {archive}
        <SettingsMore summary="What else River Pilot keeps here">
          <p className="muted">
            The sign-in sessions and Serper key River Pilot keeps are files in its data directory
            that only your user can read; GitHub sign-in is gh’s own. A provider key is an
            environment variable, a file you name, or an entry in config.toml, and River Pilot never
            shows it to windows, phones or other hosts.
          </p>
          <p className="muted">
            For phones, River Pilot keeps this computer’s connection key and the key older{' '}
            {'River Pilot'} apps check it by, files in its data directory that only your user can
            read, and for each phone you paired its public key and an id made from it, the name it
            gave, whether it is an iPhone or Android, the model, system and app version it reports,
            how and from what address it last connected, the public address it reports for itself,
            and when it paired and was last active. This list stays on this computer: it is never
            sent to linked hosts or anywhere else. Revoking a phone in Settings → Connections →
            Phones deletes its entry.
          </p>
          <p className="muted">The Analytics page keeps 32 days of model calls in memory.</p>
        </SettingsMore>
      </SettingsGroup>
      {deleteHistory && (
        <SettingsGroup title="Delete">
          <p className="muted">
            Delete local history removes threads and what they kept, and keeps your settings. Full
            reset removes everything River Pilot keeps here. Both ask first.
          </p>
          <div className="row settings-danger">
            <button type="button" className="danger" onClick={() => setDeleting('history')}>
              Delete all local history…
            </button>
            <button type="button" className="danger" onClick={() => setDeleting('everything')}>
              Full reset…
            </button>
          </div>
          {deleting && (
            <DeleteHistoryDialog
              archiveDirectory={archiveDirectory}
              everything={deleting === 'everything'}
              remove={() => deleteHistory(deleting)}
              close={() => setDeleting(undefined)}
            />
          )}
        </SettingsGroup>
      )}
    </>
  );
}

/**
 * Where a phone's traffic goes, as "Where your data goes" says it: the relay
 * in use, named only while phones are allowed.
 */
export function phonesFlow(
  phones: ConnectionsConfig | null | undefined,
  moving?: { on: boolean; address: string },
) {
  const straight =
    'A phone you pair sees your threads and works in them as this window does, encrypted and straight to this computer, over a network you set up: Tailscale, WireGuard or the same Wi-Fi.';
  if (phones === undefined) return `Off until you let phones connect. ${straight}`;
  if (moving && !moving.on)
    return `Off until you let phones connect. Phones paired before move to the new connection once you turn them on and ${moving.address || 'this computer’s address'} can be found, encrypted end to end.`;
  if (moving)
    return 'Phones paired before see your threads and work in them as this window does, encrypted and straight to this computer over the older connection, on a network you set up: Tailscale, WireGuard or the same Wi-Fi. River Pilot is moving them to its new connection.';
  if (!phones?.phones)
    return 'Off until you let phones connect. While they are allowed, a phone you pair sees your threads and works in them as this window does, encrypted end to end.';
  const relays = phones.relays;
  const base =
    'A phone you pair sees your threads and works in them as this window does, encrypted end to end between keys only the two devices hold.';
  if (relays === 'none')
    return `${base} No relay is used: phones connect only directly, on the same network or over a VPN.${
      portMapped(phones)
        ? ' River Pilot asks your router to forward one UDP port to this computer (router port mapping), so phones can reach it directly.'
        : ''
    }`;
  const relay =
    relays === 'public'
      ? 'one of n0.computer’s public relays'
      : relays.length === 1
        ? `your relay, ${relayHost(relays[0])}`
        : `one of your relays (${relays.map(relayHost).join(', ')})`;
  const lookup = lookupInEffect(phones);
  const looked =
    lookup === 'none'
      ? ''
      : ` With lookup on, this computer also publishes which relay it is on, never its addresses, to ${lookup === 'public' ? 'n0.computer’s DNS' : relayHost(lookup)}.`;
  const mapped = portMapped(phones)
    ? ' River Pilot also asks your router to forward one UDP port to this computer (router port mapping), so phones can reach it directly.'
    : '';
  return `${base} While phones are allowed, this computer stays connected to ${relay}, and a phone’s connection may start there or stay there. The relay sees both devices’ addresses and the timing of their traffic, never its content.${looked}${mapped}`;
}

/**
 * The update choice the first-launch card offers: only in a build that
 * updates itself, only when the daemon keeps the setting (an older one
 * sends none and would refuse it), and only until the card has asked
 * (`asked`); then as the setting stands.
 */
export function promptUpdates(
  selfUpdating: boolean,
  updates: { automatic: boolean; asked?: boolean } | undefined,
): boolean | undefined {
  return selfUpdating && !updates?.asked ? updates?.automatic : undefined;
}

/**
 * The first-launch card: in a build that updates itself it asks, once, about
 * automatic update checks, already checked. It hides at once on Continue and
 * returns, with the choice kept, if saving fails.
 */
export function PrivacyPrompt({
  known = true,
  updates,
  answer,
}: {
  /** Whether it is known yet if this build updates itself. */
  known?: boolean;
  /**
   * Whether this build checks for updates on its own, when it installs them
   * itself: asked on the card, already checked unless turned off.
   */
  updates?: boolean;
  /** Saves the update choice. */
  answer(automaticUpdates: boolean): Promise<void>;
}) {
  // The user's own choice once they change it; until then the setting as
  // it arrives, which may come after the card shows.
  const [automaticChoice, setAutomatic] = useState<boolean>();
  const automatic = updates === undefined ? undefined : (automaticChoice ?? updates);
  const [saving, setSaving] = useState(false);
  if (!known || saving || automatic === undefined) return null;
  return (
    <section className="privacy-prompt" role="dialog" aria-label="Updates">
      <h3>Updates</h3>
      <p>You can change this any time in Settings → Privacy.</p>
      <label className="check">
        <input
          type="checkbox"
          checked={automatic}
          onChange={(event) => setAutomatic(event.target.checked)}
        />
        <span>Check for updates automatically</span>
      </label>
      <p className="muted">{UPDATES_DISCLOSURE}</p>
      <div className="row">
        <button
          type="button"
          className="primary"
          onClick={() => {
            setSaving(true);
            answer(automatic).catch(() => setSaving(false));
          }}
        >
          Continue
        </button>
      </div>
    </section>
  );
}
