import { useEffect, useState } from 'react';
import { darkInLight, offerColours } from './HowItWorks';
import { useSignIn } from './ChatgptControls';
import { PageLink } from './PageLink';
import { report } from './report';
import { refreshSharing, setSharing, useProviderSharing } from './sharingOffers';
import { SettingsGroup } from './settingsSearch';
import type { ProviderPreset, SharingOffer } from './types';

/**
 * Data sharing a provider offers (crates/core/src/sharing.rs). Everything
 * said about what is shared is the provider's own: its title, disclosure and
 * policy. River Pilot's words here only say how to answer. A failure is reported
 * (`report`), and the view says only that the choice was not saved.
 */

const CHANGED = 'This changed since it was shown. Read it again before you choose.';
export const NOT_SAVED = 'Your choice was not saved. Try again.';

/** The provider's disclosure, with its policy. */
function Disclosure({ offer }: { offer: SharingOffer }) {
  if (!offer.disclosure && !offer.policyUrl) return null;
  return (
    <p className="muted sharing-disclosure">
      {offer.disclosure}
      {offer.policyUrl && (
        <>
          {offer.disclosure && ' '}
          <PageLink url={offer.policyUrl} />
        </>
      )}
    </p>
  );
}

/**
 * The switch for `offer`'s data sharing, as its provider words it: a click
 * shows at once and holds while the host records it, and the state the
 * provider answers with confirms it. Words that changed meanwhile are shown
 * in its place, to choose again. Sharing the provider no longer offers can
 * only be turned off.
 */
export function SharingSwitch({ offer, later }: { offer: SharingOffer; later?(): void }) {
  const [saving, setSaving] = useState<boolean | null>(null);
  const [changed, setChanged] = useState(false);
  const [failed, setFailed] = useState(false);
  const save = (enabled: boolean) => {
    setSaving(enabled);
    setChanged(false);
    setFailed(false);
    setSharing(offer, enabled)
      .then(setChanged)
      .catch((error: unknown) => {
        setFailed(true);
        void report(error);
      })
      .finally(() => setSaving(null));
  };
  const checked = saving ?? offer.enabled;
  const [intro, ...details] = later ? (offer.disclosure ?? '').split('\n\n') : [];
  const expandedText = details.join('\n\n');
  return (
    <div className="sharing-switch" aria-busy={saving !== null}>
      {intro && expandedText && <p className="first-run-what">{intro}</p>}
      <label className="check">
        <input
          type="checkbox"
          checked={checked}
          disabled={saving !== null || (!offer.offered && !checked)}
          onChange={(event) => save(event.target.checked)}
        />
        <span>{offer.offered ? offer.title : `Share data with ${offer.name}`}</span>
      </label>
      {intro && expandedText ? (
        <details>
          <summary>Learn more about what’s shared</summary>
          <Disclosure offer={{ ...offer, disclosure: expandedText }} />
        </details>
      ) : (
        <Disclosure offer={offer} />
      )}
      {changed && <p role="status">{CHANGED}</p>}
      {failed && <p role="alert">{NOT_SAVED}</p>}
      {later && (
        <>
          <span className="muted">You can change this any time in Settings → Privacy.</span>
          <button className="link" disabled={saving !== null} onClick={later}>
            Set up later
          </button>
        </>
      )}
    </div>
  );
}

/**
 * Settings → Privacy → Shared with providers: one switch for each signed-in
 * provider that offers data sharing, or has it on, read again as the page
 * opens. Nothing while none does.
 */
export function SharedWithProviders() {
  const offers = useProviderSharing();
  useEffect(() => {
    void refreshSharing();
  }, []);
  if (!offers?.length) return null;
  return (
    <SettingsGroup title="Shared with providers">
      {offers.map((offer) => (
        <section key={offer.account} aria-label={offer.name} className="sharing-provider">
          <h4>
            {offer.name}
            {offer.email && <span className="muted"> · {offer.email}</span>}
          </h4>
          <SharingSwitch offer={offer} />
        </section>
      ))}
    </SettingsGroup>
  );
}

/**
 * The check the model menu asks for: given to the words, sign-in and
 * account it was shown, so words that change, or another sign-in, ask
 * again.
 */
export interface SharingConsent {
  account: string;
  version: SharingOffer['version'];
  signIn: number;
}

/** Whether `consent` was given to the words and sign-in `offer` shows now. */
export const consentFor = (consent: SharingConsent | null, offer: SharingOffer) =>
  !!consent &&
  consent.account === offer.account &&
  consent.version === offer.version &&
  consent.signIn === offer.signIn;

/**
 * Asks, in the model menu, for the data sharing a model's provider needs
 * before the model is chosen: the provider's offer as its preset promotes
 * it (`preset`'s offer, else the provider's name), its disclosure's first
 * paragraph, and a box that is never checked until the user checks it. The
 * rest of the disclosure, and its policy, open under it.
 */
export function ModelSharingAsk({
  offer,
  preset,
  checked,
  check,
  changed,
  disabled,
}: {
  offer: SharingOffer;
  preset?: ProviderPreset;
  checked: boolean;
  check(checked: boolean): void;
  changed: boolean;
  disabled: boolean;
}) {
  // The words are the service's own, as it promotes the offer now; the
  // preset gives only its colours.
  const promoted = preset?.offer;
  const promotion = offer.promotion;
  const [open, setOpen] = useState(false);
  /** Opens or closes how sharing works, from its link, its Close or its Done. */
  const toggle = () => {
    setOpen(!open);
  };
  return (
    <section
      className="model-sharing setup-offer"
      aria-label={`${offer.name} data sharing`}
      style={promoted && offerColours(promoted)}
      data-branded={!!promoted?.ground?.length || undefined}
      data-dark-light={(promoted && darkInLight(promoted)) || undefined}
    >
      <div className="setup-offer-head">
        <strong className="setup-offer-title">{promotion?.title ?? offer.name}</strong>
        {open ? (
          <button type="button" className="model-sharing-close" onClick={toggle}>
            Close
            <svg viewBox="0 0 12 12" width="10" height="10" aria-hidden="true">
              <path
                d="M3 3l6 6M9 3 3 9"
                fill="none"
                stroke="currentColor"
                strokeWidth="1.6"
                strokeLinecap="round"
              />
            </svg>
          </button>
        ) : (
          promotion && <span className="setup-offer-badge">{promotion.label}</span>
        )}
      </div>
      <p className="setup-offer-text">
        {promotion && `${promotion.text} `}
        {!open && (
          <button type="button" className="model-sharing-how" aria-expanded={open} onClick={toggle}>
            How sharing works
          </button>
        )}
      </p>
      {open && (
        <div className="model-sharing-more">
          <Disclosure offer={offer} />
          <p className="model-sharing-later">You can change this any time in Settings → Privacy.</p>
          <button type="button" className="model-sharing-done" onClick={toggle}>
            Done
          </button>
        </div>
      )}
      {/* The whole row takes the click; the box sits at its end. */}
      <label className="model-sharing-choice">
        <span>{offer.title}</span>
        <input
          type="checkbox"
          checked={checked}
          disabled={disabled}
          onChange={(event) => check(event.target.checked)}
        />
      </label>
      {changed && <p role="status">{CHANGED}</p>}
    </section>
  );
}

/**
 * The offer a sign-in's provider promotes, as a pill at the end of the model
 * menu's search field: its title and Try it. Clicking it picks the model it
 * is for (`use`), whose ask then opens beside the list; picked, it says so.
 * Without the preset's offer, the provider's name.
 */
export function ModelOfferPill({
  offer,
  preset,
  picked,
  use,
}: {
  offer: SharingOffer;
  preset?: ProviderPreset;
  picked: boolean;
  use(): void;
}) {
  const promoted = preset?.offer;
  const label = offer.promotion?.title ?? offer.name;
  const action = picked ? 'Selected' : 'Try it';
  return (
    <button
      type="button"
      className="model-offer-pill"
      aria-label={`${label} — ${action}`}
      title={`${label} — ${action}`}
      aria-pressed={picked}
      style={promoted && offerColours(promoted)}
      onClick={use}
    >
      <span className="model-offer-dot" aria-hidden="true" />
      <span className="model-offer-title">{label}</span>
      <span className="model-offer-try">{action}</span>
    </button>
  );
}

/**
 * The data sharing of `account` on a provider's refusal for data not
 * shared: a button that shows its switch, read again as it opens.
 */
export function SharingReview({ account }: { account: string }) {
  const [open, setOpen] = useState(false);
  const offers = useProviderSharing();
  const [reading, setReading] = useState(false);
  const offer = offers?.find((candidate) => candidate.account === account);
  if (!open)
    return (
      <button
        type="button"
        className="primary"
        onClick={() => {
          setOpen(true);
          setReading(true);
          void refreshSharing().finally(() => setReading(false));
        }}
      >
        Review data sharing
      </button>
    );
  if (offer) return <SharingSwitch offer={offer} />;
  return (
    <p className="muted" role="status">
      {reading ? 'Reading what the provider offers…' : 'The provider offers no data sharing now.'}
    </p>
  );
}

/**
 * Signs `account` in again, as a provider asks to show terms that its sign-in
 * page records: out of the session it has, then in through the browser. A
 * failure is reported; the card says only that it did not work.
 */
export function SignInAgain({ account }: { account: string }) {
  const { status, phase, error, perform } = useSignIn(account);
  const failure = error || status?.error || '';
  useEffect(() => {
    if (failure) void report(failure);
  }, [failure]);
  const again = async () => {
    if (status?.signedIn && !status.requiresReauth && (await perform('sign_out')) === undefined)
      return;
    await perform('begin');
  };
  return (
    <>
      <button
        type="button"
        className="primary"
        disabled={!status || phase !== null || status.pending}
        onClick={() => void again()}
      >
        Sign in again
      </button>
      {(phase === 'begin' || status?.pending) && (
        <p className="muted" role="status">
          {phase === 'begin' ? 'Opening your browser…' : 'Finish signing in in your browser.'}
        </p>
      )}
      {failure && <p role="alert">Couldn’t sign in again. Try again.</p>}
    </>
  );
}
