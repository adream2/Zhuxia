(() => {
/* ---------- 输入法提示（ImTip 式） ---------- */

/* 模块自己的 patch：只写 tip 段，保持 settings.yaml 稀疏 */
const tpatch = (obj) => save("tip", obj);

function pageTip() {
  const v = S.tip || {};
  const rt = v.runtime || {};
  const off = !v.enabled;
  const sticky = (v.mode || "sticky") !== "flash";

  const frag = document.createDocumentFragment();
  frag.append(h("h1", "", "输入法提示"));
  frag.append(h("p", "sub",
    "在能打字的地方，紧贴输入光标显示当前输入状态：中/英、全角半角、中英标点、大写 / 小键盘。" +
    "光标移动它跟着走；拿不到光标的输入框贴在框内右上角，不压正在打的字——不用再靠猜。"));

  const status = !rt.alive
    ? "常驻进程没有运行：开关会在下次启动时生效"
    : !rt.window
      ? "提示窗还没起来：可看 logs/ 确认是否被安全软件拦了"
      : "提示窗已就绪 · 键盘钩子" + (rt.hook ? "已安装" : "未安装（只能手动呼出）");
  frag.append(h("p", "sub", status));

  /* ---- 开关与显示方式 ---- */
  const c0 = h("div", "card");
  c0.append(row("启用输入法提示", "关闭后轮询与钩子立即停止上报，正在显示的卡片一并收起",
    sw(!!v.enabled, (on) => tpatch({ enabled: on }))));
  c0.append(row("显示方式", "常驻跟随 = 贴着光标一直显示（推荐）；闪一下 = 状态变化时短暂出现",
    seg([["sticky", "常驻跟随光标"], ["flash", "变化时闪一下"]], v.mode || "sticky",
      (x) => tpatch({ mode: x })), off));
  c0.append(row("没有光标时兜底", "控制台、游戏、部分网页输入框不报告光标位置；开启后在屏幕角落常驻（位置跟随下面的「闪一下」设置）",
    sw(!!v.cornerFallback, (x) => tpatch({ noCaret: x ? "corner" : "hide" })), off));
  frag.append(c0);

  /* ---- 显示内容 ---- */
  frag.append(h("h2", "", "显示内容"));
  frag.append(h("p", "sub", "全角与标点默认关：它们变化不频繁，一直挂在光标边反而吵。"));
  const c1 = h("div", "card");
  c1.append(row("中 / 英", "只有前台窗口存在输入法上下文时才显示；控制台、游戏里通常没有",
    sw(v.showIme !== false, (x) => tpatch({ showIme: x })), off));
  c1.append(row("全角 / 半角", "输入法的全角模式", sw(!!v.showShape,
    (x) => tpatch({ showShape: x })), off));
  c1.append(row("中文 / 英文标点", "输入法的标点模式", sw(!!v.showPunct,
    (x) => tpatch({ showPunct: x })), off));
  c1.append(row("锁定键", "大写 / 小键盘 / 滚动锁，仅在这三项开着时显示",
    sw(v.showLocks !== false, (x) => tpatch({ showLocks: x })), off));
  frag.append(c1);

  /* ---- 闪一下模式的位置与时长（常驻模式下无关，直接禁用） ---- */
  frag.append(h("h2", "", "闪一下模式（可选）"));
  frag.append(h("p", "sub", "只在「变化时闪一下」模式下生效；常驻跟随模式下卡片永远贴着光标。"));
  const c2 = h("div", "card");
  c2.append(row("位置", "闪一下时出现在哪：跟随光标 / 六个固定位置",
    seg([["caret", "跟随光标"], ["top-left", "上左"], ["top-center", "上中"], ["top-right", "上右"],
         ["bottom-left", "下左"], ["bottom-center", "下中"], ["bottom-right", "下右"]],
      v.position || "caret",
      (x) => tpatch({ position: x })), off || sticky));

  const dur = document.createElement("input");
  dur.type = "number";
  dur.min = "400"; dur.max = "6000"; dur.step = "100";
  dur.value = String(v.durationMs || 1500);
  dur.style.width = "84px";
  // 清空输入框时 parseInt 会得到 NaN，JSON 里变成 null —— 后端当"没写"处理，
  // 值会悄悄回默认。这里直接不发，让用户看到的是自己填的内容。
  dur.onchange = () => {
    const n = parseInt(dur.value, 10);
    if (Number.isFinite(n)) tpatch({ durationMs: n });
  };
  c2.append(row("停留时长", "闪一下停留多久（400–6000 ms）", dur, off || sticky));
  frag.append(c2);

  /* ---- 外观与触发 ---- */
  frag.append(h("h2", "", "外观与触发"));
  const c3 = h("div", "card");

  const fs = document.createElement("input");
  fs.type = "number";
  fs.min = "9"; fs.max = "32";
  fs.value = String(v.fontSize || 13);
  fs.style.width = "72px";
  fs.onchange = () => {
    const n = parseInt(fs.value, 10);
    if (Number.isFinite(n)) tpatch({ fontSize: n });
  };
  c3.append(row("跟随对象", "跟随输入光标 = 贴在光标旁（原生输入框最准）；跟随鼠标 = 卡片跟着鼠标走，适合聊天输入框这类不给光标位置的应用",
    seg([["caret", "跟随输入光标"], ["mouse", "跟随鼠标"]], v.follow || "caret",
      (x) => tpatch({ follow: x })), off));

  c3.append(row("卡片方位", "有光标时：右上（默认，不压正在输入的这一行）/ 上方 / 下方；拿不到光标的输入框统一贴在框内右上角",
    seg([["right", "右上"], ["above", "上方"], ["below", "下方"]], v.anchor || "right",
      (x) => tpatch({ anchor: x })), off));

  c3.append(row("字号", "逻辑像素，按 DPI 缩放（9–32）", fs, off));

  const hkOff = !(v.hotkey || "").trim();
  const hkHint = hkOff
    ? "已关闭；随时可以重新打开，至少要带一个修饰键"
    : (v.hotkeyError
      ? v.hotkeyError + (v.hotkeyActive ? "，实际 " + v.hotkeyActive : "")
      : (v.hotkeyActive ? "已生效：" + v.hotkeyActive : "等待常驻进程注册；至少要带一个修饰键"))
      + (v.hotkeyWarning ? "。⚠ " + v.hotkeyWarning : "");
  c3.append(row("呼出热键", "随时按一下检查当前状态。" + hkHint,
    hkInput(v.hotkey, "Ctrl+Alt+I", (x) => tpatch({ hotkey: x })), off));

  const test = h("button", "btn primary", "立即显示一次");
  test.onclick = async () => {
    try {
      const ok = await inv("tip_preview");
      toast(ok ? "已让常驻进程刷新一次" : "常驻进程没在运行，先启动驻匣");
    } catch (_) { /* 全局 inv 已提示 */ }
  };
  c3.append(row("预览", "改完外观不用等状态变化，直接看效果", test, off));
  frag.append(c3);

  /* ---- 边界说明 ---- */
  frag.append(h("h2", "", "什么情况下不显示"));
  const c4 = h("div", "card");
  [
    ["没有输入光标", "控制台、部分游戏不报告光标位置：默认收起（可在上面开角落兜底）。"],
    ["没有输入法上下文", "该窗口不用 IME：只显示锁定键，不猜中/英；三项锁定键都关时就什么都不显示。"],
    ["不在输入位置", "焦点切到按钮、列表、桌面等没有光标的地方，150ms 内自动收起。"],
    ["卡片挡住鼠标", "不会：它点击穿透，点行尾、拖选文字都照常交给下面的程序。"],
    ["热键被占用", "注册失败只写日志（可能被别的程序抢了），不影响常驻显示。"],
    ["富文本输入框", "聊天软件的富文本框（contenteditable）不提供光标坐标：卡片贴在输入框内的右上角，不遮字；想让它动起来可切「跟随鼠标」。"],
    ["程序注入的按键", "手势、边缘滚动注入的按键不算用户操作，不会触发重算。"],
  ].forEach(([k, d]) => {
    const r = h("div", "row");
    const t = h("div", "text");
    t.append(h("div", "label", k));
    t.append(h("div", "hint", d));
    r.append(t);
    c4.append(r);
  });
  frag.append(c4);

  return frag;
}

window.pageTip = pageTip;
})();
