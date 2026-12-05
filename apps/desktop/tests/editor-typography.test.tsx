// @vitest-environment jsdom
import { act, useRef } from 'react';
import { createRoot } from 'react-dom/client';
import { EditorView } from '@codemirror/view';
import { history, undoDepth } from '@codemirror/commands';
import { afterEach, expect, it, vi } from 'vitest';
import { setEditorFont } from '../src/editorFont';
import { useEditorTypography } from '../src/editorTypography';

function Typography({ editor }: { editor: EditorView }) {
  const view = useRef(editor);
  useEditorTypography(view);
  return null;
}

afterEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it('refreshes same-height font metrics while retaining document, selection, undo and scroll', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  // jsdom has no font layout. Keep line heights fixed while character width changes.
  const rect = new DOMRect(0, 0, 200, 20);
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue(rect);
  const createRange = document.createRange.bind(document);
  vi.spyOn(document, 'createRange').mockImplementation(() => {
    const range = createRange();
    range.getBoundingClientRect = () => rect;
    range.getClientRects = () => [rect] as unknown as DOMRectList;
    return range;
  });
  for (const property of ['clientWidth', 'offsetWidth'] as const) {
    vi.spyOn(HTMLElement.prototype, property, 'get').mockReturnValue(200);
  }
  for (const property of ['clientHeight', 'offsetHeight'] as const) {
    vi.spyOn(HTMLElement.prototype, property, 'get').mockReturnValue(20);
  }
  vi.spyOn(HTMLElement.prototype, 'scrollHeight', 'get').mockReturnValue(2000);
  const frames = new Map<number, FrameRequestCallback>();
  let frameId = 0;
  vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) => {
    frames.set(++frameId, callback);
    return frameId;
  });
  vi.spyOn(window, 'cancelAnimationFrame').mockImplementation((id) => {
    frames.delete(id);
  });
  function flushFrames() {
    for (let pass = 0; frames.size && pass < 10; pass++) {
      const pending = [...frames.values()];
      frames.clear();
      for (const callback of pending) callback(performance.now());
    }
    expect(frames.size).toBe(0);
  }

  const parent = document.createElement('div');
  const controls = document.createElement('div');
  document.body.append(parent, controls);
  const root = createRoot(controls);
  const editor = new EditorView({
    parent,
    doc: Array.from({ length: 100 }, () => 'short line').join('\n'),
    extensions: [EditorView.lineWrapping, history()],
  });
  editor.contentDOM.style.whiteSpace = 'pre-wrap';
  editor.contentDOM.style.lineHeight = '20px';
  let measuredWidth = 7;
  // Stub only layout reads; exercise real CodeMirror cache invalidation and state.
  const docView = (editor as unknown as { docView: object }).docView;
  const prototype = Object.getPrototypeOf(docView);
  vi.spyOn(prototype, 'measureVisibleLineHeights').mockReturnValue([20]);
  vi.spyOn(prototype, 'measureTextSize').mockImplementation(() => ({
    lineHeight: 20,
    charWidth: measuredWidth,
    textHeight: 14,
  }));
  try {
    await act(async () => root.render(<Typography editor={editor} />));
    editor.dispatch({ changes: { from: 0, insert: 'x' }, selection: { anchor: 3 } });
    flushFrames();
    expect(editor.defaultCharacterWidth).toBe(7);
    const state = editor.state;
    const content = editor.contentDOM;
    expect(undoDepth(state)).toBe(1);
    editor.scrollDOM.scrollTop = 40;
    editor.scrollDOM.scrollLeft = 12;
    const scroll = editor.scrollSnapshot().value;

    measuredWidth = 11;
    editor.scrollDOM.style.fontFamily = 'Courier';
    await act(async () => setEditorFont('Courier'));
    flushFrames();

    expect(editor.defaultCharacterWidth).toBe(11);
    expect(editor.state.doc).toBe(state.doc);
    expect(editor.state.selection).toBe(state.selection);
    expect(editor.contentDOM).toBe(content);
    expect(editor.state.selection.main.anchor).toBe(3);
    expect(undoDepth(editor.state)).toBe(1);
    const restoredScroll = editor.scrollSnapshot().value;
    expect(restoredScroll.range).toEqual(scroll.range);
    expect(restoredScroll.yMargin).toBeCloseTo(scroll.yMargin);
    expect(editor.scrollDOM.scrollLeft).toBe(12);
  } finally {
    await act(async () => root.unmount());
    editor.destroy();
    parent.remove();
    controls.remove();
  }
});
