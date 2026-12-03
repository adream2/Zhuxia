//! docx 预览：解析 `word/document.xml`，把段落和图片画成一张纵向长图。
//!
//! 覆盖：段落文字、字号、粗体、颜色、对齐、换行/制表、表格（按行展开）、**内嵌图片**。
//! 还没做：浮动文本框、分栏、页眉页脚、域、列表编号、艺术字、图表。
//! 目标是几十毫秒出图，比启动 Word 快两个数量级。

use std::collections::HashMap;
use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use super::{read_entry, Align, Canvas, Font, MARGIN, PAGE_H, PAGE_W};
use crate::render::{Content, PageImg};

/// 一个段落（run 已经拍平：同段内不同字号时取最大值）。
struct Para {
    text: String,
    px: i32,
    bold: bool,
    color: u32,
    align: Align,
    /// 段前距（标题这类会大一点）。
    space_before: i32,
}

/// 文档流里的一块：要么是文字段落，要么是图片。
enum Block {
    Para(Para),
    /// 图片：`rid` 是关系 id，`w/h` 是文档里给的目标尺寸（px）。
    Image { rid: String, w: i32, h: i32 },
}

pub(super) fn load(path: &Path) -> Option<Content> {
    let t0 = std::time::Instant::now();
    let xml = read_entry(path, "word/document.xml")?;
    let rels = parse_rels(path);
    let t_read = t0.elapsed();
    let (blocks, page_size) = parse(&xml);
    let t_parse = t0.elapsed();

    // 把图片关系换成真实字节
    let mut images: HashMap<String, Vec<u8>> = HashMap::new();
    for b in &blocks {
        if let Block::Image { rid, .. } = b {
            if images.contains_key(rid) {
                continue;
            }
            if let Some(target) = rels.get(rid) {
                if let Some(bytes) = read_entry(path, target) {
                    images.insert(rid.clone(), bytes);
                }
            }
        }
    }

    if !blocks.iter().any(|b| match b {
        Block::Para(p) => !p.text.trim().is_empty(),
        Block::Image { .. } => true,
    }) {
        return None;
    }

    let c = render(blocks, &images, page_size);
    let t_all = t0.elapsed();
    if std::env::var_os("ZHUXIA_OFFICE_DEBUG").is_some() {
        eprintln!(
            "docx: read={}ms parse={}ms render={}ms",
            t_read.as_millis(),
            (t_parse - t_read).as_millis(),
            (t_all - t_parse).as_millis()
        );
    }
    c
}

/// `word/_rels/document.xml.rels`：rId → 包内路径（`word/media/image1.png`）。
fn parse_rels(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(xml) = read_entry(path, "word/_rels/document.xml.rels") else {
        return map;
    };
    let mut reader = Reader::from_reader(xml.as_slice());
    reader.config_mut().trim_text(true);

    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if e.local_name().as_ref() == "Relationship" {
                    let id = attr(&e, "Id");
                    let target = attr(&e, "Target");
                    if let (Some(id), Some(t)) = (id, target) {
                        let t = t.trim_start_matches('/').to_string();
                        // 外链（http 开头）跳过
                        if !t.starts_with("http") {
                            map.insert(id, format!("word/{t}"));
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    map
}

/// 解析文档流，同时返回页面尺寸（px）。读不到 `w:pgSz` 就按 A4。
fn parse(xml: &[u8]) -> (Vec<Block>, (i32, i32)) {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut out: Vec<Block> = Vec::new();
    let mut cur: Option<Para> = None;

    // run 级样式
    let mut run_px = 0i32;
    let mut run_bold = false;
    let mut run_color = 0u32;
    let mut in_text = false;
    let mut in_rpr = false;
    let mut in_ppr = false;
    let mut style_name = String::new();

    // 表格
    let mut tbl_depth = 0i32;
    let mut row_cells: Vec<String> = Vec::new();
    let mut cell_text = String::new();

    // 页面尺寸：`<w:pgSz w:w="11906" w:h="16838"/>`，单位 twips（1/20 磅）
    let mut page = (PAGE_W, PAGE_H);

    // 图片
    let mut in_drawing = false;
    let mut img_rid = String::new();
    let mut img_w = 0i32;
    let mut img_h = 0i32;

    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    "p" => {
                        cur = Some(Para {
                            text: String::new(),
                            px: 0,
                            bold: false,
                            color: 0,
                            align: Align::Left,
                            space_before: 0,
                        });
                    }
                    "r" => {
                        run_px = 0;
                        run_bold = false;
                        run_color = 0;
                    }
                    "t" => in_text = true,
                    "rPr" => in_rpr = true,
                    "pPr" => in_ppr = true,
                    "tbl" => tbl_depth += 1,
                    "drawing" => in_drawing = true,
                    "pgSz" => page = read_page_size(&e, page),
                    _ => {}
                }

                if in_rpr {
                    read_run_style(&e, &mut run_px, &mut run_bold, &mut run_color);
                }

                if in_ppr {
                    match name.as_ref() {
                        "jc" => {
                            if let (Some(p), Some(v)) = (cur.as_mut(), attr(&e, "val")) {
                                p.align = match v.as_str() {
                                    "center" => Align::Center,
                                    "right" | "end" => Align::Right,
                                    _ => Align::Left,
                                };
                            }
                        }
                        "pStyle" => {
                            if let Some(v) = attr(&e, "val") {
                                style_name = v;
                            }
                        }
                        "spacing" => {
                            if let Some(p) = cur.as_mut() {
                                if let Some(v) = attr(&e, "before").and_then(|v| v.parse::<i32>().ok()) {
                                    // twips → px（1/20 磅）
                                    p.space_before = (v as f32 / 20.0 * 96.0 / 72.0) as i32;
                                }
                            }
                        }
                        _ => {}
                    }
                }

                if in_drawing {
                    match name.as_ref() {
                        "extent" => {
                            if let (Some(cx), Some(cy)) = (
                                attr(&e, "cx").and_then(|v| v.parse::<i64>().ok()),
                                attr(&e, "cy").and_then(|v| v.parse::<i64>().ok()),
                            ) {
                                // EMU → px（914400 EMU = 1 英寸 = 96 px）
                                img_w = (cx / 9525) as i32;
                                img_h = (cy / 9525) as i32;
                            }
                        }
                        "blip" => {
                            if let Some(v) = attr(&e, "embed") {
                                img_rid = v;
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.local_name();
                if name.as_ref() == "pgSz" {
                    page = read_page_size(&e, page);
                }
                if in_rpr {
                    read_run_style(&e, &mut run_px, &mut run_bold, &mut run_color);
                } else if in_drawing {
                    match name.as_ref() {
                        "extent" => {
                            if let (Some(cx), Some(cy)) = (
                                attr(&e, "cx").and_then(|v| v.parse::<i64>().ok()),
                                attr(&e, "cy").and_then(|v| v.parse::<i64>().ok()),
                            ) {
                                img_w = (cx / 9525) as i32;
                                img_h = (cy / 9525) as i32;
                            }
                        }
                        "blip" => {
                            if let Some(v) = attr(&e, "embed") {
                                img_rid = v;
                            }
                        }
                        _ => {}
                    }
                } else {
                    match name.as_ref() {
                        "br" => {
                            if let Some(p) = cur.as_mut() {
                                p.text.push('\n');
                            }
                        }
                        "tab" => {
                            if let Some(p) = cur.as_mut() {
                                p.text.push('\t');
                            }
                        }
                        "jc" => {
                            if let (Some(p), Some(v)) = (cur.as_mut(), attr(&e, "val")) {
                                p.align = match v.as_str() {
                                    "center" => Align::Center,
                                    "right" | "end" => Align::Right,
                                    _ => Align::Left,
                                };
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::Text(e)) => {
                if in_text {
                    if let Some(p) = cur.as_mut() {
                        p.text.push_str(&e.xml_content(quick_xml::XmlVersion::Implicit1_0));
                        if run_px > p.px {
                            p.px = run_px;
                        }
                        if run_bold {
                            p.bold = true;
                        }
                        if run_color != 0 && p.color == 0 {
                            p.color = run_color;
                        }
                    }
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_text {
                    if let Some(p) = cur.as_mut() {
                        super::push_ref(&mut p.text, &r);
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    "t" => in_text = false,
                    "rPr" => in_rpr = false,
                    "pPr" => in_ppr = false,
                    "drawing" => in_drawing = false,
                    "p" => {
                        if let Some(mut p) = cur.take() {
                            if p.px == 0 && style_name.to_ascii_lowercase().contains("heading") {
                                p.px = 26;
                                p.bold = true;
                                p.space_before = p.space_before.max(12);
                            }
                            style_name.clear();
                            p.text = p.text.trim_end().to_string();

                            if tbl_depth > 0 {
                                if !cell_text.is_empty() {
                                    cell_text.push(' ');
                                }
                                cell_text.push_str(&p.text);
                            } else if !p.text.trim().is_empty() {
                                out.push(Block::Para(p));
                            }

                            // 段落里带了图片：文字在前、图在后
                            if !img_rid.is_empty() {
                                if tbl_depth == 0 {
                                    out.push(Block::Image {
                                        rid: std::mem::take(&mut img_rid),
                                        w: img_w,
                                        h: img_h,
                                    });
                                } else {
                                    // 表格单元格里的图：不画（单元格内没有图片流），但要留个痕迹
                                    cell_text.push_str("[图片]");
                                    img_rid.clear();
                                }
                                img_w = 0;
                                img_h = 0;
                            }
                        }
                    }
                    "tc" => {
                        if tbl_depth > 0 {
                            row_cells.push(cell_text.trim().to_string());
                            cell_text.clear();
                        }
                    }
                    "tr" => {
                        if tbl_depth > 0 && !row_cells.is_empty() {
                            out.push(Block::Para(Para {
                                text: row_cells.join("  │  "),
                                px: 0,
                                bold: false,
                                color: 0,
                                align: Align::Left,
                                space_before: 0,
                            }));
                            row_cells.clear();
                        }
                    }
                    "tbl" => {
                        tbl_depth = (tbl_depth - 1).max(0);
                        if !row_cells.is_empty() {
                            out.push(Block::Para(Para {
                                text: row_cells.join("  │  "),
                                px: 0,
                                bold: false,
                                color: 0,
                                align: Align::Left,
                                space_before: 0,
                            }));
                            row_cells.clear();
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    (out, page)
}

/// `w:pgSz` 的 twips → px；A4 是 11906×16838 twips ≈ 794×1123 px。
fn read_page_size(e: &quick_xml::events::BytesStart<'_>, fallback: (i32, i32)) -> (i32, i32) {
    let to_px = |v: i32| ((v as f32) * 96.0 / 72.0 / 20.0).round() as i32;
    let w = attr(e, "w").and_then(|v| v.parse::<i32>().ok()).map(to_px);
    let h = attr(e, "h").and_then(|v| v.parse::<i32>().ok()).map(to_px);
    match (w, h) {
        (Some(w), Some(h)) if w > 200 && h > 200 => (w, h),
        _ => fallback,
    }
}

fn read_run_style(
    e: &quick_xml::events::BytesStart<'_>,
    run_px: &mut i32,
    run_bold: &mut bool,
    run_color: &mut u32,
) {
    match e.local_name().as_ref() {
        "b" => *run_bold = attr(e, "val").map(|v| v != "0" && v != "false").unwrap_or(true),
        "sz" => {
            if let Some(v) = attr(e, "val").and_then(|v| v.parse::<i32>().ok()) {
                *run_px = half_points_to_px(v);
            }
        }
        "color" => {
            if let Some(v) = attr(e, "val") {
                *run_color = parse_hex_color(&v).unwrap_or(0);
            }
        }
        _ => {}
    }
}

fn render(blocks: Vec<Block>, images: &HashMap<String, Vec<u8>>, page_size: (i32, i32)) -> Option<Content> {
    let (page_w, page_h) = page_size;
    let content_w = page_w - MARGIN * 2;
    // 一页能放的内容高度（上下留边距）
    let page_body = page_h - MARGIN * 2;
    const MAX_PAGES: usize = 8;

    // 先把图片解出来（按文档给的宽高等比缩放到内容宽）
    struct Pic {
        w: u32,
        h: u32,
        /// 直接存 BGRA：画的时候 StretchDIBits 直接采样，不再拷一遍
        bgra: Vec<u8>,
        draw_w: i32,
        draw_h: i32,
    }
    let mut pics: HashMap<String, Option<Pic>> = HashMap::new();
    for b in &blocks {
        if let Block::Image { rid, w, h } = b {
            if pics.contains_key(rid) {
                continue;
            }
            let pic = images.get(rid).and_then(|bytes| {
                let (sw, sh, mut rgba) = crate::wic::decode_bytes(bytes, true)?;
                for px in rgba.as_chunks_mut::<4>().0 {
                    px.swap(0, 2); // RGBA → BGRA
                }
                let mut dw = if *w > 0 { *w } else { sw as i32 };
                let mut dh = if *h > 0 { *h } else { sh as i32 };
                if dw > content_w {
                    let k = content_w as f32 / dw as f32;
                    dw = content_w;
                    dh = (dh as f32 * k) as i32;
                }
                // 单张图不超过半页，免得一页只有一张图
                let max_h = page_body / 2;
                if dh > max_h {
                    let k = max_h as f32 / dh as f32;
                    dh = max_h;
                    dw = (dw as f32 * k) as i32;
                }
                Some(Pic {
                    w: sw,
                    h: sh,
                    bgra: rgba,
                    draw_w: dw.max(1),
                    draw_h: dh.max(1),
                })
            });
            pics.insert(rid.clone(), pic);
        }
    }

    // 量每块高度
    let probe = Canvas::new(8, 8)?;
    let mut heights: Vec<i32> = Vec::with_capacity(blocks.len());
    for b in &blocks {
        let h = match b {
            Block::Para(p) => {
                let px = if p.px > 0 { p.px } else { 16 };
                probe
                    .measure(&p.text, content_w)
                    .max((px as f32 * 1.5) as i32)
            }
            Block::Image { rid, .. } => pics
                .get(rid)
                .and_then(|p| p.as_ref())
                .map(|p| p.draw_h)
                .unwrap_or(0),
        };
        heights.push(h);
    }
    drop(probe);

    // 分页：像 Word 一样，装不下就换页
    let mut layout: Vec<Vec<(usize, i32)>> = vec![Vec::new()];
    let mut y = MARGIN;
    for (i, h) in heights.iter().enumerate() {
        let gap = match &blocks[i] {
            Block::Para(p) => p.space_before + 8,
            Block::Image { .. } => 12,
        };
        if y + h > MARGIN + page_body && y > MARGIN {
            if layout.len() >= MAX_PAGES {
                break;
            }
            layout.push(Vec::new());
            y = MARGIN;
        }
        if let Some(page) = layout.last_mut() {
            page.push((i, y));
        }
        y += gap + h;
    }

    // 逐页绘制
    let mut pages: Vec<PageImg> = Vec::with_capacity(layout.len());
    for (page_idx, page) in layout.iter().enumerate() {
        let canvas = Canvas::new(page_w as u32, page_h as u32)?;

        // 第一页的页边距里写一行提示：这不是 Word 的原版排版。
        // 图表、分栏、合并单元格这些没还原，不说明会让人以为文件本身就这样。
        if page_idx == 0 {
            let hint = Font {
                px: 12,
                bold: false,
                color: 0xC05621,
            };
            canvas.draw_text(
                "近似排版：图表 / 分栏 / 合并单元格等未还原，按 Enter 用原程序查看",
                MARGIN,
                18,
                page_w - MARGIN * 2,
                &hint,
                Align::Left,
            );
        }
        for (i, y) in page {
            match &blocks[*i] {
                Block::Para(p) => {
                    let font = Font {
                        px: if p.px > 0 { p.px } else { 16 },
                        bold: p.bold,
                        color: if p.color != 0 { p.color } else { 0x1D1D1F },
                    };
                    canvas.draw_text(
                        &p.text,
                        MARGIN,
                        *y + p.space_before,
                        content_w,
                        &font,
                        p.align,
                    );
                }
                Block::Image { rid, .. } => {
                    if let Some(Some(p)) = pics.get(rid) {
                        canvas.draw_bgra(&p.bgra, p.w, p.h, MARGIN, *y, p.draw_w, p.draw_h);
                    }
                }
            }
        }
        let (w, h, bgra) = canvas.finish_bgra();
        let png = crate::wic::encode_png_bgra(w, h, &bgra)?;
        pages.push(PageImg { w, h, png: std::sync::Arc::new(png) });
    }

    let total_blocks = blocks.len();
    let shown = layout.iter().map(|p| p.len()).sum::<usize>();
    let note = if shown < total_blocks {
        format!("共 {} 页（内容过长，仅渲染前 {} 页）", pages.len(), pages.len())
    } else {
        format!("共 {} 页", pages.len())
    };

    Some(Content::Pages {
        pages,
        index: 0,
        note,
    })
}

fn attr(e: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.local_name().as_ref() == name {
            return a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok().map(|v| v.to_string());
        }
    }
    None
}

/// docx 的 `w:sz` 是半磅：24 → 12pt → 16px（96 dpi）。
fn half_points_to_px(half_points: i32) -> i32 {
    ((half_points as f32 / 2.0) * 96.0 / 72.0).round() as i32
}

/// `w:color` 的 `FF0000` → 0xRRGGBB。
fn parse_hex_color(s: &str) -> Option<u32> {
    let s = s.trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::super::to_wide;
    use super::{half_points_to_px, parse, parse_hex_color, Block};

    const SAMPLE: &str = r#"<?xml version="1.0"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>
<w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val="40"/></w:rPr><w:t>标题</w:t></w:r></w:p>
<w:p><w:r><w:t>正文第一段</w:t></w:r></w:p>
<w:p><w:r><w:t>第二段</w:t></w:r></w:p>
</w:body></w:document>"#;

    #[test]
    fn parses_paragraphs() {
        let (blocks, _page) = parse(SAMPLE.as_bytes());
        assert_eq!(blocks.len(), 3, "应解析出三段落");
        match &blocks[0] {
            Block::Para(p) => {
                assert_eq!(p.text, "标题");
                assert!(p.bold, "粗体应被识别");
                assert_eq!(p.px, half_points_to_px(40));
                assert!(matches!(p.align, super::Align::Center));
            }
            _ => panic!("第一块应是段落"),
        }
    }

    /// 0.42 起实体引用是独立的 GeneralRef 事件：`&amp;` 不能丢，也不能原样吐给用户。
    #[test]
    fn restores_entities_in_text() {
        let xml = r#"<w:document xmlns:w="w"><w:body><w:p><w:r><w:t>a &amp; b &lt; c &#65;</w:t></w:r></w:p></w:body></w:document>"#;
        let (blocks, _page) = parse(xml.as_bytes());
        match &blocks[0] {
            Block::Para(p) => assert_eq!(p.text, "a & b < c A"),
            _ => panic!("应是段落"),
        }
    }

    #[test]
    fn parses_drawing_as_image_block() {
        let xml = r#"<w:document xmlns:w="w" xmlns:a="a" xmlns:wp="wp"><w:body><w:p><w:r><w:drawing>
            <wp:extent cx="1905000" cy="952500"/><a:blip r:embed="rId7"/>
        </w:drawing></w:r></w:p></w:body></w:document>"#;
        let (blocks, _page) = parse(xml.as_bytes());
        let img = blocks.iter().find_map(|b| match b {
            Block::Image { rid, w, h } => Some((rid.clone(), *w, *h)),
            _ => None,
        });
        // 1905000 EMU ÷ 9525 = 200px，952500 ÷ 9525 = 100px
        assert_eq!(img, Some(("rId7".to_string(), 200, 100)));
    }

    #[test]
    fn converts_units() {
        assert_eq!(half_points_to_px(24), 16); // 12pt
        assert_eq!(parse_hex_color("FF0000"), Some(0xFF0000));
        assert_eq!(parse_hex_color("#00ff00"), Some(0x00FF00));
    }

    #[test]
    fn reads_page_size() {
        let xml = r#"<w:document xmlns:w="w"><w:body><w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#;
        let (_blocks, page) = parse(xml.as_bytes());
        assert_eq!(page, (794, 1123), "A4 twips 应换算成 794×1123");
    }

    #[test]
    fn wide_string_is_nul_terminated() {
        let w = to_wide("ab");
        assert_eq!(w, vec![97, 98, 0]);
    }
}
