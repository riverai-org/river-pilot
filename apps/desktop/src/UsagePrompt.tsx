import { useState } from 'react';
import { USAGE_DISCLOSURE } from './PrivacySettings';

/**
 * The first-launch card: in a build that reports usage analytics it asks,
 * once, whether to share them, already checked, and nothing is sent until it
 * is answered. It hides at once on Continue and returns, with the choice
 * kept, if saving fails.
 */
export function UsagePrompt({
  usage,
  answer,
}: {
  /**
   * Whether usage analytics are on, in a build that reports them and until
   * the card has asked; absent, the card does not show.
   */
  usage?: boolean;
  /** Saves the choice. */
  answer(usage: boolean): Promise<void>;
}) {
  // The user's own choice once they change it; until then the setting as
  // it arrives, which may come after the card shows.
  const [choice, setChoice] = useState<boolean>();
  const [saving, setSaving] = useState(false);
  if (saving || usage === undefined) return null;
  const shares = choice ?? usage;
  return (
    <section className="usage-prompt" role="dialog" aria-label="Usage analytics">
      <label className="check">
        <input
          type="checkbox"
          checked={shares}
          onChange={(event) => setChoice(event.target.checked)}
        />
        <span>Share usage analytics</span>
      </label>
      <p className="muted">{USAGE_DISCLOSURE}</p>
      <div className="row">
        <span className="note">Change any time in Settings → Privacy.</span>
        <button
          type="button"
          className="primary"
          onClick={() => {
            setSaving(true);
            answer(shares).catch(() => setSaving(false));
          }}
        >
          Continue
        </button>
      </div>
    </section>
  );
}
