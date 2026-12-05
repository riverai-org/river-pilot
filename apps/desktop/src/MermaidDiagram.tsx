import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { ActionMenu, below, atPointer, type MenuAction, type MenuPlace } from './ActionMenu';
import { copyShownImage, copyShownText, SaveIcon, saveShown } from './contentActions';
import { imagePng, svgSize } from './imageExport';
import { chordLabel } from './keys';
import { ZoomLightbox } from './ZoomLightbox';

const renderedDiagrams = new Map<string, string>();

export const MermaidDiagram = memo(function MermaidDiagram({ text }: { text: string }) {
  const [theme, setTheme] = useState(() => document.documentElement.dataset.theme);
  const region = useRef<HTMLDivElement>(null);
  const [expanded, setExpanded] = useState(false);
  const [menu, setMenu] = useState<{ at: MenuPlace; saves: boolean }>();
  const copyButton = useRef<HTMLButtonElement>(null);
  const [result, setResult] = useState<{
    text: string;
    theme: string | undefined;
    svg?: string;
    error?: string;
  }>();

  useEffect(() => {
    const observer = new MutationObserver(() => setTheme(document.documentElement.dataset.theme));
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    });
    return () => observer.disconnect();
  }, []);

  const key = JSON.stringify([text, theme === 'dark']);
  const cached = renderedDiagrams.get(key);
  useEffect(() => {
    if (cached) {
      renderedDiagrams.delete(key);
      renderedDiagrams.set(key, cached);
      return;
    }
    let active = true;
    const timer = setTimeout(() => {
      void import('./mermaidRenderer')
        .then(({ renderDiagram }) => renderDiagram(text, theme === 'dark', () => active))
        .then((svg) => {
          if (!svg) return;
          renderedDiagrams.set(key, svg);
          if (renderedDiagrams.size > 64)
            renderedDiagrams.delete(renderedDiagrams.keys().next().value!);
          if (active) setResult({ text, theme, svg });
        })
        .catch((error: unknown) => {
          if (active)
            setResult({ text, theme, error: `Could not render Mermaid diagram: ${String(error)}` });
        });
    }, 150);
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [text, theme, key, cached]);

  if (cached && result?.svg !== cached) setResult({ text, theme, svg: cached });
  const current = result?.text === text && result.theme === theme ? result : undefined;
  const svg = cached ?? current?.svg ?? (current?.error ? undefined : result?.svg);
  const url = svg && `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;
  const size = useMemo(() => (expanded && svg ? svgSize(svg) : undefined), [expanded, svg]);
  // A failed render closes the expanded view rather than reopening it after a fix.
  if (expanded && !url) setExpanded(false);
  // The diagram is drawn for the pane behind it, so a copy keeps that background.
  const background = () =>
    region.current ? getComputedStyle(region.current).backgroundColor : undefined;
  const copyImage = (anchor: HTMLElement | null) =>
    url && copyShownImage(url, anchor, { background: background() });
  const savePng = (anchor: HTMLElement | null) =>
    url && saveShown('diagram.png', () => imagePng(url, { background: background() }), anchor);
  const saveSvg = (anchor: HTMLElement | null) => svg && saveShown('diagram.svg', svg, anchor);
  /** The menu's actions, confirming at `anchor`, the element it was opened from. */
  const actions = (anchor: HTMLElement, saving: boolean): MenuAction[] => [
    ...(saving
      ? []
      : [
          { label: 'Copy as image', run: () => copyImage(anchor) },
          { label: 'Copy Mermaid source', run: () => copyShownText(text, anchor) },
        ]),
    { label: 'Save as PNG…', run: () => savePng(anchor), separator: !saving },
    { label: 'Save as SVG…', run: () => saveSvg(anchor) },
  ];
  return (
    <>
      <div
        ref={region}
        className="mermaid-diagram"
        role="region"
        aria-label="Mermaid diagram"
        tabIndex={0}
        aria-busy={!cached && !current}
        onContextMenu={(event) => {
          if (!url) return;
          event.preventDefault();
          event.stopPropagation();
          setMenu({ at: atPointer(event, event.currentTarget), saves: false });
        }}
      >
        {url ? (
          <img alt="Mermaid diagram" src={url} />
        ) : current?.error ? (
          <>
            <div role="alert">{current.error}</div>
            <pre>
              <code>{text}</code>
            </pre>
          </>
        ) : (
          <div role="status">Rendering diagram…</div>
        )}
      </div>
      {url && (
        <button
          type="button"
          className="expand-diagram"
          aria-label="Expand diagram"
          title="Expand diagram"
          onClick={() => {
            setExpanded(true);
          }}
        >
          <svg
            viewBox="0 0 16 16"
            width="14"
            height="14"
            fill="none"
            stroke="currentColor"
            strokeWidth="1.3"
            strokeLinecap="round"
            aria-hidden="true"
          >
            <path d="M9.5 2.5h4v4M13.5 2.5 9 7M6.5 13.5h-4v-4M2.5 13.5 7 9" />
          </svg>
        </button>
      )}
      {url && (
        <button
          type="button"
          className="save-diagram"
          aria-label="Save diagram"
          title="Save diagram"
          onClick={(event) => {
            setMenu({ at: below(event.currentTarget), saves: true });
          }}
        >
          <SaveIcon />
        </button>
      )}
      {menu && url && (
        <ActionMenu
          at={menu.at}
          label="Diagram actions"
          actions={actions(menu.at.from as HTMLElement, menu.saves)}
          close={() => setMenu(undefined)}
        />
      )}
      {expanded && url && (
        <ZoomLightbox
          className="diagram-lightbox"
          label="Mermaid diagram"
          closeLabel="Close diagram"
          anchor={region}
          src={url}
          size={size}
          alt="Mermaid diagram"
          copy={() => copyImage(copyButton.current)}
          actions={
            <>
              <button
                ref={copyButton}
                type="button"
                className="lightbox-action"
                title={`Copy diagram as an image (${chordLabel('cmd+c')})`}
                onClick={(event) => {
                  copyImage(event.currentTarget);
                }}
              >
                Copy
              </button>
              <button
                type="button"
                className="lightbox-action"
                onClick={(event) => {
                  savePng(event.currentTarget);
                }}
              >
                Save as PNG…
              </button>
              <button
                type="button"
                className="lightbox-action"
                onClick={(event) => {
                  saveSvg(event.currentTarget);
                }}
              >
                Save as SVG…
              </button>
            </>
          }
          close={() => setExpanded(false)}
        />
      )}
    </>
  );
});
