//! 设置面板：软件更新（检查 / 下载 / 校验 / 解压 / 安装）。
//!
//! 状态机（`phase`）：
//!
//! ```text
//! idle → checking → latest
//!                 ↘ available → downloading → preparing → ready → installing
//!                     ↑              ↓            ↓
//!                     └────────── failed（failedAt 标明失败阶段）
//! ```
//!
//! 检查与下载都在后台线程里做，命令**立刻返回**，前端轮询 [`update_state`]。
//! 这样做的原因：GitHub 直连经常 8 秒超时，同步阻塞会让设置面板整个假死，
//! 用户看到的只是"点了没反应"，和这次要解决的问题正好相反。
//!
//! **安全姿态（2026-12 审计后）**：
//! - 只有一个更新源（GitHub），没有"镜像"开关——镜像能同时篡改包与哈希文件；
//! - 校验 fail-closed：取不到 `SHA256SUMS.txt`、校验文件里没有这个包、哈希不符，
//!   一律拒绝安装，不再"跳过校验继续装"；
//! - 解压出的 exe 当场记下 SHA256，**点安装时再算一次比对**：下载到安装之间隔多久，
//!   都不允许 staging 里的文件被换掉（那段窗口里目录是中完整性可写的）。
//!
//! 面板是独立进程，所以这里的状态**不跨进程**：关掉设置 = 下载中断（下次重新点即可）。
//! 启动时的后台检查在常驻进程里（`taskmon::update`），只负责弹提醒。

use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{json, Value};

use super::*;

const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
struct State {
    phase: String,
    /// 失败发生在哪个阶段：check / download / install（前端据此给不同的重试按钮）
    failed_at: String,
    current: String,
    latest: String,
    tag: String,
    notes: String,
    page: String,
    asset: String,
    size: u64,
    got: u64,
    stage: String,
    error: String,
    staged: Option<PathBuf>,
    /// 解压出 exe 时算的 SHA256，安装前重算比对
    staged_sha: String,
}

impl Default for State {
    fn default() -> Self {
        State {
            phase: "idle".into(),
            failed_at: String::new(),
            current: CURRENT.to_string(),
            latest: String::new(),
            tag: String::new(),
            notes: String::new(),
            page: zx_core::cfg::UPDATE_PAGE.to_string(),
            asset: String::new(),
            size: 0,
            got: 0,
            stage: String::new(),
            error: String::new(),
            staged: None,
            staged_sha: String::new(),
        }
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// 检查结果（下载要用到 asset 列表与校验文件地址）。
static REL: Mutex<Option<zx_core::update::Release>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(State::default))
}

fn snap() -> State {
    with(|s| s.clone())
}

fn busy(s: &State) -> bool {
    matches!(s.phase.as_str(), "checking" | "downloading" | "preparing" | "installing")
}

fn view() -> Value {
    let s = snap();
    json!({
        "phase": s.phase,
        "failedAt": s.failed_at,
        "current": s.current,
        "latest": s.latest,
        "tag": s.tag,
        "notes": s.notes,
        "page": s.page,
        "asset": s.asset,
        "size": s.size,
        "got": s.got,
        "stage": s.stage,
        "error": s.error,
    })
}

/// 当前更新状态（前端每 400ms 轮询一次，直到阶段不再是 checking/downloading）。
#[tauri::command]
pub(crate) fn update_state() -> Value {
    view()
}

/// 手动检查更新：立刻返回，结果通过 [`update_state`] 轮询。
///
/// 用户主动点的检查**不看 ignored_update_version**：那是"启动时别再提醒我"，
/// 不是"永远别让我看见新版本"。
#[tauri::command]
pub(crate) fn update_check() -> Value {
    let s = snap();
    if busy(&s) {
        return view();
    }
    with(|s| {
        s.phase = "checking".into();
        s.failed_at.clear();
        s.error.clear();
        s.stage.clear();
        s.got = 0;
        s.size = 0;
        s.staged = None;
        s.staged_sha.clear();
    });

    std::thread::Builder::new()
        .name("zx-update-check".into())
        .spawn(move || match zx_core::update::check() {
            Ok(rel) => {
                if !zx_core::update::is_newer(&rel.tag, CURRENT) {
                    with(|s| {
                        s.phase = "latest".into();
                        s.latest = rel.version.clone();
                        s.tag = rel.tag.clone();
                        s.page = zx_core::update::page_url(Some(&rel));
                    });
                    return;
                }
                let asset = zx_core::update::installer_asset(&rel).cloned();
                let page = zx_core::update::page_url(Some(&rel));
                if let Ok(mut g) = REL.lock() {
                    *g = Some(rel.clone());
                }
                with(|s| {
                    s.latest = rel.version.clone();
                    s.tag = rel.tag.clone();
                    s.notes = rel.notes.clone();
                    s.page = page;
                    match asset {
                        Some(a) => {
                            s.phase = "available".into();
                            s.asset = a.name;
                            s.size = a.size;
                            s.got = 0;
                        }
                        None => {
                            // 有版本号却没有对应的 Windows 运行产物：说清缺什么，
                            // 并保留 page 让用户能手动下载（不要只说"失败"）。
                            s.phase = "failed".into();
                            s.failed_at = "check".into();
                            s.error = format!(
                                "v{} 没有对应的运行产物 zhuxia-{}-win-x64.zip（包名与版本不一致或还没构建完），请到发布页手动下载",
                                rel.version, rel.version
                            );
                        }
                    }
                });
                zx_core::log::info(format!("手动检查更新：发现 {}", rel.tag));
            }
            Err(e) => {
                zx_core::log::warn(format!("手动检查更新失败：{e}"));
                with(|s| {
                    s.phase = "failed".into();
                    s.failed_at = "check".into();
                    s.error = e;
                });
            }
        })
        .ok();

    view()
}

/// 下载并准备安装（校验 + 解压）。同样立刻返回，进度见 [`update_state`]。
#[tauri::command]
pub(crate) fn update_download() -> Value {
    let s = snap();
    if busy(&s) {
        return view();
    }
    if s.phase != "available" {
        return view();
    }
    let Some(rel) = REL.lock().ok().and_then(|g| g.clone()) else {
        with(|s| {
            s.phase = "failed".into();
            s.failed_at = "check".into();
            s.error = "没有可用的版本信息，请重新检查更新".into();
        });
        return view();
    };
    let Some(asset) = zx_core::update::installer_asset(&rel).cloned() else {
        return view();
    };

    let dir = zx_core::update::update_dir()
        .join("staging")
        .join(sanitize(&rel.version));
    let _ = std::fs::remove_dir_all(&dir);

    with(|s| {
        s.phase = "downloading".into();
        s.failed_at.clear();
        s.error.clear();
        s.stage.clear();
        s.got = 0;
        s.size = asset.size;
        s.staged = None;
        s.staged_sha.clear();
    });

    std::thread::Builder::new()
        .name("zx-update-dl".into())
        .spawn(move || {
            let dl = match zx_core::update::download(&asset, &dir, &mut |got, total| {
                with(|s| {
                    s.got = got;
                    // Content-Length 比 API 里的 size 更可信（偶有 CDN 改写）
                    if let Some(t) = total {
                        if t > 0 {
                            s.size = t;
                        }
                    }
                });
            }) {
                Ok(d) => d,
                Err(e) => return fail("download", e),
            };

            with(|s| {
                s.phase = "preparing".into();
                s.stage = "校验安装包…".into();
                s.got = dl.bytes;
            });

            // 校验：fail-closed。取不到校验文件也算失败（以前会静默跳过）。
            // 失败一律删包：留着只会让下一次重试拿它去"校验"，把原因搞混。
            if let Err(e) = zx_core::update::verify_checksum(&dl.zip, &asset.name, &rel) {
                let _ = std::fs::remove_file(&dl.zip);
                return fail("download", e);
            }

            with(|s| s.stage = "解压程序文件…".into());
            let exe = match zx_core::update::stage_installer(&dl.zip, &dir) {
                Ok(p) => p,
                Err(e) => return fail("download", e),
            };
            // 解压完立刻记哈希：安装前要重算比对，挡住"下载完到点安装之间"被替换
            let sha = match zx_core::update::sha256_file(&exe) {
                Ok(h) => h,
                Err(e) => return fail("download", format!("计算程序文件哈希失败：{e}")),
            };
            let _ = std::fs::remove_file(&dl.zip);
            with(|s| {
                s.phase = "ready".into();
                s.stage.clear();
                s.staged = Some(exe);
                s.staged_sha = sha;
            });
            zx_core::log::info(format!("更新包已就绪：v{}", rel.version));
        })
        .ok();

    view()
}

/// 安装：拉起安装器 → 退出常驻与面板 → 安装器替换 exe 并重启。
#[tauri::command]
pub(crate) fn update_install() -> Value {
    let s = snap();
    if s.phase != "ready" {
        return view();
    }
    let Some(staged) = s.staged.clone() else {
        return fail_view("install", "安装包已丢失，请重新下载");
    };
    if !staged.is_file() {
        return fail_view("install", "安装包已丢失（文件不在了），请重新下载");
    }
    // 复核哈希：staging 在 exe 同目录，属于当前用户可写的范围。从"下载完"到"点安装"
    // 之间可能过了几小时，这段时间里文件可以被换掉，而接下来它会被提权执行——
    // 所以这一算不能省。
    match zx_core::update::sha256_file(&staged) {
        // `staged_sha` 空着 = **这次会话没下过这个包**（面板中途重开过，内存状态丢了）。
        // 以前它落进下面那条"被改动过"的分支，把责任推给了"有人改过文件"——错的。
        // 没有基准哈希就没法复核，也就不能装，但要说清是哪种情况。
        Ok(_) if s.staged_sha.is_empty() => {
            return fail_view(
                "install",
                "这台机器上没有本次下载的校验记录（设置面板中途重开过），无法复核安装包；请重新下载后再安装",
            );
        }
        Ok(now) if now.eq_ignore_ascii_case(&s.staged_sha) => {}
        Ok(_) => {
            if let Some(dir) = staged.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
            return fail_view(
                "install",
                "安装包在校验后被改动过（哈希不一致），已丢弃并停止安装；请重新下载",
            );
        }
        Err(e) => return fail_view("install", format!("安装前复核安装包失败：{e}")),
    }

    let Ok(target) = std::env::current_exe() else {
        return fail_view("install", "取当前程序路径失败");
    };
    let mut applier = match crate::updater::spawn_applier(&target, &staged) {
        Ok(child) => child,
        Err(e) => return fail_view("install", e),
    };

    with(|s| s.phase = "installing".into());
    // 先把响应送回前端再退出：立刻 process::exit 会让 invoke 挂起，
    // 用户看到的是"点了没反应"，正好是这次要消灭的体验。
    std::thread::spawn(move || {
        // 安装器醒来的第一件事是校验路径（目标名、staging 位置）。校验不过它会当场非 0
        // 退出——**这种时候绝不能顺手把面板关掉**，否则用户看到的就是"确认后程序直接
        // 消失，版本没变、旧版本也没了"。这里先确认它还活着，再走退出流程。
        std::thread::sleep(std::time::Duration::from_millis(800));
        // 安装器还在跑 = 正常路径；也可能它已经把活干完自己退了（那时 success）。
        if let Ok(Some(st)) = applier.try_wait() {
            if !st.success() {
                let code = st
                    .code()
                    .map(|c| format!("退出码 {c}"))
                    .unwrap_or_else(|| "无退出码".into());
                zx_core::log::warn(format!("安装器提前退出（{code}），已取消退出并保留面板"));
                with(|s| {
                    s.phase = "failed".into();
                    s.failed_at = "install".into();
                    s.error = format!(
                        "安装器启动后立即退出（{code}），没有执行替换。原因见程序目录下 update/apply.log；\
                         驻匣旧版本仍在运行，可重试（重试会重新下载安装包）"
                    );
                    s.stage.clear();
                    s.staged = None;
                    s.staged_sha.clear();
                });
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        taskmon::runtime::broadcast_quit();
        std::thread::sleep(std::time::Duration::from_millis(1200));
        std::process::exit(0);
    });
    view()
}

/// 打开更新目录（`update/`：安装包、apply.log、旧版本备份）。
#[tauri::command]
pub(crate) fn update_open_dir() -> Value {
    let dir = zx_core::update::update_dir();
    let _ = std::fs::create_dir_all(&dir);
    shell_open(&dir.to_string_lossy());
    json!({ "ok": true })
}

fn fail(at: &str, msg: String) {
    zx_core::log::warn(format!("更新失败（{at}）：{msg}"));
    fail_view(at, msg);
}

fn fail_view(at: &str, msg: impl Into<String>) -> Value {
    with(|s| {
        s.phase = "failed".into();
        s.failed_at = at.into();
        s.error = msg.into();
        s.stage.clear();
        s.staged = None;
        s.staged_sha.clear();
    });
    view()
}

/// 版本号进路径前先清洗：GitHub tag 里可能有 `+`、空格等不适合做目录名的字符。
fn sanitize(v: &str) -> String {
    let s: String = v
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect();
    if s.is_empty() { "unknown".into() } else { s }
}
