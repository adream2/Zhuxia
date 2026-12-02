//! 从 Shell 属性里读文件规格（视频分辨率）。
//!
//! 不自己枚举 Media Foundation 的流类型：Explorer 早就把这些元数据解析好了，
//! `IShellItem2` 一条 `GetUInt32` 就能拿到，比在后台线程开 MFCreateSourceReader
//! 便宜得多，也不会因为解码器缺失而失败。
//!
//! 注意：`IMFPMediaPlayer::GetIdealVideoSize` 给的是 EVR **期望的显示区域**，
//! 不是像素尺寸（实测 1280×720 的片子会返回 2560×1440），不能拿来当分辨率。

use std::path::Path;
use windows::core::{GUID, PCWSTR};
use windows::Win32::UI::Shell::PropertiesSystem::PROPERTYKEY;
use windows::Win32::UI::Shell::{IShellItem2, SHCreateItemFromParsingName};

/// `PKEY_Video_FrameWidth`（64440491-4C8B-11D1-8B70-080036B11A03, pid=3）。
fn pkey_width() -> PROPERTYKEY {
    PROPERTYKEY {
        fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
        pid: 3,
    }
}

/// `PKEY_Video_FrameHeight`（同 FMTID，pid=4）。
fn pkey_height() -> PROPERTYKEY {
    PROPERTYKEY {
        fmtid: GUID::from_u128(0x6444_0491_4c8b_11d1_8b70_0800_36b1_1a03),
        pid: 4,
    }
}

/// 视频像素尺寸。拿不到（容器没写、编码器没存）就返回 None，界面不显示这一项。
pub fn video_size(path: &Path) -> Option<(u32, u32)> {
    let wide: Vec<u16> = path
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        let item: IShellItem2 = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let w = item.GetUInt32(&pkey_width()).ok()?;
        let h = item.GetUInt32(&pkey_height()).ok()?;
        (w > 0 && h > 0).then_some((w, h))
    }
}
