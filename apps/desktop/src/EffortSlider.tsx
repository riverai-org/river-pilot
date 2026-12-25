import type { CSSProperties, PointerEvent } from 'react';
import { effortLabel } from './models';

/**
 * A model's reasoning efforts as a slider: one stop per level, lowest first,
 * filled up to the one chosen, whose thumb can be dragged or whose stops
 * clicked. It is a radio group of its levels, so keys and assistive tools
 * move through them as through any choice of one; the arrows step it.
 */
export function EffortSlider({
  levels,
  value,
  disabled,
  choose,
  preview,
}: {
  levels: readonly string[];
  value: string;
  disabled: boolean;
  choose(level: string): void;
  /** When supplied, preview a drag and commit only on release. */
  preview?(level?: string): void;
}) {
  const at = Math.max(0, levels.indexOf(value));
  const span = Math.max(1, levels.length - 1);
  /** The stop nearest where the pointer is along the slider. */
  const nearest = (event: PointerEvent<HTMLDivElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    const thumb = box.height;
    const along = (event.clientX - box.left - thumb / 2) / Math.max(1, box.width - thumb);
    return levels[Math.round(Math.min(1, Math.max(0, along)) * span)];
  };
  const pick = (level: string | undefined) => {
    if (level && level !== value && !disabled) choose(level);
  };
  return (
    <div
      className="effort-slider"
      role="radiogroup"
      aria-label="Reasoning effort"
      aria-disabled={disabled || undefined}
      style={{ '--at': at / span } as CSSProperties}
      onPointerDown={(event) => {
        if (disabled) return;
        event.currentTarget.setPointerCapture?.(event.pointerId);
        (preview ?? pick)(nearest(event));
      }}
      onPointerMove={(event) => {
        if (event.buttons === 1 && !disabled) (preview ?? pick)(nearest(event));
      }}
      onPointerUp={(event) => {
        if (!preview || disabled || !event.currentTarget.hasPointerCapture(event.pointerId)) return;
        const level = nearest(event);
        preview();
        if (level) choose(level);
      }}
      onPointerCancel={() => preview?.()}
      onKeyDown={(event) => {
        const step = { ArrowLeft: -1, ArrowDown: -1, ArrowRight: 1, ArrowUp: 1 }[event.key];
        if (!step) return;
        event.preventDefault();
        const next = levels[Math.min(levels.length - 1, Math.max(0, at + step))];
        pick(next);
        const group = event.currentTarget;
        requestAnimationFrame(() =>
          group.querySelector<HTMLButtonElement>('[aria-checked="true"]')?.focus(),
        );
      }}
    >
      <span className="effort-fill" aria-hidden="true" />
      {levels.map((level, index) => (
        <button
          key={level}
          type="button"
          role="radio"
          aria-checked={index === at}
          tabIndex={index === at ? 0 : -1}
          className={index > at ? 'effort-stop ahead' : 'effort-stop'}
          style={{ '--stop': index / span } as CSSProperties}
          disabled={disabled}
          onClick={() => pick(level)}
        >
          <span className="effort-name">{effortLabel(level)}</span>
        </button>
      ))}
      <span className="effort-thumb" aria-hidden="true" />
    </div>
  );
}
