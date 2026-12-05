import mermaid from 'mermaid';
import DOMPurify from 'dompurify';

let pending: Promise<unknown> = Promise.resolve();

export function renderDiagram(
  text: string,
  dark: boolean,
  active: () => boolean,
): Promise<string | undefined> {
  const result = pending.then(async () => {
    if (!active()) return;
    if (text.length > 50_000) throw new Error('Mermaid source exceeds 50,000 characters');
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: 'strict',
      suppressErrorRendering: true,
      theme: dark ? 'dark' : 'default',
      look: 'classic',
      htmlLabels: false,
      flowchart: { htmlLabels: false },
      maxTextSize: 50_000,
      maxEdges: 500,
      secure: [
        'secure',
        'securityLevel',
        'startOnLoad',
        'suppressErrorRendering',
        'theme',
        'look',
        'themeCSS',
        'themeVariables',
        'fontFamily',
        'htmlLabels',
        'flowchart',
        'maxTextSize',
        'maxEdges',
      ],
    });
    const { svg } = await mermaid.render(`mermaid-${crypto.randomUUID()}`, text);
    const clean = DOMPurify.sanitize(svg, {
      USE_PROFILES: { svg: true, svgFilters: true },
      FORBID_TAGS: ['foreignObject', 'a', 'image'],
      RETURN_DOM_FRAGMENT: true,
    });
    const diagram = clean.querySelector('svg');
    if (!diagram) throw new Error('Mermaid returned no SVG diagram');
    const viewBox = diagram
      .getAttribute('viewBox')
      ?.trim()
      .split(/[\s,]+/)
      .map(Number);
    if (viewBox?.length === 4 && viewBox[2] > 0 && viewBox[3] > 0) {
      diagram.setAttribute('width', String(viewBox[2]));
      diagram.setAttribute('height', String(viewBox[3]));
    }
    return diagram.outerHTML;
  });
  pending = result.catch(() => {});
  return result;
}
