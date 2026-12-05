//! 历史导入 / 导出（跨机备份）。
//!
//! 为什么不能直接用 DPAPI：`history.dat` 和附件都是按**当前用户**加密的，换台电脑、
//! 甚至重装系统后换个账户，历史就永远打不开了。所以导出包必须自带密钥材料——
//! 用口令 + PBKDF2 派生 AES-256 密钥，AES-GCM 认证加密。
//!
//! 全部走 Windows CNG（bcrypt.dll），不引第三方加密库：这个 exe 是给人下载的，
//! 多一层依赖就多一份体积和供应链。
//!
//! 包结构（小端）：
//! ```text
//! "ZXCB0001"      8B   魔数 + 版本
//! salt           16B   PBKDF2 盐
//! nonce          12B   GCM nonce
//! len             8B   密文长度（不含 tag）
//! ciphertext      len  AES-256-GCM(JSON)
//! tag            16B   认证标签（写错口令 → 校验失败，不会解出垃圾）
//! ```
//!
//! JSON 里条目的附件不存路径（换机器路径必然失效），存成 `@blob:N` 占位 +
//! 单独的 base64 数据块；导入时重新写进本机附件目录并换回新路径。

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::UI::Controls::Dialogs::*;

use crate::model::{Entry, Kind};
use crate::secure;
use crate::store;

/// 当前格式版本。同时作为 GCM 的 AAD：改了版本号的包不会被旧逻辑硬解。
const MAGIC: &[u8; 8] = b"ZXCB0002";
/// 只有当天内部测试用过的旧版本，留着是为了让已经导出的包还能打开。
const MAGIC_V1: &[u8; 8] = b"ZXCB0001";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const KEY_LEN: usize = 32;
/// PBKDF2 轮数。600k 是 OWASP 对 PBKDF2-HMAC-SHA256 的建议值，本机约 45ms——
/// 导一次备份才付一次，对离线爆破的代价却翻了 5 倍。
const ROUNDS: u64 = 600_000;
/// v1 的轮数（当时定的 120k），只用于读旧包。
const ROUNDS_V1: u64 = 120_000;
/// 单个附件上限：超过就不打包（导出包里塞 200MB 的图没有意义）。
const MAX_BLOB: usize = 32 * 1024 * 1024;
/// 导入包上限。图片附件本身可以有 32MB，几百条就是几百 MB，512MB 留够余量。
const MAX_IMPORT: u64 = 512 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct Pack {
    v: u32,
    at: i64,
    entries: Vec<Entry>,
    /// 图片附件
    #[serde(default)]
    blobs: Vec<Blob>,
    /// 原始格式快照（Excel / Word / Outlook 的私有格式包），旧包没有这一项
    #[serde(default)]
    raws: Vec<Blob>,
}

#[derive(Serialize, Deserialize)]
struct Blob {
    ext: String,
    /// base64（标准字母表，带 padding）
    data: String,
}

fn b64() -> base64::engine::general_purpose::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

// ---------------------------------------------------------------- 加密

fn nt(st: windows::Win32::Foundation::NTSTATUS, what: &str) -> Result<(), String> {
    if st.is_ok() { Ok(()) } else { Err(format!("{what} 失败（0x{:08X}）", st.0)) }
}

fn derive_key(pass: &str, salt: &[u8], rounds: u64) -> Result<[u8; KEY_LEN], String> {
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        // PRF 句柄**必须**带 HMAC 标志（BCRYPT_ALG_HANDLE_HMAC_FLAG），否则
        // BCryptDeriveKeyPBKDF2 直接返回 STATUS_INVALID_HANDLE(0xC0000008)——
        // 报错是"句柄无效"，实际是"打开方式不对"，很容易查错方向。
        nt(BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, None, BCRYPT_ALG_HANDLE_HMAC_FLAG), "打开 SHA256")?;
        let mut key = [0u8; KEY_LEN];
        let r = BCryptDeriveKeyPBKDF2(alg, Some(pass.as_bytes()), Some(salt), rounds, &mut key, 0);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        nt(r, "PBKDF2 派生密钥")?;
        Ok(key)
    }
}

/// AES-256-GCM。`encrypt=true` 时把 tag 写回 `tag`，否则用 `tag` 校验。
unsafe fn gcm(key: &[u8], nonce: &[u8], aad: &[u8], input: &[u8], tag: &mut [u8], encrypt: bool)
    -> Result<Vec<u8>, String>
{
    let mut alg = BCRYPT_ALG_HANDLE::default();
    nt(BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, None, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0)), "打开 AES")?;

    // 链模式是"属性"而不是参数：BCryptSetProperty 要的是宽字符串的字节。
    let mut mode: Vec<u8> = "ChainingModeGCM".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    mode.extend_from_slice(&[0, 0]);
    let set = BCryptSetProperty(BCRYPT_HANDLE(alg.0), BCRYPT_CHAINING_MODE, &mode, 0);
    if set.is_err() {
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        return nt(set, "设置 GCM 模式").map(|_| Vec::new());
    }

    let mut hkey = BCRYPT_KEY_HANDLE::default();
    let gen = BCryptGenerateSymmetricKey(alg, &mut hkey, None, key, 0);
    if gen.is_err() {
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        return nt(gen, "生成对称密钥").map(|_| Vec::new());
    }

    let mut nonce_v = nonce.to_vec();
    let mut aad_v = aad.to_vec();
    let mut tag_v = tag.to_vec();
    let info = BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        cbSize: std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32,
        dwInfoVersion: 1,
        pbNonce: nonce_v.as_mut_ptr(),
        cbNonce: nonce_v.len() as u32,
        pbAuthData: aad_v.as_mut_ptr(),
        cbAuthData: aad_v.len() as u32,
        pbTag: tag_v.as_mut_ptr(),
        cbTag: tag_v.len() as u32,
        ..Default::default()
    };

    let mut out = vec![0u8; input.len()];
    let mut written = 0u32;
    let st = if encrypt {
        BCryptEncrypt(hkey, Some(input), Some(&info as *const _ as *const core::ffi::c_void),
                      None, Some(&mut out), &mut written, BCRYPT_FLAGS(0))
    } else {
        BCryptDecrypt(hkey, Some(input), Some(&info as *const _ as *const core::ffi::c_void),
                      None, Some(&mut out), &mut written, BCRYPT_FLAGS(0))
    };
    let _ = BCryptDestroyKey(hkey);
    let _ = BCryptCloseAlgorithmProvider(alg, 0);
    if st.is_err() {
        // 解密时最常见的失败就是口令不对（tag 校验不过），别把 NTSTATUS 直译给用户。
        return if encrypt {
            nt(st, "加密").map(|_| Vec::new())
        } else {
            Err("口令不对，或文件已损坏".into())
        };
    }
    out.truncate(written as usize);
    tag.copy_from_slice(&tag_v);
    Ok(out)
}

fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    unsafe {
        let mut h = BCRYPT_ALG_HANDLE::default();
        nt(BCryptOpenAlgorithmProvider(&mut h, BCRYPT_RNG_ALGORITHM, None, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0)), "打开随机源")?;
        let mut buf = vec![0u8; n];
        let r = BCryptGenRandom(h, &mut buf, BCRYPTGENRANDOM_FLAGS(0));
        let _ = BCryptCloseAlgorithmProvider(h, 0);
        nt(r, "生成随机数")?;
        Ok(buf)
    }
}

pub fn seal(payload: &[u8], pass: &str) -> Result<Vec<u8>, String> {
    seal_with(MAGIC, ROUNDS, payload, pass)
}

/// 版本相关的那点差异（魔数 + 轮数）在这里收口，`seal` 只是「用当前版本」的快捷方式。
fn seal_with(magic: &[u8; 8], rounds: u64, payload: &[u8], pass: &str) -> Result<Vec<u8>, String> {
    let salt = random_bytes(SALT_LEN)?;
    let nonce = random_bytes(NONCE_LEN)?;
    let mut key = derive_key(pass, &salt, rounds)?;
    let mut tag = [0u8; TAG_LEN];
    // 魔数进 AAD：改了包头版本号也会校验失败，不会出现"按旧格式硬解"的错乱。
    let ct = unsafe { gcm(&key, &nonce, magic, payload, &mut tag, true)? };
    // 派生的密钥用完立刻擦。它是"口令 → 全量明文"的那把钥匙，留在栈上会一直活到
    // 被覆盖 / 写进 crash dump / 换页到磁盘（round6 P3-1）。
    secure::zero(&mut key);
    let mut out = Vec::with_capacity(MAGIC.len() + SALT_LEN + NONCE_LEN + 8 + ct.len() + TAG_LEN);
    out.extend_from_slice(magic);
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&(ct.len() as u64).to_le_bytes());
    out.extend_from_slice(&ct);
    out.extend_from_slice(&tag);
    Ok(out)
}

pub fn open(blob: &[u8], pass: &str) -> Result<Vec<u8>, String> {
    let head = MAGIC.len() + SALT_LEN + NONCE_LEN + 8;
    if blob.len() < head + TAG_LEN {
        return Err("不是驻匣的导出包（长度不对）".into());
    }
    // 版本写在包头里：v1 用 120k 轮，v2 用 600k。轮数不对的话 PBKDF2 出的密钥
    // 就是错的，GCM 校验必然失败——不会解出垃圾，只会报"口令不对"。
    let magic: [u8; 8] = blob[..8].try_into().unwrap_or([0; 8]);
    let rounds = if magic == *MAGIC {
        ROUNDS
    } else if magic == *MAGIC_V1 {
        ROUNDS_V1
    } else {
        return Err("不是驻匣的导出包（魔数不对）".into());
    };
    let salt = &blob[8..8 + SALT_LEN];
    let nonce = &blob[8 + SALT_LEN..8 + SALT_LEN + NONCE_LEN];
    let len_at = 8 + SALT_LEN + NONCE_LEN;
    let len = u64::from_le_bytes(blob[len_at..len_at + 8].try_into().unwrap_or([0; 8]));
    // 长度字段来自文件：必须用 checked 算术，否则一个构造出来的超大 len 会让
    // `head + len + TAG_LEN` 溢出成小数字，紧接着的切片就会 panic（导入线程直接崩）。
    let Some(end) = usize::try_from(len)
        .ok()
        .and_then(|len| head.checked_add(len))
        .and_then(|e| e.checked_add(TAG_LEN))
        .filter(|end| *end <= blob.len())
    else {
        return Err("导出包不完整（可能拷贝中断）".into());
    };
    let len = end - TAG_LEN - head;
    let ct = &blob[head..head + len];
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&blob[head + len..end]);
    let mut key = derive_key(pass, salt, rounds)?;
    let out = unsafe { gcm(&key, nonce, &magic, ct, &mut tag, false) };
    // 见 `seal_with`：派生的密钥不留在栈上。
    secure::zero(&mut key);
    out
}

// ---------------------------------------------------------------- 打包

fn in_own_dir(path: &str) -> bool {
    Path::new(path).starts_with(zx_core::cfg::clipboard_dir())
}

/// 打包结果：条目（附件换成占位）+ 两类数据块 + 跳过条数。
struct Packed {
    entries: Vec<Entry>,
    blobs: Vec<Blob>,
    raws: Vec<Blob>,
    skipped: usize,
}

/// 把条目里的附件摘出来，正文换成 `@blob:N` / `@raw:N` 占位。
///
/// 独立成纯函数是为了能单测：真正的落盘/读盘只在 `export_to` 里发生。
fn pack_entries(entries: Vec<Entry>, include_secrets: bool) -> Packed {
    let mut out = Vec::new();
    let mut blobs: Vec<Blob> = Vec::new();
    let mut raws: Vec<Blob> = Vec::new();
    let mut skipped = 0usize;
    for mut e in entries {
        if e.secret && !include_secrets {
            skipped += 1;
            continue;
        }
        // 附件（图片）是我们自己落在 clipboard 目录里的密文，必须跟着走；
        // 用户自己的文件（Kind::File / Video）只留路径——把人家整个硬盘拷进包里不合适。
        if e.kind == Kind::Image && e.is_external() && in_own_dir(&e.content) {
            let Some(bytes) = store::Store::read_attachment(&e.content) else {
                skipped += 1;
                continue;
            };
            if bytes.len() > MAX_BLOB {
                skipped += 1;
                continue;
            }
            blobs.push(Blob {
                ext: e.ext.clone().unwrap_or_else(|| "png".into()),
                data: b64().encode(&bytes),
            });
            e.content = format!("@blob:{}", blobs.len() - 1);
        }
        // 原始格式包同理：换机器之后本机路径作废，逐条内容里换成占位。
        if let Some(path) = e.raw.clone() {
            let bytes = if in_own_dir(&path) { store::Store::read_attachment(&path) } else { None };
            match bytes.filter(|b| b.len() <= MAX_BLOB) {
                Some(b) => {
                    raws.push(Blob { ext: "raw".into(), data: b64().encode(&b) });
                    e.raw = Some(format!("@raw:{}", raws.len() - 1));
                }
                // 读不出来就别留一个指向旧机器的路径。
                None => e.raw = None,
            }
        }
        // 单条快捷键导入到另一台机器上可能撞车，导出时就不带。
        e.hotkey.clear();
        e.id = 0;
        out.push(e);
    }
    Packed { entries: out, blobs, raws, skipped }
}

/// `pack_entries` 的逆过程：占位换成本机的新路径。两个 `save` 由调用方注入
/// （正常路径是写进加密附件目录；单测里换成假的）。
fn unpack_entries(
    entries: Vec<Entry>,
    blobs: &[Blob],
    raws: &[Blob],
    save_media: impl Fn(&[u8], &str) -> Option<String>,
    save_raw: impl Fn(&[u8]) -> Option<String>,
) -> (Vec<Entry>, usize) {
    let mut out = Vec::new();
    let mut skipped = 0usize;
    for mut e in entries {
        // 内容是不是**本机重新落盘**的附件。只有这条路能把一条记录真的变成图片：
        // 字节是我们自己解出来写下去的，路径也是我们生成的。
        let mut blob_backed = false;
        if let Some(idx) = e.content.strip_prefix("@blob:") {
            let Some(b) = idx.parse::<usize>().ok().and_then(|i| blobs.get(i)) else {
                skipped += 1;
                continue;
            };
            let Ok(bytes) = b64().decode(b.data.as_bytes()) else {
                skipped += 1;
                continue;
            };
            let Some(p) = save_media(&bytes, &b.ext) else {
                skipped += 1;
                continue;
            };
            e.content = p;
            blob_backed = true;
        }
        match e.raw.as_deref() {
            Some(r) if r.starts_with("@raw:") => {
                // 原始格式丢了不影响这条记录本身（文本还在），只是粘贴时不再带格式。
                e.raw = r
                    .strip_prefix("@raw:")
                    .and_then(|i| i.parse::<usize>().ok())
                    .and_then(|i| raws.get(i))
                    .and_then(|b| b64().decode(b.data.as_bytes()).ok())
                    .and_then(|bytes| save_raw(&bytes));
            }
            // 不是占位符 = 别的机器上的路径，留着只会指向不存在的东西。
            Some(_) => e.raw = None,
            None => {}
        }
        e.id = 0;
        e.hotkey.clear();
        out.push(sanitize_imported(e, blob_backed));
    }
    (out, skipped)
}

/// 导入收口：把一条来自外部的记录收敛成"本机可以安全执行"的形态。
///
/// 导出包是**别人给的**（口令也是对方给你的），GCM 只能证明"传输过程没被改"，
/// 证明不了"里面写的东西可信"。以前这里只替换占位符，其余 `content`/`kind` 原样
/// 进历史——于是一个 `kind: "image"`、`content: "C:\\Windows\\System32\\calc.exe"`
/// 的条目，能在列表里双击之后被交给 `ShellExecute`（round6 P2-1 实测复现过）。
///
/// 现在的口径：**只有 `@blob:` 还原出来的附件才算图片**；文件/视频必须是绝对路径；
/// 链接必须 http/https；其余一律降级成纯文本（内容照旧显示/粘贴，但不再驱动任何动作）。
fn sanitize_imported(mut e: Entry, blob_backed: bool) -> Entry {
    let to_text = |e: &mut Entry| {
        e.kind = Kind::Text;
        e.ext = None;
        e.html = None;
    };
    match e.kind {
        Kind::Image => {
            if !blob_backed {
                to_text(&mut e);
            }
        }
        Kind::File | Kind::Video => {
            let absolute = !e.content.trim().is_empty()
                && e.content
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .all(|l| Path::new(l).is_absolute());
            if absolute {
                e.ext = None;
            } else {
                to_text(&mut e);
            }
        }
        Kind::Url => {
            let c = e.content.trim().to_ascii_lowercase();
            if !(c.starts_with("http://") || c.starts_with("https://")) {
                to_text(&mut e);
            }
        }
        Kind::Text | Kind::Code | Kind::RichText => {}
    }
    e
}

/// 收集要写进包里的记录。`include_secrets=false` 时跳过「密钥」分类。
fn collect(include_secrets: bool) -> Packed {
    let all = store::store()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .list(&store::Query::default());
    pack_entries(all, include_secrets)
}

/// 导出到 `path`。返回（写入条数，跳过的条数）。
pub fn export_to(path: &Path, pass: &str, include_secrets: bool) -> Result<(usize, usize), String> {
    let packed = collect(include_secrets);
    let pack = Pack {
        v: 1,
        at: crate::model::now_ms(),
        entries: packed.entries,
        blobs: packed.blobs,
        raws: packed.raws,
    };
    let json = serde_json::to_vec(&pack).map_err(|e| format!("序列化失败：{e}"))?;
    let sealed = seal(&json, pass)?;
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(path, &sealed).map_err(|e| format!("写入失败：{e}"))?;
    Ok((pack.entries.len(), packed.skipped))
}

/// 从 `path` 导入并合并（按内容哈希去重）。返回（新写入条数，跳过的条数）。
pub fn import_from(path: &Path, pass: &str) -> Result<(usize, usize), String> {
    // 先看大小再读：整个包要一次性读进内存、解密、再解析 JSON，
    // 一个别人塞过来的几百 MB 文件足以把常驻进程顶死。
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() > MAX_IMPORT {
            return Err(format!("备份文件有 {} MB，超过上限 {} MB", meta.len() / 1048576, MAX_IMPORT / 1048576));
        }
    }
    let blob_bytes = std::fs::read(path).map_err(|e| format!("读取失败：{e}"))?;
    let json = open(&blob_bytes, pass)?;
    let pack: Pack = serde_json::from_slice(&json).map_err(|e| format!("包内容无法解析：{e}"))?;

    let (entries, bad) = unpack_entries(
        pack.entries,
        &pack.blobs,
        &pack.raws,
        |bytes, ext| store::store().lock().unwrap_or_else(|p| p.into_inner()).save_attachment(bytes, ext),
        |bytes| store::store().lock().unwrap_or_else(|p| p.into_inner()).save_raw_blob(bytes),
    );
    // 一次性入库：`add_many` 内部只在末尾落一次盘。
    let (imported, rest) = store::store()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .add_many(entries);
    Ok((imported, bad + rest))
}

// ---------------------------------------------------------------- 文件对话框

/// 打开系统对话框前初始化一次 COM（`OFN_EXPLORER` 会加载 shell 扩展，没初始化会报错）。
/// 只在 UI 线程调用，所以用线程局部标记，不做跨线程同步。
fn ensure_com() {
    thread_local! {
        static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    DONE.with(|d| {
        if d.get() {
            return;
        }
        d.set(true);
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
    });
}

/// 保存对话框，返回用户选的路径。`filter` 用「说明\0模式\0…\0\0」格式。
///
/// `dir` 是打开时定位的目录（不存在就忽略，交给系统记忆上次的位置）。
/// 默认后缀从 `default_name` 的后缀推——以前写死成 `zxcb`，导致「把图片存成
/// 文件」选了 PNG 过滤器、名字不写后缀时会得到 `图片_时间.zxcb`。
pub fn pick_save(
    title: &str,
    filter: &str,
    default_name: &str,
    dir: Option<&Path>,
    owner: HWND,
) -> Option<PathBuf> {
    ensure_com();
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf: Vec<u16> = default_name.encode_utf16().collect();
    buf.resize(1024, 0);
    let def: Vec<u16> = Path::new(default_name)
        .extension()
        .map(|x| x.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect())
        .unwrap_or_default();
    let init: Vec<u16> = dir
        .filter(|d| d.is_dir())
        .map(|d| d.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect())
        .unwrap_or_default();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: windows::core::PCWSTR(title.as_ptr()),
        lpstrInitialDir: if init.is_empty() {
            windows::core::PCWSTR::null()
        } else {
            windows::core::PCWSTR(init.as_ptr())
        },
        lpstrDefExt: if def.is_empty() {
            windows::core::PCWSTR::null()
        } else {
            windows::core::PCWSTR(def.as_ptr())
        },
        Flags: OFN_EXPLORER | OFN_PATHMUSTEXIST | OFN_OVERWRITEPROMPT | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetSaveFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 { return None; }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

pub fn pick_open(title: &str, filter: &str, owner: HWND) -> Option<PathBuf> {
    ensure_com();
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 1024];
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: windows::core::PCWSTR(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut ofn) }.as_bool() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 { return None; }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seal_open_roundtrip() {
        let payload = br#"{"v":1,"at":0,"entries":[],"blobs":[]}"#;
        let sealed = seal(payload, "correct horse battery staple").expect("加密");
        assert_ne!(&sealed[..8], payload as &[u8], "明文绝不能原样落盘");
        let opened = open(&sealed, "correct horse battery staple").expect("解密");
        assert_eq!(opened, payload);
    }

    #[test]
    fn earlier_version_archive_still_opens() {
        // 模拟当天用 v1（120k 轮、ZXCB0001）导出的包：格式没变，只是 KDF 参数低一档。
        let payload = b"old-backup";
        let blob = seal_with(MAGIC_V1, ROUNDS_V1, payload, "p").expect("加密");
        assert_eq!(&blob[..8], MAGIC_V1, "包头必须是旧版本号");
        assert_eq!(open(&blob, "p").expect("旧包要能打开"), payload);
        assert!(open(&blob, "q").is_err(), "旧包同样要校验口令");
    }

    #[test]
    fn wrong_password_is_rejected() {
        let sealed = seal(b"hello", "pass-a").expect("加密");
        let err = open(&sealed, "pass-b").expect_err("错口令必须失败");
        assert!(err.contains("口令"), "错误信息要能看懂：{err}");
    }

    #[test]
    fn tampered_ciphertext_is_rejected() {
        let mut sealed = seal(b"hello world", "p").expect("加密");
        let last = sealed.len() - TAG_LEN - 1;
        sealed[last] ^= 0xFF;
        assert!(open(&sealed, "p").is_err(), "密文被改动必须校验失败");
    }

    #[test]
    fn two_seals_differ() {
        // 同一份内容两次导出必须不同（盐和 nonce 都是随机的），否则能看出"导了两次一样的"
        let a = seal(b"same", "p").expect("加密");
        let b = seal(b"same", "p").expect("加密");
        assert_ne!(a, b);
    }

    fn text(content: &str) -> Entry {
        Entry { kind: Kind::Text, content: content.into(), preview: content.into(), ..Default::default() }
    }

    #[test]
    fn secrets_are_left_out_unless_asked_for() {
        let mut s = text("password");
        s.secret = true;
        let p = pack_entries(vec![s.clone(), text("普通")], false);
        assert_eq!(p.entries.len(), 1, "默认不导出密钥");
        assert_eq!(p.skipped, 1);

        let p = pack_entries(vec![s], true);
        assert_eq!(p.entries.len(), 1, "明确要求时可以导出");
        assert_eq!(p.entries[0].content, "password", "导出的是内容本身，不是占位");
    }

    #[test]
    fn hotkey_is_dropped_on_export() {
        let mut e = text("x");
        e.hotkey = "Ctrl+Alt+1".into();
        let p = pack_entries(vec![e], true);
        assert!(p.entries[0].hotkey.is_empty(), "快捷键不能跟着跨机走，会撞车");
    }

    #[test]
    fn blob_placeholder_survives_json_roundtrip() {
        let mut e = text("@blob:0");
        e.kind = Kind::Image;
        // 这里只验证占位与数据块的搬运，不碰磁盘：save 用假的。
        let pack = Pack {
            v: 1,
            at: 0,
            entries: vec![e],
            blobs: vec![Blob { ext: "png".into(), data: b64().encode(b"PNGDATA") }],
            raws: Vec::new(),
        };
        let json = serde_json::to_vec(&pack).expect("序列化");
        let back: Pack = serde_json::from_slice(&json).expect("反序列化");
        assert_eq!(back.entries[0].content, "@blob:0");

        let (out, skipped) = unpack_entries(
            back.entries, &back.blobs, &back.raws,
            |bytes, ext| {
                assert_eq!(bytes, b"PNGDATA");
                assert_eq!(ext, "png");
                Some(r"D:\att\abc.png".into())
            },
            |_| None,
        );
        assert_eq!(skipped, 0);
        assert_eq!(out[0].content, r"D:\att\abc.png", "占位必须换成本机路径");
    }

    #[test]
    fn raw_placeholder_is_rewritten_on_import() {
        // 原始格式包换机器后路径作废，导入时要换成新的 .raw
        let mut e = text("表格内容");
        e.raw = Some("@raw:0".into());
        let raws = vec![Blob { ext: "raw".into(), data: b64().encode(b"ZXRF...") }];
        let (out, skipped) = unpack_entries(
            vec![e], &[], &raws,
            |_, _| None,
            |bytes| {
                assert_eq!(bytes, b"ZXRF...");
                Some(r"D:ttbc.raw".into())
            },
        );
        assert_eq!(skipped, 0, "原始格式缺失不该连累这条记录");
        assert_eq!(out[0].raw.as_deref(), Some(r"D:ttbc.raw"));
        assert_eq!(out[0].content, "表格内容", "正文照旧");
    }

    #[test]
    fn missing_raw_blob_keeps_the_entry() {
        let mut e = text("只有文本也照样能用");
        e.raw = Some("@raw:9".into());
        let (out, _) = unpack_entries(vec![e], &[], &[], |_, _| None, |_| None);
        assert_eq!(out.len(), 1);
        assert!(out[0].raw.is_none(), "引用越界就把格式丢掉，记录本身保留");
    }

    #[test]
    fn missing_blob_is_skipped_not_panicked() {
        let mut e = text("@blob:7");
        e.kind = Kind::Image;
        let (out, skipped) = unpack_entries(vec![e], &[], &[], |_, _| Some("x".into()), |_| None);
        assert!(out.is_empty());
        assert_eq!(skipped, 1, "引用越界要跳过这一条，不能整包失败");
    }

    // ------------------------------------------- round6 P2-1：导入包里的内容不可信

    /// 一个 `kind: image`、`content: 某个 exe` 的条目，导入后不能还是图片——
    /// 否则列表里双击就会把它交给 `ShellExecute`。
    #[test]
    fn imported_image_without_blob_is_downgraded_to_text() {
        let mut e = text(r"C:\Windows\System32\calc.exe");
        e.kind = Kind::Image;
        e.ext = Some("png".into());
        e.html = Some("<b>不是图</b>".into());
        let (out, skipped) = unpack_entries(vec![e], &[], &[], |_, _| None, |_| None);
        assert_eq!(skipped, 0);
        assert_eq!(out[0].kind, Kind::Text, "没有附件支撑的'图片'只能当文本");
        assert!(out[0].ext.is_none(), "扩展名也要清掉，别再按图片渲染");
        assert!(out[0].html.is_none());
        assert_eq!(out[0].content, r"C:\Windows\System32\calc.exe", "内容本身保留（当文本显示）");
    }

    #[test]
    fn imported_files_must_be_absolute_paths() {
        // 相对路径 / 一行合法一行不合法：都降级
        for bad in ["calc.exe", "C:\\ok.txt\nbad.txt"] {
            let mut e = text(bad);
            e.kind = Kind::File;
            let (out, _) = unpack_entries(vec![e], &[], &[], |_, _| None, |_| None);
            assert_eq!(out[0].kind, Kind::Text, "{bad:?} 不是全绝对路径，只能当文本");
        }
        let mut e = text("C:\\a.txt\nD:\\b.txt");
        e.kind = Kind::File;
        let (out, _) = unpack_entries(vec![e], &[], &[], |_, _| None, |_| None);
        assert_eq!(out[0].kind, Kind::File, "全是绝对路径就保持文件记录");
        assert!(out[0].ext.is_none());
    }

    #[test]
    fn imported_urls_must_be_http() {
        for (content, want) in [
            ("https://example.com/a", Kind::Url),
            ("http://example.com", Kind::Url),
            ("file:///C:/Windows/System32/calc.exe", Kind::Text),
            ("ms-settings:privacy", Kind::Text),
            ("javascript:alert(1)", Kind::Text),
        ] {
            let mut e = text(content);
            e.kind = Kind::Url;
            let (out, _) = unpack_entries(vec![e], &[], &[], |_, _| None, |_| None);
            assert_eq!(out[0].kind, want, "{content} 应判成 {want:?}");
        }
    }

    /// 非占位符的 `raw` 是"另一台机器上的路径"，留着只会在粘贴时去读一个不存在的文件。
    #[test]
    fn imported_raw_path_that_is_not_a_placeholder_is_dropped() {
        let mut e = text("表格");
        e.raw = Some(r"D:\old\abcdef.raw".into());
        let (out, _) = unpack_entries(vec![e], &[], &[], |_, _| None, |_| None);
        assert!(out[0].raw.is_none());
    }
}
