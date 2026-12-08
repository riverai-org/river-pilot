import type { NeedsHuman } from './types';

const OPEN = '\uE200';
/** A marker's body after its opening character: a lowercase kind, a separator, a reference, the close. */
const BODY = /[a-z_]+\uE202([^\uE200\uE201\n]*)\uE201/y;
/** The longest reference taken for a marker's, in UTF-8 bytes as core counts it. */
const REFERENCE_BYTES = 512;
const utf8 = new TextEncoder();

/**
 * `text` without the citation markers a provider left unresolved, as core's
 * `without_markers` takes them out of a finished answer; keep the two in
 * step. Other private-use characters stay: fonts draw icons with them.
 */
export function withoutCitationMarkers(text: string): string {
  let shown = '';
  let rest = text;
  for (let start = rest.indexOf(OPEN); start >= 0; start = rest.indexOf(OPEN)) {
    BODY.lastIndex = start + 1;
    const body = BODY.exec(rest);
    if (!body || utf8.encode(body[1]).length > REFERENCE_BYTES) {
      shown += rest.slice(0, start + 1);
      rest = rest.slice(start + 1);
      continue;
    }
    shown += rest.slice(0, start);
    rest = rest.slice(BODY.lastIndex);
    // A marker follows its sentence after a space; that space goes with it
    // at the end of a line, and is not doubled inside one.
    if (rest === '' || rest.startsWith('\n')) shown = shown.replace(/[ \t]+$/, '');
    else if (shown.endsWith(' ') && rest.startsWith(' ')) rest = rest.slice(1);
  }
  return shown + rest;
}

/**
 * A need as its card shows it. Its words stay as declared wherever they find
 * the need again: its ID, its link, and what an action on it sends.
 */
export function shownNeed<Need extends NeedsHuman>(need: Need): Need {
  const title = withoutCitationMarkers(need.title);
  const body = need.body && withoutCitationMarkers(need.body);
  const blockedOn = need.blockedOn && withoutCitationMarkers(need.blockedOn);
  const context = need.context && withoutCitationMarkers(need.context);
  const recommendation = need.recommendation && withoutCitationMarkers(need.recommendation);
  const recommendations = need.recommendations?.map(withoutCitationMarkers);
  const recommendationsUnchanged =
    recommendations === need.recommendations ||
    (!!recommendations &&
      !!need.recommendations &&
      recommendations.length === need.recommendations.length &&
      recommendations.every((value, index) => value === need.recommendations![index]));
  return title === need.title &&
    body === need.body &&
    blockedOn === need.blockedOn &&
    context === need.context &&
    recommendation === need.recommendation &&
    recommendationsUnchanged
    ? need
    : {
        ...need,
        title,
        body,
        blockedOn,
        context,
        recommendation,
        ...(recommendations !== undefined ? { recommendations } : {}),
      };
}
