(() => {
/* ---------- 快速预览（自 app.js 拆出） ---------- */

/* 模块自己的 patch：只写 quicklook 段，保持 settings.yaml 稀疏 */
const qpatch = (obj) => save("quicklook", obj);

function pageQuicklook() {
  const v = S.quicklook || {};
  const frag = document.createDocumentFragment();
  frag.append(h("h1", "", "快速预览"));
  frag.append(h("p", "sub",
    "在资源管理器（含桌面与打开/保存对话框）里选中文件，按空格直接看内容；再按空格或 Esc 收起。" +
    "图片可缩放平移，PDF 可翻页，音视频直接播，压缩包能看目录。全部本地渲染，不联网。"));

  /* ---- 开关 ---- */
  const c0 = h("div", "card");
  c0.append(row("启用快速预览",
    "关闭后不装键盘钩子、不占线程；预览窗与鼠标钩子一并停用",
    sw(!!v.enabled, (on) => qpatch({ enabled: on }))));

  // 尺寸：宽 × 高（逻辑像素，和窗口 100% 缩放时一致）
  const sizeCtl = h("div", "ctl");
  sizeCtl.append(
    numInput(v.maxWidth || 1100, 400, 1600, (n) => qpatch({ maxWidth: n })),
    h("span", "hint", "×"),
    numInput(v.maxHeight || 760, 300, 1200, (n) => qpatch({ maxHeight: n })),
  );
  c0.append(row("预览窗上限", "内容不超过这个尺寸；小图保持原尺寸，大图等比缩到框内",
    sizeCtl, !v.enabled));
  frag.append(c0);

  /* ---- 操作说明 ---- */
  const c1 = h("div", "card");
  c1.append(h("div", "row", ""));
  const keys = [
    ["空格 / Esc", "打开或收起预览（Esc 在全屏时先退全屏）"],
    ["← → ↑ ↓", "同目录上一张 / 下一张"],
    ["Enter", "用默认程序打开当前文件"],
    ["滚轮", "图片缩放 · 文本与目录滚动 · PDF 翻页 · 媒体调音量"],
    ["拖动 / 双击", "平移图片 / 回到适配大小"],
    ["F11", "全屏切换"],
    ["Ctrl+C / Ctrl+E", "复制文件路径 / 在资源管理器里定位"],
    ["Shift + ← →", "音视频快退 / 快进 5 秒"],
    ["M", "静音"],
  ];
  keys.forEach(([k, d]) => {
    const r = h("div", "row");
    const t = h("div", "text");
    t.append(h("div", "label", k));
    t.append(h("div", "hint", d));
    r.append(t);
    c1.append(r);
  });
  frag.append(c1);

  /* ---- 支持范围 ---- */
  const c2 = h("div", "card");
  const caps = [
    ["图片", "PNG / JPG / WebP / GIF / BMP / TIFF / ICO，可缩放平移"],
    ["文档", "PDF 逐页渲染；纯文本与代码按行显示，UTF-8 / UTF-16 / GBK 自动识别"],
    ["音视频", "MP4 / MKV / MOV / AVI / MP3 / FLAC / WAV…（系统解码器支持的范围）"],
    ["压缩包", "ZIP 家族（zip / jar / apk / ipa…）列目录；RAR / 7z 不支持"],
    ["文件夹", "前 800 项，目录排在前面"],
    ["Office", "不内嵌渲染：显示文件信息，按 Enter 用默认程序打开"],
  ];
  caps.forEach(([k, d]) => {
    const r = h("div", "row");
    const t = h("div", "text");
    t.append(h("div", "label", k));
    t.append(h("div", "hint", d));
    r.append(t);
    c2.append(r);
  });
  frag.append(c2);

  return frag;
}

window.pageQuicklook = pageQuicklook;
})();
