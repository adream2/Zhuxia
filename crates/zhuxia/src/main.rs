//! 驻匣（Zhuxia）宿主进程。
//!
//! 顺序：DPI → 配置 → 提权闸门 → 单实例 → 首次引导 → 模块启动 → 消息循环。
//! 模块表按"可扩展"的形状摆好：新模块只要在 `modules` 里登记，宿主不关心它内部
//! 怎么画、怎么采样。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]


mod modules;
mod ocr_ai;
mod panel;
mod updater;

fn main() {
    // 0. 先把"裸名 DLL 搜索"关掉。
    //
    // 必须在任何窗口/线程/DLL 加载之前：默认搜索顺序第一位是 exe 目录，而便携版通常
    // 解压在用户可写的目录。放一个 `uxtheme.dll` 进去，下次启动就是**以管理员加载它**。
    zx_core::win::harden_dll_search();

    // 自更新安装器：`--apply-update <目标exe> <新exe>`。
    // 必须放在**所有**分支之前——这是旧 exe 的副本，醒来只做一件事：
    // 等主进程松手、替换文件、拉起新版本，然后退出。
    if let Some(code) = updater::handle_cli(&std::env::args().collect::<Vec<_>>()) {
        std::process::exit(code);
    }

    // 设置面板：独立进程（关掉即退出，WebView2 的内存全部还给系统）
    if std::env::args().any(|a| a == "--settings") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        // `--settings <page>`：直达某个标签页（general / appearance / sampling / about）
        if let Some(i) = std::env::args().position(|a| a == "--settings") {
            if let Some(page) = std::env::args().nth(i + 1).filter(|p| !p.starts_with("--")) {
                std::env::set_var("ZHUXIA_SETTINGS_PAGE", page);
            }
        }
        panel::run();
        return;
    }

    // 图片转换：资源管理器右键 / 快捷方式调起的短命进程。
    // 必须放在提权闸门**之前**——给右键菜单配 UAC 弹窗等于废掉这个功能。
    // 常驻进程在跑时这里只负责把任务丢进管道然后退出，转换与提示都在常驻侧完成。
    if std::env::args().any(|a| a == "--img-convert" || a == "--imgconv-menu") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let args: Vec<String> = std::env::args().collect();
        if let Some(code) = imgconv::handle_cli(&args) {
            std::process::exit(code);
        }
    }

    // 图床：命令行上传 / 连接测试 / 离线自检。上传不需要管理员，放在提权闸门之前。
    if std::env::args().any(|a| {
        a == "--imgbed" || a == "--imgbed-test" || a == "--imgbed-selftest"
            || a == "--imgbed-token" || a == "--imgbed-token-clear"
            || a == "--imgbed-secret" || a == "--imgbed-dirs" || a == "--imgbed-ls"
            || a == "--imgbed-backends"
    }) {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let args: Vec<String> = std::env::args().collect();
        if let Some(code) = imgbed::handle_cli(&args) {
            std::process::exit(code);
        }
    }

    // OCR 翻译/AI 探活：排查"接口通不通"用，同样要在提权闸门之前——
    // 提权会把参数丢给子进程，子进程的输出不在当前控制台上。
    if std::env::args().any(|a| a == "--ocr-ai-probe") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let args: Vec<String> = std::env::args().collect();
        let i = args.iter().position(|a| a == "--ocr-ai-probe").unwrap_or(0);
        let kind = args.get(i + 1).cloned().unwrap_or_else(|| "translate".into());
        // 第三个参数可以给要翻的原文，不给自己用内置样本
        let sample = args.get(i + 2).cloned().unwrap_or_else(|| {
            if kind == "ai" {
                "这是一段测试文本，用来确认 AI 接口通不通。".into()
            } else {
                "Hello, world. This is a connectivity test.".into()
            }
        });
        // 第四个参数可以指定目标语言：--ocr-ai-probe translate "你好" en
        let to = args.get(i + 3).cloned().unwrap_or_else(|| "auto".into());
        let r: Result<(String, Option<String>), String> = if kind == "ai" {
            ocr_ai::polish(&sample).map(|t| (t, None))
        } else {
            ocr_ai::translate(&sample, &to)
        };
        match r {
            Ok((t, warn)) => {
                if let Some(w) = warn { println!("WARN: {w}"); }
                println!("OK: {t}")
            }
            Err(e) => {
                println!("FAIL: {e}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }

    // 图标提取：同样是右键/快捷方式调起的短命进程，也必须放在提权闸门之前。
    if std::env::args().any(|a| {
        a == "--appicon" || a == "--appicon-menu" || a == "--appicon-selftest"
    }) {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let args: Vec<String> = std::env::args().collect();
        if let Some(code) = appicon::handle_cli(&args) {
            std::process::exit(code);
        }
    }

    // 截图 UI 自检：只跑截图模块，建窗上屏 1.2 秒后自动关闭并退出。
    // 用来验证分层窗口的上屏链路（结果看 logs/ 里的 UpdateLayeredWindow 与"截图结束"）。
    if std::env::args().any(|a| a == "--capture-selftest-ui") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        capture::overlay::register();
        capture::pin::register();
        // 自检也要能看到图床按钮：宿主正常启动时由 modules::install 接线，
        // 这条路径不走模块装载，补一个空钩子（只影响自检进程）。
        capture::set_upload_hook(|| true, |_| {});
        // 允许外部覆盖（截图核对美化面板时要让覆盖层多留几秒）
        if std::env::var("ZHUXIA_CAPTURE_SELFTEST_UI").is_err() {
            std::env::set_var("ZHUXIA_CAPTURE_SELFTEST_UI", "1");
        }
        if !capture::overlay::begin() {
            std::process::exit(1);
        }
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1800));
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    tid,
                    windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        });
        zx_ui::window::run_loop();
        std::process::exit(0);
    }

    // OCR 模型管理（脚本友好，也方便排查网络问题）
    if std::env::args().any(|a| a == "--ocr-model-status") {
        zx_core::log::info(format!("{:?}", capture::ocr_model::status()));
        let st = capture::ocr_model::status();
        std::process::exit(if st.installed { 0 } else { 1 });
    }
    if std::env::args().any(|a| a == "--ocr-model-remove") {
        let _ = capture::ocr_model::remove();
        std::process::exit(0);
    }
    if let Some(i) = std::env::args().position(|a| a == "--ocr-model-import") {
        let dir = std::env::args().nth(i + 1).unwrap_or_default();
        let ok = capture::ocr_model::install_from_dir(std::path::Path::new(&dir));
        zx_core::log::info(format!("导入 OCR 模型：{ok:?}"));
        std::process::exit(if ok.is_ok() { 0 } else { 1 });
    }
    if let Some(i) = std::env::args().position(|a| a == "--ocr-model-download") {
        let src = std::env::args().nth(i + 1).unwrap_or_else(|| "auto".into());
        let (source, custom) = match src.as_str() {
            "hf" => (capture::ocr_model::Source::HuggingFace, String::new()),
            "mirror" => (capture::ocr_model::Source::HfMirror, String::new()),
            s if s.starts_with("http") => (capture::ocr_model::Source::Custom, s.to_string()),
            _ => (capture::ocr_model::Source::Auto, String::new()),
        };
        let ok = capture::ocr_model::download(source, &custom);
        zx_core::log::info(format!("下载 OCR 模型：{ok:?}"));
        std::process::exit(if ok.is_ok() { 0 } else { 1 });
    }

    // 更新链路自检：查 → 下载 → 校验 → 解压，产物只落在 update/staging/selftest，
    // **不安装、不退出常驻**。专门用来回答"源通不通、包对不对、校验过不过"。
    if std::env::args().any(|a| a == "--update-selftest") {
        let _ = zx_core::cfg::load();
        let rel = match zx_core::update::check() {
            Ok(r) => r,
            Err(e) => {
                println!("FAIL check: {e}");
                std::process::exit(1);
            }
        };
        println!("OK check: {}", rel.tag);
        let Some(asset) = zx_core::update::installer_asset(&rel).cloned() else {
            println!("FAIL asset: 该版本没有 win-x64 运行产物");
            std::process::exit(1);
        };
        println!("ASSET: {}（{} 字节）", asset.name, asset.size);
        let dir = zx_core::update::update_dir().join("staging").join("selftest");
        let _ = std::fs::remove_dir_all(&dir);
        let mut mark = 0u64;
        let dl = match zx_core::update::download(&asset, &dir, &mut |got, total| {
            if got / (4 * 1024 * 1024) != mark / (4 * 1024 * 1024) {
                mark = got;
                println!("  下载 {} / {}", got, total.map(|t| t.to_string()).unwrap_or_else(|| "?".into()));
            }
        }) {
            Ok(d) => d,
            Err(e) => {
                println!("FAIL download: {e}");
                std::process::exit(1);
            }
        };
        println!("OK download: {} 字节", dl.bytes);
        let mut failed = false;
        match zx_core::update::verify_checksum(&dl.zip, &asset.name, &rel) {
            Ok(()) => println!("OK verify: SHA256 一致"),
            Err(e) => {
                println!("FAIL verify: {e}");
                failed = true;
            }
        }
        if failed {
            println!("（校验未通过，按 fail-closed 策略不会解压/安装）");
            std::process::exit(1);
        }
        match zx_core::update::stage_installer(&dl.zip, &dir) {
            Ok(p) => println!("OK stage: {}", p.display()),
            Err(e) => {
                println!("FAIL stage: {e}");
                std::process::exit(1);
            }
        }
        std::process::exit(0);
    }

    // 更新检查的诊断口：不建窗、不写配置，打一行结果。
    if std::env::args().any(|a| a == "--check-update") {
        let _ = zx_core::cfg::load();
        match zx_core::update::check() {
            Ok(rel) => {
                println!(
                    "OK: {}（当前 {}，{}）",
                    rel.tag,
                    env!("CARGO_PKG_VERSION"),
                    if zx_core::update::is_newer(&rel.tag, env!("CARGO_PKG_VERSION")) {
                        "有新版本"
                    } else {
                        "已是最新"
                    }
                );
                match zx_core::update::installer_asset(&rel) {
                    Some(a) => println!("ASSET: {} ({} 字节)", a.name, a.size),
                    None => println!("ASSET: 缺失（该版本没有与 tag 对应的 win-x64 运行产物）"),
                }
                println!("PAGE: {}", zx_core::update::page_url(Some(&rel)));
                std::process::exit(0);
            }
            Err(e) => {
                println!("FAIL: {e}");
                std::process::exit(1);
            }
        }
    }

    // 手势诊断：把门控/配置/窗口状态一次打出来（不需要装钩子，也不改配置）
    if std::env::args().any(|a| a == "--gesture-doctor") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let report = gesture::doctor();
        println!("{report}");
        std::process::exit(0);
    }

    // 手势覆盖层自检：建全屏分层窗口，画一条折线 + 动作提示，2.5 秒后退出。
    // 不装钩子、不改配置——只验证「识别结果能画到屏幕上」这条链路。
    if std::env::args().any(|a| a == "--gesture-selftest") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        if !gesture::selftest() {
            zx_core::log::warn("手势自检失败：覆盖层没建起来");
            std::process::exit(1);
        }
        let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(2500));
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    tid,
                    windows::Win32::UI::WindowsAndMessaging::WM_QUIT,
                    windows::Win32::Foundation::WPARAM(0),
                    windows::Win32::Foundation::LPARAM(0),
                );
            }
        });
        zx_ui::window::run_loop();
        std::process::exit(0);
    }

    // 输入法提示探针：把当前前台窗口的输入法/锁定键状态打成一行，不改配置、不弹窗。
    // 排查「为什么不提示」时先看它——有输入法上下文才谈得上中/英。
    if std::env::args().any(|a| a == "--tip-probe") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        println!("{}", tip::probe());
        std::process::exit(0);
    }

    // 只跑输入法提示模块（调试"贴光标常驻"用）：不装其它模块、不提权，跑 N 秒退出。
    // 例：`zhuxia.exe --tip-run 60` 然后在记事本里打字，观察卡片是否跟着光标走。
    if let Some(i) = std::env::args().position(|a| a == "--tip-run") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let secs: u64 = std::env::args()
            .nth(i + 1)
            .and_then(|v| v.parse().ok())
            .unwrap_or(20);
        tip::start();
        std::thread::sleep(std::time::Duration::from_secs(secs));
        std::process::exit(0);
    }

    // 输入法提示自检：不依赖真实输入法，直接画一张样张（中 / 全角 / 中文标点 / 大写），
    // 2 秒后自动退出。验证「分层窗能上屏 + 内容能画出来」这条链路。
    if std::env::args().any(|a| a == "--tip-selftest") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        tip::start();
        std::thread::sleep(std::time::Duration::from_millis(250));
        if !tip::preview_sample() {
            zx_core::log::warn("输入法提示自检失败：提示窗没建起来");
            std::process::exit(1);
        }
        std::thread::sleep(std::time::Duration::from_millis(2200));
        std::process::exit(0);
    }

    // 截图自检：抓一帧 → 合成 → PNG 存盘，不弹窗口、不碰剪贴板。
    // 放在提权闸门之前：它只读屏幕，普通权限就够。
    if std::env::args().any(|a| a == "--capture-selftest") {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let ok = capture::selftest();
        std::process::exit(if ok { 0 } else { 1 });
    }

    // 录屏自检（都不需要弹窗口）：
    //   --record-selftest-compose  四种布局各出一张 PNG
    //   --record-selftest-gif      20 帧 → GIF，再读回来核对帧数/延迟
    //   --record-selftest-camera   枚举设备 + 抓一帧 PNG
    if let Some(which) = std::env::args().find(|a| a.starts_with("--record-selftest")) {
        zx_ui::window::init_dpi();
        let _ = zx_core::cfg::load();
        let ok = match which.as_str() {
            "--record-selftest-compose" => capture::record::selftest_compose(),
            "--record-selftest-gif" => capture::record::selftest_gif(),
            "--record-selftest-camera" => capture::record::selftest_camera(),
            "--record-selftest-e2e" => capture::record::selftest_e2e(),
            "--record-selftest-audio" => capture::record::selftest_audio(),
            // 不带后缀 = 全跑一遍（摄像头没有设备时不算失败）
            _ => {
                let a = capture::record::selftest_compose();
                let b = capture::record::selftest_gif();
                let _ = capture::record::selftest_camera();
                // 音频只是报告，不算失败条件：没有声卡/麦克风的机器也该能跑完
                let _ = capture::record::selftest_audio();
                a && b
            }
        };
        std::process::exit(if ok { 0 } else { 1 });
    }

    // 脚本/开发便利：`--quit` 让已在运行的实例退出。
    // 必须放在提权闸门**之前**——否则它会先把自己 runas 重启一遍，永远走不到这行。
    if std::env::args().any(|a| a == "--quit") {
        zx_ui::window::init_dpi();
        taskmon::runtime::broadcast_quit();
        zx_core::log::info("已广播退出请求");
        return;
    }

    zx_ui::window::init_dpi();
    let (cfg, fresh) = zx_core::cfg::load();
    zx_core::log::info(format!("启动 v{}（全新安装={fresh}）", env!("CARGO_PKG_VERSION")));
    // 目录可写 + 默认提权 = 同用户任何进程都能换掉本程序的文件。这条没法在代码里消掉，
    // 只能记一笔，并让设置面板把这个事实摆出来。
    if zx_core::win::run_dir_untrusted() {
        zx_core::log::warn("程序目录当前用户可写：同用户进程可替换 exe/settings.yaml/OCR 模型，建议移到 Program Files");
    }
    // 上一次自更新留下的安装器副本 / 安装包：那时它们被锁着删不掉，现在可以清了
    updater::cleanup_stale();
    zx_ui::window::set_apps_dark(!zx_core::win::apps_light());

    // ---- 1. 提权闸门 ----
    // 未提权时：从未同意过 → 问一次；同意过 → 直接 runas 重启自己。
    // 开发调试可用 ZHUXIA_NO_ELEVATE=1 跳过。
    let skip_elevate = std::env::var("ZHUXIA_NO_ELEVATE").ok().as_deref() == Some("1");
    if !zx_core::win::is_admin() && !skip_elevate {
        let consent = cfg.elevation_consent == Some(true);
        let allowed = consent || taskmon::dialogs::consent();
        if !allowed {
            zx_core::log::info("用户拒绝提权，退出");
            return;
        }
        if !consent {
            zx_core::cfg::update_cfg(|c| {
                c.elevation_consent = Some(true);
                // 让提升后的进程还能看到首次引导
                c.startup_guide_completed = Some(false);
            });
        }
        // 参数要带过去：UAC 重启丢参数会让 `--open-settings` 这类一次性命令失效
        let args: Vec<String> = std::env::args().skip(1).collect();
        if zx_core::win::relaunch_elevated(&args) {
            zx_core::log::info("已请求提权重启");
            return;
        }
        zx_core::log::warn("提权失败，继续以普通权限运行");
    }

    // ---- 2. 单实例 ----
    // 提权重启后的自己要多等一会儿：父进程可能还没退干净（见 runtime 里的注释）
    let after_elevate = std::env::args().any(|a| a == zx_core::win::AFTER_ELEVATE_ARG);
    if !taskmon::runtime::acquire_single_instance(after_elevate) {
        // 已经有一个在跑：带 --open-settings 就让它把设置面板叫出来，否则提示一下
        if std::env::args().any(|a| a == "--open-settings") {
            taskmon::runtime::signal_open_settings();
            taskmon::runtime::request_open_settings();
        } else {
            taskmon::runtime::signal_running_instance();
            taskmon::dialogs::already_running();
        }
        return;
    }

    // ---- 3. 首次启动引导 ----
    let cfg = zx_core::cfg::cfg();
    if fresh || cfg.startup_guide_completed != Some(true) {
        let pick = taskmon::dialogs::guide();
        // 第二步：要不要接管 Win+V。这属于改系统的默认行为，交给用户决定，
        // 不塞进默认值里（默认不接管，随时能在设置里改）。
        let takeover = taskmon::dialogs::guide_win_v();
        zx_core::cfg::update_cfg(|c| {
            c.floating_mode = Some(pick == 1);
            c.clipboard
                .get_or_insert_with(Default::default)
                .takeover_win_v = Some(takeover);
            c.startup_guide_completed = Some(true);
        });
    }

    // ---- 4. 启动模块 ----
    // 设置面板走 Tauri（按需创建）；起不来就回退到原生设置页
    taskmon::set_panel_opener(panel::open);
    taskmon::set_panel_page_opener(panel::open_page);
    taskmon::set_panel_closer(panel::close);
    // 托盘菜单的「截图 / 录屏」转给 capture（都走 trigger，投递到热键线程执行）
    taskmon::set_action_hook(|op| match op {
        "capture" => capture::trigger(),
        "record" => capture::trigger_record(),
        // 托盘开关：手势用运行期暂停（enabled 只在启动时读一次），回显独立切换。
        "toggle-gesture" => gesture::set_paused(!gesture::paused()),
        "toggle-keyecho" => gesture::set_key_echo_enabled(!gesture::key_echo_enabled()),
        // 输入法提示：独立小工具，写回配置后立即生效（不需要重启）。
        "toggle-tip" => tip::set_enabled(!tip::is_enabled()),
        // 图床是设置里的一页，不再是独立窗口：直接开设置并跳过去
        "imgbed" => { let _ = crate::panel::open_page("imgbed"); }
        "imgbed-clip" => imgbed::upload_clipboard(),
        // 开发者工具箱同样是设置里的一页（纯前端计算，没有常驻侧逻辑）
        "devtools" => { let _ = crate::panel::open_page("devtools"); }
        other => zx_core::log::warn(format!("未知的托盘动作：{other}")),
    });
    clipboard::set_settings_opener(|| {
        let _ = panel::open();
    });
    modules::install();
    // 托盘菜单要显示各模块的真实状态，但 taskmon 不直接依赖其它模块；
    // 由宿主提供一个只读探针（每次弹菜单现读，改完立即反映）。
    taskmon::set_tray_state(|| {
        let c = zx_core::cfg::cfg();
        let g = c.gesture();
        taskmon::TrayState {
            gesture_enabled: g.enabled,
            gesture_paused: g.paused,
            key_echo: g.key_echo.enabled,
            tip_enabled: c.tip().enabled,
            imgbed_enabled: c.imgbed().enabled,
            imgbed_configured: imgbed::configured(),
            capture_enabled: c.capture().enabled,
        }
    });
    taskmon::detail::register();
    taskmon::overlay::register();
    taskmon::app::start();
    // 命令行直达设置（也可作为快捷方式的参数）
    if std::env::args().any(|a| a == "--open-settings") {
        taskmon::app::open_settings();
    }
    // 命令行直达开发者工具箱（纯前端页，同样借设置面板的窗口）
    if std::env::args().any(|a| a == "--devtools") {
        let _ = panel::open_page("devtools");
    }
    // 命令行直达剪贴板面板（也可作为快捷方式的参数）
    if std::env::args().any(|a| a == "--clipboard") {
        clipboard::panel::show(true);
    }
    // 命令行直接截一张（也能放进快捷方式/计划任务）
    if std::env::args().any(|a| a == "--capture") {
        capture::trigger();
    }
    // 命令行直接进录屏（框选 → 开录）。必须投递到热键线程，否则会阻塞主消息循环。
    if std::env::args().any(|a| a == "--record") {
        capture::trigger_record();
    }
    // 命令行直达某个详情面板：--detail 0..4（0=CPU 1=内存 2=磁盘 3=GPU 4=网络）
    if let Some(i) = std::env::args().position(|a| a == "--detail") {
        if let Some(slot) = std::env::args().nth(i + 1).and_then(|v| v.parse::<i32>().ok()) {
            match taskmon::overlay::first_hwnd() {
                Some(h) => {
                    zx_core::log::info(format!("命令行 --detail {slot} → 覆盖层 {h:?}"));
                    taskmon::app::toggle_detail(slot, h);
                }
                None => zx_core::log::warn("命令行 --detail：还没有覆盖层窗口"),
            }
        }
    }

    // ---- 5. 消息循环 ----
    zx_ui::window::run_loop();
    zx_core::log::info("已退出");
}
