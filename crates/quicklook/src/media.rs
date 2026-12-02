//! MFPlay 播放器：音视频都交给 `MFPCreateMediaPlayer`。
//!
//! **为什么要专用线程 + 消息泵**：MFPlay 是异步状态机，`SetMediaItem` / `Play`
//! 之后要靠创建线程的消息队列推进。首版把播放器建在无消息循环的工作线程上，
//! 表现是 duration 有值、state 永远 EMPTY、Play 无声也不报错（视频路径从未真机验证，
//! 这个坑一直没暴露）。现在：
//!
//! - `zx-ql-mplay` 线程：CoInitialize(STA) + MFStartup → 建播放器 → 循环
//!   「PeekMessage + 120ms 睡眠」推进状态机，顺带把状态写进共享原子量；
//! - 窗口线程只读原子量画 UI，命令（播放/暂停/跳转/音量/静音）走队列 +
//!   `PostThreadMessage` 投给媒体线程，**不跨套间碰 COM 接口**。
//!
//! 视频由 EVR 画进传入的子窗口；音频只出声。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{GUID, PCWSTR, PROPVARIANT};
use windows::Win32::Foundation::{BOOL, HWND, TRUE};
use windows::Win32::Media::MediaFoundation::{
    IMFPMediaItem, IMFPMediaPlayer, MFPCreateMediaPlayer, MFStartup, MFP_CREATION_OPTIONS,
    MFP_MEDIAPLAYER_STATE_PAUSED, MFP_MEDIAPLAYER_STATE_PLAYING,
    MFP_MEDIAPLAYER_STATE_STOPPED, MFSTARTUP_LITE, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, PostThreadMessageW, TranslateMessage, MSG, PM_REMOVE, WM_APP,
};

/// 100ns → 秒。
const TICKS: f64 = 10_000_000.0;
const WM_MEDIA_CMD: u32 = WM_APP + 0x51;

/// 播放状态（MFP_MEDIAPLAYER_STATE 的简化版）。
pub const ST_EMPTY: u32 = 0;
pub const ST_PLAYING: u32 = 1;
pub const ST_PAUSED: u32 = 2;
pub const ST_STOPPED: u32 = 3;

/// 媒体线程与窗口线程共享的状态（全部原子量，窗口线程零 COM 调用）。
pub struct Shared {
    pub state: AtomicU32,
    pub pos_ms: AtomicU64,
    pub dur_ms: AtomicU64,
    /// 0.0–1.0 的 f32 位模式。
    pub volume: AtomicU32,
    pub muted: AtomicBool,
    pub ever_played: AtomicBool,
    /// EVR 的理想视频尺寸（0 = 还没解析出来）。
    pub vid_w: AtomicU32,
    pub vid_h: AtomicU32,
}

impl Shared {
    fn new() -> Self {
        Self {
            state: AtomicU32::new(ST_EMPTY),
            pos_ms: AtomicU64::new(0),
            dur_ms: AtomicU64::new(0),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            ever_played: AtomicBool::new(false),
            vid_w: AtomicU32::new(0),
            vid_h: AtomicU32::new(0),
        }
    }
}

enum Cmd {
    Toggle,
    Pause,
    Seek(f64),
    SeekBy(f64),
    Volume(f64),
    ToggleMute,
    Stop,
    Quit,
}

pub struct Player {
    shared: Arc<Shared>,
    queue: Arc<Mutex<VecDeque<Cmd>>>,
    tid: u32,
}

impl Player {
    /// 创建播放器并开始播放。失败返回 None（调用方回落信息卡）。
    /// **会短暂阻塞**（最多 ~3s 等媒体就绪），必须在工作线程调用。
    pub fn start(hwnd: HWND, path: &Path) -> Option<Arc<Player>> {
        let shared = Arc::new(Shared::new());
        let queue: Arc<Mutex<VecDeque<Cmd>>> = Arc::new(Mutex::new(VecDeque::new()));
        let (tid_tx, tid_rx) = mpsc::channel::<u32>();
        let (fail_tx, fail_rx) = mpsc::channel::<()>();

        let path = path.to_path_buf();
        let shared_t = shared.clone();
        let queue_t = queue.clone();
        let hwnd_id = hwnd.0 as isize;
        std::thread::Builder::new()
            .name("zx-ql-mplay".into())
            .spawn(move || {
                media_thread(hwnd_id, &path, shared_t, queue_t, tid_tx, fail_tx);
            })
            .ok()?;

        let tid = tid_rx.recv_timeout(Duration::from_secs(2)).ok()?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if fail_rx.try_recv().is_ok() {
                return None;
            }
            let dur = shared.dur_ms.load(Ordering::SeqCst);
            let st = shared.state.load(Ordering::SeqCst);
            if dur > 0 || st == ST_PLAYING || st == ST_PAUSED {
                break;
            }
            if Instant::now() > deadline {
                zx_core::log::warn("快速预览：媒体 3 秒内没就绪，按失败处理");
                return None;
            }
            std::thread::sleep(Duration::from_millis(60));
        }
        Some(Arc::new(Player { shared, queue, tid }))
    }

    fn send(&self, cmd: Cmd) {
        if let Ok(mut q) = self.queue.lock() {
            q.push_back(cmd);
        }
        unsafe {
            let _ = PostThreadMessageW(
                self.tid,
                WM_MEDIA_CMD,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
    }

    pub fn state(&self) -> u32 {
        self.shared.state.load(Ordering::SeqCst)
    }

    pub fn is_playing(&self) -> bool {
        self.state() == ST_PLAYING
    }

    pub fn position(&self) -> f64 {
        self.shared.pos_ms.load(Ordering::SeqCst) as f64 / 1000.0
    }

    pub fn duration(&self) -> f64 {
        self.shared.dur_ms.load(Ordering::SeqCst) as f64 / 1000.0
    }

    pub fn finished(&self) -> bool {
        let st = self.state();
        self.shared.ever_played.load(Ordering::SeqCst) && (st == ST_STOPPED || st == ST_EMPTY)
    }

    pub fn volume(&self) -> f64 {
        f32::from_bits(self.shared.volume.load(Ordering::SeqCst)) as f64
    }

    /// EVR 的理想视频尺寸（容器解析出来后才有值）。
    pub fn ideal_video_size(&self) -> Option<(i32, i32)> {
        let w = self.shared.vid_w.load(Ordering::SeqCst);
        let h = self.shared.vid_h.load(Ordering::SeqCst);
        (w > 0 && h > 0).then_some((w as i32, h as i32))
    }

    pub fn is_muted(&self) -> bool {
        self.shared.muted.load(Ordering::SeqCst)
    }

    pub fn toggle_pause(&self) {
        self.send(Cmd::Toggle);
    }

    pub fn pause(&self) {
        self.send(Cmd::Pause);
    }

    pub fn seek_fraction(&self, frac: f64) {
        self.send(Cmd::Seek(frac.clamp(0.0, 1.0)));
    }

    pub fn seek_by(&self, secs: f64) {
        self.send(Cmd::SeekBy(secs));
    }

    pub fn set_volume(&self, v: f64) {
        self.send(Cmd::Volume(v.clamp(0.0, 1.0)));
    }

    pub fn toggle_mute(&self) {
        self.send(Cmd::ToggleMute);
    }

    pub fn stop(&self) {
        self.send(Cmd::Stop);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.send(Cmd::Quit);
    }
}

fn read_time(pv: Option<PROPVARIANT>) -> f64 {
    let Some(pv) = pv else { return 0.0 };
    let raw = pv.as_raw();
    // 必须验 vt：GetPosition 在起播前可能返回 VT_EMPTY，此时联合体里是未初始化内存，
    // 直接读 hVal 会得到 1e19 这种垃圾值（实测显示成「541655:43:34」）。
    let vt = unsafe { raw.Anonymous.Anonymous.vt };
    // VT_I8 / VT_UI8 都可能出现（duration 常给无符号），别只认 I8。
    let ticks = match vt {
        0x0014 => unsafe { raw.Anonymous.Anonymous.Anonymous.hVal },
        0x0015 => unsafe { raw.Anonymous.Anonymous.Anonymous.uhVal as i64 },
        _ => return 0.0,
    };
    if ticks <= 0 {
        0.0
    } else {
        ticks as f64 / TICKS
    }
}

fn set_position(p: &IMFPMediaPlayer, secs: f64) {
    let pv = PROPVARIANT::from((secs * TICKS) as i64);
    unsafe {
        let _ = p.SetPosition(&GUID::zeroed(), &pv);
    }
}

fn media_thread(
    hwnd_id: isize,
    path: &Path,
    shared: Arc<Shared>,
    queue: Arc<Mutex<VecDeque<Cmd>>>,
    tid_tx: mpsc::Sender<u32>,
    fail_tx: mpsc::Sender<()>,
) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = tid_tx.send(tid);
        // 让线程消息队列先建立，PeekMessage 才有东西可查
        let mut warm = MSG::default();
        let _ = PeekMessageW(&mut warm, None, 0, 0, PM_REMOVE);

        let url: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain([0])
            .collect();
        let hwnd = HWND(hwnd_id as *mut core::ffi::c_void);

        let mut player: Option<IMFPMediaPlayer> = None;
        let created = MFPCreateMediaPlayer(
            PCWSTR(url.as_ptr()),
            BOOL(0),
            MFP_CREATION_OPTIONS(0),
            None,
            hwnd,
            Some(&mut player),
        );
        let p = match (created, player) {
            (Ok(()), Some(p)) => p,
            _ => {
                zx_core::log::warn("快速预览：MFPCreateMediaPlayer 失败");
                let _ = fail_tx.send(());
                return;
            }
        };

        let mut item: Option<IMFPMediaItem> = None;
        if p.CreateMediaItemFromURL(PCWSTR(url.as_ptr()), TRUE, 0, Some(&mut item)).is_err()
            || item.is_none()
        {
            zx_core::log::warn("快速预览：CreateMediaItemFromURL 失败");
            let _ = fail_tx.send(());
            return;
        }
        let item = item.unwrap();
        if p.SetMediaItem(&item).is_err() {
            zx_core::log::warn("快速预览：SetMediaItem 失败");
            let _ = fail_tx.send(());
            return;
        }
        let _ = p.Play();

        let mut volume = 1.0f64;
        let mut muted = false;
        let mut quit = false;
        let mut last_state = u32::MAX;

        while !quit {
            loop {
                let cmd = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some(cmd) = cmd else { break };
                match cmd {
                    Cmd::Toggle => {
                        if shared.state.load(Ordering::SeqCst) == ST_PLAYING {
                            let _ = p.Pause();
                        } else {
                            let _ = p.Play();
                        }
                    }
                    Cmd::Pause => {
                        let _ = p.Pause();
                    }
                    Cmd::Seek(frac) => {
                        let dur = shared.dur_ms.load(Ordering::SeqCst) as f64 / 1000.0;
                        if dur > 0.0 {
                            set_position(&p, (frac * dur).min(dur - 0.05));
                        }
                    }
                    Cmd::SeekBy(secs) => {
                        let dur = shared.dur_ms.load(Ordering::SeqCst) as f64 / 1000.0;
                        let now = shared.pos_ms.load(Ordering::SeqCst) as f64 / 1000.0;
                        if dur > 0.0 {
                            set_position(&p, (now + secs).clamp(0.0, dur - 0.05));
                        }
                    }
                    Cmd::Volume(v) => {
                        volume = v;
                        muted = false;
                        let _ = p.SetVolume(v as f32);
                        let _ = p.SetMute(BOOL(0));
                        shared.volume.store((v as f32).to_bits(), Ordering::SeqCst);
                        shared.muted.store(false, Ordering::SeqCst);
                    }
                    Cmd::ToggleMute => {
                        muted = !muted;
                        let _ = p.SetMute(BOOL(muted as i32));
                        shared.muted.store(muted, Ordering::SeqCst);
                    }
                    Cmd::Stop => {
                        let _ = p.Stop();
                    }
                    Cmd::Quit => quit = true,
                }
            }

            // 推进 MFPlay 的异步状态机（事件靠这条线程消息队列投递）
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }

            let st = match p.GetState() {
                Ok(s) if s == MFP_MEDIAPLAYER_STATE_PLAYING => ST_PLAYING,
                Ok(s) if s == MFP_MEDIAPLAYER_STATE_PAUSED => ST_PAUSED,
                Ok(s) if s == MFP_MEDIAPLAYER_STATE_STOPPED => ST_STOPPED,
                _ => ST_EMPTY,
            };
            if st == ST_PLAYING {
                shared.ever_played.store(true, Ordering::SeqCst);
            }
            if st != last_state {
                zx_core::log::info(format!("快速预览：媒体状态 {last_state} → {st}"));
                last_state = st;
            }
            shared.state.store(st, Ordering::SeqCst);
            let pos = read_time(p.GetPosition(&GUID::zeroed()).ok());
            // 播放器上的时长有时要等 SetMediaItem 事件处理完才有值；先从媒体条目取兜底。
            let mut dur = read_time(p.GetDuration(&GUID::zeroed()).ok());
            if dur <= 0.0 {
                dur = read_time(item.GetDuration(&GUID::zeroed()).ok());
            }
            if pos > 0.0 {
                shared.pos_ms.store((pos * 1000.0) as u64, Ordering::SeqCst);
            }
            if dur > 0.0 {
                shared.dur_ms.store((dur * 1000.0) as u64, Ordering::SeqCst);
            }
            shared.volume.store((volume as f32).to_bits(), Ordering::SeqCst);
            shared.muted.store(muted, Ordering::SeqCst);
            if shared.vid_w.load(Ordering::SeqCst) == 0 {
                let mut min = windows::Win32::Foundation::SIZE::default();
                let mut max = windows::Win32::Foundation::SIZE::default();
                if p.GetIdealVideoSize(Some(&mut min), Some(&mut max)).is_ok()
                    && max.cx > 0
                    && max.cy > 0
                {
                    shared.vid_w.store(max.cx as u32, Ordering::SeqCst);
                    shared.vid_h.store(max.cy as u32, Ordering::SeqCst);
                }
            }

            std::thread::sleep(Duration::from_millis(120));
        }

        let _ = p.Stop();
        let _ = p.Shutdown();
    }
}

/// 视频理想尺寸轮询：解析出来后把尺寸投回窗口线程，窗口按纵横比适配。
pub fn poll_ideal_size(player: Arc<Player>, target_hwnd: isize, msg_resize: u32) {
    std::thread::Builder::new()
        .name("zx-ql-videosize".into())
        .spawn(move || unsafe {
            for _ in 0..20 {
                if let Some((w, h)) = player.ideal_video_size() {
                    let boxed = Box::into_raw(Box::new((w, h)));
                    let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                        HWND(target_hwnd as *mut core::ffi::c_void),
                        msg_resize,
                        windows::Win32::Foundation::WPARAM(0),
                        windows::Win32::Foundation::LPARAM(boxed as isize),
                    );
                    return;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
        })
        .ok();
}
