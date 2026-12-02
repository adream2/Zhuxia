//! 内容模型 + 渲染调度。
//!
//! 渲染在**工作线程**做（解码可能上百毫秒甚至秒级，不能卡窗口线程），
//! 产物是自描述的 `Content`，用 `Box` 经 `WM_QL_CONTENT` 交给窗口线程上屏。
//! 窗口线程持有代次计数，过代的产物直接丢弃（方向键快速切换时旧结果不闪现）。
//!
//! 图片不再在这里解成像素：编码字节原样交给窗口线程的 GDI+（色彩与 ICC 由它管），
//! 只有 GDI+ 不认的 WebP 才解成非预乘 RGBA8。

use std::path::Path;

use crate::{pdf, text};

/// 压缩包目录里的一项。
pub struct ArchiveEntry {
    pub name: String,
    pub size: u64,
    pub packed: u64,
    pub is_dir: bool,
}

/// 文件夹里的一项。
pub struct FolderEntry {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

/// 图片数据：编码字节交给 GDI+ 解码，WebP 只能自己解成 RGBA。
pub enum ImageData {
    /// 原始文件字节（PNG / JPEG / BMP / GIF / TIFF / ICO）——GDI+ 直接认，色彩由它管。
    Encoded(Vec<u8>),
    /// 已解码的非预乘 RGBA8（WebP）。
    Rgba(Vec<u8>),
}

/// 内置渲染器产出的一页（原始非预乘 RGBA）。
pub struct PageImg {
    pub w: u32,
    pub h: u32,
    /// 存的是**编码后的 PNG**（一页约 200 KB），翻到该页才解码成位图。
    /// 若直接常驻 RGBA，一页 3.5 MB，8 页就是 28 MB。`Arc` 让翻页只加引用计数。
    pub png: std::sync::Arc<Vec<u8>>,
}

/// 一个文件预览出的内容。
pub enum Content {
    /// 位图：`w/h` 是原始像素尺寸（编码格式拿不到时为 0，窗口解完再补）。
    Image { w: u32, h: u32, data: ImageData },
    /// 编码好的图（PDF 页面的 PNG 字节）+ 像素尺寸 + 页码。窗口线程用 GDI+ 现解。
    Page { bytes: Vec<u8>, w: u32, h: u32, page: u32, total: u32, note: String },
    /// 内置渲染器产出的多页（Office 长文档 / 幻灯片），翻页只在内存里切，不重解析。
    Pages { pages: Vec<PageImg>, index: usize, note: String },
    /// 文本（按行切好，窗口只渲染可见区间，滚动不重排）。
    /// `spans` 是语法高亮的 token 区间（与 lines 等长，空 = 不高亮）。
    Text { lines: Vec<String>, spans: Vec<Vec<crate::syntax::Span>>, note: String },
    /// 音视频：交给 MFPlay。
    Media { is_video: bool },
    /// 压缩包目录。
    Archive { entries: Vec<ArchiveEntry>, note: String },
    /// 文件夹目录。
    Folder { entries: Vec<FolderEntry>, note: String },
    /// 元信息卡（不支持的格式 / 渲染失败的兜底）。
    Info(crate::info::InfoCard),
    /// 异步加载中的占位（换页 / 换文件时先给个反馈）。
    Busy { label: String },
}

impl Content {
    /// 内容区希望的初始宽高比（None = 用默认窗口尺寸）。
    pub fn aspect(&self) -> Option<(f32, f32)> {
        match self {
            Content::Image { w, h, .. } if *w > 0 && *h > 0 => Some((*w as f32, *h as f32)),
            Content::Page { w, h, .. } => Some((*w as f32, *h as f32)),
            Content::Pages { pages, index, .. } => {
                pages.get(*index).map(|p| (p.w as f32, p.h as f32))
            }
            _ => None,
        }
    }
}

/// 像素上限：预览不是看图软件，2400 边长足够清晰，避免万级像素图直接吃掉几百 MB。
const MAX_SIDE: u32 = 2400;

/// 走 zx-media 解码的位图（PNG / JPEG / WebP）。
const EXT_ZX: &[&str] = &["png", "jpg", "jpeg", "webp"];
/// GDI+ 也不认、但系统可能装了 WIC 解码器的位图（HEIC/HEIF 为主）。
const EXT_WIC: &[&str] = &["heic", "heif", "avif", "jxr", "wdp", "dds"];
/// 走 GDI+ 文件加载的位图（GDI+ 认但 zx-media 不解的）。
const EXT_GDI: &[&str] = &["bmp", "gif", "tif", "tiff", "ico", "cur", "ani", "emf", "wmf"];
/// 文本 / 代码后缀（不含扩展名的小文件也按文本试，试不出来自动落信息卡）。
const EXT_TEXT: &[&str] = &[
    "txt", "md", "markdown", "log", "csv", "tsv", "srt", "ass", "lrc", "diff", "patch",
    "json", "jsonc", "yaml", "yml", "toml", "ini", "cfg", "conf", "env", "properties",
    "xml", "html", "htm", "xhtml", "css", "scss", "less",
    "rs", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "vue", "svelte", "astro",
    "c", "h", "cpp", "hpp", "cc", "cxx", "cs", "go", "java", "kt", "kts", "swift",
    "rb", "php", "lua", "pl", "r", "m", "mm", "dart", "scala", "clj", "ex", "exs", "erl",
    "sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd", "vim",
    "sql", "graphql", "gql", "proto", "thrift", "gradle", "cmake", "mk",
    "dockerfile", "gitignore", "gitattributes", "editorconfig", "license", "lock",
];
const EXT_VIDEO: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "3gp", "ogv",
];
const EXT_AUDIO: &[&str] = &["mp3", "wav", "flac", "ogg", "m4a", "aac", "wma", "opus", "aiff"];
/// zip 家族：能列目录（7z / tar / tar.gz 走各自的加载器，见下）。
const EXT_ZIP: &[&str] = &["zip", "jar", "apk", "aab", "ipa", "xpi", "vsix", "nupkg", "epub"];
/// Office 文档：系统预览处理器要另外挂，这里给信息卡 + 提示。
const EXT_OFFICE: &[&str] = &["doc", "docx", "xls", "xlsx", "ppt", "pptx", "rtf", "odt", "ods", "odp"];

/// 小写扩展名（不含点）。
pub fn ext_of(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// 是否值得交给系统预览处理器（`IPreviewHandler`）去渲染。
///
/// 只放 Office 家族：其余格式我们自己的渲染更快也更可控，抢过来反而是退化。
pub fn is_system_previewable(path: &Path) -> bool {
    // 内置渲染能处理的（docx/xlsx/pptx）不走预览器——那反而更慢、还要起 Office 进程
    EXT_OFFICE.contains(&ext_of(path).as_str()) && !crate::office::supports(path)
}

/// 调试开关：`ZHUXIA_QL_PH_EXT=pdf,png` 强制把这些扩展名交给系统预览器。
///
/// 只用于排查"预览器能不能在我们的窗口里画"——正常使用时这些格式走我们自己的渲染。
pub fn ph_forced(path: &Path) -> bool {
    let ext = ext_of(path);
    std::env::var("ZHUXIA_QL_PH_EXT")
        .map(|v| v.split(',').any(|e| e.trim().eq_ignore_ascii_case(&ext)))
        .unwrap_or(false)
}

/// 按文件类型挑渲染路径（工作线程调用）。
pub fn load(path: &Path) -> Content {
    let ext = ext_of(path);
    let meta = std::fs::metadata(path);

    // 文件夹优先：扩展名可能是 .app 之类的目录
    if meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
        return load_folder(path);
    }

    // 调试：强制走系统预览器（内容由子窗口负责，这里只给个兜底文案）
    if ph_forced(path) {
        return crate::info::of_path(path, "系统预览器");
    }

    if EXT_VIDEO.contains(&ext.as_str()) {
        return Content::Media { is_video: true };
    }
    if EXT_AUDIO.contains(&ext.as_str()) {
        return Content::Media { is_video: false };
    }
    if ext == "pdf" {
        return pdf::load_page(path, 0);
    }
    if ext == "7z" {
        return load_7z(path);
    }
    if ext == "rar" {
        return load_rar(path);
    }
    let lower_name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "tar" || ext == "tgz" || lower_name.ends_with(".tar.gz") {
        return load_tar(path, ext != "tar");
    }
    if EXT_ZIP.contains(&ext.as_str()) {
        return load_zip(path);
    }
    if EXT_OFFICE.contains(&ext.as_str()) {
        // 内置渲染：直接解析 OOXML，几十毫秒出图，不依赖任何 Office/WPS。
        // 老二进制格式（doc/xls/ppt）和损坏包这里返回 None，交给窗口线程试系统预览器/缩略图，
        // 都不行就停在信息卡——和 QuickLook 的行为一致，不做慢的兜底。
        if let Some(c) = crate::office::load(path) {
            return c;
        }
        return crate::info::of_path(path, "Office 文档：按 Enter 用默认程序打开");
    }
    if ext == "svg" {
        if let Some(c) = crate::svg::load(path) {
            return c;
        }
        // 渲染失败（外部图片缺失、语法错误）时退回文本，至少能看到源码
        if let Some(c) = text::load(path) {
            return c;
        }
        return crate::info::of_path(path, "SVG 渲染失败");
    }
    if EXT_WIC.contains(&ext.as_str()) {
        if let Some(c) = crate::wic::decode(path) {
            return c;
        }
        return crate::info::of_path(path, "系统没有这个格式的解码器（HEIF 扩展未安装？）");
    }
    if EXT_ZX.contains(&ext.as_str()) || EXT_GDI.contains(&ext.as_str()) {
        if let Some(c) = load_image(path, &ext) {
            return c;
        }
        return crate::info::of_path(path, "图片解码失败");
    }
    if EXT_TEXT.contains(&ext.as_str()) {
        if let Some(c) = text::load(path) {
            return c;
        }
        return crate::info::of_path(path, "读不出文本（可能是二进制文件）");
    }
    // 没见过的后缀：先按文本嗅探，再落信息卡
    if let Some(c) = text::load(path) {
        return c;
    }
    crate::info::of_path(path, "")
}

/// PDF 换页：工作线程调用。
pub fn load_pdf_page(path: &Path, page: u32) -> Content {
    pdf::load_page(path, page)
}

/// 图片：只读文件 + 读头拿尺寸，解码交给窗口线程的 GDI+。
///
/// **不要在这里解成 RGBA 再逐像素拷进画布**：那条路既慢（一张 2400² 图每帧要搬 23 MB、
/// 还要逐像素预乘），又会把 RGBA 写进 BGRA 画布导致红蓝互换（实测红图变蓝）。
/// 编码字节直接交给 GDI+，色彩与缩放都由它负责；只有 GDI+ 不认的 WebP 才自己解。
fn load_image(path: &Path, ext: &str) -> Option<Content> {
    const MAX_BYTES: u64 = 96 * 1024 * 1024;
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_BYTES {
        return Some(crate::info::of_path(path, "图片超过 96 MB，未预览"));
    }
    let bytes = std::fs::read(path).ok()?;

    if ext == "webp" || ext == "svg" {
        // svg 不走这里（按文本显示）；webp 用 zx-media 解，缩到 2400 边长控制内存。
        let img = zx_media::decode(&bytes).ok()?;
        let img = zx_media::resize(&img, MAX_SIDE);
        return Some(Content::Image {
            w: img.width,
            h: img.height,
            data: ImageData::Rgba(img.rgba),
        });
    }
    let (w, h) = zx_media::dimensions(&bytes).unwrap_or((0, 0));
    Some(Content::Image { w, h, data: ImageData::Encoded(bytes) })
}

/// 压缩包目录：最多列 2000 项，超出只统计数量（列表是"瞄一眼"，不是解压工具）。
fn load_zip(path: &Path) -> Content {
    const MAX_ENTRIES: usize = 2000;
    let Ok(file) = std::fs::File::open(path) else {
        return crate::info::of_path(path, "打不开压缩包");
    };
    let Ok(mut zip) = zip::ZipArchive::new(file) else {
        return crate::info::of_path(path, "不是有效的 ZIP");
    };
    let total = zip.len();
    let mut entries = Vec::with_capacity(total.min(MAX_ENTRIES));
    let mut unpacked = 0u64;
    for i in 0..total.min(MAX_ENTRIES) {
        let Ok(f) = zip.by_index(i) else { continue };
        unpacked = unpacked.saturating_add(f.size());
        entries.push(ArchiveEntry {
            name: f.name().unwrap_or_default().to_string(),
            size: f.size(),
            packed: f.compressed_size(),
            is_dir: f.is_dir(),
        });
    }
    let note = if total > MAX_ENTRIES {
        format!("ZIP · 共 {total} 项（只列前 {MAX_ENTRIES} 项）")
    } else {
        format!("ZIP · 共 {total} 项 · 解压后 {}", fmt_size(unpacked))
    };
    Content::Archive { entries, note }
}

/// 7z：纯 Rust 解析（`sevenz-rust`）。
///
/// 7z 是 solid 块压缩，单个条目没有独立的"压缩后大小"，`packed` 记 0，界面显示为空。
fn load_7z(path: &Path) -> Content {
    const MAX_ENTRIES: usize = 2000;
    let Ok(reader) = sevenz_rust::SevenZReader::open(path, sevenz_rust::Password::empty()) else {
        return crate::info::of_path(path, "不是有效的 7z");
    };

    let files = &reader.archive().files;
    let total = files.len();
    let mut entries = Vec::with_capacity(total.min(MAX_ENTRIES));
    let mut unpacked = 0u64;
    for f in files.iter().take(MAX_ENTRIES) {
        unpacked = unpacked.saturating_add(f.size());
        entries.push(ArchiveEntry {
            name: f.name().to_string(),
            size: f.size(),
            packed: 0,
            is_dir: f.is_directory(),
        });
    }

    let note = if total > MAX_ENTRIES {
        format!("7Z · 共 {total} 项（只列前 {MAX_ENTRIES} 项）")
    } else {
        format!("7Z · 共 {total} 项 · 解压后 {}", fmt_size(unpacked))
    };
    Content::Archive { entries, note }
}

/// RAR：走 `unrar`（只列目录，不解压；其许可禁止用于实现 RAR 压缩器，解压/预览用途合规）。
fn load_rar(path: &Path) -> Content {
    const MAX_ENTRIES: usize = 2000;
    let Ok(archive) = unrar::Archive::new(path).open_for_listing() else {
        return crate::info::of_path(path, "不是有效的 RAR");
    };

    let mut entries = Vec::new();
    let mut total = 0usize;
    let mut unpacked = 0u64;
    for item in archive.flatten() {
        total += 1;
        if entries.len() >= MAX_ENTRIES {
            continue;
        }
        if !item.is_directory() {
            unpacked = unpacked.saturating_add(item.unpacked_size);
        }
        entries.push(ArchiveEntry {
            name: item.filename.to_string_lossy().to_string(),
            size: item.unpacked_size,
            packed: 0,
            is_dir: item.is_directory(),
        });
    }
    if total == 0 {
        return crate::info::of_path(path, "RAR 里没有可列出的条目");
    }

    let note = if total > MAX_ENTRIES {
        format!("RAR · 共 {total} 项（只列前 {MAX_ENTRIES} 项）")
    } else {
        format!("RAR · 共 {total} 项 · 解压后 {}", fmt_size(unpacked))
    };
    Content::Archive { entries, note }
}

/// tar / tar.gz：纯 Rust（`tar` + `flate2`）。
fn load_tar(path: &Path, gz: bool) -> Content {
    use std::io::Read;

    const MAX_ENTRIES: usize = 2000;
    let Ok(file) = std::fs::File::open(path) else {
        return crate::info::of_path(path, "打不开压缩包");
    };
    let reader: Box<dyn Read> = if gz {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };

    let mut ar = tar::Archive::new(reader);
    let mut entries = Vec::new();
    let mut total = 0usize;
    let mut unpacked = 0u64;
    if let Ok(items) = ar.entries() {
        for item in items.flatten() {
            total += 1;
            if entries.len() >= MAX_ENTRIES {
                continue;
            }
            let size = item.size();
            unpacked = unpacked.saturating_add(size);
            let name = item
                .path()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            let is_dir = item.header().entry_type().is_dir();
            entries.push(ArchiveEntry { name, size, packed: 0, is_dir });
        }
    }
    if total == 0 {
        return crate::info::of_path(path, "不是有效的 tar");
    }

    let kind = if gz { "TAR.GZ" } else { "TAR" };
    let note = if total > MAX_ENTRIES {
        format!("{kind} · 共 {total} 项（只列前 {MAX_ENTRIES} 项）")
    } else {
        format!("{kind} · 共 {total} 项 · 解压后 {}", fmt_size(unpacked))
    };
    Content::Archive { entries, note }
}

/// 文件夹：最多列 800 项，目录在前。
fn load_folder(path: &Path) -> Content {
    const MAX_ENTRIES: usize = 800;
    let mut entries: Vec<FolderEntry> = Vec::new();
    let mut total = 0usize;
    if let Ok(rd) = std::fs::read_dir(path) {
        for e in rd.flatten() {
            total += 1;
            if entries.len() >= MAX_ENTRIES {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            entries.push(FolderEntry {
                name: e.file_name().to_string_lossy().to_string(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                is_dir: meta.is_dir(),
            });
        }
    }
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let note = if total > MAX_ENTRIES {
        format!("文件夹 · 共 {total} 项（只列前 {MAX_ENTRIES} 项）")
    } else {
        format!("文件夹 · 共 {total} 项")
    };
    Content::Folder { entries, note }
}

/// 人类可读的字节数（底栏信息、信息卡共用）。
pub fn fmt_size(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

