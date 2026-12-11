import { invoke } from '@tauri-apps/api/core';
import { Fragment, useContext, useEffect, useRef, useState } from 'react';
import { AddHost } from './AddHost';
import { backend } from './api';
import { type HostLink, hostMigration, isHostRefusal, loadHosts, useHosts } from './hosts';
import { KeyConfig, label } from './keys';
import { LinkedSignInLines, useLinkedSignIns } from './LinkedSignIns';
import { day, relayHost } from './phoneText';
import { errorText } from './report';
import type { HostAccess } from './types';

/** One saved profile left on disk by the retired separate shared-client window. */
interface RetiredSharedProfile {
  destination: string;
  transport: 'ssh' | 'tailscale';
}

/** A linked host listed here: one this daemon dials, or one that dialed it. */
interface Row {
  key: string;
  name: string;
  workspace?: string;
  link?: HostLink;
  /** This daemon dials it, so it can be made default, reconnected, or removed. */
  dialed: boolean;
  /** Configured with an explicit command instead of SSH, so Iroh SSH routing does not apply. */
  command?: boolean;
}

function cleanLabel(text: string): string {
  return text.replace(/[\p{Cc}\p{Cf}]+/gu, ' ').trim();
}

function shortEndpoint(endpoint: string): string {
  return endpoint.length > 10 ? `${endpoint.slice(0, 10)}…` : endpoint;
}

/** Status text and optional tooltip for one host row, including live Iroh transport state. */
function describeHostStatus(
  link: HostLink | undefined,
  sharedRefusal: boolean,
): { text: string; title?: string } {
  if (link?.state === 'connected') {
    if (link.transport === 'iroh') {
      const kind =
        link.irohPath === 'direct'
          ? 'Iroh, direct'
          : link.irohPath === 'relayed'
            ? 'Iroh, relayed'
            : 'Iroh';
      const text = link.rttMs !== undefined ? `${kind} · ${link.rttMs} ms` : kind;
      const title =
        link.irohPath === 'relayed' && link.irohRelay
          ? `Relayed via ${relayHost(link.irohRelay)}`
          : link.irohPath === 'direct' && link.irohAddr
            ? `Direct to ${link.irohAddr}`
            : undefined;
      return { text, title };
    }
    if (link.transport === 'ssh_fallback') {
      const text = link.rttMs !== undefined ? `SSH fallback · ${link.rttMs} ms` : 'SSH fallback';
      const title = link.irohError
        ? `Fell back to direct SSH: ${link.irohError}`
        : 'Fell back to direct SSH because Iroh could not connect';
      return { text, title };
    }
    return { text: link.rttMs !== undefined ? `${link.rttMs} ms` : 'connected' };
  }
  const migration = hostMigration(link);
  if (migration) {
    const pct =
      migration.percent !== undefined ? ` ${Math.min(100, Math.max(0, migration.percent))}%` : '';
    const title =
      [migration.phaseLabel, migration.detail, migration.reason].filter(Boolean).join(' — ') ||
      undefined;
    return { text: `migrating${pct}`, title };
  }
  if (link?.state === 'reconnecting') {
    const title =
      link.transport === 'ssh_fallback' && link.irohError
        ? `Fell back to direct SSH: ${link.irohError}`
        : link.error || undefined;
    return { text: 'offline', title };
  }
  if (link?.state === 'incompatible') {
    return { text: sharedRefusal ? 'refused' : 'needs an update' };
  }
  return { text: 'connecting' };
}

/**
 * The machines this one's daemon links to: each is an ssh destination
 * running `river-pilot-daemon`, replicated here and reachable for new threads.
 * With `access`, whether each may run commands here (`river-pilot exec`).
 */
export function HostsSettings({
  fail,
  access,
  setAccess,
  sharedDaemon,
  openPhones,
}: {
  fail(error: unknown): void;
  /** Absent from a daemon from before `river-pilot exec`: no column is shown. */
  access?: { hosts: Record<string, HostAccess> };
  setAccess(host: string, access: HostAccess): void;
  /** Whether the attached daemon is in shared mode (`shared-daemon.toml`). */
  sharedDaemon?: boolean;
  /** Opens Settings → Phones, where shared Iroh relay and network settings live. */
  openPhones?(): void;
}) {
  const hosts = useHosts();
  const isShared = sharedDaemon ?? hosts.self.shared ?? false;
  const newThread = label(useContext(KeyConfig), 'new_thread');
  const [known, setKnown] = useState<string[]>([]);
  const [retiredProfiles, setRetiredProfiles] = useState<RetiredSharedProfile[]>([]);
  const [name, setName] = useState('');
  const [workspace, setWorkspace] = useState('');
  const [busy, setBusy] = useState(false);
  const irohInFlight = useRef(false);
  const [irohAction, setIrohAction] = useState<{ host: string; kind: 'reach' | 'disable' }>();
  const [irohErrors, setIrohErrors] = useState<Map<string, string>>(() => new Map());
  const [confirmRevoke, setConfirmRevoke] = useState<string>();
  const [revokingEndpoint, setRevokingEndpoint] = useState<string>();
  const [revokeErrors, setRevokeErrors] = useState<Map<string, string>>(() => new Map());
  // The sheet that checks a host before adding it, or updates one's River Pilot.
  const [sheet, setSheet] = useState<{ host: string; workspace: string; update: boolean }>();
  const [linkedSignIns, loadLinkedSignIns] = useLinkedSignIns();
  useEffect(() => {
    void loadHosts().catch(() => {});
  }, []);
  useEffect(() => {
    void backend<{ hosts: string[] }>('ssh_hosts', {})
      .then((listed) => setKnown(listed.hosts))
      .catch(() => setKnown([]));
  }, []);
  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const listed = await invoke<RetiredSharedProfile[]>('retired_shared_profiles');
        if (active && Array.isArray(listed)) setRetiredProfiles(listed);
      } catch {
        // Reading retired profiles is best-effort; missing Tauri IPC or an
        // unreadable folder never interrupts Hosts settings.
      }
    })();
    return () => {
      active = false;
    };
  }, []);
  const run = (work: Promise<unknown>) => {
    setBusy(true);
    void work
      .then(() => loadHosts())
      .catch(fail)
      .finally(() => setBusy(false));
  };
  /** Makes `host` (this machine's own, `''`) where new threads start. */
  const makeDefault = (host: string) => {
    run(backend('set_default_host', { host }));
  };
  const clearIrohError = (host: string) => {
    setIrohErrors((prev) => {
      if (!prev.has(host)) return prev;
      const next = new Map(prev);
      next.delete(host);
      return next;
    });
  };
  /** Switches a dialed personal SSH host to Iroh (`river-pilot/ssh/1`) after a live probe. */
  const reachOverIroh = (host: string) => {
    if (busy || irohInFlight.current) return;
    irohInFlight.current = true;
    setBusy(true);
    setIrohAction({ host, kind: 'reach' });
    clearIrohError(host);
    void backend('host_iroh_reach', { host })
      .then(
        () => loadHosts().catch(fail),
        (error: unknown) => {
          setIrohErrors((prev) => new Map(prev).set(host, errorText(error)));
          fail(error);
        },
      )
      .finally(() => {
        irohInFlight.current = false;
        setIrohAction(undefined);
        setBusy(false);
      });
  };
  /** Removes a host's outbound Iroh route and returns it to direct SSH. */
  const disableIroh = (host: string) => {
    if (busy || irohInFlight.current) return;
    irohInFlight.current = true;
    setBusy(true);
    setIrohAction({ host, kind: 'disable' });
    clearIrohError(host);
    void backend('host_iroh_disable', { host })
      .then(
        () => loadHosts().catch(fail),
        (error: unknown) => {
          setIrohErrors((prev) => new Map(prev).set(host, errorText(error)));
          fail(error);
        },
      )
      .finally(() => {
        irohInFlight.current = false;
        setIrohAction(undefined);
        setBusy(false);
      });
  };
  /** Disallows an inbound computer and closes its live `river-pilot/ssh/1` connections. */
  const revokeAllowed = (endpoint: string) => {
    if (busy || irohInFlight.current) return;
    irohInFlight.current = true;
    setBusy(true);
    setRevokingEndpoint(endpoint);
    setRevokeErrors((prev) => {
      if (!prev.has(endpoint)) return prev;
      const next = new Map(prev);
      next.delete(endpoint);
      return next;
    });
    void backend('host_iroh_disallow', { endpoint })
      .then(
        () => {
          setConfirmRevoke((current) => (current === endpoint ? undefined : current));
          return loadHosts().catch(fail);
        },
        (error: unknown) => {
          setRevokeErrors((prev) => new Map(prev).set(endpoint, errorText(error)));
          fail(error);
        },
      )
      .finally(() => {
        irohInFlight.current = false;
        setRevokingEndpoint(undefined);
        setBusy(false);
      });
  };
  // A host this daemon dials is its configured entry's outbound link. One
  // that dialed in is listed by its id, unless it is a dialed host too:
  // two hosts may share a name, never an id.
  const linkOf = (entry: string): HostLink | undefined =>
    hosts.hosts.find((link) => !link.inbound && link.name === entry);
  const dialed: Row[] = hosts.config.hosts.map((entry) => ({
    key: `dialed:${entry.name}`,
    name: entry.name,
    workspace: entry.workspace,
    link: linkOf(entry.name),
    dialed: true,
    command: (entry.command?.length ?? 0) > 0,
  }));
  const dialedIds = new Set(dialed.map((row) => row.link?.id).filter(Boolean));
  const rows: Row[] = [
    ...dialed,
    ...hosts.hosts
      .filter((link) => link.inbound && !(link.id && dialedIds.has(link.id)))
      .map((link) => ({
        key: `inbound:${link.id ?? link.name}`,
        name: link.name,
        link,
        dialed: false,
      })),
  ];
  const duplicateName = (hostName: string) =>
    rows.filter((row) => row.name === hostName).length > 1;
  // Signing a linked host in or out of one of this computer's sign-ins.
  const runSignIn = (
    host: string,
    method: 'linked_sign_in_offer' | 'linked_sign_in_release',
    account: string,
  ) => {
    setBusy(true);
    void backend(method, { host, account })
      .then(() => loadLinkedSignIns())
      .catch(fail)
      .finally(() => setBusy(false));
  };
  const unmigratedProfiles = retiredProfiles.filter(
    (profile) =>
      !hosts.config.hosts.some(
        (entry) => entry.name.trim().toLowerCase() === profile.destination.trim().toLowerCase(),
      ),
  );
  const suggestions = [...new Set([...known, ...unmigratedProfiles.map((p) => p.destination)])];
  const allowedComputers = hosts.irohHosts?.allow ?? [];
  const linkedComputers = new Set(hosts.irohHosts?.linked ?? []);
  return (
    <>
      {isShared && (
        <p className="muted" role="status">
          This daemon is in shared mode. Outbound host links are disabled so personal thread stores
          stay isolated.
        </p>
      )}
      {!isShared && unmigratedProfiles.length > 0 && (
        <p className="muted" role="status" data-retired-shared-profiles="">
          The separate shared-client window has been retired. Previously saved shared daemons (
          {unmigratedProfiles
            .map((profile) =>
              profile.transport === 'tailscale'
                ? `${profile.destination} (Tailscale SSH)`
                : profile.destination,
            )
            .join(', ')}
          ) now connect directly here over SSH as one-way shared hosts — add each destination below.{' '}
          {unmigratedProfiles.some((profile) => profile.transport === 'tailscale') && (
            <>
              Tailscale SSH is no longer a separate transport option; connect over ordinary{' '}
              <code>ssh</code> (configured in <code>~/.ssh/config</code> or via Tailscale SSH on the
              host).{' '}
            </>
          )}
          Existing files under <code>~/.local/share/river-pilot-shared-clients/v1</code> were left
          untouched.
        </p>
      )}
      {/* Laid out as a grid (`style.css`), which takes a table's roles away
          in some engines: they are named here. */}
      <table className="hosts-settings-table" role="table" aria-label="Hosts">
        <tbody role="rowgroup">
          <tr role="row">
            <td className="hosts-cell-host" role="cell">
              <div className="hosts-name-line">
                <strong title={hosts.self.name}>{hosts.self.name}</strong>
                {isShared && <span className="hosts-badge">shared</span>}
              </div>
            </td>
            <td className="hosts-cell-status muted" role="cell" />
            <td className="hosts-cell-actions" role="cell">
              <div className="hosts-actions">
                {hosts.config.defaultHost === '' ? (
                  <span className="muted">default for {newThread}</span>
                ) : (
                  <button type="button" disabled={busy} onClick={() => makeDefault('')}>
                    Make default
                  </button>
                )}
              </div>
            </td>
          </tr>
          {rows.map((row) => {
            const link = row.link;
            const id = link?.id;
            // Two hosts with one name are told apart by their ids.
            const rowLabel =
              id && duplicateName(row.name) ? `${row.name} (${id.slice(0, 8)})` : row.name;
            // A refusal from a shared daemon, or by this one being shared:
            // such a host is never linked as a trusted host, and an update does
            // not change that. Its reason, which the daemon writes
            // (`link::wire::shared_daemon_refusal`), says so; nothing on the
            // wire tells the two kinds apart yet.
            // A host that is a shared daemon, as its link or this daemon
            // holds it, is linked one way: no commands from it here.
            const remoteShared = link?.shared === true || link?.daemon?.shared === true;
            const sharedRefusal = isHostRefusal(link, isShared);
            const status = describeHostStatus(link, sharedRefusal);
            // Any other refusal is a daemon too old to link, which an update
            // fixes.
            const outdated = row.dialed && link?.state === 'incompatible' && !sharedRefusal;
            const migration = hostMigration(link);
            const isMigrating = migration !== null;
            const irohDial = hosts.irohHosts?.dial.find((entry) => entry.host === row.name);
            const showIrohButton =
              hosts.irohHosts !== undefined &&
              row.dialed &&
              !row.command &&
              !isShared &&
              !isMigrating &&
              (irohDial !== undefined || (!outdated && !remoteShared && !sharedRefusal));
            const reachingThis = irohAction?.host === row.name && irohAction.kind === 'reach';
            const disablingThis = irohAction?.host === row.name && irohAction.kind === 'disable';
            const rowIrohError = row.dialed ? irohErrors.get(row.name) : undefined;
            return (
              <Fragment key={row.key}>
                <tr data-host={row.name} role="row">
                  <td className="hosts-cell-host" role="cell">
                    <div className="hosts-name-line">
                      <strong title={rowLabel}>{rowLabel}</strong>
                      {remoteShared && <span className="hosts-badge">shared</span>}
                    </div>
                    {row.workspace && (
                      <div className="muted hosts-workspace" title={row.workspace}>
                        {row.workspace}
                      </div>
                    )}
                    {link?.transport === 'ssh_fallback' &&
                      link.irohError &&
                      link.state !== 'incompatible' &&
                      !isMigrating && (
                        <div className="muted hosts-iroh-note" title={link.irohError}>
                          Iroh fallback: {link.irohError}
                        </div>
                      )}
                    {migration && (
                      <div className="hosts-migration-card" role="status">
                        <div className="hosts-migration-head">
                          <span>{migration.phaseLabel}</span>
                          {migration.percent !== undefined && (
                            <span className="muted">
                              {Math.min(100, Math.max(0, migration.percent))}%
                            </span>
                          )}
                        </div>
                        <div
                          className="hosts-migration-track"
                          role="progressbar"
                          aria-label={`Migration progress for ${row.name}`}
                          aria-valuenow={
                            migration.percent !== undefined
                              ? Math.min(100, Math.max(0, migration.percent))
                              : undefined
                          }
                          aria-valuemin={0}
                          aria-valuemax={100}
                        >
                          <div
                            className="hosts-migration-fill"
                            style={{
                              width: `${Math.min(100, Math.max(4, migration.percent ?? 15))}%`,
                            }}
                          />
                        </div>
                        {migration.detail && (
                          <div className="muted hosts-migration-detail">{migration.detail}</div>
                        )}
                        {migration.reason && (
                          <div className="muted hosts-migration-reason">{migration.reason}</div>
                        )}
                      </div>
                    )}
                    {!isMigrating &&
                      (link?.state === 'incompatible' || link?.state === 'reconnecting') &&
                      link.error && (
                        <div className="hosts-error" role="alert">
                          {link.error}
                        </div>
                      )}
                    {rowIrohError && rowIrohError !== link?.error && (
                      <div className="hosts-error" role="alert">
                        {rowIrohError}
                      </div>
                    )}
                  </td>
                  <td className="hosts-cell-status muted" role="cell" title={status.title}>
                    {status.text}
                  </td>
                  <td className="hosts-cell-actions" role="cell">
                    <div className="hosts-actions">
                      {access && id && !remoteShared && (
                        <select
                          aria-label={`Commands from ${rowLabel}`}
                          value={access.hosts[id] ?? 'off'}
                          onChange={(event) => setAccess(id, event.target.value as HostAccess)}
                        >
                          <option value="allow">Commands allowed</option>
                          <option value="off">Commands off</option>
                        </select>
                      )}
                      {row.dialed && (
                        <>
                          {outdated && (
                            <button
                              type="button"
                              disabled={busy}
                              title={`Uploads this computer’s River Pilot daemon to ${row.name}, restarts it as a service, and keeps its settings`}
                              onClick={() =>
                                setSheet({ host: row.name, workspace: '', update: true })
                              }
                            >
                              Update River Pilot
                            </button>
                          )}
                          {showIrohButton &&
                            (irohDial ? (
                              <button
                                type="button"
                                disabled={busy}
                                title={`Removes ${row.name}’s Iroh route and returns it to direct SSH`}
                                onClick={() => disableIroh(row.name)}
                              >
                                {disablingThis ? 'Switching…' : 'Use direct SSH'}
                              </button>
                            ) : (
                              <button
                                type="button"
                                disabled={busy}
                                title={`Allows this computer on ${row.name} over SSH, checks Iroh live, and switches ${row.name} to Iroh with direct-SSH fallback`}
                                onClick={() => reachOverIroh(row.name)}
                              >
                                {reachingThis ? 'Setting up Iroh…' : 'Reach over Iroh'}
                              </button>
                            ))}
                          {hosts.config.defaultHost === row.name ? (
                            <span className="muted">default for {newThread}</span>
                          ) : (
                            <button
                              type="button"
                              disabled={busy || isShared}
                              onClick={() => makeDefault(row.name)}
                            >
                              Make default
                            </button>
                          )}
                          <button
                            type="button"
                            disabled={busy || isShared}
                            onClick={() => {
                              run(backend('reconnect_host', { host: row.name }));
                            }}
                          >
                            Reconnect
                          </button>
                          <button
                            type="button"
                            className="subtle"
                            disabled={busy}
                            onClick={() => {
                              run(backend('remove_host', { host: row.name }));
                            }}
                          >
                            Remove
                          </button>
                        </>
                      )}
                    </div>
                  </td>
                </tr>
                {id && (
                  <LinkedSignInLines
                    name={rowLabel}
                    signIns={linkedSignIns[id]}
                    // Host, state, and actions: the commands setting sits
                    // with the actions.
                    columns={3}
                    busy={busy}
                    run={(method, account) => runSignIn(id, method, account)}
                  />
                )}
              </Fragment>
            );
          })}
        </tbody>
      </table>
      <form
        className="row"
        onSubmit={(event) => {
          event.preventDefault();
          const host = name.trim();
          if (!host) return;
          // The sheet checks the host first and adds it once River Pilot runs there.
          setSheet({ host, workspace: workspace.trim(), update: false });
        }}
      >
        <input
          aria-label="Host"
          list="ssh-hosts"
          placeholder="my-server"
          value={name}
          disabled={busy || isShared}
          onChange={(event) => setName(event.target.value)}
        />
        <datalist id="ssh-hosts">
          {suggestions.map((entry) => (
            <option key={entry} value={entry} />
          ))}
        </datalist>
        <input
          aria-label="Default folder on the host"
          placeholder="/home/you/code/project"
          value={workspace}
          disabled={busy || isShared}
          onChange={(event) => setWorkspace(event.target.value)}
        />
        <button type="submit" disabled={busy || isShared || !name.trim()}>
          Add host
        </button>
      </form>
      {sheet && (
        <AddHost
          key={`${sheet.update ? 'update' : 'add'}:${sheet.host}`}
          host={sheet.host}
          workspace={sheet.workspace}
          update={sheet.update}
          close={(added) => {
            setSheet(undefined);
            if (added && !sheet.update) {
              setName('');
              setWorkspace('');
            }
          }}
        />
      )}
      {allowedComputers.length > 0 && (
        <section className="hosts-allowed" aria-label="Allowed computers">
          <h4>Allowed computers</h4>
          <p className="muted">
            Computers allowed to reach this machine’s SSH server over Iroh. Those granted native
            links may also link to its River Pilot without SSH sign-in.
          </p>
          <ul className="hosts-allowed-list">
            {allowedComputers.map((entry) => {
              const displayName = cleanLabel(entry.name) || shortEndpoint(entry.endpoint);
              const confirming = confirmRevoke === entry.endpoint;
              const isRevoking = revokingEndpoint === entry.endpoint;
              const revokeError = revokeErrors.get(entry.endpoint);
              return (
                <li key={entry.endpoint} data-allowed-endpoint={entry.endpoint}>
                  <div className="hosts-allowed-row">
                    <div className="hosts-allowed-info">
                      <strong title={displayName}>
                        <bdi>{displayName}</bdi>
                      </strong>
                      <div className="hosts-allowed-meta muted">
                        <code className="hosts-allowed-id" title={entry.endpoint}>
                          {shortEndpoint(entry.endpoint)}
                        </code>
                        {entry.addedAt && (
                          <span title={entry.addedAt}>Added {day(entry.addedAt)}</span>
                        )}
                        {linkedComputers.has(entry.endpoint) && (
                          <span
                            data-native-link
                            title="Links to this machine’s River Pilot without SSH sign-in"
                          >
                            Native link
                          </span>
                        )}
                      </div>
                    </div>
                    <div className="hosts-allowed-actions">
                      {confirming ? (
                        <>
                          <button
                            type="button"
                            className="danger"
                            disabled={busy}
                            onClick={() => revokeAllowed(entry.endpoint)}
                          >
                            {isRevoking ? 'Revoking…' : 'Confirm revoke'}
                          </button>
                          <button
                            type="button"
                            className="subtle"
                            disabled={busy}
                            onClick={() => setConfirmRevoke(undefined)}
                          >
                            Cancel
                          </button>
                        </>
                      ) : (
                        <button
                          type="button"
                          className="subtle"
                          disabled={busy}
                          aria-label={`Revoke ${displayName}`}
                          title={`Disallow ${displayName} and close its live Iroh SSH connections immediately`}
                          onClick={() => setConfirmRevoke(entry.endpoint)}
                        >
                          Revoke
                        </button>
                      )}
                    </div>
                  </div>
                  {revokeError && (
                    <div className="hosts-error" role="alert">
                      {revokeError}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        </section>
      )}
      <p className="muted">
        A host is an ssh destination from <code>~/.ssh/config</code>. Adding one checks it over ssh
        and, if River Pilot is missing or another build, offers to install or update it there:{' '}
        <code>river-pilot daemon install &lt;host&gt;</code> does the same from a terminal. Its
        threads show here with their host, keep running when this window closes, and stay readable
        while it is offline. A host in shared mode links one way, without {hosts.self.name}’s
        threads. A host is signed in to your accounts here whose server lets one computer sign in
        another, each with a sign-in of its own.
      </p>
      {access && (
        <p className="muted">
          Commands from linked hosts are off by default. Allow a host to let it run commands on{' '}
          {hosts.self.name} as you with <code>river-pilot exec</code>; turning commands off does not
          change what else a linked host can do with {hosts.self.name}’s threads. A shared host
          cannot run commands on {hosts.self.name}.
        </p>
      )}
      {openPhones && ((hosts.irohHosts?.dial.length ?? 0) > 0 || allowedComputers.length > 0) && (
        <p className="muted">
          Host links over Iroh share this computer’s relay and network settings with{' '}
          <button type="button" className="link" onClick={openPhones}>
            Phones
          </button>
          .
        </p>
      )}
    </>
  );
}
