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
//! 全过程写 `update/apply.log`：面板退出后，用户/开发者只能靠这个文件判断卡在哪一步。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 等目标文件可写的最长时间。用户可能正在用任务栏/剪贴板，给足 2 分钟。
const WAIT_UNLOCK: Duration = Duration::from_secs(120);
/// 替换成功后等旧实例释放单实例互斥体的时间。
const WAIT_EXIT: Duration = Duration::from_secs(20);

/// main 里的入口：命中 `--apply-update` 立即执行并返回退出码。
///
/// 这个参数等价于"替换任意文件 + 执行"，而本进程是提权的，所以入口必须自己收紧：
/// 目标只能是 `zhuxia.exe`，新文件只能来自 `update/` 下（staging 或 selftest）。
/// 否则任何能启动本程序的人都能拿它当提权上下文里的文件替换器用。
pub fn handle_cli(args: &[String]) -> Option<i32> {
    let i = args.iter().position(|a| a == "--apply-update")?;
    let target = PathBuf::from(args.get(i + 1)?);
    let staged = PathBuf::from(args.get(i + 2)?);

    let is_target = target
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.eq_ignore_ascii_case("zhuxia.exe"))
        .unwrap_or(false);
    if !is_target {
        eprintln!("拒绝安装：目标文件名不是 zhuxia.exe（{}）", target.display());
        return Some(2);
    }
    let staged_ok = staged
        .canonicalize()
        .ok()
        .zip(zx_core::update::update_dir().canonicalize().ok())
        .map(|(s, u)| s.starts_with(&u))
        .unwrap_or(false);
    if !staged_ok {
        eprintln!("拒绝安装：新文件不在 update 目录下（{}）", staged.display());
        return Some(2);
    }
    Some(apply(&target, &staged))
}

/// 面板侧：复制自己当"安装器"，拉起后立刻返回（调用方随后必须退出）。
pub fn spawn_applier(target: &Path, staged: &Path) -> Result<(), String> {
    if !staged.is_file() {
        return Err("安装包还没准备好（找不到解压出的程序文件）".into());
    }
    if std::fs::metadata(staged).map(|m| m.len()).unwrap_or(0) < 1024 * 1024 {
        return Err("安装包异常偏小，已拒绝安装".into());
    }
    // 只认 `update/` 下的新文件：`--apply-update` 会把它当作"可执行的新版本"，
    // 不能接受任意路径（那条入口自己也会再查一次，这里提前拦是为了给出人话错误）。
    let upd_root = zx_core::update::update_dir();
    let inside = staged
        .canonicalize()
        .ok()
        .zip(upd_root.canonicalize().ok())
        .map(|(s, u)| s.starts_with(&u))
        .unwrap_or(false);
    if !inside {
        return Err("安装包不在更新目录里，已拒绝安装".into());
    }
    let dir = upd_root;
    std::fs::create_dir_all(&dir).map_err(|e| format!("建更新目录失败：{e}"))?;
    let me = std::env::current_exe().map_err(|e| format!("取当前程序路径失败：{e}"))?;
    let applier = dir.join(format!("applier-{}.exe", std::process::id()));
    std::fs::copy(&me, &applier).map_err(|e| format!("复制安装器失败：{e}"))?;

    Command::new(&applier)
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
    Ok(())
}

/// 更新目录以**目标程序**所在目录为准，不是安装器自己所在的目录。
///
/// 安装器副本就住在 `update/` 里，如果按 `run_dir()` 推，`update_dir()` 会变成
/// `update/update`——备份和 apply.log 全落到一个用户永远看不到的地方。
fn root_of(target: &Path) -> PathBuf {
    target
        .parent()
        .map(|p| p.join("update"))
        .unwrap_or_else(zx_core::update::update_dir)
}

fn apply(target: &Path, staged: &Path) -> i32 {
    let upd = root_of(target);
    log(&upd, &format!("开始安装：{} → {}", staged.display(), target.display()));
    if !staged.is_file() {
        log(&upd, "安装包不存在，放弃");
        return 2;
    }
    backup_old(&upd, target);

    // 1. 等目标文件可写（两个进程都退出后才可能成功）
    let deadline = Instant::now() + WAIT_UNLOCK;
    loop {
        match std::fs::rename(staged, target) {
            Ok(()) => {
                log(&upd, "已替换程序文件");
                break;
            }
            Err(e) => {
                if Instant::now() >= deadline {
                    log(
                        &upd,
                        &format!("等待替换超时（{e}）。驻匣可能还在运行，请手动重开后再试"),
                    );
                    return 3;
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

    // 3. 拉起新版本
    match Command::new(target).spawn() {
        Ok(child) => {
            log(&upd, &format!("已启动新版本 pid={}", child.id()));
            cleanup_in(&upd);
            0
        }
        Err(e) => {
            log(
                &upd,
                &format!("启动新版本失败：{e}。旧版本备份在 update/backup/"),
            );
            4
        }
    }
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
    if let Ok(rd) = std::fs::read_dir(&dir) {
        let mut olds: Vec<_> = rd
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".exe"))
            .filter_map(|e| e.metadata().ok().and_then(|m| m.modified().ok()).map(|t| (t, e.path())))
            .collect();
        olds.sort();
        // 新的在前，留两份
        while olds.len() > 2 {
            if let Some((_, p)) = olds.first() {
                let _ = std::fs::remove_file(p);
            }
            olds.remove(0);
        }
    }
}

/// 清理上一次安装留下的文件（新进程启动时调用）。
///
/// 安装器副本自己删不掉（正在运行），所以留到下一次启动再删——那时它早就退出了。
pub fn cleanup_stale() {
    cleanup_in(&zx_core::update::update_dir());
}

/// 同上，但显式指定更新目录（安装器进程里 `run_dir()` 是错的，见 [`root_of`]）。
fn cleanup_in(upd: &Path) {
    if let Ok(rd) = std::fs::read_dir(upd) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("applier-") && name.ends_with(".exe") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    // 安装完成后的 staging 只剩 zip；留着占地方，直接清掉
    let staging = upd.join("staging");
    if let Ok(rd) = std::fs::read_dir(&staging) {
        for e in rd.flatten() {
            let p = e.path();
            let is_zip = p
                .extension()
                .map(|x| x.eq_ignore_ascii_case("zip"))
                .unwrap_or(false);
            // 只删已经解压出 exe 的目录里的 zip：说明这次安装已经成功
            if is_zip && p.with_file_name("zhuxia.exe").is_file() {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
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
