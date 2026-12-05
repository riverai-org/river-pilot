import { describe, expect, it } from 'vitest';
import {
  captureTranscriptAnchor,
  readTranscriptAnchor,
  transcriptAnchorPosition,
} from '../src/transcriptAnchor';

function setup() {
  const viewport = { scrollTop: 120, getBoundingClientRect: () => ({ top: 0 }) };
  const content = {
    height: 1000,
    getBoundingClientRect() {
      return { height: this.height };
    },
    children: [0, 100, 200, 300].map((offset) => ({
      offset,
      isConnected: true,
      hasAttribute: () => offset === 0,
      getBoundingClientRect() {
        return {
          top: this.offset - viewport.scrollTop,
          bottom: this.offset + 80 - viewport.scrollTop,
        };
      },
    })),
  };
  return {
    viewport,
    content,
    capture: () =>
      captureTranscriptAnchor(
        viewport as unknown as HTMLElement,
        content as unknown as HTMLElement,
      ),
    prepend: () => {
      content.height += 500;
      content.children.forEach((row) => {
        row.offset += 500;
      });
    },
  };
}

describe('saved transcript anchors', () => {
  it('restores the same message offset after a cold page has different preceding content', () => {
    const viewport = { scrollTop: 120, getBoundingClientRect: () => ({ top: 20 }) };
    let top = -5;
    const row = {
      dataset: { itemId: 'message-42' },
      hasAttribute: () => true,
      getBoundingClientRect: () => ({ top, bottom: top + 80 }),
    };
    const content = { children: [row] };
    const anchor = readTranscriptAnchor(
      viewport as HTMLElement,
      content as unknown as HTMLElement,
    )!;
    expect(anchor).toEqual({ id: 'message-42', offset: -25 });
    viewport.scrollTop = 0;
    top = 520;
    expect(
      transcriptAnchorPosition(viewport as HTMLElement, content as unknown as HTMLElement, anchor),
    ).toBe(525);
  });

  it('saves a position on a row not written yet as the item it stands for, and finds the row from it', () => {
    const viewport = { scrollTop: 0, getBoundingClientRect: () => ({ top: 0 }) };
    const row = {
      dataset: { itemId: 'answer-question', anchorId: 'question', answerIds: 'question' },
      hasAttribute: () => true,
      getBoundingClientRect: () => ({ top: 40, bottom: 120 }),
    };
    const content = { children: [row] };
    const anchor = readTranscriptAnchor(
      viewport as HTMLElement,
      content as unknown as HTMLElement,
    )!;
    expect(anchor).toEqual({ id: 'question', offset: 40 });
    expect(
      transcriptAnchorPosition(viewport as HTMLElement, content as unknown as HTMLElement, anchor),
    ).toBe(0);
  });

  it('finds a saved tool in a regrouped work block and reports a deleted anchor', () => {
    const viewport = { scrollTop: 0, getBoundingClientRect: () => ({ top: 0 }) };
    const content = {
      children: [
        {
          dataset: { itemId: 'first-tool', scrollItems: 'first-tool saved-tool last-tool' },
          getBoundingClientRect: () => ({ top: 50 }),
        },
      ],
    };
    const anchor = { id: 'saved-tool', offset: -10 };
    expect(
      transcriptAnchorPosition(viewport as HTMLElement, content as unknown as HTMLElement, anchor),
    ).toBe(60);
    expect(
      transcriptAnchorPosition(viewport as HTMLElement, content as unknown as HTMLElement, {
        ...anchor,
        id: 'deleted',
      }),
    ).toBeNull();
  });
});

describe('prepending transcript pages', () => {
  it('keeps the first visible message at the same position and ignores new content below it', () => {
    const { viewport, content, capture, prepend } = setup();
    const restore = capture();
    const top = content.children[1].getBoundingClientRect().top;
    prepend();
    content.height += 200;
    restore();
    expect(viewport.scrollTop).toBe(620);
    expect(content.children[1].getBoundingClientRect().top).toBe(top);
  });

  it('uses another visible row if pagination regroups the first work block', () => {
    const { viewport, content, capture, prepend } = setup();
    const restore = capture();
    content.children[1].isConnected = false;
    prepend();
    restore();
    expect(viewport.scrollTop).toBe(620);
  });

  it('falls back to the content height delta when every prior row was regrouped', () => {
    const { viewport, content, capture, prepend } = setup();
    const restore = capture();
    content.children.forEach((row) => {
      row.isConnected = false;
    });
    prepend();
    restore();
    expect(viewport.scrollTop).toBe(620);
  });
});
