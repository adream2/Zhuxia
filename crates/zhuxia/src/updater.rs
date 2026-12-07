//! 自更新：把下载好的新 exe 替换到正在运行的位置，然后重启。
//!
//! 为什么需要"复制自己"这一套：
//!
//! - 正在运行的 exe 被自己锁着，Windows 不允许覆盖 / 删除它；
//! - 面板和常驻进程是同一个 exe 的两个进程，两个都得退出才能替换；
//! - 替换完还得有人把新版拉起来——不能指望已经退出的进程。
//!
//! 所以流程是：
//!
//! 1. 面板（提权进程）把**当前** exe 复制成 `update/applier-<pid>.exe`；
//! 2. 用 `--apply-update <目标exe> <新exe>` 拉起这份副本；
//! 3. 面板通知常驻退出、自己也退；副本每 400ms 试一次 `fs::rename`（Windows 上就是
//!    `MoveFileEx(MOVEFILE_REPLACE_EXISTING)`），等两个进程都松手；
//! 4. 替换成功后等单实例互斥体释放，再把新 exe 拉起来。
//!
//! 副本是**旧版本**，只做文件操作，所以不担心"新 exe 提前被运行又锁住自己"。
//! 全过程写 `update/apply.log`。
//!
//! **路径铁律：安装器副本住在 `<安装目录>/update/` 里，所以在安装器进程里
//! `cfg::run_dir()` 是 `<安装目录>/update`，`update::update_dir()` 会算出
//! `<安装目录>/update/update`。凡是要判断"更新目录在哪"，都必须从目标 exe 反推
//! （[`root_of`]），不能用 `run_dir()` / `update_dir()`。**
//!
//! 这条铁律踩过一次：`--apply-update` 的入参校验用了 `update_dir()`，于是正常的
//! `update/staging/<ver>/zhuxia.exe` 被判成"不在更新目录下"，安装器醒来第一件事就是
//! 拒绝并退出——而且没写日志（apply.log 也落到 update/update 里了），
//! 用户看到的是"确认更新 → 程序直接消失，什么都没发生"。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 等目标文件可写的最长时间。用户可能正在用任务栏/剪贴板，给足 2 分钟。
const WAIT_UNLOCK: Duration = Duration::from_secs(120);
/// 替换成功后等旧实例释放单实例互斥体的时间。
const WAIT_EXIT: Duration = Duration::from_secs(20);
/// 只认这个名字：本入口的唯一用途就是"换掉驻匣自己"。
const TARGET_NAME: &str = "zhuxia.exe";
/// 更新目录名（与 `zx_core::update::update_dir()` 的最后一段保持一致）。
const UPDATE_DIR_NAME: &str = "update";

/// main 里的入口：命中 `--apply-update` 立即执行并返回退出码。
///
/// 这个参数等价于"替换任意文件 + 执行"，而本进程是提权的，所以入口必须自己收紧：
/// 目标只能是 `zhuxia.exe`，新文件只能来自 `update/` 下（staging 或 selftest）。
/// 否则任何能启动本程序的人都能拿它当提权上下文里的文件替换器用。
pub fn handle_cli(args: &[String]) -> Option<i32> {
    let code = run(args)?;
    // 失败必须让用户看见：面板和常驻此时都已经退了，没有任何窗口能显示错误，
    // 静默退出就只剩"驻匣不见了"这一种解释。
    if code != 0 {
        alert(&format!(
            "更新没有完成（错误码 {code}），驻匣没能自动启动新版本。\n\n\
             详情见更新目录里的 apply.log，旧版本备份在 backup/。\n\
             可以直接双击 zhuxia.exe 先回到旧版本。"
        ));
    }
    Some(code)
}

fn run(args: &[String]) -> Option<i32> {
    let i = args.iter().position(|a| a == "--apply-update")?;

    // 参数不全会落回"正常启动"分支——那等于"安装没发生 + 又多开一个驻匣实例"。
    // 宁可报错退出，不要把一次失败的安装变成一次重复启动。
    let (Some(t), Some(s)) = (args.get(i + 1), args.get(i + 2)) else {
        log(
            &self_update_root(),
            "拒绝安装：--apply-update 参数不全（需要 <目标exe> <新exe>）",
        );
        return Some(2);
    };
    let target = PathBuf::from(t);
    let staged = PathBuf::from(s);

    let is_target = target.is_absolute()
        && target
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case(TARGET_NAME))
            .unwrap_or(false);
    if !is_target {
        log(
            &self_update_root(),
            &format!("拒绝安装：目标不是 {} 的绝对路径（{}）", TARGET_NAME, target.display()),
        );
        return Some(2);
    }

    // 更新目录由**目标**推，不是由"我自己在哪"推（见模块注释的路径铁律）。
    let root = root_of(&target);
    // 先看文件在不在，再看位置：反过来的话"文件不存在"会被 canonicalize 失败
    // 误判成"不在更新目录下"，日志里就成了一句错话。
    if !staged.is_file() {
        log(&root, &format!("拒绝安装：新文件不存在（{}）", staged.display()));
        return Some(2);
    }
    if !inside(&root, &staged) {
        log(
            &root,
            &format!(
                "拒绝安装：新文件不在更新目录 {} 下（{}）",
                root.display(),
                staged.display()
            ),
        );
        return Some(2);
    }

    log(
        &root,
        &format!(
            "安装器启动（pid={}）：{} → {}",
            std::process::id(),
            staged.display(),
            target.display()
        ),
    );
    Some(apply(&root, &target, &staged))
}

/// 面板侧：复制自己当"安装器"，拉起后立刻返回（调用方随后必须退出）。
///
/// 返回子进程句柄：调用方在真正退出前要能确认它**没有一醒来就挂掉**——
/// 否则安装器被拒（参数/路径不对）时，面板会陪着一起消失，用户只看到"点完更新，
/// 界面没了，版本没变"。
pub fn spawn_applier(target: &Path, staged: &Path) -> Result<std::process::Child, String> {
    if !staged.is_file() {
        return Err("安装包还没准备好（找不到解压出的程序文件）".into());
    }
    if std::fs::metadata(staged).map(|m| m.len()).unwrap_or(0) < 1024 * 1024 {
        return Err("安装包异常偏小，已拒绝安装".into());
    }
    // 更新目录一律按目标 exe 推：面板进程里 `update_dir()` 和它一致，但只留一条规则，
    // 免得哪天入口变了又出现 `update/update`。
    let dir = root_of(target);
    // 只认 `update/` 下的新文件：`--apply-update` 会把它当作"可执行的新版本"，
    // 不能接受任意路径（那条入口自己也会再查一次，这里提前拦是为了给出人话错误）。
    if !inside(&dir, staged) {
        return Err("安装包不在更新目录里，已拒绝安装".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("建更新目录失败：{e}"))?;
    let me = std::env::current_exe().map_err(|e| format!("取当前程序路径失败：{e}"))?;
    let applier = dir.join(format!("applier-{}.exe", std::process::id()));
    // 上一轮如果崩在半路，同一个 pid 的副本可能还在（虽然概率极低）：先清掉再写。
    let _ = std::fs::remove_file(&applier);
    std::fs::copy(&me, &applier).map_err(|e| format!("复制安装器失败：{e}"))?;

    let child = Command::new(&applier)
        .arg("--apply-update")
        .arg(target)
        .arg(staged)
        .spawn()
        .map_err(|e| format!("启动安装器失败：{e}"))?;
    log(
        &dir,
        &format!(
            "已拉起安装器 {}（目标 {}，新文件 {}）",
            applier.display(),
            target.display(),
            staged.display()
        ),
    );
    Ok(child)
}

/// 更新目录以**目标程序**所在目录为准，不是安装器自己所在的目录。
///
/// 安装器副本就住在 `update/` 里，如果按 `run_dir()` 推，`update_dir()` 会变成
/// `update/update`——校验会把正常安装包判成非法，备份和 apply.log 也全落到一个
/// 用户永远看不到的地方。
fn root_of(target: &Path) -> PathBuf {
    target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(UPDATE_DIR_NAME))
        .unwrap_or_else(self_update_root)
}

/// 安装器自己的目录就是更新目录（它被复制到 `<安装目录>/update/` 里启动）。
///
/// 只在"目标路径不可信、没法反推"时用作兜底：那时候宁可把日志写到自己旁边。
fn self_update_root() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(zx_core::update::update_dir)
}

/// `p` 是否真的在 `root` 里面（canonicalize 之后比前缀，junction / 软链接也算得对）。
fn inside(root: &Path, p: &Path) -> bool {
    p.canonicalize()
        .ok()
        .zip(root.canonicalize().ok())
        .map(|(a, b)| a.starts_with(&b))
        .unwrap_or(false)
}

fn apply(upd: &Path, target: &Path, staged: &Path) -> i32 {
    log(upd, &format!("开始安装：{} → {}", staged.display(), target.display()));
    if !staged.is_file() {
        log(upd, "安装包不存在，放弃");
        return relaunch(upd, target, 2);
    }
    backup_old(upd, target);

    // 1. 等目标文件可写（两个进程都退出后才可能成功）
    let deadline = Instant::now() + WAIT_UNLOCK;
    let mut logged = Instant::now();
    loop {
        match std::fs::rename(staged, target) {
            Ok(()) => {
                log(upd, "已替换程序文件");
                break;
            }
            Err(e) => {
                if Instant::now() >= deadline {
                    log(
                        upd,
                        &format!("等待替换超时（{e}）。驻匣可能还在运行，请手动重开后再试"),
                    );
                    return relaunch(upd, target, 3);
                }
                // 每 5 秒记一次，别把 apply.log 刷满
                if logged.elapsed() >= Duration::from_secs(5) {
                    logged = Instant::now();
                    log(upd, &format!("目标文件仍被占用，继续等（{e}）"));
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }

    // 2. 等旧实例把单实例互斥体放开，否则新进程会被判定成"重复启动"而直接退出
    let deadline = Instant::now() + WAIT_EXIT;
    while taskmon::runtime::instance_alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    if taskmon::runtime::instance_alive() {
        log(upd, "旧实例的互斥体还没释放，仍然继续启动（新进程会自己重试几轮）");
    }

    // 3. 拉起新版本。带 `--after-elevate`：让新进程把单实例的重试窗口拉长到 1.6 秒，
    //    盖住"旧进程刚退、句柄还没完全释放"的那一小段时间。
    let mut last = String::new();
    for attempt in 1..=3 {
        match Command::new(target).arg(zx_core::win::AFTER_ELEVATE_ARG).spawn() {
            Ok(child) => {
                log(upd, &format!("已启动新版本（pid={}）", child.id()));
                cleanup_in(upd);
                return 0;
            }
            Err(e) => {
                last = e.to_string();
                log(upd, &format!("启动新版本失败（第 {attempt} 次）：{e}"));
                std::thread::sleep(Duration::from_millis(500));
            }
        }
    }
    log(
        upd,
        &format!("启动新版本失败：{last}。旧版本备份在 update/backup/"),
    );
    4
}

/// 安装没能完成时，尽量把用户"还回来"：目标文件还在、旧实例也已经退了，就把目标拉起来。
///
/// 不这么做的话，失败的表现就是"点完更新，驻匣彻底没了"——比装不上更糟。
fn relaunch(upd: &Path, target: &Path, code: i32) -> i32 {
    if !target.is_file() || taskmon::runtime::instance_alive() {
        return code;
    }
    match Command::new(target).spawn() {
        Ok(c) => log(upd, &format!("安装未完成，已尝试启动现有版本 pid={}", c.id())),
        Err(e) => log(upd, &format!("安装未完成，启动现有版本也失败：{e}")),
    }
    code
}

/// 备份旧 exe，出问题时用户能手动换回去。
///
/// 复制（而不是移动）正在运行的 exe 是允许的——读共享，不受执行锁影响。
/// 只保留最近两份，避免 update/ 越滚越大。
fn backup_old(upd: &Path, target: &Path) {
    let dir = upd.join("backup");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let name = target
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("zhuxia")
        .to_string();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let dest = dir.join(format!("{name}-{stamp}.exe"));
    match std::fs::copy(target, &dest) {
        Ok(_) => log(upd, &format!("已备份旧版本：{}", dest.display())),
        Err(e) => log(upd, &format!("备份旧版本失败（继续安装）：{e}")),
    }
    // 旧的先删，只留最近两份
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut olds: Vec<_> = rd
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".exe"))
            .filter_map(|e| e.metadata().ok().and_then(|m| m.modified().ok()).map(|t| (t, e.path())))
            .collect();
        olds.sort();
        while olds.len() > 2 {
            let (_, p) = olds.remove(0);
            let _ = std::fs::remove_file(p);
        }
    }
}

/// 清理上一次安装留下的文件（新进程启动时调用）。
///
/// 安装器副本自己删不掉（正在运行），所以留到下一次启动再删——那时它早就退出了。
/// 但"下一次启动"几乎和安装器退出同时发生，所以这里先删一遍，删不掉再挂一条
/// 后台重试：否则那具 `applier-*.exe` 会一直躺在 update/ 里，直到用户下次手动重启。
pub fn cleanup_stale() {
    let upd = zx_core::update::update_dir();
    if !cleanup_in(&upd) {
        return;
    }
    std::thread::Builder::new()
        .name("zx-upd-clean".into())
        .spawn(move || {
            for _ in 0..15 {
                std::thread::sleep(Duration::from_millis(400));
                if !cleanup_in(&upd) {
                    break;
                }
            }
        })
        .ok();
}

/// 清掉安装器副本、已经装完的包和空的 staging 子目录。
///
/// 返回 `true` 表示还有删不掉的安装器副本（通常是"它自己还在跑"），调用方可以再来一次。
/// 同上，但显式指定更新目录（安装器进程里 `run_dir()` 是错的，见 [`root_of`]）。
fn cleanup_in(upd: &Path) -> bool {
    let mut remaining = false;
    if let Ok(rd) = std::fs::read_dir(upd) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("applier-")
                && name.ends_with(".exe")
                && std::fs::remove_file(e.path()).is_err()
            {
                remaining = true;
            }
        }
    }
    // 安装完成后的 staging 只剩 zip 和空目录：留着占地方，直接清掉
    let staging = upd.join("staging");
    if let Ok(rd) = std::fs::read_dir(&staging) {
        for e in rd.flatten() {
            let dir = e.path();
            if !dir.is_dir() {
                continue;
            }
            if let Ok(inner) = std::fs::read_dir(&dir) {
                for f in inner.flatten() {
                    let p = f.path();
                    let is_zip = p
                        .extension()
                        .map(|x| x.eq_ignore_ascii_case("zip"))
                        .unwrap_or(false);
                    // 只删已经解压出 exe 的目录里的 zip：说明这次安装已经成功
                    if is_zip && p.with_file_name(TARGET_NAME).is_file() {
                        let _ = std::fs::remove_file(&p);
                    }
                    // exe 已经被 rename 走了，剩下一个空壳目录也收掉
                }
            }
            // 非空（还有 zip / 别的文件）时 `remove_dir` 会失败，正好留着
            let empty = std::fs::read_dir(&dir).map(|mut it| it.next().is_none()).unwrap_or(false);
            if empty {
                let _ = std::fs::remove_dir(&dir);
            }
        }
    }
    remaining
}

fn log(dir: &Path, msg: &str) {
    // 时间是给用户看的（`update/apply.log`），别打 SystemTime 的 Debug 结构体
    let line = format!("[{}] {msg}", zx_core::win::local_time_string());
    if std::fs::create_dir_all(dir).is_ok() {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("apply.log"))
        {
            let _ = writeln!(f, "{line}");
        }
    }
    zx_core::log::info(format!("更新：{msg}"));
}

/// 安装失败时的唯一可见出口：这时面板和常驻都已退出，没有窗口可以承载提示。
fn alert(msg: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING, MB_OK};
    let text = zx_core::win::wide(msg);
    let title = zx_core::win::wide("驻匣 · 更新未完成");
    unsafe {
        MessageBoxW(
            windows::Win32::Foundation::HWND::default(),
            windows::core::PCWSTR(text.as_ptr()),
            windows::core::PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONWARNING,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：更新目录必须由**目标 exe** 推。
    ///
    /// 线上故障的根因就是这里用了 `run_dir()`——安装器住在 `update/` 里，
    /// 于是"更新目录"算成了 `update/update`，正常安装包被判成非法。
    #[test]
    fn update_root_follows_target_not_applier() {
        let target = Path::new(r"C:\Apps\Zhuxia\zhuxia.exe");
        assert_eq!(root_of(target), PathBuf::from(r"C:\Apps\Zhuxia\update"));

        // 安装器视角下的错误算法（run_dir() = ...\Zhuxia\update）
        let applier = Path::new(r"C:\Apps\Zhuxia\update\applier-1234.exe");
        let wrong = applier.parent().unwrap().join(UPDATE_DIR_NAME);
        assert_eq!(wrong, PathBuf::from(r"C:\Apps\Zhuxia\update\update"));
        assert_ne!(wrong, root_of(target), "两种算法必须不同，且只能用前者");
    }

    #[test]
    fn staged_must_be_inside_update_root() {
        let base = std::env::temp_dir().join(format!("zx-upd-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let upd = base.join("update");
        let staged = upd.join("staging").join("0.0.7").join("zhuxia.exe");
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(&staged, b"MZ").unwrap();
        let outside = base.join("zhuxia.exe");
        std::fs::write(&outside, b"MZ").unwrap();

        assert!(inside(&upd, &staged), "正常安装包必须通过");
        assert!(!inside(&upd, &outside), "更新目录外的文件必须拒绝");
        // 同一台机器上"update/update"这种算错的根，绝不能把正常安装包放进来
        assert!(!inside(&upd.join("update"), &staged));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 清理要能删掉别的安装器副本，并收掉空的 staging 子目录。
    #[test]
    fn cleanup_removes_appliers_and_empty_staging() {
        let base = std::env::temp_dir().join(format!("zx-upd-clean-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let upd = base.join("update");
        std::fs::create_dir_all(upd.join("staging").join("0.0.7")).unwrap();
        std::fs::write(upd.join("applier-9999.exe"), b"x").unwrap();
        std::fs::write(base.join("zhuxia.exe"), b"x").unwrap();

        let again = cleanup_in(&upd);
        assert!(!again, "没有删不掉的文件时不该要求重试");
        assert!(!upd.join("applier-9999.exe").exists(), "安装器副本要被清掉");
        assert!(!upd.join("staging").join("0.0.7").exists(), "空 staging 目录要收掉");
        assert!(base.join("zhuxia.exe").exists(), "目标程序不能碰");

        let _ = std::fs::remove_dir_all(&base);
    }
}
