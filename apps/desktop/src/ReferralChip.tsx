import { useEffect, useId, useRef, useState, type CSSProperties, type FormEvent } from 'react';
import { copyText } from './clipboard';
import { useDismiss } from './hooks';
import { signInOf, useComposerOfferShown } from './Palette';
import {
  allLimitWindows,
  overallLimitTone,
  useLimitClock,
  useProviderLimits,
} from './providerLimits';
import {
  activeBonus,
  canInvite,
  claimReferral,
  dismissReferralChip,
  enteredCode,
  referralPitch,
  referralProgress,
  rewardText,
  useProviderReferrals,
  useReferral,
  useReferralChipDismissed,
} from './providerReferral';
import type { Config, ProviderReferral, ReferralRefusal } from './types';

/** How long a copied link says so. */
const COPIED_MS = 2_000;

/** A wrapped present, drawn on the 16-unit grid the window's other glyphs use. */
export function GiftIcon({ className }: { className?: string }) {
  return (
    <svg
      className={className}
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.4"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <rect x="2" y="5" width="12" height="3" rx="0.8" />
      <path d="M3 8v5.2c0 .4.4.8.8.8h8.4c.4 0 .8-.4.8-.8V8M8 5v9" />
      <path d="M8 5C6.4 5 5 4.4 5 3.2 5 2.4 5.6 2 6.2 2 7.4 2 8 3.6 8 5Zm0 0c1.6 0 3-.6 3-1.8C11 2.4 10.4 2 9.8 2 8.6 2 8 3.6 8 5Z" />
    </svg>
  );
}

/**
 * Copies the invite link, and says so for a moment: in its own words, and to a screen reader
 * through a status the button names.
 */
export function CopyInviteLink({
  referral,
  label = 'Copy link',
  className,
  menu = false,
  notice,
}: {
  referral: ProviderReferral;
  label?: string;
  className?: string;
  /** Inside a menu, as one of its items. */
  menu?: boolean;
  /** The id of its `NameNotice`. */
  notice: string;
}) {
  const [state, setState] = useState<'idle' | 'copied' | 'failed'>('idle');
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const said = state === 'copied' ? 'Copied' : state === 'failed' ? 'Couldn’t copy' : label;
  return (
    <button
      type="button"
      className={className}
      role={menu ? 'menuitem' : undefined}
      aria-describedby={notice}
      data-state={state}
      onClick={() => {
        clearTimeout(timer.current);
        void copyText(referral.url)
          .then(() => setState('copied'))
          .catch((error: unknown) => {
            console.debug('copying the invite link failed:', error);
            setState('failed');
          })
          .finally(() => {
            timer.current = setTimeout(() => setState('idle'), COPIED_MS);
          });
      }}
    >
      <span aria-live="polite">{said}</span>
    </button>
  );
}

/** What a friend learns from the link, beside each button that copies it, which names it. */
function NameNotice({ id }: { id: string }) {
  return (
    <span id={id} className="referral-note">
      Your friend sees your name on the sign-in page.
    </span>
  );
}

const REFUSED: Record<ReferralRefusal | 'failed', string> = {
  invalid_code: 'That code isn’t valid. Check it and try again.',
  not_eligible: 'Invite codes are for new accounts. This account can’t use one.',
  already_referred: 'This account already used an invite code.',
  self_referral: 'You can’t use your own invite code.',
  failed: 'Couldn’t check the code. Try again.',
};

/** "Have an invite code?", for an account that may still enter a friend's. */
function ClaimCode({ referral }: { referral: ProviderReferral }) {
  const [open, setOpen] = useState(false);
  const [code, setCode] = useState('');
  const [busy, setBusy] = useState(false);
  const [refused, setRefused] = useState<ReferralRefusal | 'failed'>();
  const [applied, setApplied] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const field = useId();
  const message = useId();
  useEffect(() => {
    if (open) input.current?.focus();
  }, [open]);
  if (applied)
    return (
      <p className="referral-claim-done" role="status">
        Code applied. You get {rewardText(referral)} once you’ve started using River Pilot.
      </p>
    );
  if (!referral.canClaim) return null;
  if (!open)
    return (
      <button type="button" className="referral-link-button" onClick={() => setOpen(true)}>
        Have an invite code?
      </button>
    );
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const entered = enteredCode(code);
    if (!entered || busy) return;
    setBusy(true);
    setRefused(undefined);
    void claimReferral(referral, entered)
      .then((reason) => {
        if (reason) setRefused(reason);
        else setApplied(true);
      })
      .finally(() => setBusy(false));
  };
  return (
    <form className="referral-claim" onSubmit={submit}>
      <label htmlFor={field}>Invite code or link</label>
      <div className="referral-claim-row">
        <input
          id={field}
          ref={input}
          value={code}
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          aria-invalid={refused ? true : undefined}
          aria-describedby={refused ? message : undefined}
          onChange={(event) => {
            setCode(event.target.value);
            setRefused(undefined);
          }}
        />
        <button type="submit" disabled={busy || !enteredCode(code)}>
          {busy ? 'Checking…' : 'Apply'}
        </button>
      </div>
      {refused && (
        <p id={message} className="referral-claim-error" role="alert">
          {REFUSED[refused]}
        </p>
      )}
    </form>
  );
}

/**
 * The time to judge `referral`'s bonus by: the window's live clock, which also ticks as the
 * bonus ends, so its days left stay current while a view stays open and it is never shown past
 * its end, whether or not the service can be read again meanwhile.
 */
function useBonusClock(referral: ProviderReferral | undefined, nowOverride?: number): number {
  const ends = referral?.bonus ? Date.parse(referral.bonus.expiresAt) : undefined;
  const [now] = useLimitClock(nowOverride === undefined, ends);
  return nowOverride ?? now;
}

/**
 * An account's invite in full: what sharing the link gives, the link, how many friends joined,
 * the bonus held now, and where to enter a friend's code. The composer's popover and Settings
 * show the same. For an account that has used all its invites, only what it has.
 */
export function ReferralDetails({
  referral,
  nowOverride,
}: {
  referral: ProviderReferral;
  /** A fixed time, for tests and previews. */
  nowOverride?: number;
}) {
  const now = useBonusClock(referral, nowOverride);
  const bonus = activeBonus(referral, now);
  const filled = Math.min(referral.joined, referral.cap);
  const inviting = canInvite(referral);
  const notice = useId();
  // The link as what may be shortened and the code, which may not.
  const at = referral.url.lastIndexOf(referral.code);
  const codeAt = at < 0 ? referral.url.length : at;
  return (
    <div className="referral-details" key={`${referral.account}:${referral.signIn}`}>
      {inviting && (
        <>
          <p className="referral-pitch">{referralPitch(referral)}</p>
          <div className="referral-link">
            <code
              title={referral.url}
              style={{ '--code-width': `${referral.url.length - codeAt}ch` } as CSSProperties}
            >
              <span className="referral-link-start">{referral.url.slice(0, codeAt)}</span>
              <span className="referral-link-code">{referral.url.slice(codeAt)}</span>
            </code>
            <CopyInviteLink referral={referral} className="primary" notice={notice} />
          </div>
        </>
      )}
      <div className="referral-progress">
        {referral.inviterRewarded && referral.cap <= 12 && (
          <span className="referral-steps" aria-hidden="true">
            {Array.from({ length: referral.cap }, (_, at) => (
              <span key={at} data-filled={at < filled || undefined} />
            ))}
          </span>
        )}
        <span>
          {referralProgress(referral)}
          {bonus && ` · ${bonus.amount} active, ${bonus.left}`}
        </span>
      </div>
      {inviting && <NameNotice id={notice} />}
      <ClaimCode referral={referral} />
    </div>
  );
}

/** What the invite is called, by whether the account gets something for it, or can still invite. */
export function referralTitle(referral: ProviderReferral): string {
  if (!canInvite(referral)) return 'Invites';
  return referral.inviterRewarded ? 'Give usage, get usage' : 'Give a friend more usage';
}

/**
 * The signed-in account's invite, as a chip in the composer's controls where the offer chip
 * sits, which wins while an offer shows. It opens a popover with the invite in full. Hidden
 * from there, it stays away until one of the account's usage limits is reached; the invite
 * itself stays in the status bar's usage limits and in Settings. Never for an account that has
 * used all its invites, or for a thread on a linked host, whose sign-ins are its own.
 */
export function ReferralChip({
  config,
  current,
  linked,
}: {
  config: Config;
  current: string;
  linked: boolean;
}) {
  const referrals = useProviderReferrals();
  const offered = useComposerOfferShown(config, current, linked);
  const dismissed = useReferralChipDismissed();
  const limits = useProviderLimits(dismissed && !linked && !offered && !!referrals?.length);
  const [open, setOpen] = useState(false);
  const anchor = useRef<HTMLSpanElement>(null);
  const chip = useRef<HTMLButtonElement>(null);
  const popover = useRef<HTMLDivElement>(null);
  const heading = useId();
  const close = () => {
    setOpen(false);
    if (popover.current?.contains(document.activeElement)) chip.current?.focus();
  };
  useDismiss(open, anchor, close);
  useEffect(() => {
    if (open) popover.current?.focus();
  }, [open]);
  // The thread's own account first, so a thread on it shows its invite.
  const own = signInOf(config, current);
  const referral = referrals?.find((entry) => entry.account === own) ?? referrals?.find(canInvite);
  const offering = !linked && !offered && !!referral && canInvite(referral);
  // A popover that went with its chip does not come back open.
  if (open && !offering) setOpen(false);
  if (!offering) return null;
  const held = limits?.find((entry) => entry.account === referral.account);
  const reached = !!held && overallLimitTone(allLimitWindows(held)) === 'exhausted';
  if (dismissed && !reached && !open) return null;
  const label = referral.inviterRewarded ? 'Invite · get more usage' : 'Invite a friend';
  const title = `${label}: ${rewardText(referral)} for ${
    referral.inviterRewarded ? 'you both' : 'your friend'
  }`;
  return (
    <span className="composer-offer referral-anchor" ref={anchor}>
      <button
        ref={chip}
        type="button"
        className="model-offer-pill referral-chip"
        aria-label={label}
        aria-haspopup="dialog"
        aria-expanded={open}
        title={title}
        onClick={() => setOpen((shown) => !shown)}
      >
        <GiftIcon className="referral-chip-icon" />
        <span className="model-offer-title">{label}</span>
      </button>
      {open && (
        <div
          ref={popover}
          className="referral-popover"
          role="dialog"
          aria-labelledby={heading}
          tabIndex={-1}
        >
          <strong id={heading} className="referral-heading">
            {referralTitle(referral)}
          </strong>
          <ReferralDetails referral={referral} />
          <div className="referral-popover-footer">
            <button
              type="button"
              className="referral-link-button"
              title="The invite stays in the usage limits and in Settings"
              onClick={() => {
                dismissReferralChip();
                setOpen(false);
                // The chip is gone; the composer's model button is the nearest thing left.
                anchor.current
                  ?.closest('.composer-controls')
                  ?.querySelector<HTMLElement>('.model-button')
                  ?.focus();
              }}
            >
              Hide from composer
            </button>
          </div>
        </div>
      )}
    </span>
  );
}

/**
 * The invite on the card a reached usage limit shows: what inviting a friend gives this
 * account, and the link. Only for an account that gets the reward itself and can still invite,
 * since nothing else here helps with a limit.
 */
export function ReferralLimitAction({ account }: { account: string }) {
  const referral = useReferral(account);
  const notice = useId();
  if (!referral?.inviterRewarded || !canInvite(referral)) return null;
  return (
    <div className="referral-limit-action">
      <strong>Want more usage?</strong>
      <p>
        Invite a friend to River Pilot. When they sign up and start using it, you both get{' '}
        {rewardText(referral)}.
      </p>
      <CopyInviteLink
        referral={referral}
        label="Copy invite link"
        className="primary"
        notice={notice}
      />
      <NameNotice id={notice} />
    </div>
  );
}

/**
 * The invite in the status bar's usage limits: the bonus held now and how long it lasts, or
 * what an invite gives, beside the link. An account that has used all its invites sees only the
 * bonus.
 */
export function ReferralUsageRow({
  account,
  nowOverride,
}: {
  account: string;
  /** A fixed time, for tests and previews. */
  nowOverride?: number;
}) {
  const referral = useReferral(account);
  const now = useBonusClock(referral, nowOverride);
  const notice = useId();
  if (!referral) return null;
  const bonus = activeBonus(referral, now);
  const inviting = canInvite(referral);
  if (!inviting && !bonus) return null;
  return (
    <div className="referral-usage-row">
      <GiftIcon className="referral-usage-icon" />
      <span className="referral-usage-text">
        {bonus ? (
          <>
            Invite bonus: <strong>{bonus.amount}</strong> · {bonus.left}
          </>
        ) : referral.inviterRewarded ? (
          `Invite a friend: you both get ${rewardText(referral)}`
        ) : (
          `Invite a friend: they get ${rewardText(referral)}`
        )}
      </span>
      {inviting && (
        <>
          <CopyInviteLink referral={referral} label="Copy invite link" menu notice={notice} />
          <NameNotice id={notice} />
        </>
      )}
    </div>
  );
}

/** The invite on its provider's page in Settings. */
export function ReferralCard({ account }: { account: string }) {
  const referral = useReferral(account);
  const heading = useId();
  if (!referral) return null;
  return (
    <section className="referral-card" aria-labelledby={heading}>
      <strong id={heading} className="referral-heading">
        {referralTitle(referral)}
      </strong>
      <ReferralDetails referral={referral} />
    </section>
  );
}
