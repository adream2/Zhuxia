(() => {
/* ---------- 通用（自 app.js 拆出）：主题 / 启动 / 更新 ---------- */

/* 更新状态：面板进程里有一份状态机（检查 / 下载 / 校验 / 安装），这里只负责
 * 触发、轮询与展示。为什么不把检查放前端：GitHub 直连经常 8 秒超时，
 * 前端自己 fetch 既拿不到系统代理，也没法在关掉面板后继续。
 */
let UPD = null;              // 最近一次 update_state 的结果
let UPD_TIMER = null;        // 轮询定时器（只在 checking/downloading/preparing 时开）
let UPD_SIG = "";            // 上次画出来的状态签名，避免无意义重绘
let UPD_AUTO = false;        // 本次面板会话是否已经自动查过
let UPD_SPEED = { t: 0, got: 0, bps: 0 };

function updSig(s) {
  return s
    ? [s.phase, s.got, s.size, s.stage, s.error, s.latest, s.asset].join("|")
    : "";
}

function updBusy(s) {
  // installing 也要继续轮询：安装器被拒时后端会把状态改回 failed 并保住面板，
  // 不轮询的话界面会一直停在"正在退出并安装…"，用户看不到真实原因。
  return !!s && (s.phase === "checking" || s.phase === "downloading"
    || s.phase === "preparing" || s.phase === "installing");
}

/* 轮询：只在"有活干"的时候跑；停下来就不会每 400ms 打一次 IPC。 */
async function updPoll() {
  let s = null;
  try { s = await inv("update_state", undefined, { quiet: true }); } catch (_) { return; }
  // 下载速度：用两次采样的差值算，后端不必维护计时器
  if (s.phase === "downloading" && UPD && UPD.phase === "downloading") {
    const now = performance.now();
    const dt = now - UPD_SPEED.t;
    if (UPD_SPEED.t && dt > 120 && s.got >= UPD_SPEED.got) {
      UPD_SPEED.bps = ((s.got - UPD_SPEED.got) * 1000) / dt;
    }
    UPD_SPEED.t = now;
    UPD_SPEED.got = s.got;
  } else {
    UPD_SPEED = { t: 0, got: 0, bps: 0 };
  }
  UPD = s;
  const sig = updSig(s);
  if (sig !== UPD_SIG) {
    UPD_SIG = sig;
    updPaint();
  }
  if (updBusy(s)) {
    if (!UPD_TIMER) UPD_TIMER = setInterval(updPoll, 400);
  } else if (UPD_TIMER) {
    clearInterval(UPD_TIMER);
    UPD_TIMER = null;
  }
}

/* 进入页面时同步一次后端状态（如果面板之前就在下载，回到本页能接着看进度）。 */
function updEnter() {
  setTimeout(async () => {
    if (!document.getElementById("upd-body")) return; // 已经切走了
    await updPoll();
    if (!UPD_AUTO) {
      UPD_AUTO = true;
      // 后台静默检查一次：用户点开设置就能看到"发现新版本"，
      // 而不是一行"尚未检查"逼他再点一次按钮。
      if (UPD && UPD.phase === "idle") {
        try { await inv("update_check", undefined, { quiet: true }); } catch (_) {}
        UPD_SIG = "";
        await updPoll();
      }
    }
    updPaint();
  }, 40);
}

function updPaint() {
  const box = document.getElementById("upd-body");
  if (!box || !UPD) return;
  const s = UPD;
  const frag = document.createDocumentFragment();

  const pct = s.size > 0 ? Math.min(100, Math.round((s.got / s.size) * 100)) : 0;
  let title = "";
  let sub = "";
  let err = "";
  switch (s.phase) {
    case "idle":
      title = "尚未检查更新";
      sub = "启动时会自动检查一次（可在上面关闭）；也可以手动检查。";
      break;
    case "checking":
      title = "正在检查更新…";
      sub = "正在连接 GitHub，最多等 8 秒。";
      break;
    case "latest":
      title = `已是最新版本 v${s.current}`;
      sub = s.latest && s.latest !== s.current ? `上游最新：v${s.latest}` : "上游没有更新的版本";
      break;
    case "available":
      title = `发现新版本 v${s.latest}`;
      sub = `当前 v${s.current}${s.asset ? " · " + s.asset : ""}${s.size ? " · " + fmtBytes(s.size) : ""}`;
      break;
    case "downloading":
      title = `正在下载 v${s.latest}`;
      sub = `${fmtBytes(s.got)} / ${s.size ? fmtBytes(s.size) : "…"}${UPD_SPEED.bps > 0 ? " · " + fmtBytes(UPD_SPEED.bps) + "/s" : ""}`;
      break;
    case "preparing":
      title = `正在准备安装 v${s.latest}`;
      sub = s.stage || "处理安装包…";
      break;
    case "ready":
      title = `v${s.latest} 已下载并就绪`;
      sub = "安装包已通过 SHA256 校验（与官方发布的 SHA256SUMS.txt 一致）。点下面按钮后驻匣会退出，替换程序文件并自动重启。";
      break;
    case "installing":
      title = "正在退出并安装…";
      sub = "几秒后驻匣会自动重启；如果 15 秒内没起来，手动打开一次即可（旧版本备份在 update/backup/）";
      break;
    case "failed":
      title = s.failedAt === "download"
        ? "下载 / 安装准备失败"
        : s.failedAt === "install"
          ? "安装失败"
          : "检查更新失败";
      sub = "";
      err = s.error || "未知错误";
      break;
  }

  frag.append(h("div", "upd-title", title));
  if (sub) frag.append(h("div", "upd-sub", sub));

  // 来源是固定的：更新只从 GitHub 官方发布取，没有镜像选项（安全原因，见后端注释）
  if (s.phase !== "idle") {
    frag.append(h("div", "upd-note", "来源：GitHub 官方发布 · 已强制 SHA256 校验"));
  }

  if (s.phase === "available" && s.notes) {
    const notes = h("div", "upd-notes", s.notes);
    frag.append(notes);
  }

  if (s.phase === "downloading" || s.phase === "preparing") {
    const track = h("div", "upd-track");
    const bar = h("div", "upd-bar");
    bar.style.width = (s.phase === "preparing" ? 100 : pct) + "%";
    track.append(bar);
    const label = h("div", "upd-sub", s.phase === "preparing" ? (s.stage || "准备中…") : `${pct}%`);
    frag.append(track, label);
  }

  if (err) frag.append(h("div", "upd-err", err));

  const actions = h("div", "upd-actions");
  const btn = (text, primary, fn, disabled) => {
    const b = h("button", "btn" + (primary ? " primary" : ""), text);
    if (disabled) b.disabled = true;
    b.onclick = fn;
    return b;
  };
  const doCheck = async () => {
    UPD_SIG = "";
    UPD = { ...(UPD || {}), phase: "checking" };
    updPaint();
    try { await inv("update_check"); } catch (_) {}
    await updPoll();
  };
  const doDownload = async () => {
    UPD_SIG = "";
    UPD = { ...(UPD || {}), phase: "downloading", got: 0 };
    updPaint();
    try { await inv("update_download"); } catch (_) {}
    await updPoll();
  };
  const doInstall = async () => {
    try { await inv("update_install"); } catch (_) { return; }
    UPD.phase = "installing";
    updPaint();
    // 继续轮询：安装器可能当场失败，那时后端会退回 failed 并把错误摆出来
    await updPoll();
  };
  const openPage = () => inv("open_url", { url: s.page });

  switch (s.phase) {
    case "available":
      actions.append(btn("下载并安装", true, doDownload));
      if (s.page) actions.append(btn("打开发布页", false, openPage));
      break;
    case "downloading":
    case "preparing":
      actions.append(btn("下载中…", false, () => {}, true));
      actions.append(btn("打开更新目录", false, () => inv("update_open_dir")));
      break;
    case "ready":
      actions.append(btn("立即重启并安装", true, doInstall));
      actions.append(btn("打开发布页", false, openPage));
      break;
    case "installing":
      break;
    case "checking":
      actions.append(btn("检查中…", false, () => {}, true));
      break;
    case "failed":
      actions.append(btn(s.failedAt === "install" ? "重新检查" : "重试", true, doCheck));
      if (s.page) actions.append(btn("打开发布页", false, openPage));
      actions.append(btn("打开更新目录", false, () => inv("update_open_dir")));
      break;
    default:
      actions.append(btn(s.phase === "latest" ? "重新检查" : "检查更新", true, doCheck));
  }
  if (actions.childElementCount) frag.append(actions);
  box.replaceChildren(frag);
}

function pageGeneral() {
  const v = S.view;
  const frag = document.createDocumentFragment();
  frag.append(h("h1", "", "通用设置"), h("p", "sub", HINTS.general[0]));

  // 程序默认以管理员运行，而便携版通常解压在用户可写的目录里（下载/桌面）。
  // 这个组合没法靠代码消掉：同用户的任何进程都能改写那里的 exe、settings.yaml 甚至 OCR 模型。
  // 能做的只有如实告知，并给出可操作的收紧方式。
  if (v.runDirWritable) {
    frag.append(h("h2", "", "安全"));
    const warn = h("div", "card");
    warn.append(row("程序目录当前用户可写",
      "本程序以管理员身份运行，但 exe 所在目录普通用户能改写——同用户的其它程序因此可以替换 exe、"
      + "settings.yaml 或 OCR 模型文件。想收紧的话，把整个程序目录移到 C:\\Program Files 这类位置"
      + "（或换个只读目录）再运行；保持在解压目录使用也可以，只是这一层保护没有。"));
    frag.append(warn);
  }

  frag.append(h("h2", "", "主题"));
  const c1 = h("div", "card");
  c1.append(row("深浅色", "跟随系统或强制指定；同时作用于任务栏、剪贴板面板与本设置窗口",
    seg([["system", "跟随系统"], ["light", "浅色"], ["dark", "深色"]], v.theme,
      (x) => patch({ theme: x === "system" ? null : x }))));
  frag.append(c1);

  frag.append(h("h2", "", "启动"));
  const c2 = h("div", "card");
  c2.append(row("开机自启", "登录后用计划任务以最高权限启动", sw(v.autoStart, (x) => inv("set_autostart", { on: x }).then((s) => { S = s; render(); }))));
  c2.append(row("启动时检查更新", "后台读 GitHub Releases 的最新版本；没有新版本时安静退出，失败只写日志",
    sw(v.updateCheck, (x) => patch({ updateCheckEnabled: x }))));
  frag.append(c2);

  frag.append(h("h2", "", "更新"));
  const c3 = h("div", "card");
  c3.append(row("更新源", "固定为 GitHub 官方发布页，不可更改。镜像加速已移除——镜像能同时替换安装包与校验文件，无法保证装上去的是官方版本",
    h("div", "hint", v.updateRepo || "adream2/Zhuxia"), true));
  frag.append(c3);

  /* 状态卡片：标题 + 说明 + 进度 + 错误 + 操作按钮，全部由 updPaint 按后端状态重画。 */
  const status = h("div", "card upd");
  const body = h("div");
  body.id = "upd-body";
  body.append(h("div", "upd-title", "正在读取更新状态…"));
  status.append(body);
  frag.append(status);

  // 进来就同步一次 + 跑一次后台检查（每个面板会话只自动查一次）
  updEnter();

  return frag;
}

window.pageGeneral = pageGeneral;
})();
