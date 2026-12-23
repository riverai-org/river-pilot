import katex from 'katex';
import { memo, useContext, useLayoutEffect, useRef } from 'react';
import type { ExtraProps } from 'react-markdown';
import { ChatTextDirection } from './chatTypography';

/** The source of a `pre` whose code is tagged `language-<language>`. */
export function fencedSource(node: ExtraProps['node'], language: string): string | undefined {
  const code = node?.children.find((child) => child.type === 'element' && child.tagName === 'code');
  if (
    code?.type !== 'element' ||
    !Array.isArray(code.properties.className) ||
    !code.properties.className.includes(`language-${language}`)
  )
    return undefined;
  return code.children.map((child) => (child.type === 'text' ? child.value : '')).join('');
}

/** Renders `tex` into `element`; TeX that cannot be read shows as its source. */
export function renderTex(element: HTMLElement, tex: string, display: boolean) {
  try {
    katex.render(tex, element, {
      displayMode: display,
      output: 'mathml',
      throwOnError: false,
      strict: false,
      trust: false,
      maxExpand: 1000,
      maxSize: 20,
    });
  } catch {
    // throwOnError covers TeX errors; anything else falls back to the source.
    element.textContent = tex;
  }
}

/**
 * Renders TeX as MathML, which WebKit lays out natively: no KaTeX fonts or
 * inline style attributes, so the packaged CSP is unaffected. KaTeX is
 * bundled, so math shows as math from the first frame.
 */
export const Tex = memo(function Tex({ tex, display }: { tex: string; display: boolean }) {
  const target = useRef<HTMLSpanElement>(null);
  const direction = useContext(ChatTextDirection);
  useLayoutEffect(() => {
    if (target.current) renderTex(target.current, tex, display);
  }, [tex, display]);
  return (
    <span
      ref={target}
      dir={direction !== 'ltr' ? 'ltr' : undefined}
      className={display ? 'markdown-math-block' : 'markdown-math'}
    />
  );
});
