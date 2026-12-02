//! 用系统注册的「预览处理器」（`IPreviewHandler`）预览 Office 等格式。
//!
//! Explorer 的「预览窗格」就是这套机制：文件关联的 `ShellEx` 键里存着预览器的 CLSID，
//! 实例化后把窗口句柄 + 客户区矩形交给它，预览器自己往里画。
//!
//! 走这条路的理由：
//! - 不引第三方渲染库（OOXML 排版自己实现是不现实的）；
//! - 与 QuickLook 的 OfficeViewer 同一套机制（它就是 `IPreviewHandler` 的薄封装）；
//! - 用户装了 Office / WPS 才有预览器，而"没装就看不了 Office"本来就是事实，不算退化。
//!
//! 能力边界：注册表里的 CLSID 可能是**失效死链**（卸载残留），`CoCreateInstance` 会失败；
//! 32 位预览器在 64 位进程里也起不来。所以调用方必须准备好回落（信息卡 + Enter 打开）。

use std::path::Path;

use windows::core::{Interface, GUID, HSTRING, PCWSTR};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithFile;
use windows::Win32::UI::Shell::IPreviewHandler;

/// 预览处理器的 ShellEx 键（Explorer 预览窗格用的就是它）。
const PREVIEW_HANDLER_SHELLEX: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// 一个可用的预览处理器。
pub struct Handler {
    pub clsid: GUID,
    pub inner: IPreviewHandler,
}

impl Handler {
    /// 按扩展名找并创建预览器。找不到 / 创建失败都返回 None（调用方回落）。
    pub fn open(path: &Path) -> Option<Self> {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())?;
        let clsid = clsid_for(&ext)?;
        unsafe {
            let inner: IPreviewHandler = CoCreateInstance(&clsid, None, CLSCTX_ALL).ok()?;
            Some(Self { clsid, inner })
        }
    }

    /// 把目标文件交给预览器。优先 `IInitializeWithFile`（Office/WPS/Edge 都支持）。
    pub fn init_file(&self, path: &Path) -> bool {
        unsafe {
            let Ok(ifile) = self.inner.cast::<IInitializeWithFile>() else {
                return false;
            };
            let wide = HSTRING::from(path.as_os_str().to_string_lossy().as_ref());
            ifile.Initialize(PCWSTR(wide.as_ptr()), STGM_READ.0).is_ok()
        }
    }
}

/// 查扩展名对应的预览器 CLSID。
///
/// 先读 64 位视图（`HKCR\<ext>\ShellEx\…`），再读 `WOW6432Node` 里的 32 位注册——
/// Office 2007 这类 32 位安装只写后者。注意：查到不等于能用，32 位预览器在 64 位进程里
/// 实例化会失败，这一步只是把"注册表里有登记"和"真的能创建"区分开。
pub fn clsid_for(ext: &str) -> Option<GUID> {
    // 注册表里是 `.pdf\ShellEx\…`：扩展名带点，这里统一补上（调用方传 "pdf" 或 ".pdf" 都能用）
    let ext = ext.trim_start_matches('.');
    let key = format!(".{ext}\\ShellEx\\{PREVIEW_HANDLER_SHELLEX}");
    let key32 = format!("WOW6432Node\\{key}");
    read_clsid(&key).or_else(|| read_clsid(&key32))
}

fn read_clsid(sub: &str) -> Option<GUID> {
    let sub = HSTRING::from(sub);
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            &sub,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut len),
        )
    };
    if rc.is_err() {
        return None;
    }

    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    parse_guid(&String::from_utf16_lossy(&buf[..n]))
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}` → GUID。
fn parse_guid(s: &str) -> Option<GUID> {
    let t = s.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = t.split('-').collect();
    if parts.len() != 5 {
        return None;
    }
    let hex: String = parts.concat();
    if hex.len() != 32 {
        return None;
    }
    Some(GUID::from_u128(u128::from_str_radix(&hex, 16).ok()?))
}

#[cfg(test)]
mod tests {
    use super::parse_guid;

    #[test]
    fn parses_guid_text() {
        let g = parse_guid("{8895B1C6-B41F-4C1C-A562-0D564250836F}").unwrap();
        assert!(format!("{g:?}").to_lowercase().contains("8895b1c6"));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_guid("not-a-guid").is_none());
        assert!(parse_guid("{1234}").is_none());
    }
}
