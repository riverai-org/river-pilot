import { useEffect, useRef } from 'react';
import { drawOverview } from './overviewDraw';

/**
 * Sortie's Overview: the fleet as a globe and the last minutes of its work
 * as a feed, over the page's totals and table. A picture of what those say
 * in words and figures, so it is one image to a reader that cannot see it.
 */
export default function OverviewDisplay() {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => (canvas.current ? drawOverview(canvas.current) : undefined), []);
  return (
    <div className="sortie-overview">
      <canvas
        ref={canvas}
        role="img"
        aria-label="The fleet as a globe, a ring for each warp and an arc for each agent, with the last three minutes of agents in flight and steps reported"
      />
    </div>
  );
}
