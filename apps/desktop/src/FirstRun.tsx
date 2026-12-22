import { createContext, useContext, useEffect, useRef, type ReactNode } from 'react';
import { HowItWorks } from './HowItWorks';
import { ThemePicker } from './ThemePicker';
import { WorkingFolder } from './WorkingFolder';
import { SETUP_STEPS, track } from './usage';
import riverPilotIcon from '../icon.png';

const steps = ['Folder', 'Appearance', 'Connect', 'First thread'] as const;

/**
 * How a step hands the window its way back. While setup is on screen the window's own Back, in
 * the title bar and on its shortcut, goes back a step with it; a step with no way back offers
 * none, and Back has nowhere to go.
 */
export const SetupBack = createContext<(back?: () => void) => void>(() => {});

/**
 * The setup wizard's steps, in order: the working folder, how the window
 * looks, the provider check, then a real first thread with an unmistakable
 * success signal.
 */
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
  // Each step is reported once as it comes on screen, by its place in the trail.
  useEffect(() => {
    track({ event: 'setup_step_shown', step: SETUP_STEPS[steps.indexOf(step)] });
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

/**
 * The wizard's first step: what River Pilot is, and the folder it needs. A folder
 * once chosen is shown, and only then is there a way on (`next`).
 */
export function FirstRun({
  current,
  suggested = '',
  next,
}: {
  /** The folder chosen so far; empty until there is one. */
  current: string;
  /** Where the folder dialog starts while none is chosen, such as the folder River Pilot was opened on. */
  suggested?: string;
  next(): void;
}) {
  return (
    <SetupFrame step="Folder" label="Workspace setup">
      <h2>
        <img src={riverPilotIcon} alt="" />
        River Pilot
      </h2>
      <p className="first-run-what">
        River Pilot runs coding agents on your projects. Each task is a thread: you write what you
        want, an agent does the work in your project folder, and it asks when it needs you.
      </p>
      <WorkingFolder
        current={current || suggested}
        chosen={current}
        firstRun
        after={
          current && (
            <button type="button" className="primary" onClick={next}>
              Continue
            </button>
          )
        }
      />
    </SetupFrame>
  );
}

/**
 * The wizard's second step: the theme. It applies as it is chosen, and
 * Settings has it afterwards, with the rest of the window's look.
 */
export function SetupAppearance({ back, next }: { back(): void; next(): void }) {
  return (
    <SetupFrame step="Appearance" label="Appearance setup" className="setup-appearance" back={back}>
      <h2>Choose a theme</h2>
      <ThemePicker />
      <p className="muted">Pointing at one tries it on. Settings › Appearance has more.</p>
      <div className="row">
        <button type="button" className="primary" onClick={next}>
          Continue
        </button>
      </div>
    </SetupFrame>
  );
}
