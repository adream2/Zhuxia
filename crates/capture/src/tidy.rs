//! OCR 结果的快速整理：合并断行、删除空行、清理空格。
//!
//! 三件事都是纯文本处理：不碰窗口、不读配置、不发请求。这样既能直接单测，
//! 也能被别的入口复用（剪贴板面板、AI 整理前的预处理）。
//!
//! 设计前提是「OCR 结果典型的三种毛病」：
//! 1. 一行文字被硬换行切断，复制出去每行都断在句子中间；
//! 2. 版式空白被识别成空行，粘贴后段落之间空一大片；
//! 3. 逐字识别时字与字之间多出空格（`今 天 天 气`）。

use std::borrow::Cow;

/// 一次整理动作。菜单项和标签绑在一起，加一项只改这里。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tidy {
    /// 把被硬换行切断的段落接回去
    JoinLines,
    /// 删掉所有空行
    DropBlank,
    /// 去掉汉字之间的多余空格、行尾空格
    Squeeze,
}

impl Tidy {
    pub const ALL: [Tidy; 3] = [Tidy::JoinLines, Tidy::DropBlank, Tidy::Squeeze];

    pub fn label(self) -> &'static str {
        match self {
            Tidy::JoinLines => "合并断行",
            Tidy::DropBlank => "删除空行",
            Tidy::Squeeze => "清理空格",
        }
    }

    pub fn apply(self, s: &str) -> String {
        match self {
            Tidy::JoinLines => join_lines(s),
            Tidy::DropBlank => drop_blank_lines(s),
            Tidy::Squeeze => squeeze_spaces(s),
        }
    }
}

/// 统一成 LF：EDIT 给出来的是 CRLF，OCR 给出来的是 LF，别让两条路径行为不同。
fn normalize(s: &str) -> Cow<'_, str> {
    if s.contains('\r') {
        Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(s)
    }
}

fn count_lines(s: &str) -> usize {
    let n = normalize(s).split('\n').count();
    n.max(1)
}

/// 行数变化（正数=少了多少行），给底栏提示用。
pub fn line_delta(before: &str, after: &str) -> isize {
    count_lines(before) as isize - count_lines(after) as isize
}

/// 中日韩宽字符（含全角标点、假名、扩展区汉字）。
fn wide(c: char) -> bool {
    matches!(
        c as u32,
        0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6 | 0x20000..=0x2FA1F
    )
}

/// 中文标点（空格出现在它前面一定是噪声）。
fn cjk_punct(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F | 0xFF01..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65
            | 0x2018..=0x201D | 0x2026
    )
}

/// 收尾的引号/括号：判断「这句完了没有」时要先剥掉它们。
fn is_closer(c: char) -> bool {
    matches!(c, '"' | '\'' | '」' | '』' | '”' | '’' | '）' | ')' | '】' | '》' | '〉')
}

/// 这一行是不是「说完了」——说完了就保留换行，否则和下一行接起来。
///
/// 判据只看句末标点。中文长段落被硬换行切断时，断点一定落在普通字或逗号上；
/// 落在句号上的换行则是作者自己敲的，动了就是错。
fn ends_sentence(s: &str) -> bool {
    let core = s.trim_end_matches(|c: char| c.is_whitespace() || is_closer(c));
    matches!(
        core.chars().next_back(),
        Some('。' | '！' | '？' | '…' | '!' | '?' | '.' | '：' | ':')
    )
}

/// 把两行接成一行：落在正确的位置上决定要不要补空格。
fn join_two(left: &str, right: &str) -> String {
    let l = left.trim_end();
    let r = right.trim();
    // 英文排版在行尾断词会留下连字符（`exam-` + `ple`），接起来时它要消失；
    // 中文里 `-` 是破折号/范围符，不能删。
    if let Some(head) = l.strip_suffix('-') {
        if let Some(c) = r.chars().next() {
            if c.is_ascii_alphanumeric() {
                let mut s = head.to_string();
                s.push_str(r);
                return s;
            }
        }
    }
    let mut s = l.to_string();
    // 只有两侧都是西文字母/数字才是"被空格分开的两个词"，必须补；
    // 中文（无论中英混排）直接接上，补空格就是"每 个 字 一 个 空 格"的来源。
    if let (Some(a), Some(b)) = (l.chars().next_back(), r.chars().next()) {
        if a.is_ascii_alphanumeric() && b.is_ascii_alphanumeric() {
            s.push(' ');
        }
    }
    s.push_str(r);
    s
}

/// 合并被硬换行切断的段落。
///
/// 空行是段落边界，原样保留（要删空行是 [`drop_blank_lines`] 的事）。
pub fn join_lines(s: &str) -> String {
    let body = normalize(s);
    let mut out = String::with_capacity(body.len());
    let mut acc: Option<String> = None;
    for raw in body.split('\n') {
        let line = raw.trim_end();
        if line.trim().is_empty() {
            if let Some(a) = acc.take() {
                out.push_str(&a);
                out.push('\n');
            } else if out.is_empty() {
                // 开头的空行没意义，别攒着
                continue;
            }
            out.push('\n');
            continue;
        }
        acc = Some(match acc.take() {
            None => line.to_string(),
            Some(prev) if ends_sentence(&prev) => {
                out.push_str(&prev);
                out.push('\n');
                line.to_string()
            }
            Some(prev) => join_two(&prev, line),
        });
    }
    if let Some(a) = acc {
        out.push_str(&a);
    }
    out
}

/// 删掉所有空行（含只有空白的行）。
pub fn drop_blank_lines(s: &str) -> String {
    let body = normalize(s);
    let mut out = String::with_capacity(body.len());
    let mut first = true;
    for line in body.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        if !first {
            out.push('\n');
        }
        out.push_str(line.trim_end());
        first = false;
    }
    out
}

/// 清理空格：汉字之间的、行首行尾的、中文标点前的空格全去掉。
///
/// 不碰「汉字 ↔ 西文」之间的那一个空格：`用 OCR 试一下` 里它是排版的一部分，
/// 删了就变成 `用OCR试一下`，比原来更糟。
pub fn squeeze_spaces(s: &str) -> String {
    let body = normalize(s);
    let mut out = String::with_capacity(body.len());
    let mut space = false;
    for ch in body.chars() {
        if matches!(ch, ' ' | '\t' | '\u{3000}' | '\u{00A0}') {
            space = true;
            continue;
        }
        if space {
            space = false;
            let prev = out.chars().next_back();
            let noise = match prev {
                // 行首空格、行尾空格
                None | Some('\n') => true,
                Some(p) => wide(p) && wide(ch),
            } || cjk_punct(ch)
                || ch == '\n';
            if !noise {
                out.push(' ');
            }
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_wrapped_chinese_lines() {
        let src = "这是一段被硬换行切断的中文，\n第二行接着上半句。\n新的句子另起一行。";
        assert_eq!(
            join_lines(src),
            "这是一段被硬换行切断的中文，第二行接着上半句。\n新的句子另起一行。"
        );
    }

    #[test]
    fn joins_keeps_blank_line_as_paragraph() {
        let src = "第一段第一行\n第一段第二行\n\n第二段";
        assert_eq!(join_lines(src), "第一段第一行第一段第二行\n\n第二段");
    }

    #[test]
    fn joins_latin_with_space_and_drops_hyphen() {
        assert_eq!(join_lines("hello\nworld"), "hello world");
        assert_eq!(join_lines("exam-\nple"), "example");
        // 破折号在中文里是有意义的，不能当断词连字符吃掉
        assert_eq!(join_lines("甲—\n乙"), "甲—乙");
    }

    #[test]
    fn joins_does_not_glue_across_sentence_end() {
        let src = "第一句结束。\n第二句开始。\n第三句。";
        assert_eq!(join_lines(src), "第一句结束。\n第二句开始。\n第三句。");
    }

    #[test]
    fn joins_skips_leading_blank_lines() {
        assert_eq!(join_lines("\n\n甲乙"), "甲乙");
    }

    #[test]
    fn drops_blank_lines() {
        let src = "a\n\n  \nb\n\n\nc\n";
        assert_eq!(drop_blank_lines(src), "a\nb\nc");
    }

    #[test]
    fn squeeze_kills_spaces_between_han() {
        assert_eq!(squeeze_spaces("今 天 天 气 很 好"), "今天天气很好");
    }

    #[test]
    fn squeeze_keeps_space_between_han_and_latin() {
        assert_eq!(squeeze_spaces("用  OCR  试一下"), "用 OCR 试一下");
    }

    #[test]
    fn squeeze_drops_space_before_cjk_punct() {
        assert_eq!(squeeze_spaces("好的 。"), "好的。");
        assert_eq!(squeeze_spaces("第一 、 第二"), "第一、第二");
    }

    #[test]
    fn squeeze_trims_line_edges() {
        assert_eq!(squeeze_spaces("  abc  \n  def  "), "abc\ndef");
    }

    #[test]
    fn squeeze_collapses_latin_runs() {
        assert_eq!(squeeze_spaces("a    b\tc"), "a b c");
    }

    #[test]
    fn normalizes_crlf() {
        assert_eq!(drop_blank_lines("a\r\n\r\nb"), "a\nb");
        assert_eq!(squeeze_spaces("今 天\r\n好"), "今天\n好");
    }

    #[test]
    fn line_delta_counts_removed_lines() {
        assert_eq!(line_delta("a\nb\nc", "a\nb"), 1);
        assert_eq!(line_delta("a", "a"), 0);
    }
}
