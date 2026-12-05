import { listen } from '@tauri-apps/api/event';
import { openUrl } from '@tauri-apps/plugin-opener';
import { useEffect, useRef, useState } from 'react';
import { backend } from './api';
import { claimEscape } from './hooks';
import { loadHosts } from './hosts';
import { imeKey } from './keys';

/** One step of a check or an install, as the daemon's installer shows it. */
export interface HostStep {
  label: string;
  state: 'pending' | 'running' | 'done' | 'failed';
  detail?: string;
  /** The Tailscale SSH check the step waits on: approved at this URL. */
  check?: string;
  sent?: number;
  size?: number;
  /** How it ended, in the CLI's words. */
  summary?: string;
  millis?: number;
}

/** What `host_check` found on a host. */
export interface HostFound {
  riverPilot: 'missing' | 'old' | 'current';
  platform: string;
  /** The build this computer installs there. */
  build: string;
  /** The build the host runs, when it has one. */
  installed?: string | null;
  steps?: HostStep[];
}

/** The event the daemon sends each change to an operation's steps on. */
export const HOST_INSTALL_EVENT = 'river-pilot-host-install';

type Phase =
  | { kind: 'checking' }
  | { kind: 'offer'; found: HostFound }
  | { kind: 'installing' }
  | { kind: 'adding' }
  | { kind: 'installed' }
  | {
      kind: 'failed';
      during: 'check' | 'install' | 'add';
      error: string;
      /** For a failed add: what follows the add once it goes through. */
      then?: 'close' | 'installed';
    };

/** A daemon from before Settings installed River Pilot refuses the check as unknown. */
function unknownOperation(error: unknown): boolean {
  return String(error).includes('Unknown backend operation: host_check');
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * "Add host": a sheet over Settings that first checks the destination over
 * ssh with the daemon's installer. A host running this computer's River Pilot is
 * added at once; one without River Pilot, or with another build, is offered an
 * install or an update, which runs only on that click, the installer's
 * numbered steps shown as they go. A host is added only once River Pilot runs
 * there, or when the person chooses Add anyway: a check or install that
 * failed adds nothing. With `update`, an existing host's River Pilot is updated
 * and its link reconnected.
 */
export function AddHost({
  host,
  workspace = '',
  update = false,
  close,
}: {
  host: string;
  workspace?: string;
  update?: boolean;
  /** `added`: the host is in the list now. */
  close(added?: boolean): void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [phase, setPhase] = useState<Phase>(update ? { kind: 'installing' } : { kind: 'checking' });
  const [steps, setSteps] = useState<HostStep[]>([]);
  const [total, setTotal] = useState(update ? 3 : 1);
  // The operation this sheet follows: its answer counts, no other's.
  const operation = useRef('');
  // The operation whose steps the sheet takes from events: none once it has
  // answered, since an event can arrive after the answer that ends it.
  const streaming = useRef('');
  const live = useRef(true);
  // The check under way, by id, which the sheet stops when it goes.
  const checking = useRef('');
  // The install under way, by id, which the sheet stops if the person
  // cancels it while it uploads.
  const installing = useRef('');
  const added = useRef(false);
  const opened = useRef(new Set<string>());
  // Settles once the sheet hears its operations' events: none starts before.
  const listening = useRef<Promise<unknown>>(Promise.resolve());

  useEffect(() => {
    live.current = true;
    const unlisten = listen<{ id: string; steps: HostStep[] }>(HOST_INSTALL_EVENT, (event) => {
      if (live.current && event.payload.id === streaming.current) setSteps(event.payload.steps);
    });
    listening.current = unlisten.catch(() => {});
    return () => {
      live.current = false;
      void unlisten.then((stop) => stop()).catch(() => {});
      // Gone for good, not the unmount StrictMode rehearses: a check stops,
      // freeing the host for the next one.
      queueMicrotask(() => {
        const id = checking.current;
        if (live.current || !id) return;
        checking.current = '';
        void backend('host_install_cancel', { host, id }).catch(() => {});
      });
    };
  }, [host]);

  /** Follows a new operation: its id, and whether it is still the one this sheet follows. */
  const follow = () => {
    const id = crypto.randomUUID();
    operation.current = id;
    streaming.current = id;
    const answered = () => {
      if (streaming.current === id) streaming.current = '';
    };
    return { id, current: () => live.current && operation.current === id, answered };
  };

  /** Shows a new operation of `count` steps, `phase` under way, before it starts. */
  const reset = (count: number, phase: Phase) => {
    setSteps([]);
    setTotal(count);
    setPhase(phase);
  };

  const add = (after: 'close' | 'installed') => {
    setPhase({ kind: 'adding' });
    void backend('add_host', { name: host, workspace, command: [] })
      .then(() => {
        added.current = true;
        return loadHosts();
      })
      .then(() => {
        if (!live.current) return;
        if (after === 'close') close(true);
        else setPhase({ kind: 'installed' });
      })
      .catch((error: unknown) => {
        if (live.current)
          setPhase({ kind: 'failed', during: 'add', error: errorText(error), then: after });
      });
  };

  // A failed operation answers with its error alone, and may overtake the
  // event that ended its step: the step under way failed, and waits on
  // nothing more, a sign-in included.
  const failRunning = () =>
    setSteps((shown) =>
      shown.map((step): HostStep =>
        step.state === 'running'
          ? { label: step.label, state: 'failed', summary: `${step.label} failed` }
          : step,
      ),
    );

  // Each operation sets state only once it answers: the sheet opens already
  // showing the first one under way.
  const check = () => {
    const { id, current, answered } = follow();
    checking.current = id;
    void backend<HostFound>('host_check', { host, id })
      .finally(() => {
        answered();
        if (checking.current === id) checking.current = '';
      })
      .then((found) => {
        if (!current()) return;
        if (found.steps) setSteps(found.steps);
        if (found.riverPilot === 'current') add('close');
        else setPhase({ kind: 'offer', found });
      })
      .catch((error: unknown) => {
        if (!current()) return;
        // A daemon from before the check adds the host as it always did.
        if (unknownOperation(error)) return add('close');
        failRunning();
        setPhase({ kind: 'failed', during: 'check', error: errorText(error) });
      });
  };

  const install = () => {
    const { id, current, answered } = follow();
    installing.current = id;
    void backend<{ steps?: HostStep[] }>('host_install', { host, id })
      .finally(() => {
        answered();
        if (installing.current === id) installing.current = '';
      })
      .then((installed) => {
        if (!current()) return;
        if (installed.steps) setSteps(installed.steps);
        if (!update) return add('installed');
        // The link was refused or dropped while the daemon restarted.
        return backend('reconnect_host', { host })
          .catch(() => {})
          .then(() => loadHosts())
          .then(() => {
            if (current()) setPhase({ kind: 'installed' });
          });
      })
      .catch((error: unknown) => {
        if (!current()) return;
        failRunning();
        setPhase({ kind: 'failed', during: 'install', error: errorText(error) });
      });
  };

  // The sheet starts with the check, or, for an update the person asked
  // for, the install: once, though StrictMode runs effects twice.
  const started = useRef(false);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    // Once the sheet hears the events, the latest listener's should
    // StrictMode have replaced the first: a step's first event, such as
    // the Tailscale check it waits on, is never missed.
    void listening.current
      .then(() => listening.current)
      .then(() => {
        if (!live.current) return;
        if (update) install();
        else check();
      });
    // Once, when the sheet opens.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  const checkAgain = () => {
    reset(1, { kind: 'checking' });
    check();
  };
  const installNow = () => {
    reset(3, { kind: 'installing' });
    install();
  };

  // A Tailscale SSH check opens in the browser once; the sheet offers it again.
  const waiting = steps.find((step) => step.state === 'running' && step.check)?.check;
  useEffect(() => {
    if (!waiting || opened.current.has(waiting)) return;
    opened.current.add(waiting);
    // The page may be opened on another device: one that does not open here is no error.
    void openUrl(waiting).catch(() => {});
  }, [waiting]);

  const busy = phase.kind === 'installing' || phase.kind === 'adding';
  // An install's second step, its upload (the daemon's `install_labels`),
  // leaves the host untouched until the upload's verified rename.
  const uploading = phase.kind === 'installing' && steps[1]?.state === 'running';
  const held = busy && !uploading;
  const dismiss = () => {
    if (held) return;
    operation.current = '';
    streaming.current = '';
    // A check changes nothing on the host, so it stops, as an install does
    // while it uploads. Past its upload an install runs to its end; one the
    // daemon finds past it by then runs on without this sheet.
    const id = checking.current || (uploading ? installing.current : '');
    checking.current = '';
    if (uploading) installing.current = '';
    if (id) void backend('host_install_cancel', { host, id }).catch(() => {});
    close(added.current);
  };
  const latest = useRef(dismiss);
  useEffect(() => {
    latest.current = dismiss;
  });

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !imeKey(event) && claimEscape(event)) latest.current();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, []);
  useEffect(() => {
    const element = dialog.current!;
    if (typeof element.showModal === 'function' && !element.open) element.showModal();
    else element.setAttribute('open', '');
    return () => {
      if (typeof element.close === 'function') element.close();
    };
  }, []);

  const title = update ? `Update River Pilot on ${host}` : `Add ${host}`;
  return (
    <dialog
      ref={dialog}
      className="modal add-host"
      aria-labelledby="add-host-title"
      aria-busy={busy}
      onCancel={(event) => event.preventDefault()}
      onClick={(event) => {
        // A click on the dimmed window around the sheet, not in it.
        if (event.target === event.currentTarget) dismiss();
      }}
    >
      <div className="add-host-body">
        <header className="add-host-head">
          <h2 id="add-host-title">{title}</h2>
          <button
            type="button"
            className="add-host-close"
            aria-label="Close"
            disabled={held}
            onClick={dismiss}
          >
            ×
          </button>
        </header>
        {phase.kind === 'checking' && (
          <p className="muted">Checking {host} over ssh for River Pilot…</p>
        )}
        {phase.kind === 'offer' && <Offer host={host} found={phase.found} />}
        {steps.length > 0 && <HostSteps steps={steps} total={total} host={host} />}
        {phase.kind === 'installed' && (
          <p className="add-host-done" role="status">
            River Pilot is running on {host}.{' '}
            {update
              ? 'River Pilot reconnects to it now.'
              : 'It is added to your hosts and links now.'}
          </p>
        )}
        {phase.kind === 'failed' && (
          <div className="add-host-error">
            <p role="alert">
              {phase.during === 'check'
                ? `Couldn’t check ${host}`
                : phase.during === 'install'
                  ? `Couldn’t ${update ? 'update' : 'install'} River Pilot on ${host}`
                  : `Couldn’t add ${host}`}
            </p>
            <pre>{phase.error}</pre>
          </div>
        )}
        <footer className="add-host-foot">
          {phase.kind === 'checking' && (
            <button type="button" onClick={dismiss}>
              Cancel
            </button>
          )}
          {phase.kind === 'offer' && (
            <>
              <button type="button" className="subtle" onClick={dismiss}>
                Cancel
              </button>
              <button type="button" onClick={() => add('close')}>
                {phase.found.riverPilot === 'old' ? 'Add without updating' : 'Add anyway'}
              </button>
              <button type="button" className="primary" autoFocus onClick={installNow}>
                {phase.found.riverPilot === 'old'
                  ? `Update River Pilot on ${host}`
                  : `Install River Pilot on ${host}`}
              </button>
            </>
          )}
          {uploading && (
            <button
              type="button"
              className="subtle"
              onClick={() => {
                dismiss();
              }}
            >
              Cancel
            </button>
          )}
          {busy && (
            <span className="add-host-working" role="status">
              <span className="add-provider-spinner" aria-hidden="true" />
              {phase.kind === 'adding' ? `Adding ${host}…` : update ? 'Updating…' : 'Installing…'}
            </span>
          )}
          {phase.kind === 'installed' && (
            <button
              type="button"
              className="primary"
              autoFocus
              onClick={() => close(added.current)}
            >
              Done
            </button>
          )}
          {phase.kind === 'failed' && (
            <>
              <button type="button" className="subtle" onClick={dismiss}>
                Cancel
              </button>
              {!update && phase.during !== 'add' && (
                <button type="button" onClick={() => add('close')}>
                  Add anyway
                </button>
              )}
              <button
                type="button"
                className="primary"
                autoFocus
                onClick={() =>
                  phase.during === 'check'
                    ? checkAgain()
                    : phase.during === 'install'
                      ? installNow()
                      : add(phase.then ?? 'close')
                }
              >
                Retry
              </button>
            </>
          )}
        </footer>
      </div>
    </dialog>
  );
}

/** What the check found, and what an install or update there does. */
function Offer({ host, found }: { host: string; found: HostFound }) {
  return (
    <div className="add-host-offer">
      <p>
        {found.riverPilot === 'missing' ? (
          <>
            River Pilot isn’t installed on <strong>{host}</strong>.
          </>
        ) : (
          <>
            <strong>{host}</strong> runs another River Pilot build than this computer.
          </>
        )}
      </p>
      <p className="muted">
        {found.riverPilot === 'missing' ? 'Installing' : 'Updating'} uploads the River Pilot daemon
        to {host}, starts it as a service, and keeps any settings already there.
      </p>
    </div>
  );
}

const UNITS = ['KiB', 'MiB', 'GiB'];

/** `bytes` as the CLI writes them: `25.0 MiB`. */
function bytes(count: number): string {
  if (count < 1024) return `${count} B`;
  let value = count / 1024;
  let unit = 0;
  while (value >= 1024 && unit < UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(1)} ${UNITS[unit]}`;
}

/** The installer's numbered steps, as the CLI lists them, a waiting sign-in among them. */
export function HostSteps({
  steps,
  total,
  host,
}: {
  steps: HostStep[];
  total: number;
  host: string;
}) {
  return (
    <ol className="host-steps" aria-label="Steps">
      {steps.map((step, index) => {
        const running = step.state === 'running';
        const text = step.state === 'done' || step.state === 'failed' ? step.summary : undefined;
        return (
          <li key={index} className={`host-step ${step.state}`}>
            <div className="host-step-line">
              <span className="host-step-mark" aria-hidden="true">
                {running ? (
                  <span className="add-provider-spinner" />
                ) : step.state === 'done' ? (
                  '✓'
                ) : step.state === 'failed' ? (
                  '✗'
                ) : (
                  '○'
                )}
              </span>
              <span className="host-step-number">
                {index + 1}/{Math.max(total, steps.length)}
              </span>
              <span className="host-step-label">{text || step.label}</span>
              {step.millis !== undefined && (
                <span className="host-step-time">{(step.millis / 1000).toFixed(1)}s</span>
              )}
            </div>
            {running && step.check ? (
              <div className="host-step-sign-in" role="status">
                <strong>Waiting for sign-in</strong>
                <span className="muted">
                  {host} uses Tailscale SSH, which asks you to approve this connection in your
                  browser.
                </span>
                <button type="button" onClick={() => void openUrl(step.check!).catch(() => {})}>
                  Open sign-in page
                </button>
              </div>
            ) : running && step.size ? (
              <div className="host-step-transfer">
                <progress value={step.sent ?? 0} max={step.size} />
                <span className="muted">
                  {bytes(step.sent ?? 0)} of {bytes(step.size)}
                </span>
              </div>
            ) : running && step.detail ? (
              <div className="host-step-detail muted">{step.detail}</div>
            ) : null}
          </li>
        );
      })}
    </ol>
  );
}
