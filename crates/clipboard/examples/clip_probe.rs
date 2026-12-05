//! 剪贴板模块的离线探针（不启动宿主、不抢单实例）：
//!
//! ```text
//! cargo run -p clipboard --example clip_probe -- capture 20   # 监听 20 秒并打印记录
//! cargo run -p clipboard --example clip_probe -- shot out.png # 截一张主屏（验证界面）
//! cargo run -p clipboard --example clip_probe -- panel 30     # 直接打开面板并跑 30 秒消息循环
//! cargo run -p clipboard --example clip_probe -- winv         # 注入 Win+V 看面板是否出来
//! cargo run -p clipboard --example clip_probe -- winvclick    # Win+V 后真点一行（只看有没有 panic）
//! cargo run -p clipboard --example clip_probe -- winvpaste    # 端到端：点一行，读回目标输入框的内容
//! ```
//!
//! `winvpaste` 是唯一能证伪"点了没反应"的那条：它另起一个 `editwin` 进程当目标，
//! 造一条带标记的历史，注入 Win+V、真点第一行，最后把目标 EDIT 的内容读回来比对。
//! 只验"面板关了"是不够的——`paste_entry` 里前面几步都成功、光按键没送到，看起来一样。

unsafe extern "system" fn caret_target_proc(
    h: windows::Win32::Foundation::HWND,
    m: u32,
    w: windows::Win32::Foundation::WPARAM,
    l: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let r = DefWindowProcW(h, m, w, l);
    // 真实程序（记事本、各种编辑器）在重新激活时会把焦点还给上次编辑的控件；
    // 裸窗口不会，于是面板把前台还回来之后 Ctrl+V 落在 frame 上、什么都粘不进去。
    // 探针必须补上这一步，否则测的是探针的简陋而不是被测代码。
    if m == WM_ACTIVATE && (w.0 & 0xFFFF) != 0 {
        let edit = find_edit_child(h, 0);
        if !edit.is_invalid() {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(edit);
        }
    }
    r
}

/// 在窗口树里找第一个 `Edit` 子控件（跨进程用，只查类名不读文字）。
unsafe fn find_edit_child(
    parent: windows::Win32::Foundation::HWND,
    depth: usize,
) -> windows::Win32::Foundation::HWND {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::*;
    if depth > 4 || parent.is_invalid() {
        return HWND::default();
    }
    let mut child = GetWindow(parent, GW_CHILD).unwrap_or_default();
    while !child.is_invalid() {
        let mut c = [0u16; 64];
        let n = GetClassNameW(child, &mut c);
        if String::from_utf16_lossy(&c[..n as usize]) == "Edit" {
            return child;
        }
        let r = find_edit_child(child, depth + 1);
        if !r.is_invalid() {
            return r;
        }
        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
    }
    HWND::default()
}

/// 窗口类名（排查"最后前台是谁"用）。
unsafe fn class_of(h: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    if h.is_invalid() {
        return "<无效>".into();
    }
    let mut b = [0u16; 128];
    let n = GetClassNameW(h, &mut b);
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(String::as_str).unwrap_or("capture");
    zx_ui::window::init_dpi();
    let _ = zx_core::cfg::load();

    match mode {
        "shot" => {
            let path = args.get(2).cloned().unwrap_or_else(|| "shot.png".into());
            shot(&path);
        }
        "sendwinv" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
            };
            send(VK_LWIN.0, false);
            std::thread::sleep(std::time::Duration::from_millis(40));
            send(b'V' as u16, false);
            send(b'V' as u16, true);
            send(VK_LWIN.0, true);
            println!("sent win+v");
            std::thread::sleep(std::time::Duration::from_millis(800));
        }
        // 端到端验证「点条目有反应」：造一条带标记的历史 → Win+V 唤出 → 真点第一行
        // → 把目标输入框的内容读回来。粘贴链路上任何一环断了，读回来就是空串。
        "winvpaste" => {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            use windows::Win32::UI::WindowsAndMessaging::*;

            let marker = format!("ZXPASTE-{}", clipboard::model::now_ms());
            // 造历史：排序字段全填 now，保证它排在「最新」第一位。
            let seeded = {
                let now = clipboard::model::now_ms();
                let mut s = clipboard::store::store().lock().unwrap_or_else(|p| p.into_inner());
                s.add(clipboard::model::Entry {
                    kind: clipboard::model::Kind::Text,
                    content: marker.clone(),
                    preview: marker.clone(),
                    created_at: now,
                    last_used_at: now,
                    sort_at: now,
                    ..Default::default()
                })
            };
            println!("已造历史 id={seeded:?} marker={marker}");

            // 目标窗口放**另一个进程**：面板和它同线程时，`SetForegroundWindow` 只激活
            // 顶层窗、不会把焦点还给子控件，那样测出来的"粘不进去"是探针自己的问题。
            // 真实场景里目标一定是别的进程。
            let mut target_proc = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("editwin")
                .spawn()
                .expect("起不了目标进程");
            std::thread::sleep(std::time::Duration::from_millis(1200));

            // 退出前一律 kill + wait：只 kill 不 wait 会留僵尸进程，
            // clippy 的 `zombie_processes`（`--all-targets -D warnings` 会用上）也会拦。
            let (frame, edit) = unsafe {
                let cls: Vec<u16> = "ZXCaretTarget\0".encode_utf16().collect();
                let f = FindWindowW(windows::core::PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null())
                    .unwrap_or_default();
                if f.is_invalid() {
                    println!("目标进程没起来");
                    let _ = target_proc.kill();
                    let _ = target_proc.wait();
                    return;
                }
                (f, find_edit_child(f, 0))
            };
            if edit.is_invalid() {
                println!("目标输入框没找到");
                let _ = target_proc.kill();
                let _ = target_proc.wait();
                return;
            }
            println!("目标进程就绪 frame={:?} edit={:?}", frame.0, edit.0);

            // `auto` 对普通 EDIT 会选 Shift+Insert，而探针这个裸 EDIT 只认 Ctrl+V。
            // 不想为了探针的简陋去改被测代码，就把粘贴方式钉成 ctrl_v。
            zx_core::cfg::update_cfg(|s| {
                s.clipboard.get_or_insert_with(Default::default).paste_method = Some("ctrl_v".into());
            });

            // 真点一下目标输入框，并清空原有文字：模拟用户「光标在一个输入框里，按 Win+V」。
            unsafe {
                let mut r = windows::Win32::Foundation::RECT::default();
                let _ = GetWindowRect(edit, &mut r);
                let _ = SetCursorPos((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                for f in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 },
                        },
                    };
                    SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
                let key = |vk: u16, up: bool| {
                    let input = INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT {
                                wVk: VIRTUAL_KEY(vk),
                                wScan: 0,
                                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                };
                key(VK_CONTROL.0, false);
                key(b'A' as u16, false);
                key(b'A' as u16, true);
                key(VK_CONTROL.0, true);
                std::thread::sleep(std::time::Duration::from_millis(60));
                key(VK_DELETE.0, false);
                key(VK_DELETE.0, true);
                std::thread::sleep(std::time::Duration::from_millis(120));
                println!("前台={:?}（目标={:?}）", GetForegroundWindow().0, frame.0);
            }

            clipboard::panel::init();
            clipboard::winv::set_enabled(true);
            std::thread::sleep(std::time::Duration::from_millis(400));

            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
            };
            send(VK_LWIN.0, false);
            std::thread::sleep(std::time::Duration::from_millis(30));
            send(b'V' as u16, false);
            send(b'V' as u16, true);
            send(VK_LWIN.0, true);

            // 后台线程：1.2s 后真点第一行（BODY_Y 118 + ROW_H 54 / 2 = 145 DIP）。
            std::thread::spawn(move || {
                use windows::Win32::Foundation::POINT as P;
                use windows::Win32::Graphics::Gdi::ClientToScreen;
                use windows::Win32::UI::Input::KeyboardAndMouse::*;
                use windows::Win32::UI::WindowsAndMessaging::*;
                // 先盯 1.2 秒：面板到底什么时候可见、前台是谁、点击点上压着什么。
                let mut h = windows::Win32::Foundation::HWND::default();
                for i in 0..8 {
                    std::thread::sleep(std::time::Duration::from_millis(150));
                    h = unsafe { FindWindowW(windows::core::w!("ZhuxiaClipboardPanel"), None) }
                        .unwrap_or_default();
                    if h.is_invalid() {
                        println!("[{i}] 面板不存在");
                        continue;
                    }
                    let vis = unsafe { IsWindowVisible(h).as_bool() };
                    let fg = unsafe { GetForegroundWindow() };
                    let mut probe_pt = P { x: 250, y: 145 };
                    unsafe { let _ = ClientToScreen(h, &mut probe_pt); }
                    let under = unsafe { WindowFromPoint(probe_pt) };
                    println!(
                        "[{i}] visible={vis} fg={:?}({:?}) 点上={:?}",
                        fg.0,
                        unsafe { class_of(fg) },
                        unsafe { class_of(under) }
                    );
                }
                let h = h;
                if h.is_invalid() {
                    println!("点之前面板就不在");
                    return;
                }
                let mut pt = P { x: 250, y: 145 };
                unsafe { let _ = ClientToScreen(h, &mut pt); }
                let mut r = windows::Win32::Foundation::RECT::default();
                unsafe { let _ = GetWindowRect(h, &mut r); }
                let under = unsafe { WindowFromPoint(pt) };
                println!(
                    "面板 rect {},{} {}x{}；点击点 {},{} 上是 {:?}",
                    r.left, r.top, r.right - r.left, r.bottom - r.top,
                    pt.x, pt.y, unsafe { class_of(under) }
                );
                unsafe { let _ = SetCursorPos(pt.x, pt.y); }
                std::thread::sleep(std::time::Duration::from_millis(120));
                for f in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 },
                        },
                    };
                    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                println!("已点击第一行 {},{}", pt.x, pt.y);
            });

            unsafe {
                let end = std::time::Instant::now() + std::time::Duration::from_millis(4000);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }

            let got = unsafe {
                // 跨进程读 EDIT 只能用 WM_GETTEXT（`GetWindowTextW` 对别的进程的
                // 子控件一律返回空串）。
                let mut buf = [0u16; 512];
                let r = SendMessageW(edit, 0x000D /* WM_GETTEXT */, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize));
                let n = (r.0 as usize).min(buf.len());
                String::from_utf16_lossy(&buf[..n]).trim().to_string()
            };
            let panel_up = unsafe {
                let h = FindWindowW(windows::core::w!("ZhuxiaClipboardPanel"), None).unwrap_or_default();
                !h.is_invalid() && IsWindowVisible(h).as_bool()
            };
            // 系统剪贴板里有没有那条内容：有 = `paste_entry` 走完了，缺的只是敲键；
            // 没有 = 点下去根本没进粘贴流程。
            let on_clip = clipboard::win_clip::read_text().unwrap_or_default();
            let fg = unsafe { GetForegroundWindow() };
            println!("目标输入框 = {got:?}");
            println!("面板还开着 = {panel_up}");
            println!("系统剪贴板 = {:?}", on_clip.trim());
            println!("当前前台 = {:?}（目标={:?}）", fg.0, frame.0);
            println!("当前前台类名 = {:?} 标题={:?}", unsafe { class_of(fg) }, unsafe {
                let mut b = [0u16; 64];
                let n = GetWindowTextW(fg, &mut b);
                String::from_utf16_lossy(&b[..n as usize])
            });
            // 分工定位：写剪贴板这一步本身通不通？
            if let Some(id) = seeded {
                let e = clipboard::store::store()
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(id);
                match e {
                    Some(e) => println!("write_entry 自检 = {}", clipboard::paste::write_entry(&e, false)),
                    None => println!("write_entry 自检 = 记录不在库里"),
                }
                let n = clipboard::store::store().lock().unwrap_or_else(|p| p.into_inner()).len();
                println!("库内条数 = {n}，点的那条 id={id}");
                let direct = clipboard::paste::paste_entry(id, false, false, None);
                println!("直接调用 paste_entry = {direct}");
                println!("直接调用后剪贴板 = {:?}", clipboard::win_clip::read_text().unwrap_or_default());
            }
            println!("{}", if got.contains(&marker) { "PASS：点条目粘出来了" } else { "FAIL：没有粘出来" });
            // 收拾现场：关掉目标进程，把探针造的那条删掉，别留在探针自己的历史里。
            let _ = target_proc.kill();
            let _ = target_proc.wait();
            if let Some(id) = seeded {
                let mut s = clipboard::store::store().lock().unwrap_or_else(|p| p.into_inner());
                s.delete(id);
            }
        }
        // Win+V 唤出 → 在同一进程里点一下第二条：验证"唤出后还能操作"。
        // 一条龙做完，避免两个进程之间面板位置/时序对不上。
        "winvclick" => {
            use windows::Win32::Foundation::POINT as P;
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            use windows::Win32::UI::WindowsAndMessaging::*;
            clipboard::panel::init();
            clipboard::winv::set_enabled(true);
            std::thread::sleep(std::time::Duration::from_millis(400));
            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
            };
            send(VK_LWIN.0, false);
            std::thread::sleep(std::time::Duration::from_millis(30));
            send(b'V' as u16, false);
            send(b'V' as u16, true);
            send(VK_LWIN.0, true);
            // 后台线程到点点一下第二行（DPI 96 下 y = 118 + 54*1.5 = 199）
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(1200));
                let h = unsafe { FindWindowW(windows::core::w!("ZhuxiaClipboardPanel"), None) }
                    .unwrap_or_default();
                if h.is_invalid() {
                    println!("点之前面板就不在");
                    return;
                }
                let mut pt = P { x: 250, y: 199 };
                unsafe { let _ = ClientToScreen(h, &mut pt); }
                unsafe { let _ = SetCursorPos(pt.x, pt.y); }
                std::thread::sleep(std::time::Duration::from_millis(120));
                for f in [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP] {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 },
                        },
                    };
                    unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                println!("已点击 {},{}", pt.x, pt.y);
            });
            // 主线程泵消息：面板的输入全在这条消息循环里处理
            unsafe {
                let end = std::time::Instant::now() + std::time::Duration::from_millis(3000);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            }
            println!("点完之后 panel visible={}", clipboard::panel::is_visible());
        }
        "winv" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetClassNameW, FindWindowW};
            use windows::Win32::UI::WindowsAndMessaging::*;
            clipboard::panel::init();
            clipboard::winv::set_enabled(true);
            std::thread::sleep(std::time::Duration::from_millis(400));
            println!("hook active={}", clipboard::winv::active());
            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                let n = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
                if n == 0 {
                    println!("SendInput failed err={:?}", unsafe { windows::Win32::Foundation::GetLastError() });
                }
            };
            send(VK_LWIN.0, false);
            std::thread::sleep(std::time::Duration::from_millis(30));
            send(b'V' as u16, false);
            send(b'V' as u16, true);
            send(VK_LWIN.0, true);
            // 面板由调度窗口的消息驱动，探针这里得自己泵一会儿消息
            unsafe {
                let end = std::time::Instant::now() + std::time::Duration::from_millis(900);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            }
            println!("panel visible={}", clipboard::panel::is_visible());
            unsafe {
                let fg = GetForegroundWindow();
                let mut cls = [0u16; 128];
                let n = GetClassNameW(fg, &mut cls);
                println!("foreground class={:?}", String::from_utf16_lossy(&cls[..n as usize]));
                for name in ["XamlExplorerHostIslandWindow", "Windows.UI.Core.CoreWindow", "Shell_TrayWnd"] {
                    let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
                    let h = FindWindowW(windows::core::PCWSTR(w.as_ptr()), windows::core::PCWSTR::null());
                    println!("{name} -> {:?}", h.map(|h| !h.is_invalid()));
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(15));
        }
        "altc" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
            };
            send(VK_MENU.0, false);
            std::thread::sleep(std::time::Duration::from_millis(30));
            send(b'C' as u16, false);
            send(b'C' as u16, true);
            send(VK_MENU.0, true);
            println!("sent alt+c");
        }
        "editwin" => {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::Graphics::Gdi::CreateSolidBrush;
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::*;
            unsafe {
                let hinst = GetModuleHandleW(None).unwrap();
                let cls: Vec<u16> = "ZXCaretTarget\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(caret_target_proc),
                    hInstance: hinst.into(),
                    lpszClassName: windows::core::PCWSTR(cls.as_ptr()),
                    hbrBackground: CreateSolidBrush(windows::Win32::Foundation::COLORREF(0x00FFFFFF)),
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
                let h = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    windows::core::PCWSTR(cls.as_ptr()),
                    windows::core::w!("caret target"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    120, 120, 520, 150,
                    HWND::default(), HMENU::default(), hinst, None,
                ).unwrap();
                let edit = CreateWindowExW(
                    WS_EX_CLIENTEDGE,
                    windows::core::w!("EDIT"),
                    windows::core::w!("hello caret target text"),
                    WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0080) | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    14, 14, 470, 28,
                    h, HMENU(std::ptr::dangling_mut()), hinst, None,
                ).unwrap();
                let _ = ShowWindow(h, SW_SHOW);
                let _ = SetWindowPos(h, HWND_TOPMOST, 120, 120, 520, 150, SWP_SHOWWINDOW);
                let _ = SetForegroundWindow(h);
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(edit);
                SendMessageW(edit, 0x00B1, WPARAM(4), LPARAM(4));
                println!("editwin ready");
                let end = std::time::Instant::now() + std::time::Duration::from_secs(90);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
        "carettarget" => {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            use windows::Win32::UI::WindowsAndMessaging::*;
            let cls: Vec<u16> = "ZXCaretTarget\0".encode_utf16().collect();
            unsafe {
                let Ok(found) = FindWindowW(windows::core::PCWSTR(cls.as_ptr()), windows::core::PCWSTR::null()) else {
                    println!("target not found");
                    return;
                };
                unsafe fn find_edit(parent: HWND, depth: usize) -> HWND {
                    if depth > 4 || parent.is_invalid() { return HWND::default(); }
                    let mut child = GetWindow(parent, GW_CHILD).unwrap_or_default();
                    while !child.is_invalid() {
                        let mut c = [0u16; 64];
                        let n = GetClassNameW(child, &mut c);
                        if String::from_utf16_lossy(&c[..n as usize]) == "Edit" { return child; }
                        let r = find_edit(child, depth + 1);
                        if !r.is_invalid() { return r; }
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                    HWND::default()
                }
                let edit = find_edit(found, 0);
                if edit.is_invalid() { println!("edit not found"); return; }
                // 用真实鼠标点击把焦点交给目标编辑框（跨进程 SetFocus 不可靠）
                {
                    use windows::Win32::UI::Input::KeyboardAndMouse::*;
                    let mut r = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(edit, &mut r);
                    let _ = SetCursorPos((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                    let mk = |flags: MOUSE_EVENT_FLAGS| INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                dx: 0,
                                dy: 0,
                                mouseData: 0,
                                dwFlags: flags,
                                time: 0,
                                dwExtraInfo: 0,
                            },
                        },
                    };
                    let events = [mk(MOUSEEVENTF_LEFTDOWN), mk(MOUSEEVENTF_LEFTUP)];
                    SendInput(&events, std::mem::size_of::<INPUT>() as i32);
                }
                std::thread::sleep(std::time::Duration::from_millis(400));
                SendMessageW(edit, 0x00B1, WPARAM(6), LPARAM(6));
                let mut pid = 0u32;
                let tid = GetWindowThreadProcessId(found, Some(&mut pid));
                {
                    let mut er = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(edit, &mut er);
                    let mut cur = windows::Win32::Foundation::POINT::default();
                    let _ = GetCursorPos(&mut cur);
                    println!("edit rect {},{} {}x{}, cursor {},{}", er.left, er.top, er.right-er.left, er.bottom-er.top, cur.x, cur.y);
                    let fg = GetForegroundWindow();
                    let mut t = [0u16; 128];
                    let n = GetWindowTextW(fg, &mut t);
                    println!("foreground is target: {} title={:?}", fg == found, String::from_utf16_lossy(&t[..n as usize]));
                }
                let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                if GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndCaret.is_invalid() {
                    let mut a = windows::Win32::Foundation::POINT { x: gti.rcCaret.left, y: gti.rcCaret.top };
                    let mut b = windows::Win32::Foundation::POINT { x: gti.rcCaret.left, y: gti.rcCaret.bottom };
                    let _ = ClientToScreen(gti.hwndCaret, &mut a);
                    let _ = ClientToScreen(gti.hwndCaret, &mut b);
                    println!("caret {},{},{},{}", a.x, a.y, b.x, b.y);
                } else {
                    println!("no caret");
                }
                clipboard::panel::init();
                clipboard::panel::show(true);
                let end = std::time::Instant::now() + std::time::Duration::from_millis(900);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    let mut r = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(h, &mut r);
                    println!("panel rect {},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top);
                }
                std::thread::sleep(std::time::Duration::from_secs(12));
            }
        }
        "caret" => {
            use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::*;
            use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            let _ = std::process::Command::new("notepad.exe").spawn();
            std::thread::sleep(std::time::Duration::from_millis(3000));
            unsafe {
                let mut found = HWND::default();
                for cls in ["Notepad", "ApplicationFrameWindow"] {
                    let c: Vec<u16> = cls.encode_utf16().chain(std::iter::once(0)).collect();
                    if let Ok(h) = FindWindowW(windows::core::PCWSTR(c.as_ptr()), windows::core::PCWSTR::null()) {
                        found = h;
                        break;
                    }
                }
                if found.is_invalid() {
                    println!("notepad not found");
                    return;
                }
                let _ = SetForegroundWindow(found);
                std::thread::sleep(std::time::Duration::from_millis(400));
                unsafe fn find_edit(parent: HWND, depth: usize) -> HWND {
                    if depth > 5 || parent.is_invalid() {
                        return HWND::default();
                    }
                    let mut child = GetWindow(parent, GW_CHILD).unwrap_or_default();
                    while !child.is_invalid() {
                        let mut cls = [0u16; 64];
                        let n = GetClassNameW(child, &mut cls);
                        let c = String::from_utf16_lossy(&cls[..n as usize]);
                        if matches!(c.as_str(), "RichEditD2DPT" | "Edit" | "RICHEDIT50W" | "RichEdit20W") {
                            return child;
                        }
                        let r = find_edit(child, depth + 1);
                        if !r.is_invalid() {
                            return r;
                        }
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                    HWND::default()
                }
                let edit = find_edit(found, 0);
                if edit.is_invalid() {
                    println!("edit not found in {:?}", found.0);
                    return;
                }
                // 跨线程 SetFocus 要先 attach 目标线程的输入队列
                let mut npid = 0u32;
                let ntid = GetWindowThreadProcessId(found, Some(&mut npid));
                let self_tid = windows::Win32::System::Threading::GetCurrentThreadId();
                let attached = windows::Win32::System::Threading::AttachThreadInput(self_tid, ntid, true).as_bool();
                let _ = SetFocus(edit);
                SendMessageW(edit, 0x00B1, WPARAM(5), LPARAM(5));
                std::thread::sleep(std::time::Duration::from_millis(300));
                {
                    let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                    if GetGUIThreadInfo(ntid, &mut gti).is_ok() && !gti.hwndCaret.is_invalid() {
                        let mut a = windows::Win32::Foundation::POINT { x: gti.rcCaret.left, y: gti.rcCaret.top };
                        let mut b = windows::Win32::Foundation::POINT { x: gti.rcCaret.left, y: gti.rcCaret.bottom };
                        let _ = ClientToScreen(gti.hwndCaret, &mut a);
                        let _ = ClientToScreen(gti.hwndCaret, &mut b);
                        println!("caret before show: ({},{})..({},{})", a.x, a.y, b.x, b.y);
                    } else {
                        println!("no caret before show");
                    }
                    println!("fg is notepad: {}", GetForegroundWindow() == found);
                }
                if attached {
                    let _ = windows::Win32::System::Threading::AttachThreadInput(self_tid, ntid, false);
                }
                clipboard::panel::init();
                clipboard::panel::show(true);
                // 泵一会儿消息，让面板画出来
                let end = std::time::Instant::now() + std::time::Duration::from_millis(900);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                // 插入符屏幕坐标（独立算一遍方便对照）
                let mut pid = 0u32;
                let tid = GetWindowThreadProcessId(found, Some(&mut pid));
                let mut gti = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
                if GetGUIThreadInfo(tid, &mut gti).is_ok() && !gti.hwndCaret.is_invalid() {
                    let mut pt = windows::Win32::Foundation::POINT { x: gti.rcCaret.left, y: gti.rcCaret.bottom };
                    let _ = ClientToScreen(gti.hwndCaret, &mut pt);
                    println!("caret screen {},{},{}x{}", pt.x, pt.y, gti.rcCaret.right - gti.rcCaret.left, gti.rcCaret.bottom - gti.rcCaret.top);
                } else {
                    println!("no caret info");
                }
                let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    let mut r = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(h, &mut r);
                    println!("panel rect {},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top);
                }
                std::thread::sleep(std::time::Duration::from_secs(12));
            }
        }
        "inspect" => {
            let path = args.get(2).cloned().unwrap_or_default();
            match std::fs::read(&path) {
                Ok(bytes) => {
                    println!("len={} magic={}", bytes.len(), clipboard::secure::is_protected(&bytes));
                    match clipboard::secure::unprotect(&bytes) {
                        Some(plain) => {
                            println!("plain len={} head={:?}", plain.len(), String::from_utf8_lossy(&plain[..plain.len().min(120)]));
                            if let Some(out) = args.get(3) {
                                let _ = std::fs::write(out, &plain);
                                println!("written to {out}");
                            }
                        }
                        None => println!("decrypt failed"),
                    }
                }
                Err(e) => println!("read error: {e}"),
            }
        }
        "dirstats" => {
            let dir = std::path::PathBuf::from(
                args.get(2).cloned().unwrap_or_else(|| "target/debug/examples/clipboard".into()),
            );
            let st = clipboard::store::read_disk_stats(&dir);
            println!(
                "total={} pinned={} secret={} images={} files={} sensitive={} bytes={}",
                st.total, st.pinned, st.secret, st.images, st.files, st.sensitive, st.bytes
            );
        }
        "rect" => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let h = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr()));
                if let Ok(h) = h {
                    let mut r = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(h, &mut r);
                    println!("rect {},{} {}x{}", r.left, r.top, r.right - r.left, r.bottom - r.top);
                    let mut cr = windows::Win32::Foundation::RECT::default();
                    let _ = GetClientRect(h, &mut cr);
                    println!("client {}x{}", cr.right, cr.bottom);
                } else {
                    println!("not found");
                }
            }
        }
        "seed" => {
            let mut st = clipboard::store::store().lock().unwrap();
            let now = clipboard::model::now_ms();
            let mk = |kind, content: &str, html: Option<&str>, src: &str, ago: i64| {
                let mut e = clipboard::model::Entry {
                    kind,
                    content: content.to_string(),
                    html: html.map(|h| h.to_string()),
                    source_app: src.to_string(),
                    created_at: now - ago,
                    sort_at: now - ago,
                    ..Default::default()
                };
                e.preview = clipboard::rules::build_preview(kind, content, html);
                e.hash = clipboard::rules::text_hash(content);
                e
            };
            st.add(mk(clipboard::model::Kind::Text, "这是一条很长的文本，用来检查换行与详情页的排版。The quick brown fox jumps over the lazy dog. 0123456789 中文混排 ABC def。再补一段让预览进入第二行。", None, "WeChat", 30_000));
            st.add(mk(clipboard::model::Kind::Url, "https://github.com/example/repo", None, "Chrome", 120_000));
            st.add(mk(clipboard::model::Kind::Code, "fn main() {
    println!(\"hello\");
}", None, "Code", 300_000));
            st.add(mk(clipboard::model::Kind::RichText, "加粗的富文本内容", Some("<p><b>加粗的</b>富文本内容</p>"), "Word", 600_000));
            // 图片走附件：现在附件是 DPAPI 密文，正好验证解密显示/粘贴。
            let png = std::fs::read("assets/icons/png/zhuxia-128.png").unwrap_or_default();
            if let Some(path) = st.save_attachment(&png, "png") {
                let mut img = mk(clipboard::model::Kind::Image, &path, None, "Snipping Tool", 900_000);
                img.ext = Some("png".into());
                st.add(img);
            }
            st.add(mk(clipboard::model::Kind::File, "C:/Windows/notepad.exe
C:/Windows/explorer.exe", None, "Explorer", 1_200_000));
            // 密钥样例：只有 content 是「会粘贴」的东西，标题/描述只是元数据。
            let mut k = mk(clipboard::model::Kind::Text, "ghp_SECRET_ABC123456789xyz", None, "1Password", 1_500_000);
            let kid = st.add(k).unwrap();
            st.set_secret(kid, true, "GitHub Token");
            st.set_note(kid, "工作账号，2027-01 过期；只给 CI 用");
            k = mk(clipboard::model::Kind::Text, "P@ssw0rd!2026", None, "KeePass", 1_800_000);
            let kid2 = st.add(k).unwrap();
            st.set_secret(kid2, true, "内网 VPN 账号");
            println!("seeded -> {}", st.len());
        }
        "paste" => {
            let id: i64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(1);
            let entry = clipboard::store::store().lock().unwrap().get(id).expect("entry");
            println!("write={}", clipboard::paste::write_entry(&entry, false));
            println!("text={:?}", clipboard::win_clip::read_text().map(|t| t.chars().take(40).collect::<String>()));
            println!("html={:?}", clipboard::win_clip::read_html().map(|t| t.chars().take(40).collect::<String>()));
            println!("native={:?}", clipboard::win_clip::read_native_image().map(|(b, e, _)| (b.len(), e)));
            println!("files={:?}", clipboard::win_clip::read_files());
        }
        "text" => {
            let txt = args.get(2).cloned().unwrap_or_else(|| "hello".into());
            println!("write={}", clipboard::win_clip::write_text(&[], &txt));
            println!("read={:?}", clipboard::win_clip::read_text());
        }
        "image" => {
            let path = args.get(2).cloned().unwrap_or_default();
            println!("write={}", clipboard::win_clip::write_image_file(&path));
            println!("native={:?}", clipboard::win_clip::read_native_image().map(|(b, e, _)| (b.len(), e)));
        }
        // `mclick <x> <y>`：真点一下（SendInput，走系统的命中测试与焦点流程）。
        // 旧的 `click` 是 SendMessage 伪造消息，绕过了命中测试，测不出"点不动"。
        "mclick" => {
            use windows::Win32::Foundation::POINT as P;
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            use windows::Win32::UI::WindowsAndMessaging::*;
            let x: i32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(120);
            let y: i32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(200);
            let h = unsafe { FindWindowW(windows::core::w!("ZhuxiaClipboardPanel"), None) }
                .unwrap_or_default();
            if h.is_invalid() {
                println!("面板没开");
                return;
            }
            let mut pt = P { x, y };
            unsafe {
                let _ = ClientToScreen(h, &mut pt);
                let _ = SetCursorPos(pt.x, pt.y);
                // 修饰键状态：Ctrl+点击 是"多选"，Win 还按着会让粘贴变成 Win+Ctrl+V。
                // 这两件事在"点了没反应"的现象里最难查，先打出来。
                use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
                let st = |vk: i32| if GetAsyncKeyState(vk) < 0 { "按下" } else { "-" };
                println!(
                    "修饰键：ctrl={} alt={} shift={} lwin={} rwin={}",
                    st(0x11), st(0x12), st(0x10), st(0x5B), st(0x5C)
                );
                std::thread::sleep(std::time::Duration::from_millis(120));
                let flags = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP];
                for f in flags {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx: 0, dy: 0, mouseData: 0, dwFlags: f, time: 0, dwExtraInfo: 0 } },
                    };
                    SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                    std::thread::sleep(std::time::Duration::from_millis(60));
                }
                println!("clicked {},{}(screen {},{}）", x, y, pt.x, pt.y);
            }
            std::thread::sleep(std::time::Duration::from_millis(600));
        }
        "hover" => {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::*;
            let x: i32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(120);
            let y: i32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(160);
            let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    let mut r = windows::Win32::Foundation::RECT::default();
                    let _ = GetWindowRect(h, &mut r);
                    let _ = SetCursorPos(r.left + x, r.top + y);
                    let lp = LPARAM(((y as isize) << 16) | (x as isize & 0xFFFF));
                    let _ = SendMessageW(h, WM_MOUSEMOVE, WPARAM(0), lp);
                    println!("hover at {},{}", r.left + x, r.top + y);
                } else {
                    println!("panel not found");
                }
            }
        }
        "click" => {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::*;
            let x: i32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(120);
            let y: i32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(160);
            let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    let lp = LPARAM(((y as isize) << 16) | (x as isize & 0xFFFF));
                    let _ = SendMessageW(h, WM_LBUTTONDOWN, WPARAM(1), lp);
                    let _ = SendMessageW(h, WM_LBUTTONUP, WPARAM(0), lp);
                    println!("click {x},{y}");
                }
            }
        }
        "ctrlkey" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let vk: u16 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(b'N' as u16);
            let mk = |vk: u16, up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(vk),
                        wScan: 0,
                        dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            unsafe {
                SendInput(&[mk(VK_CONTROL.0, false)], std::mem::size_of::<INPUT>() as i32);
                std::thread::sleep(std::time::Duration::from_millis(30));
                SendInput(&[mk(vk, false), mk(vk, true)], std::mem::size_of::<INPUT>() as i32);
                std::thread::sleep(std::time::Duration::from_millis(30));
                SendInput(&[mk(VK_CONTROL.0, true)], std::mem::size_of::<INPUT>() as i32);
            }
            println!("sent ctrl+{vk:#x}");
        }
        "formdump" => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let title = args.get(2).cloned().unwrap_or_else(|| "密钥信息".into());
            let tw: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(tw.as_ptr())) {
                    let mut child = GetWindow(h, GW_CHILD).unwrap_or_default();
                    let mut i = 0usize;
                    while !child.is_invalid() {
                        let mut cls = [0u16; 32];
                        let n = GetClassNameW(child, &mut cls);
                        if String::from_utf16_lossy(&cls[..n as usize]) == "Edit" {
                            let len = GetWindowTextLengthW(child);
                            let mut buf = vec![0u16; len as usize + 1];
                            let n = GetWindowTextW(child, &mut buf);
                            println!("edit{i} = {:?}", String::from_utf16_lossy(&buf[..n as usize]));
                            i += 1;
                        }
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                } else {
                    println!("dialog not found");
                }
            }
        }
        "formset" => {
            // 只填字段，不按确定（复现“填完标题点描述”的问题）
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::*;
            let title = args.get(2).cloned().unwrap_or_else(|| "密钥信息".into());
            let text = args.get(3).cloned().unwrap_or_default();
            let tw: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(tw.as_ptr())) {
                    let mut child = GetWindow(h, GW_CHILD).unwrap_or_default();
                    let mut i = 0usize;
                    while !child.is_invalid() {
                        let mut cls = [0u16; 32];
                        let n = GetClassNameW(child, &mut cls);
                        if String::from_utf16_lossy(&cls[..n as usize]) == "Edit" && i == 0 {
                            let w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                            SendMessageW(child, WM_SETTEXT, WPARAM(0), LPARAM(w.as_ptr() as isize));
                            i += 1;
                        }
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                    println!("filled title only");
                } else {
                    println!("dialog not found");
                }
            }
        }
        "formclick" => {
            // 真鼠标点第 n 个 EDIT（0 起），用来看“点描述”会不会让程序退出
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            use windows::Win32::UI::WindowsAndMessaging::*;
            let index: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
            let title = args.get(2).cloned().unwrap_or_else(|| "密钥信息".into());
            let tw: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(tw.as_ptr())) {
                    let mut child: HWND = GetWindow(h, GW_CHILD).unwrap_or_default();
                    let mut edits = Vec::new();
                    while !child.is_invalid() {
                        let mut cls = [0u16; 32];
                        let n = GetClassNameW(child, &mut cls);
                        if String::from_utf16_lossy(&cls[..n as usize]) == "Edit" {
                            edits.push(child);
                        }
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                    if let Some(edit) = edits.get(index) {
                        let mut r = windows::Win32::Foundation::RECT::default();
                        let _ = GetWindowRect(*edit, &mut r);
                        let _ = SetCursorPos((r.left + r.right) / 2, (r.top + r.bottom) / 2);
                        let mk = |flags: MOUSE_EVENT_FLAGS| INPUT {
                            r#type: INPUT_MOUSE,
                            Anonymous: INPUT_0 {
                                mi: MOUSEINPUT {
                                    dx: 0,
                                    dy: 0,
                                    mouseData: 0,
                                    dwFlags: flags,
                                    time: 0,
                                    dwExtraInfo: 0,
                                },
                            },
                        };
                        let events = [mk(MOUSEEVENTF_LEFTDOWN), mk(MOUSEEVENTF_LEFTUP)];
                        SendInput(&events, std::mem::size_of::<INPUT>() as i32);
                        println!("clicked edit {} at {},{}", index, (r.left + r.right) / 2, (r.top + r.bottom) / 2);
                    } else {
                        println!("edit {} not found (only {})", index, edits.len());
                    }
                } else {
                    println!("dialog not found");
                }
            }
        }
        "fillform" => {
            use windows::Win32::Foundation::{LPARAM, WPARAM};
            use windows::Win32::UI::WindowsAndMessaging::*;
            let title = args.get(2).cloned().unwrap_or_else(|| "备注".into());
            let text = args.get(3).cloned().unwrap_or_default();
            let tw: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(tw.as_ptr())) {
                    // 按顺序给每个 EDIT 子窗口填一个值
                    let mut values = vec![text.clone()];
                    values.extend(args.iter().skip(4).cloned());
                    let mut child = GetWindow(h, GW_CHILD).unwrap_or_default();
                    let mut i = 0usize;
                    while !child.is_invalid() {
                        let mut cls = [0u16; 32];
                        let n = GetClassNameW(child, &mut cls);
                        if String::from_utf16_lossy(&cls[..n as usize]) == "Edit" {
                            let v = values.get(i).cloned().unwrap_or_default();
                            let w: Vec<u16> = v.encode_utf16().chain(std::iter::once(0)).collect();
                            SendMessageW(child, WM_SETTEXT, WPARAM(0), LPARAM(w.as_ptr() as isize));
                            i += 1;
                        }
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                    SendMessageW(h, WM_COMMAND, WPARAM(102), LPARAM(0));
                    println!("filled {i} field(s) and confirmed");
                } else {
                    println!("dialog not found");
                }
            }
        }
        "sendvk" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let vk: u16 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0x0D);
            let mk = |up: bool| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(vk),
                        wScan: 0,
                        dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            unsafe { SendInput(&[mk(false), mk(true)], std::mem::size_of::<INPUT>() as i32) };
            println!("sent vk {vk:#x}");
        }
        "ctrlk" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
            };
            send(VK_CONTROL.0, false);
            std::thread::sleep(std::time::Duration::from_millis(40));
            send(b'K' as u16, false);
            send(b'K' as u16, true);
            send(VK_CONTROL.0, true);
            println!("sent ctrl+k");
        }
        "typename" => {
            // 往当前前台窗口逐字符发送（用于表单对话框）
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let text = args.get(2).cloned().unwrap_or_default();
            for ch in text.chars() {
                let vk = match ch {
                    'a'..='z' => ch.to_ascii_uppercase() as u16,
                    'A'..='Z' => ch as u16,
                    '0'..='9' => ch as u16,
                    ' ' => VK_SPACE.0,
                    '-' => VK_OEM_MINUS.0,
                    _ => continue,
                };
                let shift = ch.is_ascii_uppercase();
                let mk = |vk: u16, up: bool| INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe {
                    if shift {
                        SendInput(&[mk(VK_SHIFT.0, false)], std::mem::size_of::<INPUT>() as i32);
                    }
                    SendInput(&[mk(vk, false), mk(vk, true)], std::mem::size_of::<INPUT>() as i32);
                    if shift {
                        SendInput(&[mk(VK_SHIFT.0, true)], std::mem::size_of::<INPUT>() as i32);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            println!("typed");
        }
        "key" => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let vk: u16 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0x28);
            let times: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(1);
            let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    for _ in 0..times {
                        let r = SendMessageW(h, WM_KEYDOWN, windows::Win32::Foundation::WPARAM(vk as usize), windows::Win32::Foundation::LPARAM(0));
                        println!("key ret={:?}", r.0);
                        std::thread::sleep(std::time::Duration::from_millis(30));
                    }
                }
            }
            println!("sent {times} x {vk}");
        }
        "type" => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let text = args.get(2).cloned().unwrap_or_else(|| "test".into());
            let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    if let Ok(edit) = GetWindow(h, GW_CHILD) {
                        let mut w: Vec<u16> = text.encode_utf16().collect();
                        w.push(0);
                        SendMessageW(
                            edit,
                            WM_SETTEXT,
                            windows::Win32::Foundation::WPARAM(0),
                            windows::Win32::Foundation::LPARAM(w.as_ptr() as isize),
                        );
                        println!("set text ok");
                    }
                }
            }
        }
        "dump" => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let title: Vec<u16> = "驻匣 · 剪贴板".encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), windows::core::PCWSTR(title.as_ptr())) {
                    println!("panel visible={} enabled={}", IsWindowVisible(h).as_bool(), IsWindowVisible(h).as_bool());
                    let mut child = GetWindow(h, GW_CHILD).unwrap_or_default();
                    loop {
                        if child.is_invalid() { break; }
                        let mut r = windows::Win32::Foundation::RECT::default();
                        let _ = GetWindowRect(child, &mut r);
                        let mut cls = [0u16; 64];
                        let n = GetClassNameW(child, &mut cls);
                        println!("child {:?} visible={} rect={}x{}", String::from_utf16_lossy(&cls[..n as usize]), IsWindowVisible(child).as_bool(), r.right-r.left, r.bottom-r.top);
                        child = GetWindow(child, GW_HWNDNEXT).unwrap_or_default();
                    }
                }
            }
        }
        "panel2" => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            clipboard::panel::init();
            clipboard::panel::show(true);
            let pump = |ms: u64| unsafe {
                let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
                let mut msg = MSG::default();
                while std::time::Instant::now() < end {
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
            };
            pump(400);
            clipboard::panel::hide();
            pump(300);
            // 第二次 show：走 show_now 复用分支（占位提示不能被全选）
            clipboard::panel::show(true);
            pump(400);
            println!("panel2 ready");
            std::thread::sleep(std::time::Duration::from_secs(10));
        }
        "panel" => {
            let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(20);
            clipboard::start();
            clipboard::panel::show(true);
            let hwnd = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(secs));
                // 到点自己退出
                std::process::exit(0);
            });
            let _ = hwnd;
            zx_ui::window::run_loop();
        }
        // 拿历史里最新一条图片走一遍「另存为」的落盘路径（不弹对话框）。
        // 验证的是真实附件：盘上是 DPAPI 密文，存出来必须是能打开的明文。
        "saveimg" => {
            let out_dir = args
                .get(2)
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("zx-saveimg"));
            let _ = std::fs::create_dir_all(&out_dir);
            let q = clipboard::store::Query {
                filter: Some(clipboard::store::Filter::Images),
                ..Default::default()
            };
            let img = {
                let s = clipboard::store::store().lock().unwrap();
                s.list(&q).into_iter().next()
            };
            let Some(e) = img else {
                println!("历史里没有图片");
                return;
            };
            println!(
                "#{} content={} ext={:?} 盘上密文={}",
                e.id,
                e.content,
                e.ext,
                clipboard::store::Store::attachment_is_protected(&e.content)
            );
            let target = out_dir.join(clipboard::save::default_name(&e));
            match clipboard::save::save_as(&e, &target) {
                Ok(p) => {
                    let n = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    let head = clipboard::save::sniff_ext(&std::fs::read(&p).unwrap_or_default());
                    println!("已保存 {}（{n} 字节，嗅探={head:?}）", p.display());
                }
                Err(msg) => println!("保存失败：{msg}"),
            }
        }
        // 对着面板第 N 行发一次右键，把菜单拍下来（验证菜单项与置灰状态）。
        // 用法：先把 `panel` 模式跑起来，再 `rclick out.png [row]`。
        "rclick" => {
            use windows::Win32::Foundation::{POINT as P, LPARAM, WPARAM};
            use windows::Win32::Graphics::Gdi::ClientToScreen;
            use windows::Win32::UI::HiDpi::GetDpiForWindow;
            use windows::Win32::UI::WindowsAndMessaging::*;
            let out = args.get(2).cloned().unwrap_or_else(|| "menu.png".into());
            let row: i32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let h = unsafe { FindWindowW(windows::core::w!("ZhuxiaClipboardPanel"), None) }
                .unwrap_or_default();
            if h.is_invalid() {
                println!("面板没开");
                return;
            }
            let scale = unsafe { GetDpiForWindow(h) } as f32 / 96.0;
            // 与 panel.rs 的 DIP 常量对齐：PAD=12、BODY_Y=118、ROW_H=54
            let cx = (12.0 + 120.0) * scale;
            let cy = (118.0 + 54.0 * (row as f32 + 0.5)) * scale;
            let mut pt = P { x: cx as i32, y: cy as i32 };
            unsafe {
                // TrackPopupMenu 要求窗口在前台，否则菜单刚开就被当成"点在外面"关掉。
                let _ = SetForegroundWindow(h);
                let _ = ClientToScreen(h, &mut pt);
                let _ = SetCursorPos(pt.x, pt.y);
                std::thread::sleep(std::time::Duration::from_millis(250));
                // 面板是从 GetCursorPos 取菜单位置的，所以光标必须先挪过去。
                let lp = ((cy as i32) << 16) | (cx as i32 & 0xFFFF);
                let _ = PostMessageW(h, WM_RBUTTONUP, WPARAM(0), LPARAM(lp as isize));
            }
            std::thread::sleep(std::time::Duration::from_millis(800));
            shot(&out);
            println!("已拍 {out}（row={row}）");
            // 菜单是模态的，退出前把它取消掉，否则面板线程卡在 TrackPopupMenu 里。
            unsafe {
                let menu = FindWindowW(windows::core::w!("#32768"), None).unwrap_or_default();
                if !menu.is_invalid() {
                    let _ = PostMessageW(menu, WM_KEYDOWN, WPARAM(0x1B), LPARAM(0));
                }
            }
        }
        // `key alt+c` / `key down` / `key enter` —— 真的用 SendInput 敲键盘，
        // 等价于用户手动按。用来测「面板唤出来之后还能不能操作」。
        "sendkey" => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let combo = args.get(2).cloned().unwrap_or_default().to_ascii_lowercase();
            let mut parts: Vec<&str> = combo.split('+').filter(|s| !s.is_empty()).collect();
            let main = parts.pop().unwrap_or("");
            let mut mods: Vec<u16> = Vec::new();
            for m in parts {
                match m {
                    "alt" => mods.push(VK_MENU.0),
                    "ctrl" => mods.push(VK_CONTROL.0),
                    "shift" => mods.push(VK_SHIFT.0),
                    "win" => mods.push(VK_LWIN.0),
                    _ => {}
                }
            }
            let vk: u16 = match main {
                "down" => VK_DOWN.0,
                "up" => VK_UP.0,
                "enter" => VK_RETURN.0,
                "esc" => VK_ESCAPE.0,
                "tab" => VK_TAB.0,
                "del" => VK_DELETE.0,
                "space" => VK_SPACE.0,
                s if s.chars().count() == 1 => s.to_ascii_uppercase().as_bytes()[0] as u16,
                _ => {
                    println!("不认识的键：{main}");
                    return;
                }
            };
            let send = |vk: u16, up: bool| {
                let input = INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: 0,
                            dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                };
                unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
            };
            for m in &mods {
                send(*m, false);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            send(vk, false);
            send(vk, true);
            for m in mods.iter().rev() {
                send(*m, true);
            }
            println!("sent {combo}");
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        _ => {
            let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(15);
            clipboard::start();
            std::thread::sleep(std::time::Duration::from_secs(secs));
            let s = clipboard::store::store().lock().unwrap();
            let list = s.list(&clipboard::store::Query::default());
            println!("共 {} 条", list.len());
            for e in list.iter().take(10) {
                println!("#{} [{:?}] {} ← {}", e.id, e.kind, e.preview, e.source_app);
            }
        }
    }
}

fn shot(path: &str) {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    use windows::Win32::Graphics::GdiPlus::*;
    zx_ui::painter::init_gdiplus();
    unsafe {
        let screen = GetDC(None);
        let w = GetSystemMetrics(SM_CXSCREEN);
        let h = GetSystemMetrics(SM_CYSCREEN);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bmp);
        let _ = BitBlt(mem, 0, 0, w, h, screen, 0, 0, SRCCOPY);
        let mut img: *mut GpBitmap = std::ptr::null_mut();
        GdipCreateBitmapFromHBITMAP(bmp, HPALETTE::default(), &mut img);
        let mut num = 0u32;
        let mut size = 0u32;
        GdipGetImageEncodersSize(&mut num, &mut size);
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let enc = buf.as_mut_ptr() as *mut ImageCodecInfo;
        GdipGetImageEncoders(num, size, enc);
        let mut clsid = None;
        for i in 0..num as usize {
            let info = &*enc.add(i);
            let mut len = 0usize;
            if info.MimeType.is_null() {
                continue;
            }
            while *info.MimeType.0.add(len) != 0 {
                len += 1;
            }
            let mime = String::from_utf16_lossy(std::slice::from_raw_parts(info.MimeType.0, len));
            if mime == "image/png" {
                clsid = Some(info.Clsid);
            }
        }
        if let Some(clsid) = clsid {
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            let st = GdipSaveImageToFile(img as *mut GpImage, windows::core::PCWSTR(wide.as_ptr()), &clsid, std::ptr::null());
            println!("save status {}", st.0);
        }
        GdipDisposeImage(img as *mut GpImage);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
    }
}
