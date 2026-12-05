import { useEffect, useRef, useState } from 'react';
import { backend } from './api';
import { PairPhone } from './PhonePairing';
import { PhoneConfirm, PhoneList } from './PhoneList';
import { PhoneSettingsV1 } from './PhoneSettingsV1';
import {
  DEFAULT_PORT_MAPPING,
  applied,
  describe,
  httpsUrl,
  lookupInEffect,
  parseRelays,
  portMapped,
  relayChoice,
  relayHost,
  sameUrl,
} from './phoneText';
import { SettingsMore } from './settingsSearch';
import type {
  ConnectionsConfig,
  ListenSetting,
  LookupSetting,
  PhoneAddress,
  PhonesConfig,
  PhoneStatus,
  RelaysSetting,
} from './types';
import { usePhoneStatus } from './usePhoneStatus';

/**
 * Saves one of `connections.toml`'s settings; `null` returns it to its
 * default. `failed` hears why one did not save, to say so beside it.
 */
export type SetConnection = <K extends keyof ConnectionsConfig>(
  key: K,
  value: ConnectionsConfig[K] | null,
  failed?: (error: unknown) => void,
) => void;

/**
 * Settings → Connections → Phones: phones that reach this host over Iroh,
 * encrypted end to end, directly or through a relay. A daemon from before
 * Iroh keeps its own controls (`PhoneSettingsV1`).
 */
export function PhoneSettings({
  connections,
  moving,
  moved = false,
  phones,
  setConnection,
  setPhone,
  fail,
}: {
  /** `connections.toml`, with unsaved edits; absent from a daemon from before Iroh. */
  connections: ConnectionsConfig | undefined;
  /**
   * While the daemon has still to move `phones.toml`'s phones to Iroh (no
   * `connections.toml` yet), the address the move waits to find, `''` for
   * none. It takes no change of `connections.toml` until the move is done.
   */
  moving?: string;
  /** A move from `wss://` wrote `connections.toml` (D1's `phonesMoved`). */
  moved?: boolean;
  /** `phones.toml`, for a daemon from before Iroh; absent from one older still. */
  phones: PhonesConfig | undefined;
  setConnection: SetConnection;
  setPhone<K extends keyof PhonesConfig>(key: K, value: PhonesConfig[K]): void;
  fail(error: unknown): void;
}) {
  if (connections && moving !== undefined && phones)
    return <MovingPhones address={moving} phones={phones} setPhone={setPhone} fail={fail} />;
  if (connections)
    return <PhoneControls shown={connections} moved={moved} set={setConnection} fail={fail} />;
  if (phones) return <PhoneSettingsV1 phones={phones} setPhone={setPhone} fail={fail} />;
  return (
    <p className="muted">
      This host’s River Pilot is too old to let phones connect. Update it to pair a phone.
    </p>
  );
}

/** What Phones says while the daemon is still moving phones on over `wss://` to Iroh. */
export const MOVING = 'Moving phones to the new connection; phones on the older app keep working.';

/** What Phones says while phones are off and their move to Iroh has still to run. */
export function movingOff(address: string) {
  return `Phones will move to the new connection when you turn them on and ${address || 'this computer’s address'} can be found.`;
}

/**
 * Phones while the daemon has still to move them to Iroh, on or off (it
 * waits to find the address `phones.toml` names): the switch, which goes to
 * `phones.toml` as it did, the older path's state, and the paired phones,
 * each revocable. Where the address can't be found, the user may choose
 * where phones connect now, which runs the move; nothing runs it without
 * that click. Relays, pairing and the rest wait until the move is done.
 */
function MovingPhones({
  address,
  phones,
  setPhone,
  fail,
}: {
  address: string;
  phones: PhonesConfig;
  setPhone<K extends keyof PhonesConfig>(key: K, value: PhonesConfig[K]): void;
  fail(error: unknown): void;
}) {
  const status = usePhoneStatus<PhoneStatus>(fail);
  const listener = status?.listener;
  return (
    <>
      <label className="check" data-search="connections.phones">
        <input
          type="checkbox"
          checked={phones.enabled}
          onChange={(e) => setPhone('enabled', e.target.checked)}
        />
        <span>Allow phones to connect</span>
      </label>
      <p className="muted" role="status">
        {phones.enabled ? MOVING : movingOff(address)}
      </p>
      <OlderPath listener={listener} />
      {phones.enabled && listener?.state === 'waiting' && (
        <MoveNow reason={listener.error} fail={fail} />
      )}
      <PhoneList phones={status?.phones} />
    </>
  );
}

/**
 * Where the move waits on the older listener, which can't listen (its name
 * can't be found, or its port is taken): the user chooses where phones
 * connect now, and the move runs on the click, with router port mapping
 * off. The click waits for this machine's addresses, so the choice it sends
 * is one the user saw.
 */
function MoveNow({ reason, fail }: { reason: string; fail(error: unknown): void }) {
  const addresses = usePhoneAddresses(fail);
  const [listen, setListen] = useState<ListenSetting>();
  const [moving, setMoving] = useState(false);
  const [refused, setRefused] = useState('');
  // A choice of only some starts from the first address that is not public.
  const first = firstAddress(addresses);
  const shown: ListenSetting = listen ?? (first ? [first] : 'all');
  const move = () => {
    setMoving(true);
    setRefused('');
    void backend('phone_migrate', { listen: shown })
      .catch((error: unknown) => setRefused(words(error) || 'the daemon refused it'))
      .finally(() => setMoving(false));
  };
  return (
    <fieldset className="phone-listen phone-move" data-search="connections.listen">
      <legend>
        Phones haven’t moved to the new connection yet: {reason}. Choose where phones connect now:
      </legend>
      <ListenChoice name="phone-move" value={shown} addresses={addresses} pick={setListen} />
      <p className="muted">
        Router port mapping stays off; turn it on under Advanced if you want it.
      </p>
      {refused && (
        <p className="phone-warning" role="alert">
          Couldn’t move phones: {refused}
        </p>
      )}
      <p>
        <button type="button" disabled={moving || addresses === undefined} onClick={move}>
          {moving ? 'Moving…' : 'Move phones now'}
        </button>
      </p>
    </fieldset>
  );
}

/** Where phones on an older app still connect over `wss://`, or why they can't yet. */
function OlderPath({ listener }: { listener: PhoneStatus['listener'] | undefined }) {
  if (listener?.state === 'listening')
    return (
      <p className="muted">
        Phones on an older River Pilot app still connect at {listener.address}, port {listener.port}
        , over the older connection (wss://), until they update.
        {!listener.private &&
          ' The internet may reach that address; pairing and encryption keep others out.'}
      </p>
    );
  if (listener?.state === 'waiting')
    return (
      <p className="muted">
        The older connection (wss://), for phones on an older River Pilot app, can’t listen yet:{' '}
        {listener.error}. Retrying.
      </p>
    );
  return null;
}

/** An error's own words, never an object's dump. */
function words(error: unknown) {
  const text = error instanceof Error ? error.message : String(error);
  return text.replace(/^Error: /, '').trim();
}

/** The plan's words for the migration notice, said once. */
export const MIGRATION_NOTICE =
  'Phones now connect with Iroh, and can reach this computer from anywhere through n0.computer’s public relays. The relays see addresses and timing, never content.';

function PhoneControls({
  shown,
  moved,
  set: save,
  fail,
}: {
  shown: ConnectionsConfig;
  moved: boolean;
  set: SetConnection;
  fail(error: unknown): void;
}) {
  const status = usePhoneStatus<PhoneStatus>(fail);
  // Why the latest change did not save, in the daemon's words, said here.
  const [refused, setRefused] = useState('');
  const set: SetConnection = (key, value) => {
    setRefused('');
    save(key, value, (error) => setRefused(words(error) || 'the daemon refused it'));
  };
  const allow = useRef<HTMLInputElement>(null);
  const [resetting, setResetting] = useState(false);
  // The notice, once dismissed here, goes at once; the daemon's marker
  // follows.
  const [dismissed, setDismissed] = useState(false);
  const saved = applied(shown, status?.connections);
  const endpoint = status?.endpoint;
  const ready = shown.phones && saved && endpoint?.state === 'ready';
  const notice =
    !dismissed && shown.phones && shown.relays === 'public' && status?.notice === 'relays';
  const forget = () => {
    setDismissed(true);
    void backend('phone_notice_dismiss', {}).catch(fail);
  };
  const dismiss = () => {
    forget();
  };
  const openReset = () => {
    setResetting(true);
  };
  const listener = status?.listener;
  return (
    <>
      {notice && (
        <div className="phone-notice" role="note">
          <p>{MIGRATION_NOTICE}</p>
          <p>
            To turn the relays off, choose “None: same network or VPN only” under Relays below, or
            use your own relay.
          </p>
          <button type="button" onClick={dismiss}>
            OK
          </button>
        </div>
      )}
      <label className="check" data-search="connections.phones">
        <input
          ref={allow}
          type="checkbox"
          checked={shown.phones}
          onChange={(e) => set('phones', e.target.checked)}
        />
        <span>Allow phones to connect</span>
      </label>
      <p className="muted">
        Phones reach this computer over Iroh, encrypted end to end between keys only the two devices
        hold: directly when they can, otherwise through a relay. Each phone pairs once by scanning a
        code, and you allow it here.
      </p>
      {shown.phones && (
        <Relays
          relays={shown.relays}
          set={(relays) => {
            if (notice) forget();
            set('relays', relays);
          }}
        />
      )}
      <p className="muted" role="status">
        {describe(shown, status, saved)}
      </p>
      {refused && (
        <p className="phone-warning" role="alert">
          Couldn’t save that change: {refused}
        </p>
      )}
      {shown.phones && saved && endpoint?.state === 'ready' && endpoint.missing.length > 0 && (
        <p className="phone-warning">
          Couldn’t listen on {endpoint.missing.join(', ')}: another program may hold UDP port{' '}
          {endpoint.port} there.
        </p>
      )}
      {status?.duplicateKey && (
        <div className="phone-warning" role="alert">
          <p>
            Another computer is using this computer’s connection key. If you didn’t copy this
            computer’s River Pilot data to another machine, someone may have its key file: reset the
            connection key.
          </p>
          <button type="button" onClick={openReset}>
            Reset connection key…
          </button>
        </div>
      )}
      <OlderPath listener={listener} />
      <PairPhone ready={ready} fallback={allow} fail={fail} />
      <PhoneList phones={status?.phones} />
      <SettingsMore summary="Advanced" settings>
        <Lookup shown={shown} set={set} />
        <Listen shown={shown} set={set} fail={fail} />
        <PortMapping shown={shown} moved={moved} set={set} />
        <Port shown={shown} status={status} set={set} />
        {endpoint?.state === 'ready' && (
          <p className="muted">
            This computer’s connection id: <code className="phone-id">{endpoint.id}</code>. It is
            public: every pairing code carries it.
            {endpoint.homeRelay && ` Its relay now: ${relayHost(endpoint.homeRelay)}.`}
          </p>
        )}
        {endpoint?.state === 'ready' &&
          (endpoint.network?.publicV4 || endpoint.network?.publicV6) && (
            <p className="muted">
              Its public address, as iroh’s network check saw it:{' '}
              {[endpoint.network.publicV4, endpoint.network.publicV6].filter(Boolean).join(', ')}.
            </p>
          )}
        <p>
          <button type="button" className="link" onClick={openReset}>
            Reset connection key…
          </button>
        </p>
      </SettingsMore>
      {resetting && (
        <PhoneConfirm
          title="Reset connection key?"
          action="Reset connection key"
          busy="Resetting…"
          run={() => {
            return backend('phone_reset', {});
          }}
          close={() => setResetting(false)}
        >
          <p>
            Only for a suspected theft of this computer’s key file. River Pilot makes a new
            connection key and unpairs every phone: each must pair again with a new code.
          </p>
          <p>
            Phones that aren’t connected now see this computer as offline until they pair again.
          </p>
          <p>
            You never need this for a lost or stolen phone: revoke that phone instead. Nothing else
            changes, and your other phones stay connected.
          </p>
        </PhoneConfirm>
      )}
    </>
  );
}

/** The three relay choices: n0.computer's public relays, the user's own, or none. */
function Relays({ relays, set }: { relays: RelaysSetting; set(relays: RelaysSetting): void }) {
  // Your own relay, chosen but not yet given a URL that saves.
  const [own, setOwn] = useState(false);
  const [error, setError] = useState('');
  const saved = relayChoice(relays);
  const picked = saved === 'custom' || own ? 'custom' : saved;
  const listed = Array.isArray(relays) ? relays.join(', ') : '';
  const choose = (choice: 'public' | 'none') => {
    setOwn(false);
    setError('');
    if (saved !== choice) set(choice);
  };
  const save = (text: string) => {
    const parsed = parseRelays(text);
    if ('error' in parsed) {
      setError(parsed.error);
      return;
    }
    setError('');
    const same =
      Array.isArray(relays) &&
      relays.length === parsed.urls.length &&
      relays.every((url, index) => sameUrl(url, parsed.urls[index]));
    if (!same) set(parsed.urls);
  };
  return (
    <fieldset className="phone-relays" data-search="connections.relays">
      <legend>Relays</legend>
      <label className="phone-choice">
        <input
          type="radio"
          name="phone-relays"
          checked={picked === 'public'}
          onChange={() => choose('public')}
        />
        <span>Public relays (n0.computer)</span>
      </label>
      <label className="phone-choice">
        <input
          type="radio"
          name="phone-relays"
          checked={picked === 'custom'}
          onChange={() => setOwn(true)}
        />
        <span>Your own relay…</span>
      </label>
      {picked === 'custom' && (
        <label>
          <span>Relay URL</span>
          <input
            aria-label="Relay URL"
            key={listed}
            defaultValue={listed}
            placeholder="https://relay.example.com"
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? 'phone-relay-error' : undefined}
            onBlur={(e) => save(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') save(e.currentTarget.value);
            }}
          />
        </label>
      )}
      {picked === 'custom' && error && (
        <p className="phone-warning" id="phone-relay-error" role="alert">
          {error}
        </p>
      )}
      <label className="phone-choice">
        <input
          type="radio"
          name="phone-relays"
          checked={picked === 'none'}
          onChange={() => choose('none')}
        />
        <span>None: same network or VPN only</span>
      </label>
      <p className="muted">
        {picked === 'public'
          ? 'n0.computer runs these relays for free. A relay sees both devices’ addresses and the timing of their traffic, never its content.'
          : picked === 'custom'
            ? 'Your own iroh-relay, at an https URL; more than one, separated by commas. It sees addresses and timing, never content. Phones learn it from this computer.'
            : 'Phones reach this computer only on the same Wi-Fi or over a VPN such as Tailscale, and nothing is relayed.'}
      </p>
    </fieldset>
  );
}

const LOOKUPS = {
  auto: 'Automatic',
  public: 'n0.computer DNS',
  none: 'None',
  custom: 'Your own…',
} as const;

/** How phones find which relay this computer is on. */
function Lookup({ shown, set }: { shown: ConnectionsConfig; set: SetConnection }) {
  const [own, setOwn] = useState(false);
  const [error, setError] = useState('');
  const { lookup } = shown;
  const saved: keyof typeof LOOKUPS =
    lookup === undefined ? 'auto' : lookup === 'public' || lookup === 'none' ? lookup : 'custom';
  const picked = saved === 'custom' || own ? 'custom' : saved;
  const ownUrl = saved === 'custom' ? (lookup as string) : '';
  const save = (text: string) => {
    const checked = httpsUrl(text.trim(), 'lookup server');
    if ('error' in checked) {
      setError(checked.error);
      return;
    }
    setError('');
    if (!(saved === 'custom' && sameUrl(ownUrl, checked.url))) set('lookup', checked.url);
  };
  const several = Array.isArray(shown.relays) && shown.relays.length > 1;
  return (
    <>
      <label data-search="connections.lookup">
        <span>Lookup</span>
        <select
          aria-label="Lookup"
          value={picked}
          onChange={(e) => {
            const choice = e.target.value as keyof typeof LOOKUPS;
            setError('');
            if (choice === 'custom') {
              setOwn(true);
              return;
            }
            setOwn(false);
            const value: LookupSetting | null = choice === 'auto' ? null : choice;
            if (choice !== saved) set('lookup', value);
          }}
        >
          {Object.entries(LOOKUPS).map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
      </label>
      {picked === 'custom' && (
        <label>
          <span>Lookup server URL</span>
          <input
            aria-label="Lookup server URL"
            key={ownUrl}
            defaultValue={ownUrl}
            placeholder="https://dns.example.com/pkarr"
            aria-invalid={error ? true : undefined}
            onBlur={(e) => save(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') save(e.currentTarget.value);
            }}
          />
        </label>
      )}
      {picked === 'custom' && error && (
        <p className="phone-warning" role="alert">
          {error}
        </p>
      )}
      <p className="muted">
        Lookup tells phones which relay this computer is on, so they find it after its relay
        changes. It never publishes this computer’s IP addresses. Automatic uses n0.computer’s DNS
        with public relays, and none otherwise.
      </p>
      {several && lookupInEffect(shown) === 'none' && (
        <p className="phone-warning">
          With more than one relay and no lookup, a phone tries every relay it was given. Turn
          lookup on if phones can’t find this computer.
        </p>
      )}
    </>
  );
}

const KINDS: Record<PhoneAddress['kind'], string> = {
  magicDns: 'Tailscale name',
  tailscale: 'Tailscale',
  vpn: 'VPN',
  lan: 'Local network',
  public: 'Public',
};

/** This machine's addresses phones might reach it at, asked once; `undefined` until known. */
function usePhoneAddresses(fail: (error: unknown) => void) {
  const [addresses, setAddresses] = useState<PhoneAddress[]>();
  useEffect(() => {
    let active = true;
    void backend<{ addresses: PhoneAddress[] }>('phone_addresses', {})
      .then((found) => {
        if (active) setAddresses(found.addresses);
      })
      .catch((error: unknown) => {
        if (!active) return;
        setAddresses([]);
        fail(error);
      });
    return () => {
      active = false;
    };
    // `fail` is the caller's reporter; asking for addresses once is enough.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  return addresses;
}

/** The address a choice of only some starts from: the first not public, else the first. */
function firstAddress(addresses: PhoneAddress[] | undefined) {
  const offered = (addresses ?? []).filter((candidate) => candidate.kind !== 'magicDns');
  return (offered.find((candidate) => candidate.kind !== 'public') ?? offered[0])?.address;
}

/**
 * Every network interface, or only the chosen addresses, never none: the
 * choice itself, for Listen on and for choosing where phones connect as the
 * move from `wss://` runs.
 */
function ListenChoice({
  name,
  value,
  addresses,
  pick,
}: {
  /** The radio group's name, one per place it shows. */
  name: string;
  value: ListenSetting;
  addresses: PhoneAddress[] | undefined;
  pick(listen: ListenSetting): void;
}) {
  const chosen = Array.isArray(value) ? value : [];
  // Addresses only: a name never stands for where the endpoint listens.
  const offered = (addresses ?? []).filter((candidate) => candidate.kind !== 'magicDns');
  const rows = [
    ...offered.map((candidate) => ({
      address: candidate.address,
      label: `${KINDS[candidate.kind]}${candidate.interface ? ` (${candidate.interface})` : ''}`,
    })),
    ...chosen
      .filter((address) => !offered.some((candidate) => candidate.address === address))
      .map((address) => ({ address, label: 'not found on this computer now' })),
  ];
  const first = firstAddress(addresses);
  return (
    <>
      <label className="phone-choice">
        <input type="radio" name={name} checked={value === 'all'} onChange={() => pick('all')} />
        <span>Every network interface</span>
      </label>
      <label className="phone-choice">
        <input
          type="radio"
          name={name}
          checked={value !== 'all'}
          disabled={value === 'all' && !first}
          onChange={() => {
            if (first) pick([first]);
          }}
        />
        <span>Only these addresses</span>
      </label>
      {value !== 'all' && (
        <ul className="phone-addresses" aria-label="Addresses phones connect to">
          {addresses === undefined && <li className="muted">Looking for addresses…</li>}
          {rows.map(({ address, label }) => {
            const on = chosen.includes(address);
            return (
              <li key={address}>
                <label className="phone-choice">
                  <input
                    type="checkbox"
                    checked={on}
                    // The last address stays: "every interface" is the other choice.
                    disabled={on && chosen.length === 1}
                    onChange={(e) =>
                      pick(
                        e.target.checked
                          ? [...chosen, address]
                          : chosen.filter((other) => other !== address),
                      )
                    }
                  />
                  <span>
                    {address} — {label}
                  </span>
                </label>
              </li>
            );
          })}
        </ul>
      )}
    </>
  );
}

/** Where the endpoint listens: every interface, or only the addresses chosen. */
function Listen({
  shown,
  set,
  fail,
}: {
  shown: ConnectionsConfig;
  set: SetConnection;
  fail(error: unknown): void;
}) {
  const addresses = usePhoneAddresses(fail);
  return (
    <fieldset className="phone-listen" data-search="connections.listen">
      <legend>Listen on</legend>
      <ListenChoice
        name="phone-listen"
        value={shown.listen}
        addresses={addresses}
        pick={(listen) => set('listen', listen)}
      />
      <p className="muted">
        Choose addresses, such as this computer’s Tailscale address, to keep the UDP port off other
        networks and the router. Relays keep working either way.
      </p>
    </fieldset>
  );
}

/** Router port mapping: on or off, and only ever with every network interface. */
function PortMapping({
  shown,
  moved,
  set,
}: {
  shown: ConnectionsConfig;
  /** A move from `wss://` wrote `connections.toml`, whatever address it named. */
  moved: boolean;
  set: SetConnection;
}) {
  const everywhere = shown.listen === 'all';
  return (
    <>
      <label className="check" data-search="connections.portMapping">
        <input
          type="checkbox"
          checked={portMapped(shown)}
          disabled={!everywhere}
          onChange={(e) => set('portMapping', e.target.checked)}
        />
        <span>Router port mapping</span>
      </label>
      <p className="muted">
        {everywhere
          ? `${DEFAULT_PORT_MAPPING ? '' : 'Off by default. When on, '}River Pilot asks your router to forward the UDP port to this computer (UPnP, NAT-PMP, PCP), so more phones reach it directly. Once phones or port mapping are off, River Pilot stops renewing it, and the router drops it when its lease ends.`
          : 'Only with every network interface: listening on chosen addresses keeps the port off the router.'}
      </p>
      {DEFAULT_PORT_MAPPING && moved && everywhere && shown.portMapping === false && (
        <p className="muted">
          Router port mapping stays off on a computer that moved from the older connection until you
          turn it on here.
        </p>
      )}
    </>
  );
}

/** The UDP port: picked at the first start and kept; a port in use is said, never changed. */
function Port({
  shown,
  status,
  set,
}: {
  shown: ConnectionsConfig;
  status: PhoneStatus | undefined;
  set: SetConnection;
}) {
  const endpoint = status?.endpoint;
  const running = shown.port || (endpoint && 'port' in endpoint ? endpoint.port : 0);
  return (
    <>
      <label>
        <span>UDP port</span>
        <input
          aria-label="UDP port"
          data-search="connections.port"
          type="number"
          min={1}
          max={65535}
          key={running}
          defaultValue={running || ''}
          placeholder="Picked when phones are first allowed"
          onBlur={(e) => {
            const port = Number(e.target.value);
            if (Number.isInteger(port) && port >= 1 && port <= 65535 && port !== running)
              set('port', port);
          }}
        />
      </label>
      {endpoint?.state === 'failed' && endpoint.portInUse && (
        <p className="phone-warning" role="alert">
          UDP port {endpoint.port} is in use by another program. Choose another port; River Pilot
          never changes it by itself.
        </p>
      )}
    </>
  );
}
