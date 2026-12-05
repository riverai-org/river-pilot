/** River Pilot's PR status block, set apart from the sender's words. */
export function PrStatus({ text }: { text: string }) {
  const [header, ...lines] = text.split('\n');
  return (
    <section className="peer-pr-status" aria-label="PR status from River Pilot">
      <div className="peer-pr-status-header">{header}</div>
      <pre>{lines.join('\n')}</pre>
    </section>
  );
}
