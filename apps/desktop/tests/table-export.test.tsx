// @vitest-environment jsdom
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { Markdown } from '../src/Markdown';
import { csvTable, markdownTable, tableCells, tsvTable } from '../src/tableExport';

const rows = [
  ['Arm', 'p50 (ms)', 'Note'],
  ['baseline', '34.0', 'a | b'],
  ['+graph', '22.0', 'say "hi", then go'],
];

it('reads the cells of a rendered table, header first, with whitespace collapsed', () => {
  document.body.innerHTML = `<table>
    <thead><tr><th>Arm</th><th>p50</th></tr></thead>
    <tbody><tr><td> base\n line </td><td><code>34</code> ms</td></tr></tbody>
  </table>`;
  expect(tableCells(document.querySelector('table')!)).toEqual([
    ['Arm', 'p50'],
    ['base line', '34 ms'],
  ]);
});

it('writes Markdown that River Pilot renders back to the same cell text', async () => {
  const literal = [
    ['Arm', 'p50 (ms)', 'Note'],
    ['baseline', '34.0', 'a | b'],
    ['*not emphasis*', '<tag>', '[label](https://example.com)'],
    ['`code`', '~~kept~~', '$5 and $6'],
    ['back\\slash', '&amp;', '_under_'],
  ];
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () => root.render(<Markdown text={markdownTable(literal)} />));
  expect(tableCells(container.querySelector('table')!)).toEqual(literal);
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('pads short rows so every Markdown row has the header width', () => {
  const lines = markdownTable([['a', 'b'], ['c']]).split('\n');
  expect(lines[2].split('|')).toHaveLength(lines[0].split('|').length);
});

it('writes one spreadsheet row per line and one cell per tab', () => {
  const tsv = tsvTable([
    ['a\tb', 'c\nd'],
    ['e', 'f'],
  ]);
  expect(tsv.split('\n').map((line) => line.split('\t'))).toEqual([
    ['a b', 'c d'],
    ['e', 'f'],
  ]);
});

it('quotes CSV cells that hold a comma, quote or line break', () => {
  expect(csvTable(rows).split('\r\n')).toEqual([
    'Arm,p50 (ms),Note',
    'baseline,34.0,a | b',
    '\'+graph,22.0,"say ""hi"", then go"',
    '',
  ]);
});

it('keeps cells a spreadsheet would run as formulas as text, and numbers as numbers', () => {
  const rows = [['=1+1', '+SUM(A1)', '-cmd', '@x', '-5', '+3.2%', '1,234.5', 'plain']];
  const kept = ["'=1+1", "'+SUM(A1)", "'-cmd", "'@x", '-5', '+3.2%', '1,234.5', 'plain'];
  expect(tsvTable(rows).split('\t')).toEqual(kept);
  expect(csvTable(rows)).toBe(
    `${kept.map((cell) => (cell.includes(',') ? `"${cell}"` : cell)).join(',')}\r\n`,
  );
});

it('exports a rendered formula as its shown text, without its hidden TeX source', async () => {
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal(
    'ResizeObserver',
    class {
      observe() {}
      disconnect() {}
    },
  );
  const container = document.createElement('div');
  document.body.append(container);
  const root = createRoot(container);
  await act(async () => root.render(<Markdown text={'| n |\n| --- |\n| $42$ |'} />));
  expect(container.querySelector('annotation')).not.toBeNull();
  expect(tableCells(container.querySelector('table')!)).toEqual([['n'], ['42']]);
  await act(async () => root.unmount());
  container.remove();
  vi.unstubAllGlobals();
});

it('quotes a spreadsheet cell that holds quotes, so a quoted formula stays text', () => {
  const rows = [['"=1+1"', 'say "hi"']];
  expect(tsvTable(rows)).toBe('"""=1+1"""\t"say ""hi"""');
  expect(csvTable(rows)).toBe('"""=1+1""","say ""hi"""\r\n');
});
