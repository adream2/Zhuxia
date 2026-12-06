//! 热键探针：验证"清空 = 真的不注册"，以及注销之后按键确实回到系统手里。
//!
//! ```text
//! cargo run -p zx-core --example hotkey_probe
//! ```
//!
//! 背景：老版本把录屏入口写死成 `Ctrl+Shift+R`（浏览器的强制刷新），而且只有
//! "关闭整个录屏模块"这一条路，清空截图热键还会被 `FALLBACKS` 顶上。这个探针跑一遍
//! 中央热键管理器，把每条槽位的实际结果打出来：
//!
//! - 空串的槽位必须 `active=`（没注册），不能偷偷换成别的键；
//! - `enabled=false` 的槽位同样不注册；
//! - 故意写一个 `Ctrl+Shift+R` 时，`note` 会提示它撞了浏览器；
//! - 最后整组注销，再直接问系统要一次 `Ctrl+Shift+R`，能拿到说明真的释放了。
//!
//! 跑之前先确认驻匣没有在跑，否则它可能正占着某个热键，输出会多出"被占用"。

use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use zx_core::hotkey::{self, Slot};

fn main() {
    let slots = [
        Slot { id: 1, label: "截图", text: "Alt+A", enabled: true, fallbacks: &[] },
        Slot { id: 2, label: "录屏（热键留空）", text: "   ", enabled: true, fallbacks: &[] },
        Slot { id: 3, label: "录屏（模块关闭）", text: "Ctrl+Alt+R", enabled: false, fallbacks: &[] },
        Slot { id: 4, label: "故意撞浏览器", text: "Ctrl+Shift+R", enabled: true, fallbacks: &[] },
        Slot { id: 5, label: "探针占位键", text: "Ctrl+Alt+Shift+F12", enabled: true, fallbacks: &[] },
    ];
    println!("== 注册结果 ==");
    for st in hotkey::apply("probe", &slots) {
        println!(
            "{:<16} active={:<12} error={:<28} note={}",
            st.label,
            if st.active.is_empty() { "-" } else { &st.active },
            if st.error.is_empty() { "-" } else { &st.error },
            st.note,
        );
    }

    // 整组注销：之后 Ctrl+Shift+R 必须能被重新注册，否则就是"监听没释放"。
    hotkey::apply("probe", &[]);
    println!("\n== 注销后直接向系统要按键 ==");
    // 先拿探针自己刚放掉的组合（这个能证明注销真的生效，不受别的程序干扰）
    let own = unsafe {
        RegisterHotKey(None, 9, MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, 0x7B)
    };
    match own {
        Ok(()) => {
            println!("Ctrl+Alt+Shift+F12 拿到（说明之前的注册确实释放了）");
            unsafe { let _ = UnregisterHotKey(None, 9); }
        }
        Err(e) => println!("Ctrl+Alt+Shift+F12 拿不到：{e}（这说明注销没生效）"),
    }
    // 再问 Ctrl+Shift+R：如果驻匣（旧版写死它）还在跑，这里必然拿不到
    let r = unsafe { RegisterHotKey(None, 9, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, b'R' as u32) };
    match r {
        Ok(()) => {
            println!("Ctrl+Shift+R 拿到（当前没有程序占着它）");
            unsafe { let _ = UnregisterHotKey(None, 9); }
        }
        Err(e) => println!("Ctrl+Shift+R 拿不到：{e}"),
    }

    println!("\n== 中文提示表 ==");
    for k in ["Ctrl+Shift+R", "Alt+F", "Alt+V", "Ctrl+Alt+R", "Alt+Shift+V"] {
        println!("{k:<14} → {}", hotkey::conflict_hint(k).unwrap_or("没撞车"));
    }
}
