// @vitest-environment jsdom
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { Markdown } from '../src/Markdown';
import { ThreadTitles } from '../src/hooks';
import { markdownUrl } from '../src/markdownTree';
import {
  applyShownEdit,
  composerText,
  matchThreads,
  mentionQuery,
  mentionToken,
  shownOffset,
  snapSelection,
  threadReference,
  writtenOffset,
  type MentionCandidate,
} from '../src/threadMentions';

const threads: MentionCandidate[] = [
  {
    id: 'a',
    title: 'River Pilot session referencing',
    lastUsedAt: '2026-10-16T10:00:00Z',
    placement: 'active',
  },
  {
    id: 'b',
    title: 'Referencing cleanup',
    lastUsedAt: '2026-10-15T10:00:00Z',
    placement: 'active',
  },
  {
    id: 'c',
    title: 'Old referencing notes',
    lastUsedAt: '2026-10-14T10:00:00Z',
    placement: 'retired',
  },
  {
    id: 'd',
    title: 'Référence française',
    lastUsedAt: '2026-10-17T10:00:00Z',
    placement: 'backlog',
  },
  {
    id: 'me',
    title: 'Current thread referencing',
    lastUsedAt: '2026-10-18T10:00:00Z',
    placement: 'active',
  },
];

describe('mention queries', () => {
  it('finds the @ query under the caret and nowhere else', () => {
    expect(mentionQuery('look at @bos', 12)).toEqual({ start: 8, end: 12, query: 'bos' });
    expect(mentionQuery('@', 1)).toEqual({ start: 0, end: 1, query: '' });
    expect(mentionQuery('mail me@example.com', 19)).toBeUndefined();
    expect(mentionQuery('look at @bos now', 12)).toEqual({ start: 8, end: 12, query: 'bos' });
    expect(mentionQuery('done @bos ', 10)).toBeUndefined();
  });

  it('ranks title prefixes before word prefixes before substrings, newest first', () => {
    expect(matchThreads(threads, 'ref', 'me').map((t) => t.id)).toEqual(['d', 'b', 'a', 'c']);
    expect(matchThreads(threads, '', 'me').map((t) => t.id)).toEqual(['d', 'a', 'b', 'c']);
    expect(matchThreads(threads, 'ENCING', 'me').map((t) => t.id)).toEqual(['a', 'b', 'c']);
    expect(matchThreads(threads, 'zzz', 'me')).toEqual([]);
    expect(matchThreads(threads, 'ref', 'me', 2).map((t) => t.id)).toEqual(['d', 'b']);
  });

  it('inserts a link the backend and renderer both resolve', () => {
    const token = mentionToken({ id: 'a-1', title: 'Fix [draft] titles' });
    expect(token).toBe('[@Fix  draft  titles](thread:a-1)');
    expect(threadReference('thread:a-1')).toBe('a-1');
    expect(threadReference('thread:')).toBeUndefined();
    expect(threadReference('https://example.test/thread:a-1')).toBeUndefined();
    expect(markdownUrl('thread:a-1', 'href')).toBe('thread:a-1');
    expect(markdownUrl('javascript:alert(1)', 'href')).toBe('');
  });
});

describe('mention rendering', () => {
  const render = (text: string) => {
    const container = document.createElement('div');
    container.innerHTML = renderToStaticMarkup(
      <ThreadTitles.Provider value={{ known: 'Renamed thread' }}>
        <Markdown text={text} />
      </ThreadTitles.Provider>,
    );
    return container;
  };

  it("keeps a mention's written label, and names the thread as it is now in its tooltip", () => {
    const chip = render('See [@Old title](thread:known) first.').querySelector(
      'button.thread-mention',
    );
    expect(chip?.textContent).toBe('@Old title');
    expect(chip?.getAttribute('title')).toBe('Open Renamed thread');
  });

  it("keeps a mention's label as its thread is renamed", () => {
    const chip = (title: string) => {
      const container = document.createElement('div');
      container.innerHTML = renderToStaticMarkup(
        <ThreadTitles.Provider value={{ known: title }}>
          <Markdown text="See [@Plan](thread:known)." />
        </ThreadTitles.Provider>,
      );
      return container.querySelector('button.thread-mention')!;
    };
    for (const title of ['Plan', 'Plan v2', 'Shipped plan']) {
      expect(chip(title).textContent).toBe('@Plan');
      expect(chip(title).getAttribute('title')).toBe(`Open ${title}`);
    }
  });

  it('renders every pasted reference in mixed text as a chip', () => {
    const copied = mentionToken({ id: 'known', title: 'Renamed thread' });
    expect(copied).toBe('[@Renamed thread](thread:known)');
    expect(threadReference(copied.slice(copied.indexOf('(') + 1, -1))).toBe('known');
    const chips = [
      ...render(
        `Thread ID: 6150db3a is plain text; ${copied} and [@Gone](thread:gone) are chips.`,
      ).querySelectorAll('button.thread-mention'),
    ];
    expect(chips.map((chip) => chip.textContent)).toEqual(['@Renamed thread', '@Gone']);
  });

  it('keeps the written label for a thread this River Pilot does not have', () => {
    const chip = render('See [@Elsewhere](thread:gone).').querySelector('button.thread-mention');
    expect(chip?.textContent).toBe('@Elsewhere');
    expect(chip?.hasAttribute('disabled')).toBe(true);
  });
});

describe('composer chips', () => {
  const link = '[@Chief of Staff](thread:af83e517-0737)';
  const text = `Ask ${link} that`;
  const view = composerText(text);
  const chipStart = 4;
  const chipEnd = 4 + '@Chief of Staff'.length;

  it('shows each thread link as its label', () => {
    expect(view.shown).toBe('Ask @Chief of Staff that');
    expect(view.mentions).toEqual([
      {
        id: 'af83e517-0737',
        label: '@Chief of Staff',
        text: '@Chief of Staff',
        start: 4,
        end: 4 + link.length,
        shownStart: chipStart,
        shownEnd: chipEnd,
      },
    ]);
    expect(composerText('[not a mention](thread:x) [@x](https://x)').mentions).toEqual([]);
  });

  it('maps offsets between the shown and written text', () => {
    expect(writtenOffset(view, 2, 'start')).toBe(2);
    expect(writtenOffset(view, chipStart + 3, 'start')).toBe(4);
    expect(writtenOffset(view, chipStart + 3, 'end')).toBe(4 + link.length);
    expect(writtenOffset(view, chipEnd + 1, 'start')).toBe(4 + link.length + 1);
    expect(shownOffset(view, 4 + link.length + 1)).toBe(chipEnd + 1);
    expect(shownOffset(view, 10)).toBe(chipEnd);
  });

  it('edits plain text around chips without touching the link', () => {
    const typed = applyShownEdit(text, 'Ask @Chief of Staff that!', 25);
    expect(typed.text).toBe(`${text}!`);
    const before = applyShownEdit(text, 'Please ask @Chief of Staff that', 7);
    expect(before.text).toBe(`Please ask ${link} that`);
  });

  it('removes a whole chip when any part of it is deleted', () => {
    const backspace = applyShownEdit(text, 'Ask @Chief of Staf that', chipEnd - 1);
    expect(backspace).toMatchObject({
      text: 'Ask  that',
      caret: 4,
      shown: 'Ask  that',
      shownCaret: 4,
    });
    const forward = applyShownEdit(text, 'Ask Chief of Staff that', chipStart);
    expect(forward.text).toBe('Ask  that');
  });

  it('places a backspace by the caret when the text repeats around it', () => {
    const repeated = '[@Bob](thread:b)b';
    expect(applyShownEdit(repeated, '@Bob', 3).text).toBe('b');
    expect(applyShownEdit(repeated, '@Bob', 4).text).toBe('[@Bob](thread:b)');
  });

  it('types after a chip, never into it', () => {
    expect(applyShownEdit(text, 'Ask @Chiefx of Staff that', chipStart + 7).text).toBe(
      `Ask ${link}x that`,
    );
  });

  it('turns a pasted or completed link into a chip', () => {
    const pasted = applyShownEdit('Ask  that', `Ask ${link} that`, 4 + link.length);
    expect(pasted.text).toBe(text);
    expect(pasted.shown).toBe(view.shown);
    expect(pasted.shownCaret).toBe(chipEnd);
  });

  it('replaces a selected chip with exactly the typed or pasted text', () => {
    const chip = '[@Bob](thread:b)';
    expect(applyShownEdit(chip, '@', 1, [0, 4]).text).toBe('@');
    expect(applyShownEdit(chip, '@Bill', 5, [0, 4]).text).toBe('@Bill');
    expect(applyShownEdit(`a ${chip} c`, 'a x c', 3, [2, 6]).text).toBe('a x c');
  });

  it('moves the caret over a chip as one unit', () => {
    const at = (offset: number) => [offset, offset] as const;
    expect(snapSelection(view, chipStart + 1, chipStart + 1, at(chipStart))).toEqual([
      chipEnd,
      chipEnd,
    ]);
    expect(snapSelection(view, chipEnd - 1, chipEnd - 1, at(chipEnd))).toEqual([
      chipStart,
      chipStart,
    ]);
    expect(snapSelection(view, chipStart + 2, chipStart + 2, at(0))).toEqual([
      chipStart,
      chipStart,
    ]);
    expect(snapSelection(view, chipEnd - 2, chipEnd - 2, at(0))).toEqual([chipEnd, chipEnd]);
  });

  it('grows and shrinks a selection across a chip in one step', () => {
    expect(snapSelection(view, 1, chipStart + 3, [1, 1])).toEqual([1, chipEnd]);
    expect(snapSelection(view, 1, chipStart + 1, [1, chipStart])).toEqual([1, chipEnd]);
    expect(snapSelection(view, 1, chipEnd - 1, [1, chipEnd])).toEqual([1, chipStart]);
    expect(snapSelection(view, chipEnd - 1, 22, [chipEnd, 22])).toEqual([chipStart, 22]);
    expect(snapSelection(view, chipStart + 1, 22, [chipStart, 22])).toEqual([chipEnd, 22]);
    expect(snapSelection(view, 1, 2, [1, 1])).toEqual([1, 2]);
  });
});
