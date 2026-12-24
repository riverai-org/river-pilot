import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { HowItWorks } from './HowItWorks';
import { ThemePicker } from './ThemePicker';
import { invoke } from '@tauri-apps/api/core';
import { act } from './api';
import { report } from './report';
import { WorkingFolder } from './WorkingFolder';
import { track } from './usage';

const steps = ['Connect', 'Appearance', 'First thread'] as const;
const events = {
  Appearance: 'appearance',
  Connect: 'connect',
  'First thread': 'first_thread',
} as const;

/**
 * How a step hands the window its way back. While setup is on screen the window's own Back, in
 * the title bar and on its shortcut, goes back a step with it; a step with no way back offers
 * none, and Back has nowhere to go.
 */
export const SetupBack = createContext<(back?: () => void) => void>(() => {});

export function SetupTrail({ step }: { step: (typeof steps)[number] }) {
  return (
    <div className="setup-nav">
      <ol className="setup-trail" aria-label="Setup steps">
        {steps.map((name) => (
          <li key={name} aria-current={name === step ? 'step' : undefined}>
            {name}
          </li>
        ))}
      </ol>
    </div>
  );
}

/**
 * The setup wizard's frame, the same for every step: on one side the trail,
 * at the head where the workspace's tabs are once setup is over, and the
 * step's own content under it; on the other, how River Pilot works.
 */
export function SetupFrame({
  step,
  label,
  className,
  busy,
  back,
  children,
}: {
  /** Goes to the step before, from the window's Back (`SetupBack`); absent on the first step. */
  back?(): void;
  step: (typeof steps)[number];
  label: string;
  className?: string;
  busy?: boolean;
  children: ReactNode;
}) {
  const offer = useContext(SetupBack);
  useEffect(() => {
    track({ event: 'setup_step_shown', step: events[step] });
  }, [step]);
  // The window is told when there starts or stops being a way back, and calls the latest one.
  const way = useRef(back);
  useEffect(() => {
    way.current = back;
  });
  const has = !!back;
  useEffect(() => {
    offer(has ? () => way.current?.() : undefined);
    return () => offer(undefined);
  }, [offer, has]);
  return (
    <section
      className={className ? `first-run ${className}` : 'first-run'}
      aria-label={label}
      aria-busy={busy}
    >
      <div className="first-run-body">
        <div className="first-run-main">
          <SetupTrail step={step} />
          <div className="first-run-start">{children}</div>
        </div>
        <HowItWorks />
      </div>
    </section>
  );
}

export function SetupAppearance({
  prepare,
  back,
  next,
}: {
  prepare?: string;
  back?(): void;
  next(): void;
}) {
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    if (prepare === undefined) return;
    let active = true;
    async function prepareFolder() {
      const defaultWorkspace = prepare || (await invoke<string>('prepare_default_workspace'));
      if (active) await act({ action: 'set_config', patch: { defaultWorkspace } });
    }
    void prepareFolder().catch((error: unknown) => {
      if (!active) return;
      void report(error);
      setFailed(true);
    });
    return () => {
      active = false;
    };
  }, [prepare]);
  return (
    <SetupFrame step="Appearance" label="Appearance setup" className="setup-appearance" back={back}>
      <h2>Choose a theme</h2>
      <ThemePicker sample />
      {prepare !== undefined && failed ? (
        <>
          <p>River Pilot couldn’t set up its working folder. Choose another folder to continue.</p>
          <WorkingFolder current="" firstRun />
        </>
      ) : (
        <div className="row">
          <button type="button" className="primary" disabled={prepare !== undefined} onClick={next}>
            {prepare !== undefined ? 'Preparing workspace…' : 'Continue'}
          </button>
        </div>
      )}
    </SetupFrame>
  );
}
