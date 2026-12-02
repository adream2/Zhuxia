//! PDF 预览：WinRT `Windows.Data.Pdf` 逐页渲染成 PNG 字节。
//!
//! Win8.1 起系统自带，Win10 / Win11 都有，零第三方依赖。全异步 API，
//! 这里用「轮询 Status」的方式等完成——不依赖消息泵，也不挑线程套间
//! （工作线程 MTA 即可）。加密 / 损坏 / 系统组件缺失都回落信息卡。

use std::path::Path;
use std::time::{Duration, Instant};

use windows::core::HSTRING;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Foundation::AsyncStatus;
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};

use crate::render::Content;

/// 渲染目标宽度（设备像素）。窗口再按显示尺寸缩放，1600 保证 2K 屏也清晰。
const RENDER_WIDTH: f32 = 1600.0;
const LOAD_TIMEOUT: Duration = Duration::from_secs(12);
const RENDER_TIMEOUT: Duration = Duration::from_secs(20);

/// 工作线程入口：渲染第 `index` 页（0 基），失败落信息卡。
pub fn load_page(path: &Path, index: u32) -> Content {
    match render(path, index) {
        Ok((bytes, total, w, h, page_index)) => Content::Page {
            bytes,
            w,
            h,
            page: page_index,
            total,
            note: if total > 1 {
                format!("PDF · 第 {} / {total} 页（PgUp / PgDn 翻页）", page_index + 1)
            } else {
                "PDF · 共 1 页".to_string()
            },
        },
        Err(why) => crate::info::of_path(path, &format!("PDF 渲染失败：{why}")),
    }
}

/// 渲染一页。返回 (PNG 字节, 总页数, 像素宽, 像素高, 实际页码)。
fn render(path: &Path, index: u32) -> Result<(Vec<u8>, u32, u32, u32, u32), String> {
    // WinRT 工厂初始化需要 COM（工作线程可能还没初始化过）
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }

    // GetFileFromPathAsync 只认 Win32 原生绝对路径：补全 + 正斜杠换反斜杠
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    };
    let native = abs.as_os_str().to_string_lossy().replace('/', "\\");
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(native)).map_err(|e| e.message())?;
    let file = wait_op(&file, LOAD_TIMEOUT)?;

    let doc = wait_op(&PdfDocument::LoadFromFileAsync(&file).map_err(|e| e.message())?, LOAD_TIMEOUT)?;
    let total = doc.PageCount().map_err(|e| e.message())?;
    if total == 0 {
        return Err("空 PDF".into());
    }
    let page_index = index.min(total - 1);
    let page = doc.GetPage(page_index).map_err(|e| e.message())?;

    let stream = InMemoryRandomAccessStream::new().map_err(|e| e.message())?;
    let opts = PdfPageRenderOptions::new().map_err(|e| e.message())?;
    opts.SetDestinationWidth(RENDER_WIDTH as u32).map_err(|e| e.message())?;
    let render = page
        .RenderWithOptionsToStreamAsync(&stream, &opts)
        .map_err(|e| e.message())?;
    wait_action(&render, RENDER_TIMEOUT)?;

    let size = stream.Size().map_err(|e| e.message())?;
    if size == 0 {
        return Err("渲染结果为空".into());
    }
    let reader = DataReader::CreateDataReader(&stream).map_err(|e| e.message())?;
    let loaded = reader.LoadAsync(size as u32).map_err(|e| e.message())?;
    let n = wait_op(&loaded, LOAD_TIMEOUT)?;
    let mut bytes = vec![0u8; n as usize];
    reader.ReadBytes(&mut bytes).map_err(|e| e.message())?;

    // 尺寸直接从 PNG 头读，省一次 GDI+ 解码
    let (w, h) = zx_media::dimensions(&bytes).unwrap_or((RENDER_WIDTH as u32, RENDER_WIDTH as u32));
    Ok((bytes, total, w, h, page_index))
}

/// 统一「WinRT 异步操作」的等待口：IAsyncOperation<T> 与 DataReaderLoadOperation
/// 各自实现（后者在 windows crate 里不继承前者）。
trait AsyncWait {
    type Output: Clone;
    fn status_now(&self) -> Result<AsyncStatus, windows::core::Error>;
    fn error_code(&self) -> Result<windows::core::HRESULT, windows::core::Error>;
    fn results(&self) -> Result<Self::Output, windows::core::Error>;
}

impl<T: Clone + windows::core::RuntimeType> AsyncWait for windows::Foundation::IAsyncOperation<T> {
    type Output = T;
    fn status_now(&self) -> Result<AsyncStatus, windows::core::Error> {
        self.Status()
    }
    fn error_code(&self) -> Result<windows::core::HRESULT, windows::core::Error> {
        self.ErrorCode()
    }
    fn results(&self) -> Result<Self::Output, windows::core::Error> {
        self.GetResults()
    }
}

impl AsyncWait for windows::Storage::Streams::DataReaderLoadOperation {
    type Output = u32;
    fn status_now(&self) -> Result<AsyncStatus, windows::core::Error> {
        self.Status()
    }
    fn error_code(&self) -> Result<windows::core::HRESULT, windows::core::Error> {
        self.ErrorCode()
    }
    fn results(&self) -> Result<Self::Output, windows::core::Error> {
        self.GetResults()
    }
}

/// IAsyncAction（无结果值的异步操作）同样等待。
fn wait_action(op: &windows::Foundation::IAsyncAction, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match op.Status() {
            Ok(AsyncStatus::Completed) => return Ok(()),
            Ok(AsyncStatus::Error) => {
                let code = op.ErrorCode().map(|c| c.to_string()).unwrap_or_default();
                return Err(format!("异步操作失败（{code}）"));
            }
            Ok(AsyncStatus::Canceled) => return Err("异步操作被取消".into()),
            _ => {}
        }
        if Instant::now() > deadline {
            return Err("等待超时".into());
        }
        std::thread::sleep(Duration::from_millis(12));
    }
}

/// 轮询等待一个 WinRT 异步操作完成。Error / Canceled / 超时都算失败。
fn wait_op<A: AsyncWait>(op: &A, timeout: Duration) -> Result<A::Output, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match op.status_now() {
            Ok(AsyncStatus::Completed) => return op.results().map_err(|e| e.message()),
            Ok(AsyncStatus::Error) => {
                let code = op.error_code().map(|c| c.to_string()).unwrap_or_default();
                return Err(format!("异步操作失败（{code}）"));
            }
            Ok(AsyncStatus::Canceled) => return Err("异步操作被取消".into()),
            _ => {}
        }
        if Instant::now() > deadline {
            return Err("等待超时".into());
        }
        std::thread::sleep(Duration::from_millis(12));
    }
}
