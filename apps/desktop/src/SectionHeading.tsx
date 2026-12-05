import type { ReactNode } from 'react';

/** A collapsible section's heading: caret, label, and count at the right edge, the same in every section that uses it. */
export function SectionHeading({
  label,
  count,
  expanded,
  setExpanded,
  children,
}: {
  label: string;
  count: number;
  expanded: boolean;
  setExpanded(expanded: boolean): void;
  children?: ReactNode;
}) {
  return (
    <h2 className="section-heading">
      <button
        className="section-toggle"
        aria-expanded={expanded}
        onClick={() => {
          setExpanded(!expanded);
        }}
      >
        <span className="caret" aria-hidden="true">
          {expanded ? '▾' : '▸'}
        </span>
        {label}
        {children}
        <span className="count">{count}</span>
      </button>
    </h2>
  );
}
