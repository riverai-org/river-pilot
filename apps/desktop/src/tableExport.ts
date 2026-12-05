/**
 * The text of each cell of `table` as shown, row by row, header rows first.
 * A formula's hidden TeX annotation is left out.
 */
export function tableCells(table: HTMLTableElement): string[][] {
  return [...table.rows].map((row) =>
    [...row.cells].map((cell) => {
      const shown = cell.cloneNode(true) as Element;
      for (const source of shown.querySelectorAll('annotation')) source.remove();
      return (shown.textContent ?? '').replace(/\s+/g, ' ').trim();
    }),
  );
}

/**
 * `cell` as a spreadsheet keeps it as text: a cell a spreadsheet would read as
 * a formula (`=`, `+`, `-`, `@`, or a tab or return first) gets a leading
 * apostrophe, so text from a chat or a document cannot run as one. A plain
 * number, such as -5 or +3.2%, stays a number.
 */
function spreadsheetText(cell: string): string {
  if (/^[-+]?\d[\d,]*(?:\.\d+)?%?$/.test(cell)) return cell;
  return /^[=+\-@\t\r]/.test(cell) ? `'${cell}` : cell;
}

/**
 * `text` as Markdown that shows as that text: every character that could
 * start inline syntax (emphasis, code, links, HTML, entities, math,
 * strikethrough) or end a table cell is escaped.
 */
function literal(text: string): string {
  // `[` alone: a link needs it unescaped, and River Pilot reads `\[ … \]` as display math.
  return text.replace(/[\\`*_[<>&|~$]/g, '\\$&');
}

/** `rows` as a Markdown table whose first row is the header; each cell keeps its shown text. */
export function markdownTable(rows: string[][]): string {
  const width = Math.max(0, ...rows.map((row) => row.length));
  if (!width) return '';
  const line = (row: string[]) =>
    `| ${Array.from({ length: width }, (_, i) => literal(row[i] ?? '')).join(' | ')} |`;
  const [header, ...body] = rows;
  return [line(header), `|${' --- |'.repeat(width)}`, ...body.map(line)].join('\n');
}

/** `rows` as tab-separated values, which spreadsheets paste as cells. */
export function tsvTable(rows: string[][]): string {
  return rows
    .map((row) => row.map((cell) => quoted(cell.replace(/[\t\r\n]+/g, ' '), /"/)).join('\t'))
    .join('\n');
}

/**
 * `cell` kept as text (see `spreadsheetText`), and quoted with its quotes
 * doubled when it holds a character matching `special`. A spreadsheet
 * unquotes such a field before it reads it, so a quoted formula would
 * otherwise run.
 */
function quoted(cell: string, special: RegExp): string {
  const value = spreadsheetText(cell);
  return special.test(value) ? `"${value.replace(/"/g, '""')}"` : value;
}

/** `rows` as CSV (RFC 4180): a cell with a comma, quote or line break is quoted. */
export function csvTable(rows: string[][]): string {
  return `${rows.map((row) => row.map((cell) => quoted(cell, /[",\r\n]/)).join(',')).join('\r\n')}\r\n`;
}
