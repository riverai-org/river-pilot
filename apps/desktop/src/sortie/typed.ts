/**
 * Words written out a letter at a time, as a console writes them: a copy of
 * what the chat drew is held with its text taken out, and the text is given
 * back from its start as time passes. Its lists, headings and code keep their
 * shape, since only the text inside them is held back; a paragraph or an item
 * that has none of its text yet is out of sight, so no bullet waits alone.
 */
const BLOCKS = 'p, li, h1, h2, h3, h4, h5, h6, pre, blockquote, tr';
/** Letters a millisecond, and the longest any writing takes however long it is. */
const RATE = 0.45;
const LONGEST_MS = 1800;

export function typed(holder: Element) {
  let texts: { node: Text; all: string }[] = [];
  let length = 0;
  let shown = 0;
  let last = 0;
  const write = () => {
    let left = Math.floor(shown);
    for (const { node, all } of texts) {
      const part = all.slice(0, Math.max(0, left));
      if (node.nodeValue !== part) node.nodeValue = part;
      left -= all.length;
    }
    for (const block of holder.querySelectorAll<HTMLElement>(BLOCKS))
      block.hidden = shown < length && block.textContent === '';
  };
  return {
    /**
     * Holds `content` in place of what was held. With `keep`, what was already written stays
     * written, and the writing goes on from there: the same words, grown.
     */
    set(content: Node, now: number, keep: boolean) {
      const was = length;
      holder.replaceChildren(content);
      texts = [];
      length = 0;
      const walk = document.createTreeWalker(holder, NodeFilter.SHOW_TEXT);
      for (let node = walk.nextNode(); node; node = walk.nextNode()) {
        const all = node.nodeValue ?? '';
        texts.push({ node: node as Text, all });
        length += all.length;
      }
      // Words that grow while they are being written keep the time already owed them: a reply
      // that comes faster than it is drawn would otherwise start its wait again at every change
      // and never be written.
      const writing = keep && shown < was;
      shown = keep ? Math.min(shown, length) : 0;
      if (!writing) last = now;
      write();
    },
    /** Writes as much more as the time since the last step allows, or all of it at once. */
    step(now: number, atOnce: boolean) {
      if (shown >= length) return;
      shown = atOnce
        ? length
        : Math.min(length, shown + (now - last) * Math.max(RATE, length / LONGEST_MS));
      last = now;
      write();
    },
    /** Whether all of it is written. */
    done: () => shown >= length,
    clear() {
      holder.replaceChildren();
      texts = [];
      length = 0;
      shown = 0;
    },
  };
}
