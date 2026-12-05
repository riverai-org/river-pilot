import type { ReactNode } from 'react';

/**
 * The head of a destination page: its name, one line of counts, and the
 * page's own controls at the far edge. `counts` is absent while the page's
 * data loads.
 */
export function DestinationHeader({
  name,
  counts,
  children,
}: {
  name: string;
  counts?: string;
  children?: ReactNode;
}) {
  return (
    <header className="destination-header">
      <h1>{name}</h1>
      {counts && <span className="destination-counts">{counts}</span>}
      {children}
    </header>
  );
}
