//! 提示内容：把"输入法 + 锁定键"翻译成一排小徽标。
//!
//! 这里是纯函数，不碰窗口也不碰 Win32——"该显示什么"最容易出边界错误
//! （例如没输入法却还显示"英"），单独拿出来才测得动。

use crate::ime::ImeState;

/// 实时状态。`ime = None` 表示前台窗口没有输入法上下文（记事本、
/// 终端、游戏里很常见），这时只能显示锁定键。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveState {
    pub ime: Option<ImeState>,
    pub caps: bool,
    pub num: bool,
    pub scroll: bool,
}

/// 用户勾了哪些显示项。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub show_ime: bool,
    pub show_shape: bool,
    pub show_punct: bool,
    pub show_locks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { show_ime: true, show_shape: false, show_punct: false, show_locks: true }
    }
}

/// 一个徽标。`primary = true` 的用强调色（中/英），其余用浅色底。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub primary: bool,
}

impl Item {
    pub fn primary(text: impl Into<String>) -> Item {
        Item { text: text.into(), primary: true }
    }

    pub fn chip(text: impl Into<String>) -> Item {
        Item { text: text.into(), primary: false }
    }
}

/// 当前状态 → 要显示的徽标。空 = 什么都不用显示（调用方应当直接藏窗）。
pub fn build(state: &LiveState, opt: &Options) -> Vec<Item> {
    let mut items = Vec::with_capacity(6);

    if let Some(ime) = state.ime {
        if opt.show_ime {
            // 中/英是这张卡片的主角：有输入法上下文才谈得上中英。
            items.push(Item::primary(if ime.native { "中" } else { "英" }));
        }
        if opt.show_shape {
            items.push(Item::chip(if ime.full_shape { "全角" } else { "半角" }));
        }
        if opt.show_punct {
            items.push(Item::chip(if ime.punct { "中文标点" } else { "英文标点" }));
        }
    }

    if opt.show_locks {
        // 锁定键只在"开着"时提示：没开的时候每个窗口都挂一排"未锁定"没有信息量。
        if state.caps {
            items.push(Item::chip("大写"));
        }
        if state.num {
            items.push(Item::chip("小键盘"));
        }
        if state.scroll {
            items.push(Item::chip("滚动"));
        }
    }

    items
}

/// 手动呼出时的兜底文案：按了要有个交代。
pub fn fallback() -> Vec<Item> {
    vec![Item::chip("未检测到输入法")]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ime(native: bool, full_shape: bool, punct: bool) -> Option<ImeState> {
        Some(ImeState { native, full_shape, punct })
    }

    fn all_on() -> Options {
        Options { show_ime: true, show_shape: true, show_punct: true, show_locks: true }
    }

    #[test]
    fn chinese_ime_full_shape_reports_everything() {
        let st = LiveState { ime: ime(true, true, true), caps: false, num: false, scroll: false };
        let texts: Vec<String> = build(&st, &all_on()).into_iter().map(|i| i.text).collect();
        assert_eq!(texts, vec!["中", "全角", "中文标点"]);
    }

    #[test]
    fn english_ime_never_shows_as_chinese() {
        let st = LiveState { ime: ime(false, false, false), caps: false, num: false, scroll: false };
        let items = build(&st, &all_on());
        assert_eq!(items[0].text, "英");
        assert!(items[0].primary);
        assert_eq!(items[1].text, "半角");
        assert_eq!(items[2].text, "英文标点");
    }

    #[test]
    fn no_ime_context_falls_back_to_locks_only() {
        let st = LiveState { ime: None, caps: true, num: true, scroll: false };
        let texts: Vec<String> = build(&st, &all_on()).into_iter().map(|i| i.text).collect();
        assert_eq!(texts, vec!["大写", "小键盘"], "没有输入法上下文时不能编造中/英");
    }

    #[test]
    fn nothing_worth_showing_returns_empty() {
        // 有输入法但所有显示项都关；或者没有输入法也没有锁定键
        let st = LiveState { ime: ime(true, false, false), ..Default::default() };
        let off = Options { show_ime: false, show_shape: false, show_punct: false, show_locks: false };
        assert!(build(&st, &off).is_empty());
        assert!(build(&LiveState::default(), &all_on()).is_empty());
    }

    #[test]
    fn locks_only_show_when_engaged() {
        let st = LiveState { ime: None, caps: false, num: false, scroll: false };
        assert!(build(&st, &all_on()).is_empty(), "关着的锁定键不该占位");
        let st = LiveState { ime: None, caps: false, num: false, scroll: true };
        let texts: Vec<String> = build(&st, &all_on()).into_iter().map(|i| i.text).collect();
        assert_eq!(texts, vec!["滚动"]);
    }

    #[test]
    fn shape_and_punct_are_opt_in() {
        let st = LiveState { ime: ime(true, true, true), ..Default::default() };
        let only_ime = Options { show_ime: true, show_shape: false, show_punct: false, show_locks: false };
        let texts: Vec<String> = build(&st, &only_ime).into_iter().map(|i| i.text).collect();
        assert_eq!(texts, vec!["中"]);
    }

    #[test]
    fn fallback_is_always_visible() {
        assert!(!fallback().is_empty());
    }
}
