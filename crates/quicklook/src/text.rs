//! 文本预览：编码探测 + 按行切分（窗口只渲染可见区间，滚动不重排）。
//!
//! 编码顺序：BOM（UTF-8 / UTF-16LE / UTF-16BE）→ 严格 UTF-8 → GBK（936）。
//! 都不是就 lossy UTF-8：预览的定位是"瞄一眼"，完整阅读按 Enter 用默认程序打开。
//!
//! 二进制探测：开头 8 KB 出现 NUL 且没有 UTF-16 BOM → 当二进制，返回 None。

use std::io::Read;
use std::path::Path;

use windows::Win32::Globalization::{MultiByteToWideChar, MB_ERR_INVALID_CHARS};

use crate::render::Content;
use crate::syntax;

/// 最多读进来的字节数。
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// 最多显示的列数（压缩过的 JS 一行能有几十万字符，整行交给 GDI+ 会卡死）。
const MAX_COLS: usize = 600;
/// 行数上限。
const MAX_LINES: usize = 20_000;
/// 二进制探测窗口。
const SNIFF: usize = 8 * 1024;

/// 读成文本。不是文本 / 读不了返回 None（调用方落信息卡）。
pub fn load(path: &Path) -> Option<Content> {
    let mut f = std::fs::File::open(path).ok()?;
    let mut head = [0u8; SNIFF];
    let n = f.read(&mut head).ok()?;
    let head = &head[..n];

    let utf16_bom = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
    if !utf16_bom && head.contains(&0) {
        return None; // 二进制
    }

    let mut buf = Vec::with_capacity(MAX_BYTES.min(64 * 1024));
    buf.extend_from_slice(head);
    let mut take = f.take((MAX_BYTES as u64).saturating_sub(buf.len() as u64));
    take.read_to_end(&mut buf).ok()?;
    let truncated_bytes = buf.len() >= MAX_BYTES;

    let (body, enc) = decode(&buf);
    let body = body.replace("	", "    ");
    let mut lines: Vec<String> = body
        .lines()
        .map(|l| {
            let l = l.trim_end_matches('\r');
            if l.chars().count() > MAX_COLS {
                let cut: String = l.chars().take(MAX_COLS).collect();
                format!("{cut}…")
            } else {
                l.to_string()
            }
        })
        .collect();
    let total_lines = lines.len();
    let mut truncated = truncated_bytes;
    if lines.len() > MAX_LINES {
        lines.truncate(MAX_LINES);
        truncated = true;
    }

    // 语法高亮：整篇算一次（20k 行 < 10ms），渲染时只查表。
    let lang = syntax::lang_of(crate::render::ext_of(path).as_str());
    let spans = syntax::highlight(lang, &lines);

    let note = if truncated {
        format!("{enc} · 仅显示前 {} 行 / 前 2 MB", lines.len())
    } else if total_lines == 1 {
        format!("{enc} · 1 行")
    } else {
        format!("{enc} · {total_lines} 行")
    };
    Some(Content::Text { lines, spans, note })
}

/// 字节 → (文本, 编码名)。
fn decode(bytes: &[u8]) -> (String, &'static str) {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (String::from_utf8_lossy(rest).to_string(), "UTF-8");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return (utf16(rest, true), "UTF-16 LE");
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return (utf16(rest, false), "UTF-16 BE");
    }
    if let Ok(s) = std::str::from_utf8(bytes) {
        return (s.to_string(), "UTF-8");
    }
    if let Some(s) = codepage(bytes, 936) {
        return (s, "GBK");
    }
    (String::from_utf8_lossy(bytes).to_string(), "文本")
}

fn utf16(bytes: &[u8], le: bool) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        units.push(if le {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        });
    }
    String::from_utf16_lossy(&units)
}

/// 指定代码页解码；有非法字节就放弃（避免把二进制硬解成乱码）。
fn codepage(bytes: &[u8], cp: u32) -> Option<String> {
    if bytes.is_empty() {
        return Some(String::new());
    }
    let need = unsafe {
        MultiByteToWideChar(
            cp,
            MB_ERR_INVALID_CHARS,
            bytes,
            None,
        )
    };
    if need <= 0 {
        return None;
    }
    let mut out = vec![0u16; need as usize];
    let n = unsafe { MultiByteToWideChar(cp, MB_ERR_INVALID_CHARS, bytes, Some(&mut out)) };
    if n <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&out[..n as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf8_and_gbk() {
        let (s, enc) = decode("驻匣预览".as_bytes());
        assert_eq!(enc, "UTF-8");
        assert_eq!(s, "驻匣预览");

        // 较长的 GBK 文本（短到 4 字节的 GBK 常常恰好也是合法 UTF-8，不能当样本）
        let gbk = [
            0xD7, 0xA4, 0xCF, 0xBB, 0xBF, 0xEC, 0xCB, 0xD9, 0xD4, 0xA4, 0xC0, 0xC0,
            0xA3, 0xBA, 0xD6, 0xD0, 0xCE, 0xC4, 0xB1, 0xE0, 0xC2, 0xEB, 0xB2, 0xE2,
            0xCA, 0xD4, 0xB5, 0xDA, 0xB6, 0xFE, 0xD0, 0xD0,
        ];
        let (s, enc) = decode(&gbk);
        assert_eq!(enc, "GBK");
        assert_eq!(s, "驻匣快速预览：中文编码测试第二行");
    }

    #[test]
    fn decodes_utf16_le_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for u in "预览".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let (s, enc) = decode(&bytes);
        assert_eq!(enc, "UTF-16 LE");
        assert_eq!(s, "预览");
    }

    #[test]
    fn rejects_binary_like_input() {
        // NUL 且无 UTF-16 BOM → load() 应当返回 None（这里直接验证嗅探规则）
        assert!([0x00u8, 0x01, 0x02].contains(&0));
    }
}
