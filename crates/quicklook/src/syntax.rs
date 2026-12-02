//! 轻量语法高亮：按行切 token，够用就行。
//!
//! 不引第三方 parser：预览只需要「注释/字符串/数字/关键字/类型/函数」六种颜色，
//! 一个逐字符扫描器 + 每门语言一张关键字表就够，20k 行的文本高亮耗时 < 10ms。
//!
//! 输出是**每行一组 span（字符下标区间）**，由文本加载阶段算好；渲染时只按
//! 等宽字符步进画，不再做任何分词。
//!
//! 含非 ASCII 的行直接给整行 Plain：等宽字体对中文不是等宽，硬按字符数偏移
//! 会让后面的 token 错位，不如整行一个颜色保持对齐。

/// token 类别（渲染侧映射成颜色）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Plain,
    Comment,
    Str,
    Num,
    Kw,
    Type,
    Func,
}

#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub kind: Kind,
    /// 字符下标（不是字节），左闭右开。
    pub start: usize,
    pub end: usize,
}

/// 语言族：只影响注释符、字符串符与关键字表。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Rust,
    Js,
    Py,
    C,
    Go,
    Java,
    Json,
    Shell,
    Sql,
    Markup,
    Css,
    Toml,
    Yaml,
    Plain,
}

pub fn lang_of(ext: &str) -> Lang {
    match ext {
        "rs" => Lang::Rust,
        "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx" | "vue" | "svelte" | "astro" => Lang::Js,
        "py" | "pyi" => Lang::Py,
        "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "cs" | "m" | "mm" | "swift" | "kt" | "kts"
        | "scala" | "dart" | "php" => Lang::C,
        "go" => Lang::Go,
        "java" => Lang::Java,
        "json" | "jsonc" => Lang::Json,
        "sh" | "bash" | "zsh" | "fish" | "ps1" | "psm1" | "bat" | "cmd" => Lang::Shell,
        "sql" | "graphql" | "gql" => Lang::Sql,
        "html" | "htm" | "xhtml" | "xml" | "svg" | "vue.html" => Lang::Markup,
        "css" | "scss" | "less" => Lang::Css,
        "toml" | "ini" | "cfg" | "conf" | "env" | "properties" => Lang::Toml,
        "yaml" | "yml" => Lang::Yaml,
        "md" | "markdown" | "txt" | "log" | "" => Lang::Plain,
        _ => Lang::Plain,
    }
}

impl Lang {
    fn line_comment(self) -> &'static [&'static str] {
        match self {
            Lang::Rust | Lang::Js | Lang::C | Lang::Go | Lang::Java | Lang::Json => &["//"],
            Lang::Py | Lang::Shell | Lang::Toml | Lang::Yaml => &["#"],
            Lang::Sql => &["--"],
            Lang::Markup | Lang::Css => &[],
            Lang::Plain => &[],
        }
    }

    fn block_comment(self) -> Option<(&'static str, &'static str)> {
        match self {
            Lang::Rust | Lang::Js | Lang::C | Lang::Go | Lang::Java | Lang::Css | Lang::Sql => {
                Some(("/*", "*/"))
            }
            Lang::Markup => Some(("<!--", "-->")),
            _ => None,
        }
    }

    fn quotes(self) -> &'static [char] {
        match self {
            Lang::Py => &['"', '\'', '"', '\''],
            Lang::Shell => &['"', '\''],
            Lang::Json => &['"'],
            Lang::Markup | Lang::Toml | Lang::Yaml => &['"', '\''],
            _ => &['"', '\'', '`'],
        }
    }

    fn keywords(self) -> &'static [&'static str] {
        match self {
            Lang::Rust => &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else",
                "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match",
                "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static", "struct",
                "super", "trait", "true", "type", "unsafe", "use", "where", "while", "yield",
            ],
            Lang::Js => &[
                "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger",
                "default", "delete", "do", "else", "export", "extends", "false", "finally", "for",
                "from", "function", "get", "if", "import", "in", "instanceof", "let", "new", "null",
                "of", "return", "set", "static", "super", "switch", "this", "throw", "true", "try",
                "typeof", "undefined", "var", "void", "while", "with", "yield",
            ],
            Lang::Py => &[
                "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
                "elif", "else", "except", "False", "finally", "for", "from", "global", "if",
                "import", "in", "is", "lambda", "None", "nonlocal", "not", "or", "pass", "raise",
                "return", "True", "try", "while", "with", "yield",
            ],
            Lang::C => &[
                "auto", "break", "case", "catch", "char", "class", "const", "continue", "default",
                "delete", "do", "double", "else", "enum", "explicit", "extern", "false", "float",
                "for", "friend", "goto", "if", "inline", "int", "long", "namespace", "new",
                "nullptr", "operator", "private", "protected", "public", "register", "return",
                "short", "signed", "sizeof", "static", "struct", "switch", "template", "this",
                "throw", "true", "try", "typedef", "typename", "union", "unsigned", "using",
                "virtual", "void", "volatile", "while",
            ],
            Lang::Go => &[
                "break", "case", "chan", "const", "continue", "default", "defer", "else",
                "fallthrough", "false", "for", "func", "go", "goto", "if", "import", "interface",
                "map", "nil", "package", "range", "return", "select", "struct", "switch", "true",
                "type", "var",
            ],
            Lang::Java => &[
                "abstract", "assert", "boolean", "break", "byte", "case", "catch", "char", "class",
                "const", "continue", "default", "do", "double", "else", "enum", "extends", "false",
                "final", "finally", "float", "for", "if", "implements", "import", "instanceof",
                "int", "interface", "long", "new", "null", "package", "private", "protected",
                "public", "return", "short", "static", "super", "switch", "this", "throw", "throws",
                "true", "try", "void", "while",
            ],
            Lang::Json => &["true", "false", "null"],
            Lang::Shell => &[
                "case", "do", "done", "elif", "else", "esac", "export", "fi", "for", "function",
                "if", "in", "local", "readonly", "return", "then", "until", "while",
            ],
            Lang::Sql => &[
                "select", "from", "where", "insert", "into", "values", "update", "set", "delete",
                "create", "table", "drop", "alter", "join", "left", "right", "inner", "outer",
                "on", "group", "by", "order", "having", "limit", "offset", "as", "and", "or",
                "not", "null", "is", "in", "distinct", "union", "all", "case", "when", "then",
                "else", "end",
            ],
            Lang::Markup => &[],
            Lang::Css => &[],
            Lang::Toml | Lang::Yaml => &["true", "false", "null"],
            Lang::Plain => &[],
        }
    }
}

/// 整篇文本 → 每行的 span 列表。
pub fn highlight(lang: Lang, lines: &[String]) -> Vec<Vec<Span>> {
    if lang == Lang::Plain {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut in_block = false;
    for line in lines {
        // 含非 ASCII 的行整行 Plain，避免等宽错位（见模块头）
        if !line.is_ascii() {
            // 含中文的行：先看是不是整行注释/整行在块注释里，是就整行一个颜色
            // （单 span 不存在字符对齐问题）；否则 Plain。
            let n = line.chars().count();
            let trimmed = line.trim_start();
            let mut kind = Kind::Plain;
            if in_block || lang.line_comment().iter().any(|c| trimmed.starts_with(c)) {
                kind = Kind::Comment;
            }
            let mut blocked = in_block;
            if let Some((open, close)) = lang.block_comment() {
                if !blocked {
                    if let Some(p) = line.find(open) {
                        blocked = !line[p + open.len()..].contains(close);
                    }
                } else if line.contains(close) {
                    blocked = false;
                }
            }
            in_block = blocked;
            out.push(vec![Span { kind, start: 0, end: n }]);
            continue;
        }
        let (spans, blocked) = lex_line(lang, line, in_block);
        in_block = blocked;
        out.push(spans);
    }
    out
}

fn lex_line(lang: Lang, line: &str, mut in_block: bool) -> (Vec<Span>, bool) {
    let cs: Vec<char> = line.chars().collect();
    let n = cs.len();
    let mut spans: Vec<Span> = Vec::new();
    let mut i = 0usize;

    let push = |spans: &mut Vec<Span>, kind: Kind, start: usize, end: usize| {
        if start >= end {
            return;
        }
        if let Some(last) = spans.last_mut() {
            if last.kind == kind && last.end == start {
                last.end = end;
                return;
            }
        }
        spans.push(Span { kind, start, end });
    };

    while i < n {
        if in_block {
            let Some((_, close)) = lang.block_comment() else {
                in_block = false;
                continue;
            };
            let close: Vec<char> = close.chars().collect();
            let mut j = i;
            while j + close.len() <= n {
                if starts_with(&cs, j, &close) {
                    j += close.len();
                    push(&mut spans, Kind::Comment, 0, j);
                    i = j;
                    in_block = false;
                    break;
                }
                j += 1;
            }
            if in_block {
                // 整行都在块注释里
                push(&mut spans, Kind::Comment, 0, n);
                i = n;
            }
            continue;
        }

        // 行注释
        let mut matched_comment = false;
        for lc in lang.line_comment() {
            let lc: Vec<char> = lc.chars().collect();
            if starts_with(&cs, i, &lc) {
                // 注释前的内容已经 push 过；整段行内注释一次标完
                let start = i;
                i = n;
                push(&mut spans, Kind::Comment, start, i);
                matched_comment = true;
                break;
            }
        }
        if matched_comment {
            continue;
        }

        // 块注释开始
        if let Some((open, close)) = lang.block_comment() {
            let open: Vec<char> = open.chars().collect();
            if starts_with(&cs, i, &open) {
                let start = i;
                i += open.len();
                let close: Vec<char> = close.chars().collect();
                // 同一行内闭合
                let mut j = i;
                let mut closed = false;
                while j + close.len() <= n {
                    if starts_with(&cs, j, &close) {
                        j += close.len();
                        closed = true;
                        break;
                    }
                    j += 1;
                }
                if closed {
                    i = j;
                } else {
                    i = n;
                    in_block = true;
                }
                push(&mut spans, Kind::Comment, start, i);
                continue;
            }
        }

        let ch = cs[i];
        // 字符串
        if lang.quotes().contains(&ch) {
            let quote = ch;
            let start = i;
            i += 1;
            while i < n {
                if cs[i] == '\\' {
                    i += 2;
                    continue;
                }
                if cs[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let end = i.min(n);
            push(&mut spans, Kind::Str, start, end);
            continue;
        }

        // 数字
        if ch.is_ascii_digit() {
            let start = i;
            while i < n && (cs[i].is_ascii_alphanumeric() || cs[i] == '.' || cs[i] == '_') {
                i += 1;
            }
            push(&mut spans, Kind::Num, start, i);
            continue;
        }

        // 标识符
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < n && (cs[i].is_ascii_alphanumeric() || cs[i] == '_') {
                i += 1;
            }
            let word: String = cs[start..i].iter().collect();
            let lower = word.to_ascii_lowercase();
            let kw = lang.keywords().iter().any(|k| **k == word || *k == lower);
            // 后面紧跟 ( 的当函数名
            let mut j = i;
            while j < n && cs[j] == ' ' {
                j += 1;
            }
            let is_call = j < n && cs[j] == '(';
            let kind = if kw {
                Kind::Kw
            } else if is_call {
                Kind::Func
            } else if word.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false) {
                Kind::Type
            } else {
                Kind::Plain
            };
            push(&mut spans, kind, start, i);
            continue;
        }

        // 其它：合并
        let start = i;
        i += 1;
        push(&mut spans, Kind::Plain, start, i);
    }

    // 块注释跨行时，把「整行到行尾」补成 Comment（上面循环里已经 push 到 i，若 i==n 覆盖）
    (spans, in_block)
}

fn starts_with(cs: &[char], at: usize, pat: &[char]) -> bool {
    at + pat.len() <= cs.len() && cs[at..at + pat.len()] == *pat
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(lang: Lang, line: &str) -> Vec<(Kind, String)> {
        let out = highlight(lang, &[line.to_string()]);
        out[0]
            .iter()
            .map(|s| {
                let cs: Vec<char> = line.chars().collect();
                (s.kind, cs[s.start..s.end.min(cs.len())].iter().collect())
            })
            .collect()
    }

    #[test]
    fn highlights_rust() {
        let v = spans(Lang::Rust, "let x = 42; // note");
        assert!(v.iter().any(|(k, t)| *k == Kind::Kw && t == "let"));
        assert!(v.iter().any(|(k, t)| *k == Kind::Num && t == "42"));
        assert!(v.iter().any(|(k, t)| *k == Kind::Comment && t == "// note"));
    }

    #[test]
    fn non_ascii_line_stays_plain() {
        // 含中文的行整行 Plain（等宽字体对中文不等宽，硬排会错位）
        let v = spans(Lang::Rust, "let x = 42; // 注释");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, Kind::Plain);
    }

    #[test]
    fn non_ascii_comment_line_is_comment() {
        let v = spans(Lang::Rust, "// 只有注释");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, Kind::Comment);
    }

    #[test]
    fn highlights_ascii_comment() {
        let v = spans(Lang::Rust, "let x = 1; // note");
        assert!(v.iter().any(|(k, t)| *k == Kind::Comment && t == "// note"));
    }

    #[test]
    fn strings_and_calls() {
        let v = spans(Lang::Py, "print(\"hi\")");
        assert!(v.iter().any(|(k, t)| *k == Kind::Func && t == "print"));
        assert!(v.iter().any(|(k, t)| *k == Kind::Str && t == "\"hi\""));
    }
}
