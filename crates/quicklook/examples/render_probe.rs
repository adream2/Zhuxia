//! 探针：直接跑 render::load，打印压缩包/目录的解析结果。

use std::path::Path;

use quicklook::render::{self, Content};

fn main() {
    for arg in std::env::args().skip(1) {
        let path = Path::new(&arg);
        match render::load(path) {
            Content::Archive { entries, note } => {
                let first: Vec<String> = entries
                    .iter()
                    .take(5)
                    .map(|e| format!("{}{} ({})", if e.is_dir { "d " } else { "" }, e.name, e.size))
                    .collect();
                println!("{} -> {note} | {} 项 | {}", path.display(), entries.len(), first.join(", "));
            }
            Content::Folder { entries, note } => {
                println!("{} -> folder: {note} | {} 项", path.display(), entries.len());
            }
            _ => println!("{} -> 非列表内容", path.display()),
        }
    }
}
