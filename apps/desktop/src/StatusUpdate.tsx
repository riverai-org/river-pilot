import { Component, Fragment, useRef, type ReactNode, type RefObject } from 'react';
import type { Updates } from './UpdateControls';
import { stagedKey } from './updateInstall';

/**
 * A step's words, and the shorter ones a narrow status bar shows instead
 * (`.update-short` in style.css): the control never gives way to the rest
 * of the bar, so its label shortens before Cancel could be pushed out.
 */
function Label({ long, short }: { long: string; short: string }) {
  return (
    <>
      <span className="update-long">{long}</span>
      <span className="update-short">{short}</span>
    </>
  );
}

function turnsLeft(turns: number) {
  return (
    <Label
      long={turns === 1 ? 'Restarts when 1 turn finishes' : `Restarts when ${turns} turns finish`}
      short={turns === 1 ? '1 turn left' : `${turns} turns left`}
    />
  );
}

/** The Feather icons (https://github.com/feathericons/feather) the update control shows. */
function Icon({ name }: { name: 'up' | 'down' | 'restart' | 'failed' | 'close' }) {
  return (
    <svg className="status-icon" viewBox="0 0 24 24" aria-hidden="true">
      {/* SPDX-SnippetBegin */}
      {/* SPDX-SnippetCopyrightText: Copyright (c) 2013-2023 Cole Bemis */}
      {/* SPDX-License-Identifier: MIT */}
      {name === 'up' ? (
        // `arrow-up`
        <path d="M12 19V5M5 12l7-7 7 7" />
      ) : name === 'down' ? (
        // `arrow-down`, for a go-back the user confirmed
        <path d="M12 5v14M19 12l-7 7-7-7" />
      ) : name === 'restart' ? (
        // `refresh-cw`
        <path d="M23 4v6h-6M1 20v-6h6M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15" />
      ) : name === 'failed' ? (
        // `alert-circle`
        <>
          <circle cx="12" cy="12" r="10" />
          <path d="M12 8v4M12 16h.01" />
        </>
      ) : (
        // `x`
        <path d="M18 6 6 18M6 6l12 12" />
      )}
      {/* SPDX-SnippetEnd */}
    </svg>
  );
}

type State = 'none' | 'ready' | 'draining' | 'waiting' | 'restarting' | 'restart-failed' | 'failed';

/** The steps of a restart under way, whose update dialog holds the restart's focus. */
const RESTARTING: ReadonlySet<State> = new Set(['draining', 'waiting', 'restarting']);

/**
 * Keeps keyboard focus in the update control across a commit that takes
 * away what held it, deciding from focus just before the commit
 * (`getSnapshotBeforeUpdate`) and just after it (`componentDidUpdate`),
 * with nothing remembered between commits. When the element of the
 * control's that held focus goes or is disabled, and focus fell to the body
 * (or stayed on that disabled button), the control's first enabled button
 * takes it, or, in a step with none, the control itself holds it; a button
 * that then appears takes it from there. A control with nothing left to
 * show holds nothing: focus goes to the body, and stays there when a later
 * update shows the control again; focus returned to the control once its
 * step has ended, by a dialog closing, say, is let go too. During a
 * restart, focus in the update dialog that saves for it counts as the
 * control's, so a failed save or install hands it to Retry. Focus anywhere else is never touched: a
 * later status must not pull it into the status bar, where a stray Enter
 * would start a restart.
 */
class KeepFocus extends Component<
  {
    control: RefObject<HTMLElement | null>;
    restarting: boolean;
    empty: boolean;
    children: ReactNode;
  },
  object,
  Element | null
> {
  getSnapshotBeforeUpdate(previous: Readonly<{ restarting: boolean }>) {
    const control = this.props.control.current;
    const active = document.activeElement;
    if (!control || !active || active === document.body) return null;
    if (control.contains(active)) return active;
    return previous.restarting && active.closest('.update-dialog') ? active : null;
  }

  componentDidUpdate(
    previous: Readonly<{ empty: boolean }>,
    _state: unknown,
    held: Element | null,
  ) {
    const control = this.props.control.current;
    if (!control) return;
    const active = document.activeElement;
    const first =
      control.querySelector<HTMLButtonElement>('[data-default-focus]:not(:disabled)') ??
      control.querySelector<HTMLButtonElement>('button:not(:disabled)');
    if (active === control) {
      // Focus resting on the control is the step's: a button takes it only
      // if the control showed a step before this commit too. Focus that
      // came to an empty control another way, as a dialog returning it
      // there, is let go, never handed on.
      if (this.props.empty || previous.empty) control.blur();
      else first?.focus();
      return;
    }
    if (!held) return;
    const gone = !held.isConnected || (held instanceof HTMLButtonElement && held.disabled);
    const fell = !active || active === document.body || active === held;
    if (!gone || !fell) return;
    if (first) first.focus();
    else if (!this.props.empty) control.focus();
  }

  render() {
    return this.props.children;
  }
}

/**
 * River Pilot's one update control, in the status bar beside the update
 * channel. A staged build shows **Update client** (or **Go back**),
 * which starts the restart sequence (`restartSequence.ts`, whose rules hold
 * here): this machine's daemon starts no new turn, the control says how many
 * still run, with **Restart now** to skip the wait and × to cancel, and once
 * they finish (or **Restart now** is chosen) the update dialog saves every
 * draft and River Pilot restarts. A restart that fails says so, with Retry.
 * Nothing restarts without the click. With no build staged, it says when a
 * background check, download or install failed (`updateFailure.ts`):
 * **Update failed** opens the update dialog, which names the failure and
 * retries, and × hides that failure.
 *
 * The control never shrinks: the rest of the status bar gives way first,
 * and in a narrow bar the control's words shorten, so Cancel and Retry stay
 * in reach and clear of the pin.
 *
 * The control is a polite live region, so each step is announced; a
 * restart's failure is an alert. When the button holding keyboard focus
 * goes, focus moves to the next state's first button (`KeepFocus`), so
 * Cancel and Retry are a keystroke away.
 *
 * `data-state` says which state shows, for the status dock: an unpinned bar
 * stays up while a restart runs or says why it failed, and its pin is marked
 * while an update or a failure waits.
 */
export function StatusUpdate({ updates }: { updates: Updates }) {
  const { status, restart, failure } = updates;
  const wrapper = useRef<HTMLSpanElement>(null);
  const key = stagedKey(status);
  const staged = key ? status?.available : null;

  let state: State;
  let content: ReactNode = null;
  if (status && staged) {
    const sequence = restart.sequence;
    const ours = sequence?.key === key ? sequence : null;
    // The window's own restart that failed, or the installer's, which reopened this build.
    const notInstalled = status.failed === 'install' ? failure.shown : null;
    const failed = restart.failure?.key === key ? restart.failure : notInstalled;
    const error = sequence ? null : failed?.error;
    const channel = (staged.channel ?? 'release') === 'main' ? 'Main' : 'Release';
    const stagedAt = staged.stagedAt
      ? ` · staged ${new Date(staged.stagedAt * 1000).toLocaleString()}`
      : '';
    const builds = `${status.currentBuildId} → ${staged.buildId} · ${channel} channel${stagedAt}`;
    // Update client, and Retry on a failed restart: one action, one name.
    const start = () => {
      void restart.start();
    };
    if (ours?.step === 'draining' || ours?.step === 'waiting') {
      state = ours.step;
      content = (
        <Fragment key="wait">
          <span
            className="update-step"
            title={`New turns wait until River Pilot restarts · ${builds}`}
          >
            <Icon name="restart" />
            {ours.step === 'draining' ? (
              <Label long="Getting ready to restart…" short="Getting ready…" />
            ) : (
              turnsLeft(ours.turns)
            )}
          </span>
          <button
            type="button"
            title="Save drafts and restart now, interrupting running turns"
            onClick={() => {
              restart.restartNow?.();
            }}
          >
            Restart now
          </button>
          <button
            type="button"
            className="update-dismiss"
            data-default-focus
            aria-label="Cancel restart"
            title="Cancel the restart: turns start again and every draft stays"
            onClick={() => {
              restart.cancel();
            }}
          >
            <Icon name="close" />
          </button>
        </Fragment>
      );
    } else if (ours || updates.phase === 'installing') {
      state = 'restarting';
      content = (
        <span key="restarting" className="update-step" title={builds}>
          <Icon name="restart" />
          {updates.saving ? 'Saving work…' : 'Restarting…'}
        </span>
      );
    } else if (error) {
      state = 'restart-failed';
      content = (
        <Fragment key="restart-failed">
          <span className="update-error" role="alert" title={error}>
            <Icon name="failed" />
            Restart failed
            <span className="update-error-detail">: {error}</span>
          </span>
          <button type="button" title={`Restart into ${staged.buildId} again`} onClick={start}>
            Retry
          </button>
          <button
            type="button"
            className="update-dismiss"
            aria-label="Dismiss restart failure"
            title="Dismiss"
            onClick={() => {
              restart.clearFailure();
              if (notInstalled) failure.dismiss();
            }}
          >
            <Icon name="close" />
          </button>
        </Fragment>
      );
    } else {
      state = 'ready';
      content = (
        <button
          key="ready"
          type="button"
          className="update-available"
          disabled={!!sequence}
          title={builds}
          onClick={start}
        >
          <Icon name={staged.back ? 'down' : 'up'} />
          {staged.back ? 'Go back' : 'Update client'}
        </button>
      );
    }
  } else if (failure.shown) {
    state = 'failed';
    const shown = failure.shown;
    content = (
      <Fragment key="failed">
        <button
          type="button"
          className="update-failed"
          title={`${shown.title}: ${shown.error}`}
          onClick={() => {
            updates.setOpen(true);
          }}
        >
          <Icon name="failed" />
          Update failed
        </button>
        <button
          type="button"
          className="update-dismiss"
          aria-label="Dismiss update failure"
          title="Hide this failure until a check succeeds or another fails"
          onClick={() => {
            failure.dismiss();
          }}
        >
          <Icon name="close" />
        </button>
      </Fragment>
    );
  } else state = 'none';

  // Its box in the bar (`.status-updates`) says when it shows nothing, from this
  // state, not from a selector over the control's children.
  return (
    <div className="status-updates" data-empty={state === 'none' || undefined}>
      <span ref={wrapper} className="status-update" role="status" data-state={state} tabIndex={-1}>
        <KeepFocus control={wrapper} restarting={RESTARTING.has(state)} empty={state === 'none'}>
          {content}
        </KeepFocus>
      </span>
    </div>
  );
}
