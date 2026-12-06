//! 全局热键的**唯一**管理入口：解析、注册、禁用、冲突检查、注销、状态发布。
//!
//! 语法是 `修饰键+修饰键+主键`（`Ctrl`/`Alt`/`Shift`/`Win`，主键可以是字母、数字、
//! `F1`–`F24` 或功能键名）。没有修饰键的裸键**不给注册**——那会把整台机器的输入抢走。
//!
//! 几条硬规则，改这里之前先读：
//!
//! 1. **空串 = 关闭**。用户把热键清空就是"我不要这个快捷键"，绝不能再拿默认值或
//!    `FALLBACKS` 顶上——以前截图模块就是这么干的，清空后反而绑了 `Ctrl+Alt+A`。
//! 2. **注册前先 `UnregisterHotKey`**。`RegisterHotKey` 对同一个 id 重复调用会失败，
//!    配置变更必须"先解后绑"，否则改一次热键就永远报"被占用"。
//! 3. **一个组合键只属于一个功能**。`CLAIMS` 记录本进程内已经占用的组合键，
//!    跨模块重复时直接报"与「X」重复"，而不是让 Win32 甩一个 `ERROR_HOTKEY_ALREADY_REGISTERED`。
//! 4. **状态对外发布**。设置面板是独立进程，只认 `<exe>/hotkeys.<模块>.json`；
//!    热键线程把每次注册结果写进去，面板读它显示"实际生效 / 失败原因"。
//! 5. **注册线程必须自己收消息**。`RegisterHotKey(None, …)` 绑的是调用线程，
//!    热键消息只会进那条线程的消息队列——`apply` 必须在宿主的热键线程里调。
//!
//! 模块只负责"配置 → 槽位"和"id → 动作"，其余逻辑都在这份文件里。

use std::sync::Mutex;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

/// `Ctrl+Alt+1` → (MOD_CONTROL|MOD_ALT, VK_1)。解析失败返回 None。
pub fn parse(text: &str) -> Option<(HOT_KEY_MODIFIERS, u16)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let mut mods = HOT_KEY_MODIFIERS(0);
    let mut key = None;
    for part in text.split('+') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" | "meta" => mods |= MOD_WIN,
            other => key = vk_of(other),
        }
    }
    let vk = key?;
    if mods.0 == 0 {
        return None;
    }
    Some((mods, vk))
}

/// 单个键名 → 虚拟键码。允许裸键解析（界面回显用），注册前由 `parse` 把关。
pub fn vk_of(k: &str) -> Option<u16> {
    let upper = k.to_ascii_uppercase();
    if upper.len() == 1 {
        let c = upper.chars().next()?;
        if c.is_ascii_alphanumeric() {
            return Some(c as u16);
        }
    }
    if let Some(rest) = upper.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u16>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n);
            }
        }
    }
    Some(match upper.as_str() {
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "SPACE" => 0x20,
        "ENTER" | "RETURN" => 0x0D,
        "TAB" => 0x09,
        "ESC" | "ESCAPE" => 0x1B,
        "BACKSPACE" => 0x08,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        "`" | "BACKQUOTE" => 0xC0,
        _ => return None,
    })
}

/// 规范化成 `Ctrl+Alt+Shift+Win+键` 的固定写法，用来比较"是不是同一个组合键"。
///
/// 用户可能写 `alt + ctrl + a` 或 `Control+Shift+A`，比较时必须归一。
pub fn normalize(text: &str) -> String {
    let Some((mods, vk)) = parse(text) else {
        return text.trim().to_ascii_uppercase();
    };
    let mut out = String::new();
    if mods.contains(MOD_CONTROL) {
        out.push_str("Ctrl+");
    }
    if mods.contains(MOD_ALT) {
        out.push_str("Alt+");
    }
    if mods.contains(MOD_SHIFT) {
        out.push_str("Shift+");
    }
    if mods.contains(MOD_WIN) {
        out.push_str("Win+");
    }
    out.push_str(&vk_name(vk));
    out
}

fn vk_name(vk: u16) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk as u32).unwrap_or('?').to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x2D => "Insert".into(),
        0x2E => "Delete".into(),
        0x24 => "Home".into(),
        0x23 => "End".into(),
        0x21 => "PageUp".into(),
        0x22 => "PageDown".into(),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x1B => "Esc".into(),
        0x08 => "Backspace".into(),
        0x26 => "Up".into(),
        0x28 => "Down".into(),
        0x25 => "Left".into(),
        0x27 => "Right".into(),
        0xC0 => "`".into(),
        other => format!("VK{other:02X}"),
    }
}

/// 已知会撞车的组合键：注册前提醒，别等用户发现 Chrome 刷新不了才来查。
///
/// 表里只放**确定被系统或主流浏览器/常用软件占用**的组合，别把"可能"也写进来——
/// 满屏警告等于没有警告。
pub fn conflict_hint(text: &str) -> Option<&'static str> {
    let n = normalize(text);
    Some(match n.as_str() {
        "Ctrl+Shift+R" => "浏览器和多数编辑器的「强制刷新」，Chrome/Edge/Firefox 都占用",
        "Ctrl+R" | "Ctrl+F5" => "浏览器的刷新键",
        "Ctrl+W" => "浏览器关闭标签页",
        "Ctrl+T" | "Ctrl+Shift+T" => "浏览器新建/恢复标签页",
        "Ctrl+N" | "Ctrl+Shift+N" => "浏览器新建窗口/无痕窗口",
        "Ctrl+L" | "Alt+D" => "浏览器地址栏",
        "Ctrl+Shift+V" | "Ctrl+Alt+V" => "浏览器/Office 的「无格式粘贴」",
        "Ctrl+Shift+S" => "浏览器与多数编辑器的「另存为」",
        "Ctrl+S" => "保存",
        "Ctrl+P" => "打印",
        "Ctrl+F" => "页内查找",
        "Alt+F" | "Alt+E" => "Chrome/Edge/Firefox 的菜单栏",
        "Alt+V" => "Firefox 的「查看」菜单",
        "Alt+A" | "Ctrl+Alt+A" => "微信/QQ 的截图热键",
        "Win+V" => "Windows 剪贴板历史",
        "Win+Shift+S" => "Windows 截图工具",
        "Ctrl+Shift+A" => "Firefox 的附加组件页",
        "Ctrl+Shift+I" | "Ctrl+Shift+J" => "浏览器开发者工具",
        _ => return None,
    })
}

/// 一条要注册的热键。
pub struct Slot<'a> {
    /// 线程内唯一的 id（`WM_HOTKEY` 的 wParam），由模块自己分配。
    pub id: i32,
    /// 出错时给用户看的功能名：「截图」「录屏」「顺序粘贴」。
    pub label: &'a str,
    /// 配置原文。**空串 = 关闭**，不会再退回默认值。
    pub text: &'a str,
    /// 功能本身是否启用。false 时不注册（模块关掉了，热键留着只会误导）。
    pub enabled: bool,
    /// 首选被别的程序占用时依次尝试。不想换键就传空。
    ///
    /// 只在"格式合法但注册失败"时使用；格式错误或用户主动清空绝不走这里。
    pub fallbacks: &'a [&'a str],
}

/// 一条热键的最终结果。
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Status {
    pub id: i32,
    pub label: String,
    /// 用户配置的值（规范化后）。
    pub wanted: String,
    /// 实际生效的值；空 = 没注册。
    pub active: String,
    /// 失败原因；空 = 正常。
    pub error: String,
    /// 注册成功但需要提醒的事（撞了浏览器快捷键 / 临时换了键）。
    pub note: String,
    /// `true` = **用户主动关掉的**（模块禁用 / 热键留空），不是错误。
    ///
    /// 界面据此区分灰字和红字：把"功能已关闭"画成红色警告，用户会以为出故障了。
    /// 旧版状态文件没有这个字段，`serde(default)` 兜住（读旧文件时按失败处理，安全侧）。
    #[serde(default)]
    pub off: bool,
}

impl Status {
    fn new(slot: &Slot) -> Self {
        Status {
            id: slot.id,
            label: slot.label.to_string(),
            wanted: normalize(slot.text),
            ..Default::default()
        }
    }

    /// 主动关闭：界面显示成中性的"已关闭"，不报警。
    fn closed(label: &str, id: i32, wanted: &str, reason: &str) -> Self {
        Status { off: true, ..Status::failed(label, id, wanted, reason) }
    }

    /// 真失败（格式不合法 / 组合键重复 / 被别的程序占用）。
    fn failed(label: &str, id: i32, wanted: &str, reason: &str) -> Self {
        Status {
            id,
            label: label.to_string(),
            wanted: normalize(wanted),
            error: reason.to_string(),
            ..Default::default()
        }
    }
}

/// 本进程内已经占用的组合键。跨模块重复必须在这里拦住。
struct Claim {
    module: &'static str,
    id: i32,
    text: String,
    label: String,
}

static CLAIMS: Mutex<Vec<Claim>> = Mutex::new(Vec::new());

/// 谁已经占了这个组合键。
///
/// 排除"自己这个槽位"：整组重注册前已经 `retain` 掉了本模块的旧记录，但同一模块里
/// **两个槽位写同一个组合**也算重复——以前按模块名过滤，这种情况漏判，最后靠
/// Win32 报 `ERROR_HOTKEY_ALREADY_REGISTERED`，文案变成"可能被其它程序占用"，
/// 用户永远查不出原因（其实是自己在同一个页面里填重了）。
fn taken_by(claims: &[Claim], module: &str, id: i32, text: &str) -> Option<(String, String)> {
    claims
        .iter()
        .find(|c| !(c.module == module && c.id == id) && c.text == text)
        .map(|c| (c.module.to_string(), c.label.clone()))
}

/// 注册一组热键（注册到当前线程）。
pub fn apply(module: &'static str, slots: &[Slot]) -> Vec<Status> {
    apply_on(module, None, slots)
}

/// 注册一组热键到指定窗口（输入法提示这类挂在窗口上的热键用）。
///
/// `hwnd = None` 表示绑定当前线程。**调用点必须在收 `WM_HOTKEY` 的那条线程上**。
pub fn apply_on(module: &'static str, hwnd: Option<HWND>, slots: &[Slot]) -> Vec<Status> {
    // windows crate 的 `Param<HWND>` 不收 `Option`：null 句柄就是"绑当前线程"。
    let hwnd = hwnd.unwrap_or(HWND(std::ptr::null_mut()));
    let mut claims = CLAIMS.lock().unwrap_or_else(|p| p.into_inner());
    // 整模块重注册：先把它上次占的 id 全部解绑——**包括这次没再出现的**。
    // 少了这步，模块清空热键后旧绑定会一直挂着（探针里就是这么发现漏注销的）。
    let stale: Vec<i32> = claims
        .iter()
        .filter(|c| c.module == module)
        .map(|c| c.id)
        .collect();
    for id in stale {
        unsafe {
            let _ = UnregisterHotKey(hwnd, id);
        }
    }
    claims.retain(|c| c.module != module);

    let mut out = Vec::with_capacity(slots.len());
    for slot in slots {
        unsafe {
            let _ = UnregisterHotKey(hwnd, slot.id);
        }
        let wanted = slot.text.trim();
        if !slot.enabled {
            out.push(Status::closed(slot.label, slot.id, wanted, "功能已关闭"));
            continue;
        }
        if wanted.is_empty() {
            out.push(Status::closed(slot.label, slot.id, "", "热键已关闭（留空）"));
            continue;
        }
        let Some((mods, vk)) = parse(wanted) else {
            out.push(Status::failed(
                slot.label,
                slot.id,
                wanted,
                &format!("「{wanted}」格式不合法，需要至少一个修饰键"),
            ));
            continue;
        };
        let key = normalize(wanted);
        if let Some((_m, label)) = taken_by(&claims, module, slot.id, &key) {
            out.push(Status::failed(
                slot.label,
                slot.id,
                wanted,
                &format!("与「{label}」的 {key} 重复"),
            ));
            continue;
        }
        match unsafe { RegisterHotKey(hwnd, slot.id, mods | MOD_NOREPEAT, vk as u32) } {
            Ok(()) => {
                claims.push(Claim {
                    module,
                    id: slot.id,
                    text: key.clone(),
                    label: slot.label.to_string(),
                });
                let mut st = Status::new(slot);
                st.active = wanted.to_string();
                st.note = conflict_hint(wanted).unwrap_or("").to_string();
                out.push(st);
            }
            Err(e) => {
                // 首选被占：按配置里的候选依次试，试到就明确告诉用户换了键，
                // 绝不静默——否则用户按原热键没反应会以为功能坏了。
                let mut done = false;
                for cand in slot.fallbacks {
                    let cand = cand.trim();
                    if cand.is_empty() || normalize(cand) == key {
                        continue;
                    }
                    let Some((m2, v2)) = parse(cand) else { continue };
                    if taken_by(&claims, module, slot.id, &normalize(cand)).is_some() {
                        continue;
                    }
                    if unsafe { RegisterHotKey(hwnd, slot.id, m2 | MOD_NOREPEAT, v2 as u32) }.is_ok() {
                        claims.push(Claim {
                            module,
                            id: slot.id,
                            text: normalize(cand),
                            label: slot.label.to_string(),
                        });
                        let mut st = Status::new(slot);
                        st.active = cand.to_string();
                        st.note = format!("{wanted} 被占用，已临时改用 {cand}（可在设置里改）");
                        out.push(st);
                        done = true;
                        break;
                    }
                }
                if !done {
                    out.push(Status::failed(
                        slot.label,
                        slot.id,
                        wanted,
                        &format!("{wanted} 注册失败，可能被其它程序占用（{e}）"),
                    ));
                }
            }
        }
    }
    out
}

/// 热键状态文件：`<exe>/hotkeys.<模块>.json`。
///
/// 设置面板是独立进程，只能靠文件拿"实际生效的值"。JSON 而不是 key=value：
/// 错误信息里带冒号、括号、中文标点，用 `=` 分隔迟早被解析错。
pub fn status_path(module: &str) -> std::path::PathBuf {
    crate::cfg::run_dir().join(format!("hotkeys.{module}.json"))
}

pub fn publish(module: &str, rows: &[Status]) {
    let Ok(text) = serde_json::to_string_pretty(rows) else { return };
    let path = status_path(module);
    // 先写临时文件再改名：面板是另一个进程，边写边读会读到半截 JSON，
    // `read` 那里只能退化成空数组，界面就会闪一下"未注册"。
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, text).is_err() || std::fs::rename(&tmp, &path).is_err() {
        // exe 目录不可写（塞进 Program Files 又没提权）时只能放弃，但必须留痕：
        // 否则面板永远显示"等待常驻进程注册"，谁也查不出是权限问题。
        let _ = std::fs::remove_file(&tmp);
        crate::log::warn(format!("热键状态写不进去：{}", path.display()));
    }
}

/// 删掉本模块的状态文件。
///
/// 模块禁用时压根走不到 `apply`（`start()` 直接 return），旧文件就一直留着上次的
/// "已生效：Alt+C"，面板照着它显示——用户按下热键没反应，跟没修一样。所以禁用
/// 分支必须显式清掉，让"没有文件"如实表示"没有状态"。
pub fn clear(module: &str) {
    let _ = std::fs::remove_file(status_path(module));
}

pub fn read(module: &str) -> Vec<Status> {
    let Ok(text) = std::fs::read_to_string(status_path(module)) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// 按 id 取状态；面板拼视图用。
pub fn find(rows: &[Status], id: i32) -> Option<&Status> {
    rows.iter().find(|s| s.id == id)
}

/// 给日志用的一行摘要。
pub fn summary(rows: &[Status]) -> String {
    rows.iter()
        .map(|s| {
            if !s.active.is_empty() {
                if s.note.is_empty() {
                    format!("{}={}", s.label, s.active)
                } else {
                    format!("{}={}（{}）", s.label, s.active, s.note)
                }
            } else {
                format!("{}=关（{}）", s.label, s.error)
            }
        })
        .collect::<Vec<_>>()
        .join("；")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 当前环境能不能注册全局热键。
    ///
    /// GitHub Actions 的 Windows runner、沙箱、服务会话里 `RegisterHotKey` 可能直接
    /// 失败——那是"这里测不了"，不是代码坏了。这种情况打印原因后跳过，别让发版卡在
    /// 一个和代码无关的环境问题上；本地真桌面一定走真注册路径。
    fn can_register_hotkeys() -> bool {
        let Some(vk) = vk_of("F7") else { return false };
        let ok = unsafe {
            RegisterHotKey(None, 9299, MOD_CONTROL | MOD_ALT | MOD_SHIFT, vk as u32)
        }
        .is_ok();
        if ok {
            unsafe {
                let _ = UnregisterHotKey(None, 9299);
            }
        }
        ok
    }

    #[test]
    fn parses_combinations() {
        assert_eq!(parse("Alt+C").map(|(m, v)| (m.0, v)), Some((1, b'C' as u16)));
        assert_eq!(parse("Ctrl+Shift+V").map(|(m, v)| (m.0, v)), Some((2 | 4, b'V' as u16)));
        assert_eq!(parse("Ctrl+Alt+1").map(|(m, v)| (m.0, v)), Some((1 | 2, b'1' as u16)));
        assert!(parse("").is_none());
        assert!(parse("F5").is_none());
        assert!(parse("Ctrl+Alt+F5").is_some());
    }

    #[test]
    fn normalize_is_order_insensitive() {
        assert_eq!(normalize("shift+ctrl+r"), "Ctrl+Shift+R");
        assert_eq!(normalize(" Control + ALT + f5 "), "Ctrl+Alt+F5");
        assert_eq!(normalize(""), "");
        // 解析不了的原样大写返回，至少能比较"两个都写错了的值是否相同"
        assert_eq!(normalize("banana"), "BANANA");
    }

    #[test]
    fn conflict_table_matches_known_browser_keys() {
        assert!(conflict_hint("Ctrl+Shift+R").is_some());
        assert!(conflict_hint("ctrl+ shift + r").is_some());
        assert!(conflict_hint("Alt+F").is_some());
        assert!(conflict_hint("Alt+V").is_some());
        assert!(conflict_hint("Ctrl+Alt+Shift+F9").is_none());
        assert!(conflict_hint("").is_none());
    }

    #[test]
    fn duplicate_is_detected_across_modules() {
        let claims = vec![Claim {
            module: "clipboard",
            id: 1,
            text: "Ctrl+Alt+Shift+F10".into(),
            label: "剪贴板面板".into(),
        }];
        // 同一个槽位重注册自己不算冲突（先解后绑的正常路径）
        assert!(taken_by(&claims, "clipboard", 1, "Ctrl+Alt+Shift+F10").is_none());
        // 别的高键位抢同一个组合一律拦住
        let hit = taken_by(&claims, "capture", 2, "Ctrl+Alt+Shift+F10").expect("应判定为重复");
        assert_eq!(hit.1, "剪贴板面板");
        // 同一模块的**另一个**槽位写重了也要拦住——以前按模块名过滤，这种情况
        // 会漏到 Win32 那层，报成"可能被其它程序占用"，用户查不出原因。
        assert!(taken_by(&claims, "clipboard", 2, "Ctrl+Alt+Shift+F10").is_some());
    }

    #[test]
    fn duplicate_inside_one_module_says_duplicate_not_occupied() {
        if !can_register_hotkeys() {
            eprintln!("跳过：当前环境注册不了全局热键（无交互桌面 / 沙箱）");
            return;
        }
        let combo = "Ctrl+Alt+Shift+F8";
        let rows = apply(
            "hotkey-dup",
            &[
                Slot { id: 9301, label: "甲", text: combo, enabled: true, fallbacks: &[] },
                Slot { id: 9302, label: "乙", text: combo, enabled: true, fallbacks: &[] },
            ],
        );
        assert_eq!(rows[0].active, combo);
        assert!(
            rows[1].error.contains("重复"),
            "应判定为重复而不是被占用：{}",
            rows[1].error
        );
        assert!(!rows[1].off, "重复是错误，不是主动关闭");
        apply("hotkey-dup", &[]);
    }

    #[test]
    fn clearing_a_slot_releases_the_hotkey() {
        if !can_register_hotkeys() {
            eprintln!("跳过：当前环境注册不了全局热键（无交互桌面 / 沙箱）");
            return;
        }
        // 和别的用例用不同的组合，避免并行跑测试时互相抢
        let combo = "Ctrl+Alt+Shift+F10";
        let rows = apply(
            "hotkey-release",
            &[Slot { id: 9201, label: "释放测试", text: combo, enabled: true, fallbacks: &[] }],
        );
        assert_eq!(rows[0].active, combo, "先要能注册上");

        // 整组清空：必须解绑。以前只按"新列表里的 id"解，空列表等于一个都不解，
        // 旧热键会一直挂着（探针就是这么发现漏注销的）。
        apply("hotkey-release", &[]);
        let (mods, vk) = parse(combo).unwrap();
        let again = unsafe { RegisterHotKey(None, 9202, mods, vk as u32) };
        assert!(again.is_ok(), "清空槽位后该组合应能重新注册：{again:?}");
        unsafe { let _ = UnregisterHotKey(None, 9202); }
    }

    #[test]
    fn status_file_roundtrip_and_legacy_format_still_reads() {
        let rows = vec![
            Status {
                id: 1,
                label: "甲".into(),
                wanted: "Alt+C".into(),
                active: "Alt+C".into(),
                ..Default::default()
            },
            Status::closed("乙", 2, "", "热键已关闭（留空）"),
        ];
        publish("hotkey-test", &rows);
        assert_eq!(read("hotkey-test"), rows, "写出去要能原样读回来");
        assert!(read("hotkey-test")[1].off);

        // 旧版本的状态文件没有 `off` 字段：解析失败会让设置页整片显示"等待常驻
        // 进程注册"，比不显示更糟。所以字段必须 serde(default)。
        let legacy = r#"[{"id":1,"label":"甲","wanted":"Alt+C","active":"Alt+C","error":"","note":""}]"#;
        std::fs::write(status_path("hotkey-test"), legacy).unwrap();
        let back = read("hotkey-test");
        assert_eq!(back.len(), 1, "旧格式必须还能读");
        assert!(!back[0].off);

        // 模块禁用时用它把文件清掉，别让面板照着旧内容谎报"已生效"
        clear("hotkey-test");
        assert!(read("hotkey-test").is_empty(), "清掉后应读不到任何状态");
    }

    #[test]
    fn disabled_and_empty_slots_do_not_register() {        let slots = [
            Slot { id: 9101, label: "测试禁用", text: "Ctrl+Alt+Shift+F11", enabled: false, fallbacks: &[] },
            Slot { id: 9102, label: "测试留空", text: "   ", enabled: true, fallbacks: &[] },
            Slot { id: 9103, label: "测试乱写", text: "banana", enabled: true, fallbacks: &[] },
        ];
        let rows = apply("hotkey-selftest", &slots);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].active.is_empty());
        assert!(rows[0].error.contains("功能已关闭"));
        assert!(rows[0].off, "功能关闭属于主动关闭，界面不该报红");
        assert!(rows[1].active.is_empty());
        assert!(rows[1].off);
        assert!(rows[2].active.is_empty());
        assert!(rows[2].error.contains("格式不合法"));
        assert!(!rows[2].off, "格式错是真失败");
        // 清空模块占位，别影响别的测试
        apply("hotkey-selftest", &[]);
    }
}
