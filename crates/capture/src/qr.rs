//! 二维码解析：把当前图里的二维码解成文本。
//!
//! 纯本地算（`rqrr`，不联网、不上传图），一张图里多个码也能一起解出来。
//!
//! 三层"坑"决定了单靠一遍 `rqrr` 解不出来：
//!
//! 1. **尺寸**：网页里的公众号/收款码常常只显示 80px 上下（模块 2–3 像素），
//!    rqrr 的网格采样在这个密度下基本必错（报 `DataEcc`）。放大 3 倍再解就正常——
//!    这是实测的"能不能解"分水岭。
//! 2. **整窗截图里的小码**：整图缩到 1400 之后模块不足 2px，检测能定位、解码必错。
//!    这种要靠 `grid.bounds` 回原图裁一小块再解。
//! 3. **颜色**：彩色美术码（微信/支付宝那种蓝底圆角模块 + 中心 logo）会被自适应
//!    二值化判错，得起用固定阈值和"先模糊再阈值"。
//!
//! 所以按成本从低到高依次试，命中就停。

use image::{imageops::FilterType, GrayImage, Luma};
use zx_ui::Canvas;

/// 解码前把大图缩到这个长边以内：rqrr 的检测是线性扫全图，1600px 单遍就要
/// 300ms 以上，而二维码在这个尺度下依然清晰。
const MAX_SIDE: u32 = 1400;
/// 长边不超过这个值就当"小码"处理：先放大再解。
/// 实测 82px（网页页脚的公众号码）原始尺寸怎么调阈值都 `DataEcc`，×3 就正常；
/// 344px 的原图直接解就行，所以门槛放在 260。
const SMALL_SIDE: u32 = 260;
/// 小码放大的倍数。
const SMALL_ZOOM: f32 = 3.0;

/// 检测到、但没解开的二维码大致位置（当前这张图的坐标）。
type QrBox = (f32, f32, f32, f32);

/// 解出图里所有二维码的文本（按检测顺序，去重）。
pub fn decode(canvas: &Canvas) -> Result<Vec<String>, String> {
    // 一个二维码最少 21×21 模块，图比这还小就不可能了
    if canvas.w < 21 || canvas.h < 21 {
        return Err("图太小，放不下二维码".into());
    }
    decode_gray(gray_of(canvas))
}

/// 同上，但直接吃灰度图：调用方可以先在主线程转好灰度，再丢给后台线程
/// （大图上解码要几百毫秒，压着消息循环会让整个覆盖层像卡死）。
pub fn decode_gray(gray: GrayImage) -> Result<Vec<String>, String> {
    if gray.width() < 21 || gray.height() < 21 {
        return Err("图太小，放不下二维码".into());
    }
    let long = gray.width().max(gray.height());

    // 候选尺度：小码先放大（原始尺寸往往解不出来），大图先缩小（省时间）。
    // 第二个值是这一层相对原图的缩放比，用来把"候选框"换算回原图。
    let mut plans: Vec<(GrayImage, f32)> = Vec::new();
    if long <= SMALL_SIDE {
        let k = SMALL_ZOOM.min(MAX_SIDE as f32 / long as f32);
        plans.push((scale(&gray, k), k));
        plans.push((gray.clone(), 1.0));
    } else {
        let k = (MAX_SIDE as f32 / long as f32).min(1.0);
        plans.push((scale(&gray, k), k));
    }

    let mut out: Vec<String> = Vec::new();
    let mut err: Option<String> = None;
    for (img, k) in &plans {
        let mut boxes: Vec<QrBox> = Vec::new();
        err = scan(img, &mut out, &mut boxes).or(err);
        if !out.is_empty() {
            break;
        }
        // 检测到了却解不开（整窗截图里夹着 80px 的小码、或码被 logo 压住）：
        // 回原图按候选框裁一小块再解——裁出来的块小，会走"小码先放大"那条路。
        for rect in candidate_crops(&boxes, *k, gray.width(), gray.height())
            .into_iter()
            .take(4)
        {
            let Some(crop) = crop_gray(&gray, rect) else { continue };
            err = scan_small(&crop, &mut out).or(err);
            if !out.is_empty() {
                break;
            }
        }
    }
    // 整图/放大都没结果：回到**原分辨率**做一次快速检测（只跑三遍，别把时间翻倍）。
    // 整窗截图里夹着的 80px 小码，缩到 1400 就只剩 45px，检测直接漏掉；
    // 原分辨率下定位得到、只是解不开，再用候选框裁块放大，就成了。
    if out.is_empty() && long > MAX_SIDE && (gray.width() * gray.height()) <= 12_000_000 {
        let mut boxes: Vec<QrBox> = Vec::new();
        err = scan_quick(&gray, &mut out, &mut boxes).or(err);
        if out.is_empty() {
            for rect in candidate_crops(&boxes, 1.0, gray.width(), gray.height())
                .into_iter()
                .take(4)
            {
                let Some(crop) = crop_gray(&gray, rect) else { continue };
                err = scan_small(&crop, &mut out).or(err);
                if !out.is_empty() {
                    break;
                }
            }
        }
    }
    if out.is_empty() {
        return Err(err.unwrap_or_else(|| "没有找到二维码".into()));
    }
    Ok(out)
}

/// 全分辨率下的"快速检测"：只跑自适应 + 一个固定阈值 + 一个模糊阈值。
/// 目的是拿到候选框，不指望直接解出来（这时候模块本来就不够粗）。
fn scan_quick(img: &GrayImage, out: &mut Vec<String>, boxes: &mut Vec<QrBox>) -> Option<String> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut err = None;
    {
        let mut prep = rqrr::PreparedImage::prepare(img.clone());
        err = drain(prep.detect_grids(), out, boxes).or(err);
        if !out.is_empty() {
            return err;
        }
    }
    for thr in [150u8, 140] {
        let src = if thr == 140 { Some(blur3(img)) } else { None };
        let mut prep = rqrr::PreparedImage::prepare_from_bitmap(w, h, |x, y| {
            let g = match &src {
                Some(s) => s,
                None => img,
            };
            g.get_pixel(x as u32, y as u32).0[0] < thr
        });
        err = drain(prep.detect_grids(), out, boxes).or(err);
        if !out.is_empty() {
            return err;
        }
    }
    err
}

/// 一张灰度图上的全部尝试：自适应 → 固定阈值 → 先模糊再阈值。
fn scan(img: &GrayImage, out: &mut Vec<String>, boxes: &mut Vec<QrBox>) -> Option<String> {
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut err = None;

    // 1) 自适应二值化：干净的黑白码一遍就过
    {
        let mut prep = rqrr::PreparedImage::prepare(img.clone());
        err = drain(prep.detect_grids(), out, boxes).or(err);
        if !out.is_empty() {
            return err;
        }
    }
    // 2) 固定阈值：彩色模块靠这一组（微信收款码 150 就能解）
    for thr in [150u8, 180, 210] {
        let mut prep = rqrr::PreparedImage::prepare_from_bitmap(w, h, |x, y| {
            img.get_pixel(x as u32, y as u32).0[0] < thr
        });
        err = drain(prep.detect_grids(), out, boxes).or(err);
        if !out.is_empty() {
            return err;
        }
    }
    // 3) 3×3 均值模糊后再阈值：圆角模块 + 模块间白缝的码，糊一下才连成块
    //    （支付宝收款码走这步）
    let soft = blur3(img);
    for thr in [140u8, 190] {
        let mut prep = rqrr::PreparedImage::prepare_from_bitmap(w, h, |x, y| {
            soft.get_pixel(x as u32, y as u32).0[0] < thr
        });
        err = drain(prep.detect_grids(), out, boxes).or(err);
        if !out.is_empty() {
            return err;
        }
    }
    err
}

/// 小图（裁出来的候选块）先放大再解：和主阶梯里的规则保持一致。
fn scan_small(g: &GrayImage, out: &mut Vec<String>) -> Option<String> {
    let long = g.width().max(g.height());
    let mut scratch = Vec::new();
    if long <= SMALL_SIDE {
        let k = SMALL_ZOOM.min(MAX_SIDE as f32 / long as f32);
        let up = scale(g, k);
        let err = scan(&up, out, &mut scratch);
        if !out.is_empty() {
            return err;
        }
        return scan(g, out, &mut scratch);
    }
    scan(g, out, &mut scratch)
}

/// 候选框换算回原图坐标，扩成带静区的方形（二维码检测需要边缘留白）。
fn candidate_crops(boxes: &[QrBox], k: f32, w: u32, h: u32) -> Vec<(u32, u32, u32, u32)> {
    let k = k.max(0.01);
    let mut out: Vec<(u32, u32, u32, u32)> = Vec::new();
    for &(bx, by, bw, bh) in boxes {
        if bw <= 0.0 || bh <= 0.0 {
            continue;
        }
        let cx = (bx + bw / 2.0) / k;
        let cy = (by + bh / 2.0) / k;
        // 1.35 倍 + 12px：把静区一起包进来，否则检测又会失败
        let side = (bw.max(bh) / k * 1.35 + 12.0).max(28.0);
        let x = (cx - side / 2.0).max(0.0) as u32;
        let y = (cy - side / 2.0).max(0.0) as u32;
        let cw = (side.ceil() as u32).min(w.saturating_sub(x)).max(1);
        let ch = (side.ceil() as u32).min(h.saturating_sub(y)).max(1);
        if out.contains(&(x, y, cw, ch)) {
            continue;
        }
        out.push((x, y, cw, ch));
    }
    out
}

fn crop_gray(g: &GrayImage, r: (u32, u32, u32, u32)) -> Option<GrayImage> {
    let (x, y, w, h) = r;
    if w < 21 || h < 21 || x >= g.width() || y >= g.height() {
        return None;
    }
    Some(image::imageops::crop_imm(g, x, y, w, h).to_image())
}

/// 把一组 grid 解成文本塞进 `out`；全都解不开就返回最后一个错误，
/// 同时把"定位到但解不开"的位置记进 `boxes`。
fn drain<G: rqrr::BitGrid>(
    grids: Vec<rqrr::Grid<G>>,
    out: &mut Vec<String>,
    boxes: &mut Vec<QrBox>,
) -> Option<String> {
    let mut last_err = None;
    for grid in grids {
        match grid.decode() {
            Ok((_meta, text)) => {
                if !text.trim().is_empty() && !out.contains(&text) {
                    out.push(text);
                }
            }
            // 定位到了但解码失败（遮挡/变形/像素太粗）
            Err(e) => {
                last_err = Some(format!("{e:?}"));
                let mut x0 = f64::MAX;
                let mut y0 = f64::MAX;
                let mut x1 = f64::MIN;
                let mut y1 = f64::MIN;
                for p in grid.bounds {
                    let (px, py) = (p.x as f64, p.y as f64);
                    x0 = x0.min(px);
                    y0 = y0.min(py);
                    x1 = x1.max(px);
                    y1 = y1.max(py);
                }
                if boxes.len() < 6 && x1 > x0 && y1 > y0 {
                    boxes.push((x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32));
                }
            }
        }
    }
    last_err
}

/// 等比缩放（`k` > 1 放大、< 1 缩小），双线性。
fn scale(gray: &GrayImage, k: f32) -> GrayImage {
    let (w, h) = (gray.width(), gray.height());
    if (k - 1.0).abs() < 0.01 {
        return gray.clone();
    }
    let nw = ((w as f32 * k).round() as u32).max(1);
    let nh = ((h as f32 * k).round() as u32).max(1);
    image::imageops::resize(gray, nw, nh, FilterType::Triangle)
}

/// 3×3 均值模糊（边界只统计有效邻居）。
fn blur3(gray: &GrayImage) -> GrayImage {
    let (w, h) = (gray.width(), gray.height());
    let mut out = GrayImage::new(w, h);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let mut sum = 0u32;
            let mut n = 0u32;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx >= 0 && ny >= 0 && (nx as u32) < w && (ny as u32) < h {
                        sum += gray.get_pixel(nx as u32, ny as u32).0[0] as u32;
                        n += 1;
                    }
                }
            }
            out.put_pixel(x as u32, y as u32, Luma([(sum / n.max(1)) as u8]));
        }
    }
    out
}

/// Canvas（BGRA，预乘 alpha）→ 8bpp 灰度。
///
/// 用 BT.601 的感知系数而不是 (r+g+b)/3：二维码黑白色块的亮度差在加权后更明显，
/// 浅灰底上的码检出率更好。
pub fn gray_of(canvas: &Canvas) -> GrayImage {
    let (w, h) = (canvas.w.max(1) as u32, canvas.h.max(1) as u32);
    let stride = canvas.stride();
    let px = canvas.pixels();
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h as usize {
        let row = y * stride;
        for x in 0..w as usize {
            let i = row + x * 4;
            if i + 3 >= px.len() {
                out.push(255);
                continue;
            }
            let mut b = px[i] as u32;
            let mut g = px[i + 1] as u32;
            let mut r = px[i + 2] as u32;
            let a = px[i + 3] as u32;
            // DIB 里是预乘 alpha：半透明像素要还原成直通色，否则整块会发暗。
            // 截图通常是全不透明的，这条只在贴图/美化带圆角时才走到。
            if a > 0 && a < 255 {
                b = (b * 255 / a).min(255);
                g = (g * 255 / a).min(255);
                r = (r * 255 / a).min(255);
            } else if a == 0 {
                r = 255;
                g = 255;
                b = 255;
            }
            out.push(((r * 299 + g * 587 + b * 114) / 1000) as u8);
        }
    }
    GrayImage::from_raw(w, h, out).unwrap_or_else(|| GrayImage::new(w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把 PNG 读进 Canvas（BGRA）。素材不在就返回 None，让测试跳过。
    fn load(path: &str) -> Option<Canvas> {
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        let img = image::open(&p).ok()?.to_rgba8();
        let (w, h) = (img.width() as i32, img.height() as i32);
        let mut c = Canvas::new(w, h, 96);
        let stride = c.stride();
        let dst = c.pixels_mut();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = img.get_pixel(x as u32, y as u32).0;
                let i = y * stride + x * 4;
                dst[i] = p[2];
                dst[i + 1] = p[1];
                dst[i + 2] = p[0];
                dst[i + 3] = p[3];
            }
        }
        Some(c)
    }

    #[test]
    fn gray_of_white_and_black() {
        let mut c = Canvas::new(4, 2, 96);
        c.fill_rect(0.0, 0.0, 4.0, 2.0, 0xFFFF_FFFF);
        let g = gray_of(&c);
        assert_eq!((g.width(), g.height()), (4, 2));
        assert!(g.as_raw().iter().all(|&v| v > 250));
    }

    #[test]
    fn tiny_canvas_is_rejected() {
        let c = Canvas::new(8, 8, 96);
        assert!(decode(&c).is_err());
    }

    /// 生成的干净二维码：验证「灰度 → 检测 → 解码」主链路。
    #[test]
    fn decodes_a_clean_qr() {
        let code = qrcode::QrCode::new("https://lxzt.fun/qr-selftest").unwrap();
        let colors = code.to_colors();
        let n = code.width() as i32;
        let (quiet, scale) = (4, 6);
        let side = (n + quiet * 2) * scale;
        let mut c = Canvas::new(side, side, 96);
        c.clear(0xFFFF_FFFF);
        for y in 0..n {
            for x in 0..n {
                if colors[(y * n + x) as usize] == qrcode::Color::Dark {
                    c.fill_rect(
                        ((x + quiet) * scale) as f32,
                        ((y + quiet) * scale) as f32,
                        scale as f32,
                        scale as f32,
                        0xFF00_0000,
                    );
                }
            }
        }
        let texts = decode(&c).expect("干净二维码必须能解");
        assert_eq!(texts, vec!["https://lxzt.fun/qr-selftest".to_string()]);
    }

    /// 真实素材：微信收款码（彩色 + 中心 logo）靠固定阈值那一步解出来。
    #[test]
    fn decodes_wechat_pay_code() {
        let Some(c) = load("../../site/pay/wechat.png") else { return };
        let texts = decode(&c).expect("微信收款码应该能解");
        assert!(texts[0].starts_with("wxp://"), "解出来是 {:?}", texts[0]);
    }

    /// 支付宝收款码：同样的美术风，靠「模糊 + 阈值」那一步。
    #[test]
    fn decodes_alipay_pay_code() {
        let Some(c) = load("../../site/pay/alipay.png") else { return };
        let texts = decode(&c).expect("支付宝收款码应该能解");
        assert!(
            texts[0].starts_with("https://qr.alipay.com/"),
            "解出来是 {:?}",
            texts[0]
        );
    }

    /// 整窗截图（2560×1440）里夹着一个 82px 的小码：整图缩到 1400 后模块不足 2px，
    /// 检测能定位但解码必错，必须回原图按候选框裁一块再解。
    #[test]
    fn decodes_small_qr_inside_a_big_screenshot() {
        let Some(small) = load("testdata/gzh82.png") else { return };
        let mut big = Canvas::new(2560, 1440, 96);
        big.clear(0xFFF5_F5F7);
        // 模拟常见网页底色 + 一点文字噪声
        for i in 0..40 {
            big.fill_rect(
                60.0,
                40.0 + i as f32 * 26.0,
                700.0 + (i % 5) as f32 * 50.0,
                9.0,
                0xFF9A_A0A6,
            );
        }
        big.draw_canvas(&small, 1200.0, 600.0, small.w as f32, small.h as f32);
        let texts = decode(&big).expect("大图里的小码也应该能解");
        assert!(texts[0].contains("weixin.qq.com"), "解出来是 {:?}", texts[0]);
    }

    /// 真实翻车现场：网页页脚里的公众号二维码只有 82×82（模块 2px 出头），
    /// 不放大怎么调阈值都 `DataEcc`；这条守住「先放大再解」。
    #[test]
    fn decodes_small_official_account_qr() {
        let Some(c) = load("testdata/gzh82.png") else { return };
        let texts = decode(&c).expect("82px 的公众号二维码应该能解");
        assert!(
            texts[0].contains("weixin.qq.com"),
            "解出来是 {:?}",
            texts[0]
        );
    }
}
