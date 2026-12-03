//! xlsx 预览：解析 `sharedStrings.xml` + 第一个工作表，画成带网格的表格。
//!
//! 覆盖：文字（共享字符串 / 内联字符串）、数字、行列位置。
//! **不做**：公式计算（显示缓存值）、条件格式、图表、合并单元格、多 sheet 切换。
//! 目标是一眼看清表格内容。
//!
//! 渲染成图片而不是复用文本预览，是因为表格的列对齐和网格线对"看懂"很关键。

use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use super::{list_entries, read_entry, Align, Canvas, Font};
use crate::render::Content;

/// 列宽 / 行高（像素）。
const COL_W: i32 = 104;
const ROW_H: i32 = 22;
const HEAD_H: i32 = 24;
const GUTTER: i32 = 44;
const MAX_COLS: usize = 10;
const MAX_ROWS: usize = 42;

pub(super) fn load(path: &Path) -> Option<Content> {
    let shared = read_entry(path, "xl/sharedStrings.xml")
        .map(|x| parse_shared_strings(&x))
        .unwrap_or_default();

    // 表名不一定叫 sheet1.xml；字符串排序会把 sheet10 排到 sheet2 前面，这里按数字取最小
    let mut sheets: Vec<String> = list_entries(path, "xl/worksheets/")
        .into_iter()
        .filter(|n| n.ends_with(".xml"))
        .collect();
    sheets.sort_by_key(|n| {
        n.chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(u32::MAX)
    });
    let sheet_name = sheets.into_iter().next()?;
    let sheet = read_entry(path, &sheet_name)?;
    let rows = parse_sheet(&sheet, &shared);
    if rows.is_empty() {
        return None;
    }

    render(rows)
}

/// `<sst><si><t>文字</t></si>…</sst>` → 字符串表。
fn parse_shared_strings(xml: &[u8]) -> Vec<String> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_si = false;
    let mut in_t = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "si" => {
                    in_si = true;
                    cur.clear();
                }
                "t" => in_t = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "si"
                    if in_si => {
                        out.push(std::mem::take(&mut cur));
                        in_si = false;
                    }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_t {
                    cur.push_str(&e.xml_content(quick_xml::XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_t {
                    super::push_ref(&mut cur, &r);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

/// 解析工作表：返回 `(行号, [(列索引, 文本)])`。
fn parse_sheet(xml: &[u8], shared: &[String]) -> Vec<(usize, Vec<(usize, String)>)> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut rows: Vec<(usize, Vec<(usize, String)>)> = Vec::new();
    let mut cur_row: Option<(usize, Vec<(usize, String)>)> = None;
    let mut cur_col = 0usize;
    let mut cell_type = String::new();
    let mut in_v = false;
    let mut in_t = false;
    let mut value = String::new();

    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "row" => {
                    let r = attr(&e, "r")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(rows.len() + 1);
                    cur_row = Some((r, Vec::new()));
                }
                "c" => {
                    cur_col = attr(&e, "r")
                        .map(|v| col_index(&v))
                        .unwrap_or(cur_col + 1);
                    cell_type = attr(&e, "t").unwrap_or_default();
                    value.clear();
                }
                "v" => in_v = true,
                "t" => in_t = true,
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "v" => in_v = false,
                "t" => in_t = false,
                "c" => {
                    let text = if cell_type == "s" {
                        value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i))
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        value.trim().to_string()
                    };
                    if !text.is_empty() {
                        if let Some((_, cells)) = cur_row.as_mut() {
                            cells.push((cur_col, text));
                        }
                    }
                    cell_type.clear();
                }
                "row" => {
                    if let Some(row) = cur_row.take() {
                        if !row.1.is_empty() {
                            rows.push(row);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                // 共享字符串在 <v> 里（索引），内联字符串在 <is><t> 里
                if in_v || (in_t && (cell_type == "inlineStr" || cell_type == "str")) {
                    value.push_str(&e.xml_content(quick_xml::XmlVersion::Implicit1_0));
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_v || (in_t && (cell_type == "inlineStr" || cell_type == "str")) {
                    super::push_ref(&mut value, &r);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    rows
}

fn render(rows: Vec<(usize, Vec<(usize, String)>)>) -> Option<Content> {
    // 按实际出现过的最大列号决定列数：表格窄就画窄，不硬撑满页宽
    let max_col = rows
        .iter()
        .flat_map(|(_, cells)| cells.iter().map(|(c, _)| *c))
        .max()
        .unwrap_or(0);
    let cols = (max_col + 1).min(MAX_COLS);
    let take_rows = rows.len().min(MAX_ROWS);
    // 超出部分要明说，否则用户会以为表格只有这么多行列
    let truncated = rows.len() > MAX_ROWS || max_col + 1 > MAX_COLS;

    let w = GUTTER + cols as i32 * COL_W + 8;
    let h = HEAD_H + take_rows as i32 * ROW_H + 12;
    let canvas = Canvas::new(w.max(240) as u32, h.max(120) as u32)?;

    let grid = 0xE3E3E8;

    // 表头背景 + 竖线
    for c in 0..=cols {
        let x = GUTTER + c as i32 * COL_W;
        canvas.line(x, 0, x, h - 8, grid);
    }
    canvas.line(0, HEAD_H - 1, w, HEAD_H - 1, grid);
    canvas.line(GUTTER, 0, GUTTER, h - 8, grid);

    // 横线
    for r in 0..=take_rows {
        let y = HEAD_H + r as i32 * ROW_H;
        canvas.line(0, y, w - 8, y, grid);
    }

    let small = Font {
        px: 12,
        bold: false,
        color: 0x86868B,
    };
    for c in 0..cols {
        let x = GUTTER + c as i32 * COL_W + 6;
        canvas.draw_text(&col_name(c), x, 4, COL_W - 8, &small, Align::Left);
    }
    for (i, (r, _)) in rows.iter().take(take_rows).enumerate() {
        let y = HEAD_H + i as i32 * ROW_H + 4;
        canvas.draw_text(&r.to_string(), 8, y, GUTTER - 10, &small, Align::Right);
    }

    let cell_font = Font {
        px: 14,
        bold: false,
        color: 0x1D1D1F,
    };
    for (i, (_, cells)) in rows.iter().take(take_rows).enumerate() {
        let y = HEAD_H + i as i32 * ROW_H + 4;
        for (col, text) in cells {
            if *col >= cols {
                continue;
            }
            let x = GUTTER + *col as i32 * COL_W + 6;
            canvas.draw_text(text, x, y, COL_W - 10, &cell_font, Align::Left);
        }
    }

    let (w, h, bgra) = canvas.finish_bgra();
    let png = crate::wic::encode_png_bgra(w, h, &bgra)?;
    let note = if truncated {
        format!("仅显示前 {} 行 · {} 列", take_rows, cols)
    } else {
        String::new()
    };
    Some(Content::Pages {
        pages: vec![crate::render::PageImg { w, h, png: std::sync::Arc::new(png) }],
        index: 0,
        note,
    })
}

/// 0 → A，25 → Z，26 → AA。
fn col_name(mut idx: usize) -> String {
    let mut s = String::new();
    loop {
        s.insert(0, (b'A' + (idx % 26) as u8) as char);
        if idx < 26 {
            break;
        }
        idx = idx / 26 - 1;
    }
    s
}

/// `"C12"` → 2。
fn col_index(r: &str) -> usize {
    let mut n = 0usize;
    for ch in r.chars() {
        if ch.is_ascii_alphabetic() {
            n = n * 26 + (ch.to_ascii_uppercase() as usize - 'A' as usize + 1);
        } else {
            break;
        }
    }
    n.saturating_sub(1)
}

fn attr(e: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.local_name().as_ref() == name {
            return a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{col_index, col_name, parse_sheet, parse_shared_strings};

    #[test]
    fn column_math() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_index("A1"), 0);
        assert_eq!(col_index("C12"), 2);
    }

    #[test]
    fn parses_shared_strings() {
        let xml = br#"<sst><si><t>hello</t></si><si><r><t>a</t></r><r><t>b</t></r></si></sst>"#;
        let out = parse_shared_strings(xml);
        assert_eq!(out, vec!["hello".to_string(), "ab".to_string()]);
    }

    #[test]
    fn parses_sheet() {
        let shared = vec!["姓名".to_string()];
        let xml = br#"<worksheet><sheetData>
            <row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>42</v></c></row>
        </sheetData></worksheet>"#;
        let rows = parse_sheet(xml, &shared);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 1);
        assert_eq!(rows[0].1[0], (0, "姓名".to_string()));
        assert_eq!(rows[0].1[1], (1, "42".to_string()));
    }
}
