import {
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ClipboardEventHandler,
  type ReactNode,
} from 'react';

/** The collapsed height in px: about six lines. A context this tall or shorter shows whole. */
const COLLAPSED = 132;
/** A context only a little taller shows whole too: a button that reveals two lines is noise. */
const SLACK = 44;

/**
 * What a thread wrote to explain a decision, above its answer form. A long one
 * starts as its first lines with a fade and a "Show more" button, so the
 * options and Send stay in view; opened, it shows whole.
 */
export function DecisionContext({
  className,
  dir,
  onCopy,
  collapsed = COLLAPSED,
  children,
}: {
  className: string;
  dir?: 'auto' | 'ltr' | 'rtl';
  onCopy?: ClipboardEventHandler<HTMLDivElement>;
  /** The height in px a long context is cut to. */
  collapsed?: number;
  children: ReactNode;
}) {
  const content = useRef<HTMLDivElement>(null);
  const [long, setLong] = useState(false);
  const [expanded, setExpanded] = useState(false);
  const id = useId();
  useLayoutEffect(() => {
    const element = content.current;
    if (!element) return;
    const measure = () => setLong(element.scrollHeight > collapsed + SLACK);
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, [collapsed]);
  const cut = long && !expanded;
  return (
    <div className="decision-context">
      <div
        id={id}
        className="decision-context-text"
        data-cut={cut || undefined}
        style={cut ? { maxHeight: collapsed } : undefined}
      >
        <div ref={content} className={className} dir={dir} onCopy={onCopy}>
          {children}
        </div>
      </div>
      {long && (
        <button
          type="button"
          className="decision-context-more"
          aria-expanded={expanded}
          aria-controls={id}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? 'Show less' : 'Show more'}
        </button>
      )}
    </div>
  );
}
