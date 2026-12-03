//! pptx 预览：解析每张幻灯片的文本框位置与文字，按 16:9 画出来。
//!
//! 覆盖：文本框位置/尺寸、字号、粗体、段落文字。
//! 不做：图片、图表、SmartArt、动画、主题配色（文字统一深色）。
//! 目标是一眼看出这页讲了什么。

use std::path::Path;

use quick_xml::events::Event;
use quick_xml::Reader;

use super::{list_entries, read_entry, Align, Canvas, Font};
use crate::render::{Content, PageImg};

/// 画布尺寸（16:9）。PowerPoint 的 EMU 按 12192000×6858000 换算到这里。
const W: i32 = 960;
const H: i32 = 540;
const EMU_PER_PX: f32 = 12192000.0 / W as f32;
/// 单个文本框最多画这么多字（避免长文本溢出到画布外）。
const MAX_CHARS: usize = 600;
/// 最多渲染这么多张幻灯片（一张 2 MB，别让百页 PPT 吃爆内存）。
const MAX_PAGES: usize = 12;

struct TextBox {
    x: i32,
    y: i32,
    w: i32,
    #[allow(dead_code)]
    h: i32,
    text: String,
    px: i32,
    bold: bool,
}

pub(super) fn load(path: &Path) -> Option<Content> {
    // slide10 排在 slide2 前面是字符串排序的锅，按数字重排
    let mut slides: Vec<String> = list_entries(path, "ppt/slides/slide")
        .into_iter()
        .filter(|n| n.ends_with(".xml"))
        .collect();
    slides.sort_by_key(|n| {
        n.chars()
            .filter(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(0)
    });

    let mut pages: Vec<PageImg> = Vec::new();
    for name in slides.iter().take(MAX_PAGES) {
        let Some(xml) = read_entry(path, name) else {
            continue;
        };
        let boxes = parse_slide(&xml);
        if boxes.iter().all(|b| b.text.trim().is_empty()) {
            continue;
        }
        if let Some(page) = render_slide(&boxes) {
            pages.push(page);
        }
    }

    if pages.is_empty() {
        return None;
    }

    let note = if slides.len() > MAX_PAGES {
        format!("共 {} 页（仅渲染前 {} 页）", slides.len(), MAX_PAGES)
    } else {
        format!("共 {} 页", pages.len())
    };
    Some(Content::Pages {
        pages,
        index: 0,
        note,
    })
}

fn render_slide(boxes: &[TextBox]) -> Option<PageImg> {
    let canvas = Canvas::new(W as u32, H as u32)?;
    // 幻灯片本身是白的，给一圈浅灰边框，免得和窗口背景糊在一起
    canvas.line(0, 0, W - 1, 0, 0xD8D8DE);
    canvas.line(W - 1, 0, W - 1, H - 1, 0xD8D8DE);
    canvas.line(W - 1, H - 1, 0, H - 1, 0xD8D8DE);
    canvas.line(0, H - 1, 0, 0, 0xD8D8DE);

    for b in boxes {
        let font = Font {
            px: b.px,
            bold: b.bold,
            color: 0x1D1D1F,
        };
        let mut text = b.text.clone();
        if text.chars().count() > MAX_CHARS {
            text = text.chars().take(MAX_CHARS).collect::<String>() + "…";
        }
        canvas.draw_text(&text, b.x, b.y, b.w, &font, Align::Left);
    }

    let (w, h, bgra) = canvas.finish_bgra();
    let png = crate::wic::encode_png_bgra(w, h, &bgra)?;
    Some(PageImg { w, h, png: std::sync::Arc::new(png) })
}

fn parse_slide(xml: &[u8]) -> Vec<TextBox> {
    let mut reader = Reader::from_reader(xml);
    reader.config_mut().trim_text(false);

    let mut out: Vec<TextBox> = Vec::new();
    let mut cur: Option<TextBox> = None;
    let mut off = (0i32, 0i32);
    let mut ext = (0i32, 0i32);
    let mut run_px = 0i32;
    let mut run_bold = false;
    let mut in_t = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "sp" => {
                    cur = Some(TextBox {
                        x: 0,
                        y: 0,
                        w: W,
                        h: H,
                        text: String::new(),
                        px: 20,
                        bold: false,
                    });
                    off = (0, 0);
                    ext = (0, 0);
                    run_px = 0;
                    run_bold = false;
                }
                "off" => {
                    off = (
                        attr(&e, "x").and_then(|v| v.parse().ok()).unwrap_or(0),
                        attr(&e, "y").and_then(|v| v.parse().ok()).unwrap_or(0),
                    );
                }
                "ext" => {
                    ext = (
                        attr(&e, "cx").and_then(|v| v.parse().ok()).unwrap_or(0),
                        attr(&e, "cy").and_then(|v| v.parse().ok()).unwrap_or(0),
                    );
                }
                "rPr" => {
                    if let Some(v) = attr(&e, "sz").and_then(|v| v.parse::<i32>().ok()) {
                        // sz 是 1/100 磅
                        run_px = ((v as f32 / 100.0) * 96.0 / 72.0).round() as i32;
                    }
                    if let Some(v) = attr(&e, "b") {
                        run_bold = v == "1" || v == "true";
                    }
                }
                "t" => in_t = true,
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref() {
                "off" => {
                    off = (
                        attr(&e, "x").and_then(|v| v.parse().ok()).unwrap_or(0),
                        attr(&e, "y").and_then(|v| v.parse().ok()).unwrap_or(0),
                    );
                }
                "ext" => {
                    ext = (
                        attr(&e, "cx").and_then(|v| v.parse().ok()).unwrap_or(0),
                        attr(&e, "cy").and_then(|v| v.parse().ok()).unwrap_or(0),
                    );
                }
                "rPr" => {
                    if let Some(v) = attr(&e, "sz").and_then(|v| v.parse::<i32>().ok()) {
                        run_px = ((v as f32 / 100.0) * 96.0 / 72.0).round() as i32;
                    }
                    if let Some(v) = attr(&e, "b") {
                        run_bold = v == "1" || v == "true";
                    }
                }
                _ => {}
            },
            Ok(Event::Text(e)) => {
                if in_t {
                    if let Some(b) = cur.as_mut() {
                        b.text.push_str(&e.xml_content(quick_xml::XmlVersion::Implicit1_0));
                        if run_px > 0 {
                            b.px = run_px;
                        }
                        if run_bold {
                            b.bold = true;
                        }
                    }
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if in_t {
                    if let Some(b) = cur.as_mut() {
                        super::push_ref(&mut b.text, &r);
                    }
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref() {
                "t" => in_t = false,
                "p" => {
                    if let Some(b) = cur.as_mut() {
                        if !b.text.is_empty() {
                            b.text.push('\n');
                        }
                    }
                }
                "sp" => {
                    if let Some(mut b) = cur.take() {
                        b.x = (off.0 as f32 / EMU_PER_PX) as i32;
                        b.y = (off.1 as f32 / EMU_PER_PX) as i32;
                        if ext.0 > 0 {
                            b.w = (ext.0 as f32 / EMU_PER_PX) as i32;
                        }
                        if ext.1 > 0 {
                            b.h = (ext.1 as f32 / EMU_PER_PX) as i32;
                        }
                        b.text = b.text.trim_end().to_string();
                        if !b.text.trim().is_empty() {
                            out.push(b);
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    out.sort_by_key(|b| (b.y, b.x));
    out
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
    use super::parse_slide;

    #[test]
    fn parses_text_boxes() {
        let xml = r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree>
            <p:sp><p:spPr><a:xfrm><a:off x="609600" y="609600"/><a:ext cx="3657600" cy="914400"/></a:xfrm></p:spPr>
              <p:txBody><a:p><a:r><a:rPr sz="3200" b="1"/><a:t>标题文字</a:t></a:r></a:p></p:txBody></p:sp>
            <p:sp><p:spPr><a:xfrm><a:off x="609600" y="2286000"/><a:ext cx="5486400" cy="1828800"/></a:xfrm></p:spPr>
              <p:txBody><a:p><a:r><a:rPr sz="1800"/><a:t>正文内容</a:t></a:r></a:p></p:txBody></p:sp>
        </p:spTree></p:cSld></p:sld>"#;
        let boxes = parse_slide(xml.as_bytes());
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].text, "标题文字");
        assert!(boxes[0].bold);
        assert_eq!(boxes[0].x, 48); // 609600 EMU ÷ 12700 = 48px
        assert_eq!(boxes[1].text, "正文内容");
    }
}
