use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_util::{
    future::join_all,
    stream::{self, StreamExt},
};
use rusqlite::{OptionalExtension, params};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    app::Core,
    link::LINK_ERROR,
    peer_reads::{self, READ_BOUND},
    records::is_id_prefix,
    session::Request,
    store::{Store, rows},
};

/// Content format of a brief body, detected deterministically from its text so
/// rendering follows actual content across hosts and setting changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BriefFormat {
    Markdown,
    Html,
}

/// Top-level HTML block elements accepted immediately after a leading `<style>`
/// block when classifying a fragment-style self-contained HTML brief.
const HTML_ROOT_AFTER_STYLE: [&str; 10] = [
    "main", "article", "section", "div", "header", "body", "svg", "figure", "table", "h1",
];

/// Classifies a brief body as self-contained HTML or Markdown without
/// misclassifying Markdown that contains inline HTML tags or fenced code blocks.
pub fn detect_brief_format(text: &str) -> BriefFormat {
    if is_html_brief(text) {
        BriefFormat::Html
    } else {
        BriefFormat::Markdown
    }
}

/// Returns `true` when `text` is a self-contained HTML document (starting, after
/// optional UTF-8 BOM, whitespace, and HTML comments, with `<!DOCTYPE html>`,
/// `<html...>`, `<head...>`, `<body...>`, or `<style>...</style>` followed
/// directly by a top-level HTML container tag).
pub fn is_html_brief(text: &str) -> bool {
    let rest = skip_leading_ws_and_comments(text.strip_prefix('\u{FEFF}').unwrap_or(text));
    if starts_with_doctype_html(rest)
        || starts_with_open_tag(rest, "html")
        || starts_with_open_tag(rest, "head")
        || starts_with_open_tag(rest, "body")
    {
        return true;
    }
    if let Some(after_open) = strip_open_tag(rest, "style")
        && let Some(after_style) = skip_until_close_tag(after_open, "style")
    {
        let next = skip_leading_ws_and_comments(after_style);
        return HTML_ROOT_AFTER_STYLE
            .iter()
            .any(|tag| starts_with_open_tag(next, tag));
    }
    false
}

const MAX_BRIEF_BYTES: usize = 2 * 1024 * 1024;

/// Splits a brief body into `(markdown_text, optional_html)`, rejecting
/// oversized bodies before running the HTML-to-Markdown converter.
///
/// For self-contained HTML briefs, `optional_html` holds the full HTML document
/// while `markdown_text` holds a readable Markdown fallback with preserved
/// headings, structure, SVG labels, and clickable `[label](href)` citations so
/// older desktop builds, rolled-back versions, mobile apps, `.md` exports, and
/// Windows fallback readers never see raw escaped HTML markup.
pub(crate) fn split_brief_body(
    raw: &str,
    title: &str,
    summary: &str,
) -> Result<(String, Option<String>)> {
    if raw.len() > MAX_BRIEF_BYTES {
        bail!("Artifact exceeds the 2 MiB limit");
    }
    if is_html_brief(raw) {
        Ok((
            brief_html_to_markdown(raw, title, summary),
            Some(raw.to_owned()),
        ))
    } else {
        Ok((raw.to_owned(), None))
    }
}

struct TableCell {
    text: String,
    colspan: usize,
    /// `0` means HTML5 "span all remaining rows in the current row group".
    rowspan: usize,
}

struct TableRow {
    group: usize,
    cells: Vec<TableCell>,
}

const MAX_TABLE_COLS: usize = 64;

struct RpQuestionsTrack {
    tag: String,
    depth: usize,
    container_text: String,
    pending_space: bool,
    list_items: Vec<(usize, String)>,
    current_li: Option<(usize, String, bool)>,
    pending_json: Option<String>,
}
const MAX_TABLE_GRID_CELLS: usize = 20_000;

/// Derives a readable Markdown fallback from a self-contained HTML brief,
/// preserving headings, paragraphs, list items, tables, `<details>` summaries,
/// SVG text labels, and clickable `[label](href)` citations.
pub fn brief_html_to_markdown(html: &str, title: &str, summary: &str) -> String {
    let mut out = String::new();
    let mut skip_depth: usize = 0;
    let mut skip_tag = String::new();
    let mut in_pre = false;
    let mut pre_buf = String::new();
    let mut in_code = false;
    let mut in_svg = false;
    let mut in_svg_defs = false;
    let mut rp_questions_tag: Option<RpQuestionsTrack> = None;
    let mut active_link: Option<(String, String)> = None;
    let mut table_rows: Vec<TableRow> = Vec::new();
    let mut table_row_cells: Vec<TableCell> = Vec::new();
    let mut table_group: usize = 0;
    let mut in_table_row = false;
    let mut in_table_cell = false;
    let mut cell_colspan: usize = 1;
    let mut cell_rowspan: usize = 1;
    let mut cell_buf = String::new();

    let mut i = 0;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment `<!-- ... -->`
            if html[i..].starts_with("<!--") {
                if let Some(end) = html[i + 4..].find("-->") {
                    i += 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }
            // Doctype / declaration `<!...>`
            if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
                if let Some(end) = find_tag_end(&html[i..]) {
                    i += end + 1;
                } else {
                    break;
                }
                continue;
            }
            let Some(end_rel) = find_tag_end(&html[i..]) else {
                break;
            };
            let raw_tag = &html[i + 1..i + end_rel];
            i += end_rel + 1;

            let trimmed = raw_tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_closing = trimmed.starts_with('/');
            let self_closing = trimmed.ends_with('/');
            let body = trimmed.trim_start_matches('/').trim_end_matches('/').trim();
            let name_end = body
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(body.len());
            let tag = body[..name_end].to_ascii_lowercase();
            let attrs = &body[name_end..];

            // HTML raw-text/RCDATA elements (`<style>`, `<script>`, `<noscript>`,
            // `<noframes>`, and document `<title>` outside `<svg>`) can contain
            // arbitrary `<` and quote characters (for example CSS `content: '<'`);
            // fast-forward directly to the matching close tag. Document `<head>`
            // itself is not skipped because all other valid `<head>` children
            // (`<meta>`, `<link>`, `<base>`) are void elements and HTML5 allows
            // omitting `</head>` before body elements.
            if !is_closing
                && !self_closing
                && (matches!(tag.as_str(), "style" | "script" | "noscript" | "noframes")
                    || (tag == "title" && !in_svg))
            {
                if let Some((raw_inner, after)) = split_until_close_tag(&html[i..], &tag) {
                    if skip_depth == 0
                        && tag == "script"
                        && let Some(ref mut track) = rp_questions_tag
                        && track.pending_json.is_none()
                        && extract_attr(attrs, "type").is_some_and(|kind| {
                            kind.trim().eq_ignore_ascii_case("application/json")
                        })
                    {
                        track.pending_json = Some(raw_inner.to_owned());
                    }
                    i = bytes.len() - after.len();
                } else {
                    break;
                }
                continue;
            }

            if skip_depth == 0 {
                if let Some(ref mut track) = rp_questions_tag {
                    if is_rp_questions_block_tag(&tag) {
                        if !track.container_text.is_empty() {
                            track.pending_space = true;
                        }
                        if let Some((_, ref li, ref mut li_space)) = track.current_li
                            && !li.is_empty()
                        {
                            *li_space = true;
                        }
                    }
                    if tag == "li" {
                        if is_closing {
                            if let Some((start, item, _)) = track.current_li.take()
                                && !item.is_empty()
                            {
                                track.list_items.push((start, item));
                            }
                        } else if !self_closing {
                            if let Some((start, item, _)) = track.current_li.take()
                                && !item.is_empty()
                            {
                                track.list_items.push((start, item));
                            }
                            track.current_li =
                                Some((track.container_text.len(), String::new(), false));
                        }
                    }
                    if tag == track.tag {
                        if is_closing {
                            track.depth -= 1;
                            if track.depth == 0 {
                                if let Some((start, item, _)) = track.current_li.take()
                                    && !item.is_empty()
                                {
                                    track.list_items.push((start, item));
                                }
                                if let Some(raw_json) = track.pending_json.take() {
                                    append_rp_questions_markdown(
                                        &mut out,
                                        &raw_json,
                                        &track.container_text,
                                        &track.list_items,
                                    );
                                }
                                rp_questions_tag = None;
                            }
                        } else if !self_closing {
                            track.depth += 1;
                        }
                    }
                } else if !is_closing && !self_closing && has_attr(attrs, "data-rp-questions") {
                    rp_questions_tag = Some(RpQuestionsTrack {
                        tag: tag.clone(),
                        depth: 1,
                        container_text: String::new(),
                        pending_space: false,
                        list_items: Vec::new(),
                        current_li: None,
                        pending_json: None,
                    });
                }
            }

            if skip_depth > 0 {
                if tag == skip_tag {
                    if is_closing {
                        skip_depth -= 1;
                    } else if !self_closing {
                        skip_depth += 1;
                    }
                }
                continue;
            }

            if !is_closing && tag == "template" {
                if !self_closing {
                    skip_depth = 1;
                    skip_tag = tag;
                }
                continue;
            }

            if in_pre {
                if tag == "pre" && is_closing {
                    in_pre = false;
                    if in_table_cell {
                        push_text_target(&mut out, &mut cell_buf, &mut active_link, true, &pre_buf);
                        pre_buf.clear();
                    } else {
                        flush_pre_block(&mut out, &mut pre_buf);
                    }
                } else if tag == "br" {
                    pre_buf.push('\n');
                }
                continue;
            }

            if tag == "svg" {
                if is_closing {
                    in_svg = false;
                    in_svg_defs = false;
                    ensure_blank_line(&mut out);
                } else if !self_closing {
                    in_svg = true;
                    ensure_blank_line(&mut out);
                }
                continue;
            }
            if in_svg {
                if tag == "defs" {
                    in_svg_defs = !is_closing && !self_closing;
                    continue;
                }
                if is_closing && matches!(tag.as_str(), "text" | "title") {
                    push_text_target(
                        &mut out,
                        &mut cell_buf,
                        &mut active_link,
                        in_table_cell,
                        "\n",
                    );
                }
                continue;
            }

            match tag.as_str() {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    if in_table_cell {
                        push_text_target(&mut out, &mut cell_buf, &mut active_link, true, " ");
                    } else {
                        let level = (tag.as_bytes()[1] - b'0') as usize;
                        if is_closing {
                            ensure_blank_line(&mut out);
                        } else {
                            ensure_blank_line(&mut out);
                            for _ in 0..level {
                                out.push('#');
                            }
                            out.push(' ');
                        }
                    }
                }
                "p" | "div" | "section" | "article" | "main" | "header" | "footer" | "details"
                | "ul" | "ol" | "dl" | "dt" | "dd" | "figure" | "figcaption" => {
                    if in_table_cell {
                        push_text_target(&mut out, &mut cell_buf, &mut active_link, true, " ");
                    } else {
                        ensure_blank_line(&mut out);
                    }
                }
                "blockquote" => {
                    if in_table_cell {
                        push_text_target(&mut out, &mut cell_buf, &mut active_link, true, " ");
                    } else if is_closing {
                        ensure_blank_line(&mut out);
                    } else {
                        ensure_blank_line(&mut out);
                        out.push_str("> ");
                    }
                }
                "summary" => {
                    if in_table_cell {
                        push_text_target(&mut out, &mut cell_buf, &mut active_link, true, " ");
                    } else if is_closing {
                        out.push_str("**");
                        ensure_blank_line(&mut out);
                    } else {
                        ensure_blank_line(&mut out);
                        out.push_str("**");
                    }
                }
                "li" => {
                    if in_table_cell {
                        push_text_target(&mut out, &mut cell_buf, &mut active_link, true, " ");
                    } else if is_closing {
                        if !out.ends_with('\n') {
                            out.push('\n');
                        }
                    } else {
                        if !out.is_empty() && !out.ends_with('\n') {
                            out.push('\n');
                        }
                        out.push_str("- ");
                    }
                }
                "br" => {
                    push_text_target(
                        &mut out,
                        &mut cell_buf,
                        &mut active_link,
                        in_table_cell,
                        if in_table_cell { " " } else { "\n" },
                    );
                }
                "hr" => {
                    ensure_blank_line(&mut out);
                    out.push_str("---\n\n");
                }
                "pre" => {
                    if !is_closing {
                        in_pre = true;
                        pre_buf.clear();
                    }
                }
                "code" if !in_pre => {
                    in_code = !is_closing;
                    push_text_target(
                        &mut out,
                        &mut cell_buf,
                        &mut active_link,
                        in_table_cell,
                        "`",
                    );
                }
                "table" => {
                    flush_table(
                        &mut out,
                        &mut table_rows,
                        &mut table_row_cells,
                        table_group,
                        &mut in_table_row,
                        &mut cell_buf,
                        &mut active_link,
                        &mut in_table_cell,
                        &mut cell_colspan,
                        &mut cell_rowspan,
                    );
                    table_group = 0;
                    ensure_blank_line(&mut out);
                }
                "thead" | "tbody" | "tfoot" => {
                    flush_table_row(
                        &mut out,
                        &mut table_rows,
                        &mut table_row_cells,
                        table_group,
                        &mut in_table_row,
                        &mut cell_buf,
                        &mut active_link,
                        &mut in_table_cell,
                        &mut cell_colspan,
                        &mut cell_rowspan,
                    );
                    table_group = table_group.saturating_add(1);
                }
                "tr" => {
                    flush_table_row(
                        &mut out,
                        &mut table_rows,
                        &mut table_row_cells,
                        table_group,
                        &mut in_table_row,
                        &mut cell_buf,
                        &mut active_link,
                        &mut in_table_cell,
                        &mut cell_colspan,
                        &mut cell_rowspan,
                    );
                    if !is_closing {
                        in_table_row = true;
                    }
                }
                "th" | "td" => {
                    flush_table_cell(
                        &mut out,
                        &mut table_row_cells,
                        &mut cell_buf,
                        &mut active_link,
                        &mut in_table_cell,
                        &mut cell_colspan,
                        &mut cell_rowspan,
                    );
                    if !is_closing {
                        in_table_cell = true;
                        cell_colspan = extract_attr(attrs, "colspan")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .map_or(1, |n| n.clamp(1, MAX_TABLE_COLS));
                        cell_rowspan = extract_attr(attrs, "rowspan")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .map_or(1, |n| if n == 0 { 0 } else { n.min(65_534) });
                    }
                }
                "a" => {
                    flush_active_link(&mut out, &mut cell_buf, &mut active_link, in_table_cell);
                    if !is_closing && !self_closing {
                        let href = extract_attr(attrs, "href")
                            .map(|v| decode_html_entities(&v))
                            .unwrap_or_default();
                        active_link = Some((href.trim().to_owned(), String::new()));
                    }
                }
                _ => {}
            }
            continue;
        }

        // Plain text segment until next `<`.
        let next_tag = html[i..].find('<').map_or(bytes.len(), |pos| i + pos);
        if skip_depth == 0 && !in_svg_defs {
            let decoded = decode_html_entities(&html[i..next_tag]);
            if in_pre {
                pre_buf.push_str(&decoded);
            } else {
                let piece = if in_code {
                    decoded
                } else {
                    collapse_inline_ws(&decoded)
                };
                if !piece.is_empty() {
                    if let Some(ref mut track) = rp_questions_tag {
                        append_collapsed_text(
                            &mut track.container_text,
                            &mut track.pending_space,
                            &piece,
                        );
                        if let Some((_, ref mut li, ref mut li_space)) = track.current_li {
                            append_collapsed_text(li, li_space, &piece);
                        }
                    }
                    push_text_target(
                        &mut out,
                        &mut cell_buf,
                        &mut active_link,
                        in_table_cell,
                        &piece,
                    );
                }
            }
        }
        i = next_tag;
    }

    flush_table(
        &mut out,
        &mut table_rows,
        &mut table_row_cells,
        table_group,
        &mut in_table_row,
        &mut cell_buf,
        &mut active_link,
        &mut in_table_cell,
        &mut cell_colspan,
        &mut cell_rowspan,
    );
    flush_active_link(&mut out, &mut cell_buf, &mut active_link, false);
    if in_pre {
        flush_pre_block(&mut out, &mut pre_buf);
    }

    let cleaned = normalize_markdown(&out);
    if cleaned.is_empty() {
        let mut fallback = String::new();
        if !title.trim().is_empty() {
            fallback.push_str("# ");
            fallback.push_str(title.trim());
        }
        if !summary.trim().is_empty() {
            if !fallback.is_empty() {
                fallback.push_str("\n\n");
            }
            fallback.push_str(summary.trim());
        }
        fallback
    } else {
        cleaned
    }
}

fn flush_active_link(
    out: &mut String,
    cell_buf: &mut String,
    active_link: &mut Option<(String, String)>,
    in_table_cell: bool,
) {
    if let Some((href, label)) = active_link.take() {
        let label = collapse_ws(&label);
        let rendered = if label.is_empty() {
            String::new()
        } else if is_safe_markdown_href(&href) {
            format!("[{}]({})", escape_md_label(&label), escape_md_href(&href))
        } else {
            label
        };
        push_text_target(out, cell_buf, &mut None, in_table_cell, &rendered);
    }
}

fn flush_table_cell(
    out: &mut String,
    table_row_cells: &mut Vec<TableCell>,
    cell_buf: &mut String,
    active_link: &mut Option<(String, String)>,
    in_table_cell: &mut bool,
    cell_colspan: &mut usize,
    cell_rowspan: &mut usize,
) {
    if *in_table_cell {
        flush_active_link(out, cell_buf, active_link, true);
        table_row_cells.push(TableCell {
            text: normalize_cell(cell_buf),
            colspan: *cell_colspan,
            rowspan: *cell_rowspan,
        });
        cell_buf.clear();
        *in_table_cell = false;
        *cell_colspan = 1;
        *cell_rowspan = 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_table_row(
    out: &mut String,
    table_rows: &mut Vec<TableRow>,
    table_row_cells: &mut Vec<TableCell>,
    table_group: usize,
    in_table_row: &mut bool,
    cell_buf: &mut String,
    active_link: &mut Option<(String, String)>,
    in_table_cell: &mut bool,
    cell_colspan: &mut usize,
    cell_rowspan: &mut usize,
) {
    flush_table_cell(
        out,
        table_row_cells,
        cell_buf,
        active_link,
        in_table_cell,
        cell_colspan,
        cell_rowspan,
    );
    if !table_row_cells.is_empty() || *in_table_row {
        table_rows.push(TableRow {
            group: table_group,
            cells: std::mem::take(table_row_cells),
        });
    }
    *in_table_row = false;
}

fn span_for_rowspan(rowspan: usize) -> usize {
    if rowspan == 0 {
        usize::MAX
    } else {
        rowspan.saturating_sub(1)
    }
}

fn consume_span(span: &mut usize) {
    if *span > 0 && *span != usize::MAX {
        *span -= 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_table(
    out: &mut String,
    table_rows: &mut Vec<TableRow>,
    table_row_cells: &mut Vec<TableCell>,
    table_group: usize,
    in_table_row: &mut bool,
    cell_buf: &mut String,
    active_link: &mut Option<(String, String)>,
    in_table_cell: &mut bool,
    cell_colspan: &mut usize,
    cell_rowspan: &mut usize,
) {
    flush_table_row(
        out,
        table_rows,
        table_row_cells,
        table_group,
        in_table_row,
        cell_buf,
        active_link,
        in_table_cell,
        cell_colspan,
        cell_rowspan,
    );
    if table_rows.is_empty() {
        return;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }

    // Measure logical grid dimensions (honoring `colspan`, `rowspan`,
    // `rowspan="0"`, empty `<tr></tr>` rows, and row-group boundaries) before
    // allocating an expanded GFM grid so adversarial wide/tall tables cannot
    // exhaust memory while holding the store lock.
    let mut measure_spans: Vec<usize> = Vec::new();
    let mut prev_group: Option<usize> = None;
    let mut max_cols: usize = 0;
    let mut within_budget = true;
    for row in table_rows.iter() {
        if prev_group != Some(row.group) {
            measure_spans.clear();
            prev_group = Some(row.group);
        }
        let mut col: usize = 0;
        for cell in &row.cells {
            while col < measure_spans.len() && measure_spans[col] > 0 {
                consume_span(&mut measure_spans[col]);
                col += 1;
            }
            let end = col.saturating_add(cell.colspan);
            if end > MAX_TABLE_COLS {
                within_budget = false;
                break;
            }
            if measure_spans.len() < end {
                measure_spans.resize(end, 0);
            }
            let next_span = span_for_rowspan(cell.rowspan);
            for span in &mut measure_spans[col..end] {
                *span = (*span).max(next_span);
            }
            col = end;
        }
        if !within_budget {
            break;
        }
        while col < measure_spans.len() {
            consume_span(&mut measure_spans[col]);
            col += 1;
        }
        max_cols = max_cols.max(measure_spans.len());
        if table_rows.len().saturating_mul(max_cols) > MAX_TABLE_GRID_CELLS {
            within_budget = false;
            break;
        }
    }

    if !within_budget || max_cols == 0 {
        // Bounded O(n) fallback preserving every cell without quadratic grid expansion.
        for row in table_rows.drain(..) {
            let values: Vec<&str> = row
                .cells
                .iter()
                .map(|c| c.text.as_str())
                .filter(|t| !t.is_empty())
                .collect();
            if !values.is_empty() {
                out.push_str("- ");
                out.push_str(&values.join(" · "));
                out.push('\n');
            }
        }
        return;
    }

    let mut active_spans: Vec<usize> = vec![0; max_cols];
    let mut active_group: Option<usize> = None;
    let mut header_emitted = false;
    for row in table_rows.drain(..) {
        if active_group != Some(row.group) {
            active_spans.fill(0);
            active_group = Some(row.group);
        }
        let is_empty_row = row.cells.is_empty();
        let mut grid_row: Vec<String> = vec![String::new(); max_cols];
        let mut col: usize = 0;
        for cell in row.cells {
            while col < max_cols && active_spans[col] > 0 {
                consume_span(&mut active_spans[col]);
                col += 1;
            }
            if col >= max_cols {
                break;
            }
            grid_row[col] = cell.text;
            let end = col.saturating_add(cell.colspan).min(max_cols);
            let next_span = span_for_rowspan(cell.rowspan);
            for span in &mut active_spans[col..end] {
                *span = (*span).max(next_span);
            }
            col = end;
        }
        while col < max_cols {
            consume_span(&mut active_spans[col]);
            col += 1;
        }
        if is_empty_row {
            continue;
        }
        out.push('|');
        for cell in &grid_row {
            out.push(' ');
            out.push_str(cell);
            out.push_str(" |");
        }
        out.push('\n');
        if !header_emitted {
            out.push('|');
            for _ in 0..max_cols {
                out.push_str(" --- |");
            }
            out.push('\n');
            header_emitted = true;
        }
    }
}

fn push_text_target(
    out: &mut String,
    cell_buf: &mut String,
    active_link: &mut Option<(String, String)>,
    in_table_cell: bool,
    text: &str,
) {
    let target = if let Some((_, label)) = active_link.as_mut() {
        label
    } else if in_table_cell {
        cell_buf
    } else {
        out
    };
    if text == " " {
        if !target.is_empty() && !target.ends_with([' ', '\n', '\t', '(', '[']) {
            target.push(' ');
        }
        return;
    }
    let trimmed = if text.starts_with(' ')
        && (target.is_empty() || target.ends_with([' ', '\n', '\t', '(', '[']))
    {
        &text[1..]
    } else {
        text
    };
    target.push_str(trimmed);
}

fn ensure_blank_line(out: &mut String) {
    if out.is_empty() {
        return;
    }
    let trimmed = out.trim_end_matches([' ', '\t']);
    if trimmed.len() != out.len() {
        out.truncate(trimmed.len());
    }
    if out.ends_with("\n\n") {
        return;
    }
    if out.ends_with('\n') {
        out.push('\n');
    } else {
        out.push_str("\n\n");
    }
}

fn find_tag_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate().skip(1) {
        match quote {
            Some(q) if b == q => quote = None,
            Some(_) => {}
            None if b == b'"' || b == b'\'' => quote = Some(b),
            None if b == b'>' => return Some(idx),
            None => {}
        }
    }
    None
}

fn find_attr<'a>(attrs: &'a str, target: &str) -> Option<Option<&'a str>> {
    let bytes = attrs.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
        {
            i += 1;
        }
        if i == name_start {
            // Skip stray `/` or `=` tokens so malformed attributes never loop forever.
            i += 1;
            continue;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = None;
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let q = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != q {
                    i += 1;
                }
                value = Some(&attrs[val_start..i]);
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = Some(&attrs[val_start..i]);
            }
        }
        if name.eq_ignore_ascii_case(target) {
            return Some(value);
        }
    }
    None
}

fn extract_attr(attrs: &str, target: &str) -> Option<String> {
    find_attr(attrs, target).flatten().map(str::to_owned)
}

fn is_safe_markdown_href(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }
    let normalized: String = trimmed
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    !(normalized.starts_with("javascript:")
        || normalized.starts_with("vbscript:")
        || normalized.starts_with("data:"))
}

fn escape_md_label(label: &str) -> String {
    label.replace('[', "\\[").replace(']', "\\]")
}

fn escape_md_href(href: &str) -> String {
    let mut out = String::with_capacity(href.len());
    for ch in href.trim().chars() {
        match ch {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            c if c.is_ascii_whitespace() => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out
}

fn normalize_cell(cell: &str) -> String {
    collapse_ws(cell).replace('|', "\\|")
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim_end().to_owned()
}

fn collapse_inline_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn flush_pre_block(out: &mut String, pre_buf: &mut String) {
    let body = pre_buf.trim_matches(['\n', '\r']);
    if !body.is_empty() {
        let mut max_run = 0usize;
        let mut run = 0usize;
        for b in body.bytes() {
            if b == b'`' {
                run += 1;
                max_run = max_run.max(run);
            } else {
                run = 0;
            }
        }
        let fence = "`".repeat(max_run.max(2) + 1);
        ensure_blank_line(out);
        out.push_str(&fence);
        out.push('\n');
        out.push_str(body);
        out.push('\n');
        out.push_str(&fence);
        out.push_str("\n\n");
    }
    pre_buf.clear();
}

fn normalize_markdown(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank_run = 0usize;
    let mut fence_len: Option<usize> = None;
    for line in s.lines() {
        let trimmed = line.trim();
        let is_pure_fence = trimmed.len() >= 3 && trimmed.bytes().all(|b| b == b'`');
        match fence_len {
            None if is_pure_fence => {
                fence_len = Some(trimmed.len());
                blank_run = 0;
                out.push_str(trimmed);
                out.push('\n');
                continue;
            }
            Some(open_len) if is_pure_fence && trimmed.len() >= open_len => {
                fence_len = None;
                blank_run = 0;
                out.push_str(trimmed);
                out.push('\n');
                continue;
            }
            Some(_) => {
                out.push_str(line.trim_end_matches('\r'));
                out.push('\n');
                continue;
            }
            None => {}
        }
        if trimmed.is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !out.is_empty() {
                out.push('\n');
            }
        } else {
            blank_run = 0;
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out.trim().to_owned()
}

pub(crate) fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        // Bound the semicolon search to 12 ASCII bytes after `&` so inputs with
        // many literal `&` characters stay strictly O(n).
        if let Some(semi) = rest.as_bytes().iter().take(13).position(|&b| b == b';') {
            let entity = &rest[1..semi];
            if let Some(decoded) = decode_entity(entity) {
                out.push_str(&decoded);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = &rest[1..];
    }
    out.push_str(rest);
    out
}

fn decode_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "nbsp" => Some(" ".to_owned()),
        "mdash" => Some("—".to_owned()),
        "ndash" => Some("–".to_owned()),
        "rarr" => Some("→".to_owned()),
        "larr" => Some("←".to_owned()),
        "times" => Some("×".to_owned()),
        "middot" => Some("·".to_owned()),
        _ if entity.starts_with("#x") || entity.starts_with("#X") => {
            u32::from_str_radix(&entity[2..], 16)
                .ok()
                .and_then(char::from_u32)
                .map(|c| c.to_string())
        }
        _ if entity.starts_with('#') => entity[1..]
            .parse::<u32>()
            .ok()
            .and_then(char::from_u32)
            .map(|c| c.to_string()),
        _ => None,
    }
}

fn skip_leading_ws_and_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if let Some(after) = s.strip_prefix("<!--") {
            let Some(end) = after.find("-->") else {
                return s;
            };
            s = &after[end + 3..];
        } else {
            return s;
        }
    }
}

fn starts_with_doctype_html(s: &str) -> bool {
    let Some(rest) = strip_ascii_prefix_ignore_case(s, "<!doctype") else {
        return false;
    };
    let Some(first) = rest.chars().next() else {
        return false;
    };
    if !first.is_ascii_whitespace() {
        return false;
    }
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let Some(after_html) = strip_ascii_prefix_ignore_case(rest, "html") else {
        return false;
    };
    let Some(next) = after_html.chars().next() else {
        return false;
    };
    if next != '>' && !next.is_ascii_whitespace() {
        return false;
    }
    after_html.contains('>')
}

fn starts_with_open_tag(s: &str, tag: &str) -> bool {
    strip_open_tag(s, tag).is_some()
}

fn strip_open_tag<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    let rest = s.strip_prefix('<')?;
    let after_name = strip_ascii_prefix_ignore_case(rest, tag)?;
    let next = after_name.chars().next()?;
    if next != '>' && !next.is_ascii_whitespace() {
        return None;
    }
    let end = after_name.find('>')?;
    Some(&after_name[end + 1..])
}

fn has_attr(attrs: &str, target: &str) -> bool {
    find_attr(attrs, target).is_some()
}

fn append_collapsed_text(dst: &mut String, pending_space: &mut bool, raw: &str) {
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !dst.is_empty() {
                *pending_space = true;
            }
        } else {
            if *pending_space {
                dst.push(' ');
                *pending_space = false;
            }
            dst.push(ch);
        }
    }
}

fn is_rp_questions_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "main"
            | "nav"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "table"
            | "tr"
            | "td"
            | "th"
            | "blockquote"
            | "pre"
            | "br"
            | "hr"
            | "details"
            | "summary"
    )
}

fn option_already_listed(list_items: &[&str], option: &str) -> bool {
    let norm = collapse_ws(option);
    list_items.iter().any(|item| {
        *item == norm
            || item
                .strip_prefix(&norm)
                .is_some_and(|rest| rest.starts_with(" (") || rest.starts_with(" —"))
    })
}

fn append_rp_questions_markdown(
    out: &mut String,
    raw_json: &str,
    existing_text: &str,
    static_list_items: &[(usize, String)],
) {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return;
    };
    let questions = parsed.as_array().or_else(|| {
        parsed
            .get("questions")
            .and_then(serde_json::Value::as_array)
    });
    let Some(list) = questions else {
        return;
    };

    struct ParsedQuestion<'a> {
        prompt: &'a str,
        normalized_prompt: String,
        options: Vec<&'a str>,
        matched_span: Option<(usize, usize)>,
    }

    let mut parsed_questions: Vec<ParsedQuestion<'_>> = Vec::new();
    for item in list {
        let Some(prompt) = item
            .get("question")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty())
        else {
            continue;
        };
        let options = item
            .get("options")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        parsed_questions.push(ParsedQuestion {
            prompt,
            normalized_prompt: collapse_ws(prompt),
            options,
            matched_span: None,
        });
    }
    if parsed_questions.is_empty() {
        return;
    }

    let mut used_offsets: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for q in &mut parsed_questions {
        if existing_text.is_empty() {
            continue;
        }
        let search_from = used_offsets.get(&q.normalized_prompt).copied().unwrap_or(0);
        if let Some(rel) = existing_text[search_from..].find(&q.normalized_prompt) {
            let start = search_from + rel;
            let end = start + q.normalized_prompt.len();
            q.matched_span = Some((start, end));
            used_offsets.insert(q.normalized_prompt.clone(), end);
        }
    }

    let matched_starts: Vec<(usize, usize)> = parsed_questions
        .iter()
        .enumerate()
        .filter_map(|(idx, q)| q.matched_span.map(|(start, _)| (idx, start)))
        .collect();

    let mut appended_any = false;
    for (idx, q) in parsed_questions.iter().enumerate() {
        let (prompt_present, missing_options, can_attach_directly) = if let Some((_, end)) =
            q.matched_span
        {
            let next_prompt_start = matched_starts
                .iter()
                .filter(|&&(other_idx, other_start)| other_idx != idx && other_start >= end)
                .map(|&(_, other_start)| other_start)
                .min()
                .unwrap_or(existing_text.len());
            let own_items: Vec<&str> = static_list_items
                .iter()
                .filter(|(pos, _)| *pos >= end && *pos < next_prompt_start)
                .map(|(_, text)| text.as_str())
                .collect();
            let missing: Vec<&str> = q
                .options
                .iter()
                .copied()
                .filter(|label| !option_already_listed(&own_items, label))
                .collect();
            let trailing = existing_text[end..].trim();
            let only_own_list_follows = trailing == own_items.join(" ");
            let can_attach =
                !appended_any && next_prompt_start == existing_text.len() && only_own_list_follows;
            (true, missing, can_attach)
        } else {
            (false, q.options.clone(), false)
        };
        if prompt_present && missing_options.is_empty() {
            continue;
        }
        ensure_blank_line(out);
        let options_to_emit = if can_attach_directly {
            missing_options
        } else {
            out.push_str("**");
            out.push_str(q.prompt);
            out.push_str("**\n");
            q.options.clone()
        };
        for label in options_to_emit {
            out.push_str("- ");
            out.push_str(label);
            out.push('\n');
        }
        appended_any = true;
    }
    ensure_blank_line(out);
}

fn split_until_close_tag<'a>(s: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && bytes.get(i + 1) == Some(&b'/')
            && let Some(after_name) = strip_ascii_prefix_ignore_case(&s[i + 2..], tag)
        {
            let trimmed = after_name.trim_start_matches(|c: char| c.is_ascii_whitespace());
            if let Some(after) = trimmed.strip_prefix('>') {
                return Some((&s[..i], after));
            }
        }
        i += 1;
    }
    None
}

fn skip_until_close_tag<'a>(s: &'a str, tag: &str) -> Option<&'a str> {
    split_until_close_tag(s, tag).map(|(_, after)| after)
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then_some(&s[prefix.len()..])
}

#[derive(Deserialize, JsonSchema)]
pub struct CreateBrief {
    pub title: String,
    /// One sentence the Briefs list shows under the title.
    pub summary: String,
    /// The brief's body (Markdown, or self-contained HTML when Rich HTML briefs are enabled).
    pub text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BriefEdit {
    /// Exact text to replace. Must match exactly once unless replace_all is set.
    pub old_string: String,
    /// Replacement text.
    pub new_string: String,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateBrief {
    pub id: String,
    pub revision: u64,
    pub title: Option<String>,
    pub summary: Option<String>,
    /// Replaces the whole brief body. Cannot be combined with edits.
    pub text: Option<String>,
    /// Ordered exact string replacements applied atomically to the brief body. Cannot be combined with text.
    pub edits: Option<Vec<BriefEdit>>,
}

/// Applies `edits` in order to `source`, returning the updated body and the
/// byte spans in the updated body written or modified by those edits.
/// Fails atomically on the first edit that cannot be applied, naming its 1-based
/// index and reason without including the brief body.
fn apply_brief_edits(
    source: &str,
    edits: &[BriefEdit],
    is_html: bool,
    fallback_text: Option<&str>,
) -> Result<(String, Vec<std::ops::Range<usize>>)> {
    let total = edits.len();
    let target = if is_html { "brief HTML" } else { "brief" };
    let mut content = source.to_owned();
    let mut touched: Vec<std::ops::Range<usize>> = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        let num = index + 1;
        if edit.old_string.is_empty() {
            bail!(
                "edit {num} of {total} failed, so the brief was not changed: old_string must not be empty"
            );
        }
        let matches = content.matches(edit.old_string.as_str()).count();
        if matches == 0 {
            if is_html && fallback_text.is_some_and(|text| text.contains(edit.old_string.as_str()))
            {
                bail!(
                    "edit {num} of {total} failed, so the brief was not changed: old_string not found in {target} (it matched the Markdown fallback text; read the brief's html field and edit that)"
                );
            }
            bail!(
                "edit {num} of {total} failed, so the brief was not changed: old_string not found in {target}"
            );
        }
        if matches > 1 && !edit.replace_all {
            bail!(
                "edit {num} of {total} failed, so the brief was not changed: old_string matches {matches} times in {target}; include more context or set replace_all"
            );
        }
        let applied = if edit.replace_all { matches } else { 1 };
        let next_len = content
            .len()
            .saturating_sub(applied.saturating_mul(edit.old_string.len()))
            .saturating_add(applied.saturating_mul(edit.new_string.len()));
        if next_len > MAX_BRIEF_BYTES {
            bail!(
                "edit {num} of {total} failed, so the brief was not changed: result exceeds the 2 MiB limit"
            );
        }
        if !is_html {
            let starts: Vec<usize> = if edit.replace_all {
                content
                    .match_indices(edit.old_string.as_str())
                    .map(|(start, _)| start)
                    .collect()
            } else {
                content.find(edit.old_string.as_str()).into_iter().collect()
            };
            touched = remap_and_merge_touched(
                &touched,
                &starts,
                edit.old_string.len(),
                edit.new_string.len(),
            );
        }
        content = if edit.replace_all {
            content.replace(&edit.old_string, &edit.new_string)
        } else {
            content.replacen(&edit.old_string, &edit.new_string, 1)
        };
    }
    Ok((content, touched))
}

/// Remaps sorted, disjoint, non-empty `touched` byte ranges through sorted,
/// non-overlapping replacement `starts` and merges any non-empty newly written
/// spans in O(touched.len() + starts.len()) time. Pure deletions (`new_len == 0`)
/// never add new spans.
fn remap_and_merge_touched(
    touched: &[std::ops::Range<usize>],
    starts: &[usize],
    old_len: usize,
    new_len: usize,
) -> Vec<std::ops::Range<usize>> {
    let delta = new_len as isize - old_len as isize;
    let mut mapped = Vec::with_capacity(touched.len());
    let mut k = 0usize;
    for range in touched {
        while k < starts.len() && starts[k] + old_len <= range.start {
            k += 1;
        }
        let mapped_start = if k < starts.len() && starts[k] < range.start {
            (starts[k] as isize + k as isize * delta) as usize
        } else {
            (range.start as isize + k as isize * delta) as usize
        };
        let mut j = k;
        while j < starts.len() && starts[j] + old_len <= range.end {
            j += 1;
        }
        let mapped_end = if j < starts.len() && starts[j] < range.end {
            (starts[j] as isize + j as isize * delta + new_len as isize) as usize
        } else {
            (range.end as isize + j as isize * delta) as usize
        };
        k = j;
        if mapped_start < mapped_end {
            mapped.push(mapped_start..mapped_end);
        }
    }

    let mut out =
        Vec::with_capacity(
            mapped
                .len()
                .saturating_add(if new_len > 0 { starts.len() } else { 0 }),
        );
    let mut mi = 0usize;
    let mut ni = 0usize;
    let new_count = if new_len > 0 { starts.len() } else { 0 };
    while mi < mapped.len() || ni < new_count {
        let next_new = (ni < new_count).then(|| {
            let start = (starts[ni] as isize + ni as isize * delta) as usize;
            start..(start + new_len)
        });
        let take_mapped = match (mapped.get(mi), next_new.as_ref()) {
            (Some(m), Some(n)) => m.start <= n.start,
            (Some(_), None) => true,
            (None, Some(_)) => false,
            (None, None) => break,
        };
        if take_mapped {
            push_coalesced(&mut out, mapped[mi].clone());
            mi += 1;
        } else if let Some(n) = next_new {
            push_coalesced(&mut out, n);
            ni += 1;
        }
    }
    out
}

fn push_coalesced(out: &mut Vec<std::ops::Range<usize>>, range: std::ops::Range<usize>) {
    if range.start >= range.end {
        return;
    }
    if let Some(last) = out.last_mut()
        && range.start <= last.end
    {
        last.end = last.end.max(range.end);
        return;
    }
    out.push(range);
}

/// Returns the 1-based index of the first edit in `edits` whose HTML + derived
/// Markdown fallback exceeds `MAX_BRIEF_BYTES`.
fn first_edit_exceeding_combined_limit(
    source: &str,
    edits: &[BriefEdit],
    title: &str,
    summary: &str,
) -> usize {
    let mut content = source.to_owned();
    for (index, edit) in edits.iter().enumerate() {
        content = if edit.replace_all {
            content.replace(&edit.old_string, &edit.new_string)
        } else {
            content.replacen(&edit.old_string, &edit.new_string, 1)
        };
        if is_html_brief(&content) {
            let markdown = brief_html_to_markdown(&content, title, summary);
            if markdown.len().saturating_add(content.len()) > MAX_BRIEF_BYTES {
                return index + 1;
            }
        }
    }
    edits.len()
}

enum BriefBodyUpdate {
    Unchanged,
    Replace(String),
    Edits(Vec<BriefEdit>),
}

struct ParsedUpdateBrief {
    id: String,
    revision: u64,
    title: Option<String>,
    summary: Option<String>,
    body: BriefBodyUpdate,
}

fn parse_update_brief(input: Value) -> Result<ParsedUpdateBrief> {
    #[derive(Deserialize)]
    struct RawUpdateBrief {
        id: String,
        revision: u64,
        title: Option<String>,
        summary: Option<String>,
        text: Option<String>,
        edits: Option<Vec<Value>>,
    }
    let raw: RawUpdateBrief = serde_json::from_value(input).context("Invalid brief update")?;
    let body = match (raw.text, raw.edits) {
        (Some(_), Some(_)) => {
            bail!(
                "Cannot pass both text and edits to update_brief; use text to replace the whole body or edits for partial replacements"
            );
        }
        (Some(text), None) => BriefBodyUpdate::Replace(text),
        (None, Some(entries)) => {
            let total = entries.len();
            if total == 0 {
                bail!("edits must not be empty; omit edits when only updating title or summary");
            }
            let mut parsed = Vec::with_capacity(total);
            for (index, entry) in entries.into_iter().enumerate() {
                let edit: BriefEdit = serde_json::from_value(entry).map_err(|err| {
                    anyhow::anyhow!(
                        "edit {} of {total} is invalid, so the brief was not changed: {err}",
                        index + 1
                    )
                })?;
                parsed.push(edit);
            }
            BriefBodyUpdate::Edits(parsed)
        }
        (None, None) => BriefBodyUpdate::Unchanged,
    };
    Ok(ParsedUpdateBrief {
        id: raw.id,
        revision: raw.revision,
        title: raw.title,
        summary: raw.summary,
        body,
    })
}

#[derive(Deserialize, JsonSchema)]
pub struct ReadBrief {
    /// The brief to read in full; omit to list every brief, newest first.
    pub id: Option<String>,
}

#[derive(Deserialize)]
pub struct SetBriefState {
    pub id: String,
    pub unread: Option<bool>,
    pub archived: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BriefStateUpdate {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBriefStates {
    pub updates: Vec<BriefStateUpdate>,
    #[serde(default)]
    pub local: bool,
}

#[derive(Default)]
pub struct BriefStateBatchOutcome {
    pub updated: Vec<Value>,
    pub changed_threads: Vec<String>,
    pub failed: Vec<Value>,
}

const PEER_FALLBACK_CONCURRENCY: usize = 8;

/// Matches `"Unknown <product> operation: <operation>"` from both current
/// River Pilot daemons and older pre-rename daemons without hardcoding legacy
/// product names.
fn is_unknown_operation(error: &str, operation: &str) -> bool {
    let suffix = format!(" operation: {operation}");
    error.split("Unknown ").skip(1).any(|tail| {
        tail.find(&suffix).is_some_and(|idx| {
            let product = &tail[..idx];
            !product.is_empty()
                && product
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-' | b'_'))
                && tail[idx + suffix.len()..]
                    .bytes()
                    .next()
                    .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
        })
    })
}

fn brief_state_summary(id: &str, thread_id: &str, brief: &Value) -> Value {
    json!({
        "id": id,
        "threadId": thread_id,
        "unread": brief["unread"],
        "archived": brief["archived"],
    })
}

impl Store {
    pub fn create_brief(&mut self, owner: &str, input: Value) -> Result<Value> {
        let input: CreateBrief = serde_json::from_value(input).context("Invalid brief")?;
        let (text, html) = split_brief_body(&input.text, &input.title, &input.summary)?;
        let mut body = json!({
            "kind": "brief", "revision": 0, "title": input.title,
            "summary": input.summary, "text": text,
            "unread": true, "archived": false,
        });
        if let Some(html) = html {
            body["html"] = json!(html);
        }
        self.update_artifact(owner, &body)
    }

    pub fn update_brief(&mut self, owner: &str, input: Value) -> Result<Value> {
        self.update_brief_with_image_refs(owner, input)
            .map(|(saved, _)| saved)
    }

    /// Updates a brief and also returns local Markdown image references newly
    /// introduced or modified by partial `edits` (empty for `text` replacements,
    /// title/summary-only updates, and HTML briefs).
    pub(crate) fn update_brief_with_image_refs(
        &mut self,
        owner: &str,
        input: Value,
    ) -> Result<(Value, Vec<String>)> {
        let input = parse_update_brief(input)?;
        let mut brief = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![input.id, owner],
        )?
        .pop()
        .context("Brief not found in this thread")?;
        if brief["kind"] != "brief" {
            bail!("{} is not a brief", input.id);
        }
        brief = self.restore_brief_html(brief)?;
        if brief["revision"].as_u64() != Some(input.revision) {
            bail!("This brief changed since you read it. Read the latest revision before saving.");
        }
        if let Some(title) = input.title {
            brief["title"] = json!(title);
        }
        if let Some(summary) = input.summary {
            brief["summary"] = json!(summary);
        }
        let mut edit_image_refs = Vec::new();
        let (next_body, edit_context) = match input.body {
            BriefBodyUpdate::Replace(raw_text) => (Some(raw_text), None),
            BriefBodyUpdate::Edits(edits) => {
                let current_html = brief
                    .get("html")
                    .and_then(Value::as_str)
                    .filter(|h| !h.is_empty());
                if current_html.is_none()
                    && brief
                        .get("recoveredHtml")
                        .and_then(Value::as_str)
                        .is_some_and(|h| !h.is_empty())
                {
                    bail!(
                        "This brief has unresolved recovered HTML from a prior revision; restore its HTML or replace the body explicitly with text before using edits"
                    );
                }
                let fallback_text = brief.get("text").and_then(Value::as_str);
                let (source, is_html) = match current_html {
                    Some(html) => (html.to_owned(), true),
                    None => (fallback_text.unwrap_or("").to_owned(), false),
                };
                let (updated, touched) =
                    apply_brief_edits(&source, &edits, is_html, fallback_text)?;
                if !is_html {
                    edit_image_refs = crate::markdown_images::extract_touched_local_image_refs(
                        &source, &updated, &touched,
                    );
                }
                (Some(updated), Some((source, edits, is_html)))
            }
            BriefBodyUpdate::Unchanged => (None, None),
        };
        if let Some(raw_text) = next_body {
            let had_html = brief
                .get("html")
                .or_else(|| brief.get("recoveredHtml"))
                .and_then(Value::as_str)
                .is_some_and(|h| !h.is_empty());
            let title = brief["title"].as_str().unwrap_or("");
            let summary = brief["summary"].as_str().unwrap_or("");
            let (text, html) = split_brief_body(&raw_text, title, summary)?;
            if let Some((ref source, ref edits, edited_html_brief)) = edit_context {
                if edited_html_brief && html.is_none() {
                    bail!(
                        "edits removed the HTML document root; keep <!DOCTYPE html>/<html> or pass text to convert this brief to Markdown"
                    );
                }
                if let Some(ref html_body) = html
                    && text.len().saturating_add(html_body.len()) > MAX_BRIEF_BYTES
                {
                    let num = first_edit_exceeding_combined_limit(source, edits, title, summary);
                    let total = edits.len();
                    bail!(
                        "edit {num} of {total} failed, so the brief was not changed: result exceeds the 2 MiB limit"
                    );
                }
            }
            brief["text"] = json!(text);
            if let Some(html) = html {
                brief["html"] = Value::String(html);
                brief["format"] = Value::Null;
            } else {
                brief["html"] = Value::Null;
                if had_html {
                    brief["format"] = json!("markdown");
                }
            }
        }
        // A new revision from the agent brings new content to read while keeping archive status.
        brief["unread"] = json!(true);
        let saved = self.update_artifact(owner, &brief)?;
        Ok((self.restore_brief_html(saved)?, edit_image_refs))
    }

    /// Updates a brief's read/archived state in place without creating a new
    /// revision or changing its timestamp, so users can triage briefs while
    /// the owning thread is busy.
    pub fn set_brief_state(&mut self, owner: &str, input: Value) -> Result<Value> {
        self.writable(owner)?;
        let input: SetBriefState =
            serde_json::from_value(input).context("Invalid brief state update")?;
        let mut brief = rows(
            &self.conn,
            "SELECT body FROM artifacts WHERE id=?1 AND thread_id=?2",
            params![input.id, owner],
        )?
        .pop()
        .context("Brief not found in this thread")?;
        if brief["kind"] != "brief" {
            bail!("{} is not a brief", input.id);
        }
        let mut changed = false;
        if let Some(unread) = input.unread
            && brief["unread"].as_bool() != Some(unread)
        {
            brief["unread"] = json!(unread);
            changed = true;
        }
        if let Some(archived) = input.archived
            && brief["archived"].as_bool() != Some(archived)
        {
            brief["archived"] = json!(archived);
            changed = true;
        }
        if !changed {
            return Ok(brief);
        }
        self.conn.execute(
            "UPDATE artifacts SET body=?2 WHERE id=?1",
            params![input.id, brief.to_string()],
        )?;
        Ok(brief)
    }

    /// Updates read/archived flags for a batch of locally owned briefs in one
    /// SQLite transaction without bumping revisions or timestamps. Per-brief
    /// failures (such as a missing or non-brief artifact, deleted thread, or
    /// non-owned replica) are reported in `failed` without aborting the rest.
    pub fn set_brief_states(
        &mut self,
        updates: &[BriefStateUpdate],
    ) -> Result<BriefStateBatchOutcome> {
        let mut outcome = BriefStateBatchOutcome::default();
        if updates.is_empty() {
            return Ok(outcome);
        }
        let own_host = self.host.clone();
        let tx = self.conn.write_transaction()?;
        let mut updated_by_id: BTreeMap<String, Value> = BTreeMap::new();
        let mut order: Vec<String> = Vec::new();
        let mut changed_threads: BTreeSet<String> = BTreeSet::new();
        for update in updates {
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT thread_id, body FROM artifacts WHERE id=?1",
                    [&update.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((thread_id, body)) = row else {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": "Brief not found",
                }));
                continue;
            };
            if let Some(expected) = update.thread_id.as_deref()
                && !expected.is_empty()
                && expected != thread_id
            {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": "Brief not found in this thread",
                }));
                continue;
            }
            if let Err(error) = crate::store::writable(&tx, &thread_id) {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("{error:#}"),
                }));
                continue;
            }
            let owner_host: Option<String> = tx
                .query_row(
                    "SELECT json_extract(body, '$.host') FROM threads WHERE id=?1",
                    [&thread_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(host) = owner_host
                && !host.is_empty()
                && host != own_host
            {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("Brief belongs to host {host}"),
                }));
                continue;
            }
            let mut brief: Value = match serde_json::from_str(&body) {
                Ok(brief) => brief,
                Err(error) => {
                    outcome.failed.push(json!({
                        "id": update.id,
                        "error": format!("Invalid brief record: {error}"),
                    }));
                    continue;
                }
            };
            if brief["kind"] != "brief" {
                outcome.failed.push(json!({
                    "id": update.id,
                    "error": format!("{} is not a brief", update.id),
                }));
                continue;
            }
            let mut changed = false;
            if let Some(unread) = update.unread
                && brief["unread"].as_bool() != Some(unread)
            {
                brief["unread"] = json!(unread);
                changed = true;
            }
            if let Some(archived) = update.archived
                && brief["archived"].as_bool() != Some(archived)
            {
                brief["archived"] = json!(archived);
                changed = true;
            }
            if changed {
                tx.execute(
                    "UPDATE artifacts SET body=?2 WHERE id=?1",
                    params![update.id, brief.to_string()],
                )?;
                changed_threads.insert(thread_id.clone());
            }
            if !updated_by_id.contains_key(&update.id) {
                order.push(update.id.clone());
            }
            updated_by_id.insert(
                update.id.clone(),
                brief_state_summary(&update.id, &thread_id, &brief),
            );
        }
        tx.commit()?;
        for id in order {
            if let Some(entry) = updated_by_id.remove(&id) {
                outcome.updated.push(entry);
            }
        }
        outcome.changed_threads = changed_threads.into_iter().collect();
        Ok(outcome)
    }
}

/// Updates read/archived flags for a batch of briefs across this host and its
/// linked peers. Local briefs commit in one SQLite transaction; peer briefs
/// batch one RPC per peer and fall back gracefully on peers that predate
/// `set_brief_states` or `set_brief_state` (including older pre-rename daemons).
pub async fn set_states(core: &Core, input: Value) -> Result<Value> {
    let parsed: SetBriefStates =
        serde_json::from_value(input).context("Invalid brief state batch")?;
    if parsed.updates.is_empty() {
        return Ok(json!({
            "updated": [],
            "unsupported": [],
            "failed": [],
        }));
    }
    if parsed.local {
        let outcome = core.state.store.lock().set_brief_states(&parsed.updates)?;
        for thread_id in &outcome.changed_threads {
            core.emit("river-pilot-changed", thread_id)?;
        }
        return Ok(json!({
            "updated": outcome.updated,
            "unsupported": [],
            "failed": outcome.failed,
        }));
    }

    let own_host = core.state.host.clone();
    let mut local_updates = Vec::new();
    let mut peer_updates: BTreeMap<String, Vec<BriefStateUpdate>> = BTreeMap::new();
    let mut failed: Vec<Value> = Vec::new();

    for update in parsed.updates {
        let resolved_owner = update
            .thread_id
            .as_deref()
            .filter(|tid| !tid.is_empty())
            .map(|tid| crate::peers::owner(core, tid));
        match resolved_owner {
            Some(crate::peers::Owner::Here) => local_updates.push(update),
            Some(crate::peers::Owner::Peer(host)) => {
                peer_updates.entry(host).or_default().push(update);
            }
            Some(crate::peers::Owner::Unknown) | None => {
                if let Some(host) = update.host.as_deref().filter(|h| !h.is_empty()) {
                    if host == own_host {
                        local_updates.push(update);
                    } else if let Some(peer) = core
                        .state
                        .peers
                        .get(host)
                        .or_else(|| core.state.peers.by_name(host))
                    {
                        peer_updates
                            .entry(peer.host.clone())
                            .or_default()
                            .push(update);
                    } else {
                        failed.push(json!({
                            "id": update.id,
                            "error": format!(
                                "{}{host} is not linked to this daemon; add it in Settings → Hosts or wait for it to come back",
                                LINK_ERROR
                            ),
                        }));
                    }
                } else {
                    // Check if the brief exists locally when `threadId` was omitted.
                    let local_thread = core
                        .state
                        .reader
                        .lock()
                        .plan(&update.id)
                        .ok()
                        .and_then(|plan| plan["threadId"].as_str().map(str::to_owned));
                    match local_thread
                        .as_deref()
                        .map(|tid| (tid, crate::peers::owner(core, tid)))
                    {
                        Some((tid, crate::peers::Owner::Peer(host))) => {
                            let mut update = update;
                            if update.thread_id.as_deref().is_none_or(str::is_empty) {
                                update.thread_id = Some(tid.to_owned());
                            }
                            peer_updates.entry(host).or_default().push(update);
                        }
                        _ => local_updates.push(update),
                    }
                }
            }
        }
    }

    let mut updated = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();

    if !local_updates.is_empty() {
        let local_outcome = core.state.store.lock().set_brief_states(&local_updates)?;
        for thread_id in &local_outcome.changed_threads {
            core.emit("river-pilot-changed", thread_id)?;
        }
        updated.extend(local_outcome.updated);
        failed.extend(local_outcome.failed);
    }

    let peer_results = join_all(
        peer_updates
            .into_iter()
            .map(|(host, updates)| async move { set_states_on_peer(core, host, updates).await }),
    )
    .await;

    for (peer_updated, peer_unsupported, peer_failed) in peer_results {
        updated.extend(peer_updated);
        unsupported.extend(peer_unsupported);
        failed.extend(peer_failed);
    }

    Ok(json!({
        "updated": updated,
        "unsupported": unsupported,
        "failed": failed,
    }))
}

async fn set_states_on_peer(
    core: &Core,
    host: String,
    updates: Vec<BriefStateUpdate>,
) -> (Vec<Value>, Vec<String>, Vec<Value>) {
    let Some(peer) = core.state.peers.get(&host) else {
        let error = format!("{LINK_ERROR}thread's host {host} is not linked to this daemon");
        let failed = updates
            .into_iter()
            .map(|u| json!({"id": u.id, "error": error}))
            .collect();
        return (Vec::new(), Vec::new(), failed);
    };
    let required_flags = {
        let store = core.state.store.lock();
        let ids: Vec<&str> = updates
            .iter()
            .filter_map(|u| u.thread_id.as_deref())
            .filter(|tid| !tid.is_empty())
            .collect();
        match crate::warps::union_local_flags(&store, &ids) {
            Ok(flags) => flags,
            Err(error) => {
                let message = format!("{error:#}");
                let failed = updates
                    .into_iter()
                    .map(|u| json!({"id": u.id, "error": message}))
                    .collect();
                return (Vec::new(), Vec::new(), failed);
            }
        }
    };
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "set_brief_states".to_owned(),
        input: Some(json!({
            "updates": updates,
            "local": true,
        })),
    };
    match peer
        .call_requiring_flags(request, required_flags.clone())
        .await
    {
        Ok(reply) => {
            let updated = reply["updated"].as_array().cloned().unwrap_or_default();
            let unsupported = reply["unsupported"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            let failed = reply["failed"].as_array().cloned().unwrap_or_default();
            (updated, unsupported, failed)
        }
        Err(error) => {
            let message = format!("{error:#}");
            if !is_unknown_operation(&message, "set_brief_states") {
                let failed = updates
                    .into_iter()
                    .map(|u| json!({"id": u.id, "error": message}))
                    .collect();
                return (Vec::new(), Vec::new(), failed);
            }
            // Peer predates `set_brief_states`: resolve any omitted `thread_id`s
            // (so explicit-host updates like `{id, host, archived: true}` match
            // upgraded-peer behavior against pre-batch peers), then probe once
            // with `set_brief_state` so a legacy pre-rename daemon short-circuits
            // after one refusal instead of receiving N doomed RPCs.
            let mut updates = updates;
            let mut required_flags = required_flags;
            if updates
                .iter()
                .any(|u| u.thread_id.as_deref().is_none_or(str::is_empty))
            {
                resolve_missing_peer_thread_ids(core, &peer, &mut updates).await;
                let store = core.state.store.lock();
                let ids: Vec<&str> = updates
                    .iter()
                    .filter_map(|u| u.thread_id.as_deref())
                    .filter(|tid| !tid.is_empty())
                    .collect();
                if let Ok(flags) = crate::warps::union_local_flags(&store, &ids) {
                    required_flags.extend(flags);
                }
            }
            let mut iter = updates.into_iter();
            let Some(first) = iter.next() else {
                return (Vec::new(), Vec::new(), Vec::new());
            };
            let rest: Vec<BriefStateUpdate> = iter.collect();
            let mut updated = Vec::new();
            let mut unsupported = Vec::new();
            let mut failed = Vec::new();

            match call_single_on_peer(&peer, &first, &required_flags).await {
                Ok(brief) => {
                    let tid = first
                        .thread_id
                        .as_deref()
                        .or_else(|| brief["threadId"].as_str())
                        .unwrap_or_default();
                    updated.push(brief_state_summary(&first.id, tid, &brief));
                }
                Err(probe_err) => {
                    let probe_msg = format!("{probe_err:#}");
                    if is_unknown_operation(&probe_msg, "set_brief_state") {
                        unsupported.push(first.id);
                        unsupported.extend(rest.into_iter().map(|u| u.id));
                        return (updated, unsupported, failed);
                    }
                    failed.push(json!({"id": first.id, "error": probe_msg}));
                }
            }

            let peer_unsupported = Arc::new(AtomicBool::new(false));
            let results: Vec<(BriefStateUpdate, Option<Result<Value>>)> = stream::iter(rest)
                .map(|update| {
                    let peer = peer.clone();
                    let flags = required_flags.clone();
                    let stop = peer_unsupported.clone();
                    async move {
                        if stop.load(Ordering::Acquire) {
                            return (update, None);
                        }
                        let res = call_single_on_peer(&peer, &update, &flags).await;
                        if let Err(ref err) = res
                            && is_unknown_operation(&format!("{err:#}"), "set_brief_state")
                        {
                            stop.store(true, Ordering::Release);
                        }
                        (update, Some(res))
                    }
                })
                .buffer_unordered(PEER_FALLBACK_CONCURRENCY)
                .collect()
                .await;

            for (update, result) in results {
                match result {
                    None => unsupported.push(update.id),
                    Some(Ok(brief)) => {
                        let tid = update
                            .thread_id
                            .as_deref()
                            .or_else(|| brief["threadId"].as_str())
                            .unwrap_or_default();
                        updated.push(brief_state_summary(&update.id, tid, &brief));
                    }
                    Some(Err(err)) => {
                        let msg = format!("{err:#}");
                        if is_unknown_operation(&msg, "set_brief_state") {
                            unsupported.push(update.id);
                        } else {
                            failed.push(json!({"id": update.id, "error": msg}));
                        }
                    }
                }
            }
            (updated, unsupported, failed)
        }
    }
}

async fn resolve_missing_peer_thread_ids(
    core: &Core,
    peer: &crate::peers::Peer,
    updates: &mut [BriefStateUpdate],
) {
    let mut still_missing = false;
    {
        let reader = core.state.reader.lock();
        for update in updates.iter_mut() {
            if !update.thread_id.as_deref().is_none_or(str::is_empty) {
                continue;
            }
            if let Ok(plan) = reader.plan(&update.id)
                && let Some(tid) = plan["threadId"].as_str()
                && !tid.is_empty()
            {
                update.thread_id = Some(tid.to_owned());
            } else {
                still_missing = true;
            }
        }
    }
    if !still_missing {
        return;
    }
    let request = Request::Workflow {
        thread_id: String::new(),
        operation: "plans".to_owned(),
        input: Some(json!({"local": true, "summaries": true})),
    };
    let Ok(Ok(index)) = tokio::time::timeout(READ_BOUND, peer.call(request)).await else {
        return;
    };
    let Some(plans) = index["plans"].as_array() else {
        return;
    };
    let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
    for plan in plans {
        if let (Some(id), Some(tid)) = (plan["id"].as_str(), plan["threadId"].as_str())
            && !tid.is_empty()
        {
            owners.insert(id, tid);
        }
    }
    for update in updates.iter_mut() {
        if update.thread_id.as_deref().is_none_or(str::is_empty)
            && let Some(tid) = owners.get(update.id.as_str())
        {
            update.thread_id = Some((*tid).to_owned());
        }
    }
}

async fn call_single_on_peer(
    peer: &crate::peers::Peer,
    update: &BriefStateUpdate,
    required_flags: &BTreeSet<String>,
) -> Result<Value> {
    let mut body = serde_json::Map::new();
    body.insert("id".into(), json!(update.id));
    if let Some(unread) = update.unread {
        body.insert("unread".into(), json!(unread));
    }
    if let Some(archived) = update.archived {
        body.insert("archived".into(), json!(archived));
    }
    let request = Request::Workflow {
        thread_id: update.thread_id.clone().unwrap_or_default(),
        operation: "set_brief_state".to_owned(),
        input: Some(Value::Object(body)),
    };
    peer.call_requiring_flags(request, required_flags.clone())
        .await
}

/// One brief in full by `id` (or unique prefix / `brief:<id>`), or every
/// brief on this host and its linked peers, newest first, without bodies.
pub async fn read(core: &Core, input: Value) -> Result<Value> {
    read_for(core, None, input).await
}

/// Like [`read`], applying any extension-supplied thread read scope for `caller`.
pub async fn read_for(core: &Core, caller: Option<&str>, input: Value) -> Result<Value> {
    read_for_with_bound(core, caller, input, READ_BOUND).await
}

#[cfg(test)]
pub(crate) async fn read_with_bound(core: &Core, input: Value, bound: Duration) -> Result<Value> {
    read_for_with_bound(core, None, input, bound).await
}

#[cfg(test)]
type BriefsMidTxHook = Box<dyn FnOnce() + Send>;

#[cfg(test)]
static TEST_BRIEFS_MID_TX_HOOKS: std::sync::LazyLock<
    crate::test_hooks::ScopedHooks<String, BriefsMidTxHook>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn set_test_briefs_mid_tx_hook(
    host: &str,
    hook: BriefsMidTxHook,
) -> crate::test_hooks::ScopedHookGuard<String, BriefsMidTxHook> {
    TEST_BRIEFS_MID_TX_HOOKS.set(host.to_owned(), hook)
}

#[cfg(test)]
fn run_test_briefs_mid_tx_hook(host: &str) {
    TEST_BRIEFS_MID_TX_HOOKS.run(host);
}

async fn read_for_with_bound(
    core: &Core,
    caller: Option<&str>,
    input: Value,
    bound: Duration,
) -> Result<Value> {
    let input: ReadBrief = serde_json::from_value(input).context("Invalid brief read")?;
    if let Some(id) = input.id {
        return read_one(core, caller, &id, bound).await;
    }
    let (allowed, local_index) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let allowed = match caller {
            Some(caller) => crate::modules::readable_threads(&reader, caller)?,
            None => None,
        };
        #[cfg(test)]
        run_test_briefs_mid_tx_hook(&core.state.host);
        let mut local_index = reader.plan_summaries()?;
        if allowed.is_some() {
            crate::workflow::filter_restricted_plan_index(&reader, &mut local_index)?;
        }
        (allowed, local_index)
    };
    let restricted = allowed.is_some();
    let host_filter = allowed.as_ref().map(|threads| remote_owners(core, threads));
    let mut index = peer_reads::plans_scoped_from_local(
        core,
        local_index,
        bound,
        true,
        host_filter.as_ref(),
        restricted,
    )
    .await?
    .index;
    let briefs: Vec<Value> = index["plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|artifact| artifact["kind"] == "brief")
        .filter(|artifact| {
            allowed.as_ref().is_none_or(|threads| {
                artifact["threadId"]
                    .as_str()
                    .is_some_and(|thread| threads.contains(thread))
            })
        })
        .cloned()
        .collect();
    Ok(json!({"briefs": briefs, "unreachable": index["unreachable"].take()}))
}

fn remote_owners(core: &Core, threads: &HashSet<String>) -> HashSet<String> {
    threads
        .iter()
        .filter_map(|thread| peer_reads::remote_owner(core, thread))
        .collect()
}

async fn read_one(core: &Core, caller: Option<&str>, raw: &str, bound: Duration) -> Result<Value> {
    let raw = raw.trim();
    let id = strip_brief_scheme(raw);
    if id.is_empty() {
        bail!("No brief {raw}");
    }
    let is_prefix = is_id_prefix(id) && id.len() < 36;
    let mut local_briefs = Vec::new();
    let mut blocked_exact = false;
    let mut exact_non_brief = false;
    let mut exact_peer: Option<(String, String, String, bool)> = None;
    let (allowed, prefix_local_index) = {
        let reader = core.state.reader.lock();
        let _snapshot = reader
            .conn
            .is_autocommit()
            .then(|| reader.conn.unchecked_transaction())
            .transpose()?;
        let allowed = match caller {
            Some(caller) => crate::modules::readable_threads(&reader, caller)?,
            None => None,
        };
        let restricted = allowed.is_some();
        #[cfg(test)]
        run_test_briefs_mid_tx_hook(&core.state.host);
        let local_matches = reader.plans_matching(id)?;
        for item in local_matches {
            let Some(thread) = item["threadId"].as_str() else {
                continue;
            };
            let exact = item["id"]
                .as_str()
                .is_some_and(|candidate| candidate.eq_ignore_ascii_case(id));
            let is_brief = item["kind"] == "brief";
            match crate::peers::owner_in(&reader, thread) {
                crate::peers::Owner::Here => {
                    if is_brief {
                        if allowed
                            .as_ref()
                            .is_none_or(|threads| threads.contains(thread))
                        {
                            if restricted {
                                let local_thread = reader.find_thread(thread)?;
                                let Some(local_thread) = local_thread else {
                                    if exact {
                                        blocked_exact = true;
                                    }
                                    continue;
                                };
                                if crate::modules::allow_restricted_flags_for_host(
                                    &core.state.host,
                                    &local_thread.flags,
                                )
                                .is_err()
                                {
                                    if exact {
                                        blocked_exact = true;
                                    }
                                    continue;
                                }
                            }
                            if exact {
                                return Ok(item);
                            }
                            local_briefs.push(item);
                        } else if exact {
                            blocked_exact = true;
                        }
                    } else if exact {
                        exact_non_brief = true;
                    }
                }
                crate::peers::Owner::Peer(host) if exact => {
                    if let Some(full_id) = item["id"].as_str() {
                        exact_peer = Some((host, full_id.to_owned(), thread.to_owned(), is_brief));
                    }
                }
                crate::peers::Owner::Peer(_) => {}
                crate::peers::Owner::Unknown => {
                    if !restricted {
                        if is_brief {
                            if exact {
                                return Ok(item);
                            }
                            local_briefs.push(item);
                        } else if exact {
                            exact_non_brief = true;
                        }
                    }
                }
            }
        }
        let prefix_index = if is_prefix {
            let mut idx = reader.plan_summaries()?;
            if restricted {
                crate::workflow::filter_restricted_plan_index(&reader, &mut idx)?;
            }
            Some(idx)
        } else {
            None
        };
        (allowed, prefix_index)
    };
    let restricted = allowed.is_some();
    let ext_ok = local_briefs.is_empty() && !blocked_exact && !exact_non_brief && !restricted;
    if ext_ok
        && exact_peer.is_none()
        && prefix_local_index.is_none()
        && let Some(r) = crate::team_sharing::try_read_ext_brief(core, caller, id).await?
    {
        return Ok(r);
    }
    if local_briefs.len() > 1 {
        bail!("Brief prefix {id} is ambiguous");
    }
    if blocked_exact {
        bail!("Brief {id} is outside this session's readable scope");
    }
    if exact_non_brief {
        bail!("No brief {id}");
    }
    if let Some((host, full_id, thread, is_brief)) = exact_peer {
        if let Some(ref threads) = allowed
            && !threads.contains(&thread)
        {
            if is_brief {
                bail!("Brief {id} is outside this session's readable scope");
            }
            bail!("No brief {id}");
        }
        let brief =
            peer_reads::plan_from_host_scoped(core, &host, &full_id, bound, restricted).await?;
        return validate_remote_brief(brief, id, allowed.as_ref());
    }

    let host_filter = allowed.as_ref().map(|threads| remote_owners(core, threads));
    if let Some(prefix_index) = prefix_local_index {
        if local_briefs.len() == 1 && !peer_reads::has_linked_peers(core, host_filter.as_ref()) {
            return Ok(local_briefs.remove(0));
        }
        if host_filter.as_ref().is_some_and(HashSet::is_empty) {
            bail!("No brief {id}");
        }
        let scoped = peer_reads::plans_scoped_from_local(
            core,
            prefix_index,
            bound,
            true,
            host_filter.as_ref(),
            restricted,
        )
        .await?;
        let needle = id.to_ascii_lowercase();
        let matches: Vec<&Value> = scoped.index["plans"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|artifact| artifact["kind"] == "brief")
            .filter(|artifact| {
                allowed.as_ref().is_none_or(|threads| {
                    artifact["threadId"]
                        .as_str()
                        .is_some_and(|thread| threads.contains(thread))
                })
            })
            .filter(|artifact| {
                artifact["id"]
                    .as_str()
                    .is_some_and(|candidate| candidate.to_ascii_lowercase().starts_with(&needle))
            })
            .collect();
        return match matches.len() {
            0 => {
                if !restricted
                    && let Some(r) =
                        crate::team_sharing::try_read_ext_brief(core, caller, id).await?
                {
                    return Ok(r);
                }
                if let Some(error) = peer_reads::unreachable_error(&scoped.index["unreachable"]) {
                    bail!("{error}");
                }
                bail!("No brief {id}");
            }
            1 => {
                if !scoped.peer_failures.is_empty() {
                    bail!("{}", scoped.peer_failures.join("; "));
                }
                let full_id = matches[0]["id"].as_str().unwrap_or(id);
                if local_briefs.len() == 1 && local_briefs[0]["id"].as_str() == Some(full_id) {
                    return Ok(local_briefs.remove(0));
                }
                let brief = if let Some(host) = matches[0]["threadId"]
                    .as_str()
                    .and_then(|thread| peer_reads::remote_owner(core, thread))
                {
                    peer_reads::plan_from_host_scoped(core, &host, full_id, bound, restricted)
                        .await?
                } else {
                    peer_reads::plan_from_peers_scoped(
                        core,
                        full_id,
                        bound,
                        host_filter.as_ref(),
                        restricted,
                    )
                    .await?
                };
                validate_remote_brief(brief, id, allowed.as_ref())
            }
            _ => bail!("Brief prefix {id} is ambiguous"),
        };
    }
    if local_briefs.len() == 1 {
        return Ok(local_briefs.remove(0));
    }
    if host_filter.as_ref().is_some_and(HashSet::is_empty) {
        bail!("No brief {id}");
    }
    let lookup_id = if is_id_prefix(id) {
        id.to_ascii_lowercase()
    } else {
        id.to_owned()
    };
    let brief = peer_reads::plan_from_peers_scoped(
        core,
        &lookup_id,
        bound,
        host_filter.as_ref(),
        restricted,
    )
    .await?;
    validate_remote_brief(brief, id, allowed.as_ref())
}

fn strip_brief_scheme(id: &str) -> &str {
    match id.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("brief:") => id[6..].trim(),
        _ => id,
    }
}

fn validate_remote_brief(
    brief: Value,
    id: &str,
    allowed: Option<&HashSet<String>>,
) -> Result<Value> {
    if brief["kind"] != "brief" {
        bail!("No brief {id}");
    }
    if let Some(threads) = allowed
        && !brief["threadId"]
            .as_str()
            .is_some_and(|thread| threads.contains(thread))
    {
        bail!("Brief {id} is outside this session's readable scope");
    }
    Ok(brief)
}
