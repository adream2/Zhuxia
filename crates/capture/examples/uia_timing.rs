//! UIA 快照耗时剖析：把"组件识别要等一会儿"拆成可度量的几段。
//!
//! ```text
//! cargo run --release --example uia_timing
//! cargo run --release --example uia_timing -- --plan   # 只打计划，不采
//! ```
//!
//! 输出三段：
//! 1. 冷启动：第一次 snapshot 含 COM 初始化 + CoCreateInstance + UIA proxy 加载
//! 2. 热调用：同一进程内第二/三次 snapshot，只含遍历
//! 3. 单窗口：逐个目标窗口单独采，找出是谁在吃预算

use std::time::{Duration, Instant};

use capture::uielem;

const BUDGET: Duration = Duration::from_millis(2500);

fn main() {
    let only_plan = std::env::args().any(|a| a == "--plan");
    // `--hwnd 0x1234` 直接指定窗口，省得为了"前台是谁"折腾。
    let forced: Vec<isize> = std::env::args()
        .skip_while(|a| a != "--hwnd")
        .skip(1)
        .filter_map(|a| {
            let t = a.trim_start_matches("0x");
            isize::from_str_radix(t, 16).ok()
        })
        .collect();
    let targets = if forced.is_empty() { uielem::capture_targets() } else { forced };
    println!("目标窗口 {} 个：", targets.len());
    for h in &targets {
        println!("  {h:#x}");
    }
    if only_plan {
        return;
    }

    for round in 1..=3 {
        let hit = uielem::cached_snapshot(&targets, uielem::snap_ttl()).map(|v| v.len());
        println!("第 {round} 轮前 缓存：{hit:?}");
        let t0 = Instant::now();
        let elems = uielem::snapshot_targets(&targets, BUDGET);
        let ms = t0.elapsed().as_millis();
        println!("第 {round} 轮：{} 个元素，{ms}ms", elems.len());
    }

    println!("\n--- 逐窗口 ---");
    for h in &targets {
        let t0 = Instant::now();
        let elems = uielem::snapshot_targets(&[*h], BUDGET);
        let ms = t0.elapsed().as_millis();
        println!("{h:#x}：{} 个元素，{ms}ms", elems.len());
    }

    println!("\n--- 增量推送 ---");
    let t0 = Instant::now();
    let elems = uielem::snapshot_stream(
        &targets,
        BUDGET,
        Box::new(move |part: Vec<uielem::Element>| {
            println!("  推送 {} 个 @ {}ms", part.len(), t0.elapsed().as_millis());
        }),
    );
    println!("最终 {} 个，{}ms", elems.len(), t0.elapsed().as_millis());
}
