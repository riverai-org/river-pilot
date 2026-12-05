/** `text` on one line, ellipsized by CSS to its container's width. `title` is the
 * full text shown on hover; pass `null` only when an ancestor already shows it,
 * as `ThreadChip`'s `ThreadTooltip` does. */
export function Truncated({ text, title = text }: { text: string; title?: string | null }) {
  return (
    <span className="truncated" title={title ?? undefined}>
      {text}
    </span>
  );
}
