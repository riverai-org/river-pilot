import { useContext, useEffect, useEffectEvent, useRef, useState } from 'react';
import { ActionMenu, type MenuPlace } from './ActionMenu';
import { DaemonCapabilities } from './hooks';
import { linkDot, ownerSupports } from './HostChip';
import { label } from './keys';
import {
  type HostLink,
  type HostsState,
  hostChoices,
  hostMigration,
  hostName,
  hostOf,
  hostOffline,
  isHostRefusal,
  isLocal,
  useHosts,
} from './hosts';
import type { Config, Thread } from './types';

/** Opens the host menu of the thread in `detail`. */
export const CYCLE_HOST = 'river-pilot-cycle-host';
/**
 * Asks whether the host menu of the thread in `detail` shows at the
 * thread's host with the keyboard on it, so Cycle host changes nothing
 * there: a menu that does cancels the event.
 */
export const HOST_MENU_SHOWS = 'river-pilot-host-menu-shows';
/**
 * Asks to run on `host` (`''` for this machine). An unused `thread` moves
 * there; otherwise New Thread opens on that host, as ⌘⇧N does.
 */
export const NEW_THREAD_ON = 'river-pilot-new-thread-on';

export interface NewThreadOn {
  host: string;
  thread: string;
}

/** Why a host cannot take a thread now, or `null` when it can. */
export function hostIssue(choice: string, link: HostLink | null): string | null {
  if (!choice) return null;
  if (!link) return 'not linked';
  switch (link.state) {
    case 'connected':
      return null;
    case 'connecting':
      return 'connecting';
    case 'reconnecting': {
      const m = hostMigration(link);
      if (m) {
        return m.percent !== undefined ? `migrating (${m.percent}%)` : 'migrating';
      }
      return 'unreachable';
    }
    case 'incompatible':
      return isHostRefusal(link) ? 'refused' : 'needs update';
  }
}

/** A host a thread can be forked or moved to, as a picker lists it. */
export interface HandoffTarget {
  /** The host id; `''` for a host in `hosts.toml` that has not linked yet. */
  id: string;
  label: string;
  link: HostLink | null;
  /** Why it cannot take the thread now, or `null` when it can. */
  issue: string | null;
}

/**
 * Where `thread` can go: its own host first, where a fork is the ordinary
 * one, then this machine and every host in `hosts.toml` order. `hub` is
 * this window's daemon's capabilities. The thread's owner and the target
 * must both run `thread_handoff`.
 */
export function handoffTargets(
  thread: Thread,
  hosts: HostsState,
  hub: readonly string[],
): HandoffTarget[] {
  const owner = thread.host || hosts.self.id;
  const link = hostOf(thread, hosts);
  const label = hostName(thread, hosts);
  const remote = owner !== hosts.self.id;
  const offline = remote && (link ? hostIssue(label, link) : 'not linked');
  const own: HandoffTarget = {
    id: owner,
    label,
    link,
    issue: offline ? `${label} is ${offline}` : null,
  };
  const others = hostChoices(hosts)
    .map(({ value, label, link }) => ({
      id: value ? (link?.id ?? '') : hosts.self.id,
      label,
      link,
      issue: hostIssue(value, link),
    }))
    .filter((target) => target.id !== owner);
  const ownerName = own.label;
  return [
    own,
    ...others.map((target) => {
      if (own.issue) return { ...target, issue: own.issue };
      if (target.issue) return { ...target, issue: `${target.label} is ${target.issue}` };
      if (owner !== hosts.self.id && target.id !== hosts.self.id)
        return {
          ...target,
          issue: `Send it from River Pilot on ${ownerName}; this machine cannot tell whether ${ownerName} is linked to ${target.label}`,
        };
      if (!ownerSupports(owner, HANDOFF, hub, hosts))
        return {
          ...target,
          issue: `Update River Pilot on ${ownerName} to send threads to other hosts`,
        };
      if (!ownerSupports(target.id, HANDOFF, hub, hosts))
        return {
          ...target,
          issue: `Update River Pilot on ${target.label} to take threads from other hosts`,
        };
      return target;
    }),
  ];
}

const HANDOFF = 'thread_handoff';

/**
 * The host picker Fork thread… and the fork control open: `handoffTargets`
 * as an `ActionMenu` that follows the host list. `choose` is told whether
 * the target is the thread's own host.
 */
export function HandoffPicker({
  thread,
  at,
  label,
  choose,
  close,
}: {
  thread: Thread;
  at: MenuPlace;
  label: string;
  choose(target: HandoffTarget, own: boolean): void;
  close(): void;
}) {
  const hosts = useHosts();
  const hub = useContext(DaemonCapabilities);
  return (
    <ActionMenu
      at={at}
      label={label}
      close={close}
      actions={handoffTargets(thread, hosts, hub).map((target, index) => ({
        label: target.label,
        dot: target.link ? linkDot(target.link) : 'connected',
        unavailable: target.issue ?? undefined,
        run: () => choose(target, index === 0),
      }))}
    />
  );
}

/**
 * The composer's fourth segment, after model, effort, and context: where
 * the thread runs. It opens a menu of every host with its state; a thread
 * stays on the host it was created on.
 */
export function HostSegment({ thread, config }: { thread: Thread; config: Config }) {
  const hosts = useHosts();
  const [open, setOpen] = useState(false);
  const [active, setActive] = useState(0);
  const anchor = useRef<HTMLSpanElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const choices = hostChoices(hosts);
  const link = hostOf(thread, hosts);
  const name = hostName(thread, hosts);
  const current = isLocal(thread, hosts) ? '' : name;
  const offline = hostOffline(link);
  /** The thread's own host in the menu. */
  const at = Math.max(
    0,
    choices.findIndex((choice) => choice.value === current),
  );
  const item = (index: number) =>
    list.current?.querySelectorAll<HTMLElement>('[role="menuitemradio"]')[index];
  const show = () => {
    setActive(at);
    setOpen(true);
    // Open already: the keyboard comes back to the thread's host.
    if (open) item(at)?.focus();
  };
  /** Opens the menu for the key; whether there is one to open. */
  const showFromKey = useEffectEvent(() => {
    if (choices.length < 2) return false;
    show();
    return true;
  });
  /** Whether the menu shows at the thread's host with the keyboard on it. */
  const showsHere = useEffectEvent(
    () => open && active === at && !!item(at) && document.activeElement === item(at),
  );
  useEffect(() => {
    // Takes the key (`preventDefault`) only where it opens the menu: the
    // shortcut counts only then (`App`).
    const cycle = (event: Event) => {
      if ((event as CustomEvent<string>).detail === thread.id && showFromKey())
        event.preventDefault();
    };
    const shows = (event: Event) => {
      if ((event as CustomEvent<string>).detail === thread.id && showsHere())
        event.preventDefault();
    };
    window.addEventListener(CYCLE_HOST, cycle);
    window.addEventListener(HOST_MENU_SHOWS, shows);
    return () => {
      window.removeEventListener(CYCLE_HOST, cycle);
      window.removeEventListener(HOST_MENU_SHOWS, shows);
    };
  }, [thread.id]);
  useEffect(() => {
    if (!open) return;
    const outside = (event: PointerEvent) => {
      if (!anchor.current?.contains(event.target as Node)) setOpen(false);
    };
    document.addEventListener('pointerdown', outside);
    return () => document.removeEventListener('pointerdown', outside);
  }, [open]);
  useEffect(() => {
    if (open)
      list.current?.querySelectorAll<HTMLElement>('[role="menuitemradio"]')[active]?.focus();
  }, [open, active]);
  if (choices.length < 2) return null;
  const rtt = link?.state === 'connected' && link.rttMs !== undefined ? ` · ${link.rttMs} ms` : '';
  const close = () => {
    setOpen(false);
    button.current?.focus();
  };
  const choose = (value: string) => {
    if (value === current) {
      close();
      return;
    }
    setOpen(false);
    window.dispatchEvent(
      new CustomEvent<NewThreadOn>(NEW_THREAD_ON, { detail: { host: value, thread: thread.id } }),
    );
  };
  return (
    <span className="host-menu-anchor" ref={anchor}>
      <button
        ref={button}
        className={`host-button${offline ? ' offline' : ''}`}
        aria-label="Host"
        aria-haspopup="menu"
        aria-expanded={open}
        title={`Runs on ${name}${rtt}${offline ? ' · offline' : ''}; click or ${label(config, 'cycle_host')} for hosts`}
        onClick={() => {
          if (open) setOpen(false);
          else show();
        }}
      >
        <span className={`status-dot ${link ? linkDot(link) : 'connected'}`} aria-hidden="true" />
        <span className="host-button-name">{name}</span>
        <small aria-hidden="true">▾</small>
      </button>
      {open && (
        <div
          ref={list}
          className="host-menu"
          role="menu"
          aria-label="Run on"
          onKeyDown={(event) => {
            const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
            if (step) {
              event.preventDefault();
              setActive((index) => (index + step + choices.length) % choices.length);
            } else if (event.key === 'Home' || event.key === 'End') {
              event.preventDefault();
              setActive(event.key === 'Home' ? 0 : choices.length - 1);
            } else if (event.key === 'Enter' || event.key === ' ') {
              event.preventDefault();
              event.stopPropagation();
              choose(choices[active].value);
            } else if (event.key === 'Escape' || event.key === 'Tab') {
              event.preventDefault();
              event.stopPropagation();
              close();
            }
          }}
        >
          {choices.map((choice, index) => {
            const issue = hostIssue(choice.value, choice.link);
            const selected = choice.value === current;
            const latency =
              choice.link?.state === 'connected' && choice.link.rttMs !== undefined
                ? `${choice.link.rttMs} ms`
                : '';
            return (
              <button
                key={choice.value}
                type="button"
                role="menuitemradio"
                aria-checked={selected}
                tabIndex={index === active ? 0 : -1}
                className="host-menu-item"
                data-host={choice.label}
                onMouseEnter={() => setActive(index)}
                onClick={() => {
                  choose(choice.value);
                }}
              >
                <span className="host-menu-check" aria-hidden="true">
                  {selected ? '✓' : ''}
                </span>
                <span
                  className={`status-dot ${
                    !issue
                      ? 'connected'
                      : choice.link?.state === 'connecting' || hostMigration(choice.link)
                        ? 'connecting'
                        : choice.link?.state === 'incompatible' && !isHostRefusal(choice.link)
                          ? 'waiting'
                          : 'failed'
                  }`}
                  aria-hidden="true"
                />
                <span className="host-menu-name">{choice.label}</span>
                <span className="host-menu-detail">{issue ?? latency}</span>
              </button>
            );
          })}
          <p className="host-menu-note">
            A thread stays on its host. Start one elsewhere with{' '}
            {label(config, 'new_thread_dialog')}.
          </p>
        </div>
      )}
    </span>
  );
}
