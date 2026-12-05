//! 把历史里的图片另存成磁盘文件。
//!
//! 为什么不能直接 `fs::copy`：本模块的图片附件在盘上是 **DPAPI 密文**
//! （见 `store::Store::save_attachment`），按原文件复制出去得到的是打不开的
//! `xxxx.png`。所以统一走 `Store::read_attachment`（密文就地解密、旧版明文照读）
//! 再写到用户选的位置。
//!
//! 另外两个坑：
//! - 用户在保存框里可能把后缀改掉（把 png 写成 `.jpg`）。字节不会因为改个名字
//!   就转码，所以要按真实类型把后缀钉死，否则得到一个假装是 JPEG 的 PNG。
//! - 记录里的 `ext` 是采集时记下的，个别程序会往「png」槽里塞 JPEG。落盘前按
//!   文件头嗅一遍，以真实字节为准。

use std::path::{Path, PathBuf};

use crate::model::Entry;
use crate::store;

/// 文件头嗅探。只认最常见的几种；认不出返回 `None`，交给记录里的 `ext`。
pub fn sniff_ext(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        [b'B', b'M', ..] => Some("bmp"),
        [b'R', b'I', b'F', b'F', ..] if bytes.len() >= 12 && &bytes[8..12] == b"WEBP" => Some("webp"),
        _ => None,
    }
}

/// 这个路径上的文件是不是一张能认出来的图片（按文件头，不看后缀）。
///
/// 「打开」一条 image 记录时用来兜一道：`content` 可能来自导入包（任意字符串），
/// 不能因为记录自称是图片就把这个路径丢给 `ShellExecute`（round6 P2-1）。
pub fn looks_like_image(path: &str) -> bool {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut head = [0u8; 32];
    let Ok(n) = f.read(&mut head) else { return false };
    sniff_ext(&head[..n]).is_some()
}

/// 记录声明的扩展名：`ext` 字段 → 路径后缀 → png。
/// 内联 `data:` 图没有真实路径，直接从 MIME 里取。
pub fn declared_ext(e: &Entry) -> String {
    if let Some(rest) = e.content.strip_prefix("data:") {
        // data:image/png;base64,...
        if let Some(media) = rest.split(';').next() {
            if let Some(sub) = media.strip_prefix("image/") {
                if !sub.is_empty() {
                    return sub.to_ascii_lowercase();
                }
            }
        }
        return "png".to_string();
    }
    if let Some(ext) = e.ext.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
        return ext.trim_start_matches('.').to_ascii_lowercase();
    }
    Path::new(&e.content)
        .extension()
        .map(|x| x.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| "png".to_string())
}

/// 解出图片的原始字节。密文附件就地解密，`data:` 内联图从 base64 还原。
pub fn image_bytes(e: &Entry) -> Result<Vec<u8>, String> {
    use base64::Engine;
    if let Some(rest) = e.content.strip_prefix("data:") {
        let b64 = rest.split_once(',').map(|(_, b)| b).unwrap_or("");
        return base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|err| format!("内联图片解码失败：{err}"));
    }
    store::Store::read_attachment(&e.content)
        .ok_or_else(|| format!("读不到图片文件：{}", e.content))
}

/// 把后缀钉成真实类型。用户改过后缀也以真实字节为准。
pub fn with_ext(path: &Path, ext: &str) -> PathBuf {
    let want = ext.trim_start_matches('.').to_ascii_lowercase();
    let same = path
        .extension()
        .map(|x| x.to_string_lossy().eq_ignore_ascii_case(&want))
        .unwrap_or(false);
    if same {
        return path.to_path_buf();
    }
    // 用户完全没写后缀（或无扩展名的怪异路径）时 `with_extension` 会退化成
    // 「把最后一段当后缀替换掉」，那种情况下点名要的是追加。
    match path.extension() {
        Some(_) => path.with_extension(want),
        None => {
            let mut s = path.as_os_str().to_os_string();
            s.push(".");
            s.push(&want);
            PathBuf::from(s)
        }
    }
}

/// 保存框里的默认文件名：`图片_2026-12-05_12-30-11.png`。
pub fn default_name(e: &Entry) -> String {
    default_name_at(&declared_ext(e), &zx_core::win::local_time_string())
}

/// 时间戳单独传进来只是为了可测。`2026-12-05 12:30:11` → `2026-12-05_12-30-11`。
pub fn default_name_at(ext: &str, stamp: &str) -> String {
    let s = stamp.replace(':', "-").replace(' ', "_");
    format!("图片_{s}.{ext}")
}

/// 保存框的过滤器字符串（`说明\0模式\0…\0\0`）。
pub fn filter(ext: &str) -> String {
    let up = ext.to_ascii_uppercase();
    format!("{up} 图片 (*.{ext})\0*.{ext}\0所有文件 (*.*)\0*.*\0\0")
}

/// 真正落盘，返回最终路径（后缀可能被修正过）。
pub fn save_as(e: &Entry, path: &Path) -> Result<PathBuf, String> {
    let bytes = image_bytes(e)?;
    let ext = match sniff_ext(&bytes) {
        Some(x) => x.to_string(),
        None => declared_ext(e),
    };
    let path = with_ext(path, &ext);
    std::fs::write(&path, &bytes).map_err(|err| format!("写盘失败：{err}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    fn img(content: &str, ext: Option<&str>) -> Entry {
        Entry { kind: Kind::Image, content: content.into(), ext: ext.map(|s| s.to_string()), ..Default::default() }
    }

    #[test]
    fn sniff_recognises_common_headers() {
        assert_eq!(sniff_ext(&[0x89, b'P', b'N', b'G', 0x0D]), Some("png"));
        assert_eq!(sniff_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(sniff_ext(b"GIF89a...."), Some("gif"));
        assert_eq!(sniff_ext(b"BM6\0\0\0"), Some("bmp"));
        assert_eq!(sniff_ext(b"RIFF\x20\0\0\0WEBPVP8 "), Some("webp"));
        // RIFF 但不是 WEBP（比如 wav）不该被当成图片
        assert_eq!(sniff_ext(b"RIFF\x20\0\0\0WAVEfmt "), None);
        assert_eq!(sniff_ext(b"not an image at all"), None);
        assert_eq!(sniff_ext(&[]), None);
    }

    #[test]
    fn declared_ext_checks_field_then_path() {
        assert_eq!(declared_ext(&img("C:/a/b.PNG", Some("JPEG"))), "jpeg");
        assert_eq!(declared_ext(&img("C:/a/b.GIF", None)), "gif");
        assert_eq!(declared_ext(&img("C:/a/noext", None)), "png");
        assert_eq!(declared_ext(&img("data:image/webp;base64,AAAA", None)), "webp");
        assert_eq!(declared_ext(&img("data:image/png;base64,AAAA", Some("gif"))), "png");
    }

    #[test]
    fn with_ext_pins_real_type() {
        // 后缀一致（含大小写）就不用动
        assert_eq!(with_ext(Path::new("C:/a/x.png"), "png"), PathBuf::from("C:/a/x.png"));
        assert_eq!(with_ext(Path::new("C:/a/x.PNG"), "png"), PathBuf::from("C:/a/x.PNG"));
        // 改错的后缀按真实类型纠正
        assert_eq!(with_ext(Path::new("C:/a/x.jpg"), "png"), PathBuf::from("C:/a/x.png"));
        // 没有后缀就追加，而不是把目录名当后缀替换掉
        assert_eq!(with_ext(Path::new("C:/a/x"), "png"), PathBuf::from("C:/a/x.png"));
        // 名字里本来带点：只替换最后一段
        assert_eq!(with_ext(Path::new("C:/a/v1.2.png"), "gif"), PathBuf::from("C:/a/v1.2.gif"));
    }

    #[test]
    fn default_name_is_timestamped() {
        assert_eq!(default_name_at("png", "2026-12-05 12:30:11"), "图片_2026-12-05_12-30-11.png");
        assert_eq!(default_name_at("gif", "2026-01-02 03:04:05"), "图片_2026-01-02_03-04-05.gif");
    }

    #[test]
    fn filter_lists_the_real_type_first() {
        let f = filter("png");
        assert!(f.starts_with("PNG 图片 (*.png)\0*.png\0"));
        // 必须以双 NUL 收尾，否则对话框会把后面的栈内容当过滤器"读下去"
        assert!(f.ends_with("\0\0"));
    }

    /// 端到端：盘上那份是密文，落盘的必须是明文原图。
    #[test]
    fn saving_an_encrypted_attachment_writes_plain_bytes() {
        // 一个最小的合法 PNG（1×1），文件头要能被嗅成 png。
        let png: Vec<u8> = vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, b'I', b'H', b'D',
            b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1F, 0x15, 0xC4, 0x89,
        ];
        let sealed = crate::secure::protect(&png).expect("DPAPI 加密失败");

        let dir = std::env::temp_dir().join(format!("zx-save-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let attach = dir.join("deadbeef.png");
        std::fs::write(&attach, &sealed).unwrap();

        let e = img(&attach.to_string_lossy(), Some("png"));
        // 用户把后缀改成了 .jpg：写出来的必须是纠正后的 .png，内容是明文原图。
        let out = save_as(&e, &dir.join("另存测试.jpg")).unwrap();
        assert_eq!(out.file_name().unwrap().to_string_lossy(), "另存测试.png");
        assert_eq!(std::fs::read(&out).unwrap(), png);
        // 原附件仍是密文，不能被"顺手解密"破坏
        assert!(crate::secure::is_protected(&std::fs::read(&attach).unwrap()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
