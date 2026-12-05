// @vitest-environment jsdom
import { readFileSync } from 'node:fs';
import { beforeAll, expect, test } from 'vitest';

/** Each message's computed spacing, read once: jsdom recomputes a `padding`
 * that holds a `var()`, as an assistant message's does, wrongly on a second
 * read. */
const computed = new Map<string, { position: string; paddingBottom: string }>();
const style = (id: string) => computed.get(id)!;

beforeAll(() => {
  const sheet = document.createElement('style');
  sheet.textContent = readFileSync(`${import.meta.dirname}/../src/style.css`, 'utf8');
  document.head.append(sheet);
  const card = (id: string, kind = 'recovery') =>
    `<article class="message ${kind}" id="${id}"><details><summary>Resumed</summary></details><div class="message-meta"></div></article>`;
  const span = (rows: string) =>
    `<details class="message trace work-block collapsed-updates" open><summary>Updates</summary><div class="work-content">${rows}</div></details>`;
  document.body.innerHTML = `
    <div class="messages-content">
      ${card('top')}
      ${span(`${card('first')}${card('middle')}${card('last', 'assistant')}`)}
      ${span(card('only'))}
    </div>`;
  for (const element of document.querySelectorAll<HTMLElement>('[id]')) {
    const { position, paddingBottom } = getComputedStyle(element);
    computed.set(element.id, { position, paddingBottom });
  }
});

/** A message's copy and fork row sits in its bottom padding, so the message
 * places it and leaves it the room a top-level message does: anywhere in an
 * opened span, its last or only message too, or the row lands over the text. */
test.each(['first', 'middle', 'last', 'only'])(
  'a message in an opened span holds its own meta row (%s)',
  (id) => {
    expect(style(id).position).toBe('relative');
    expect(style(id).position).toBe(style('top').position);
    expect(style(id).paddingBottom).toBe(style('top').paddingBottom);
  },
);
