# 宣传页（GitHub Pages）

`site/` 是宣传页的全部源码：一个构建脚本 + 一份文案 + 一套按源码复刻的界面。
页面在发布时由 CI 自动重建并部署，日常不需要手工改 HTML。

## 触发方式

| 触发 | 入口 | 做什么 |
| --- | --- | --- |
| 发版 | `release.yml` 的 `site` job | 建好标签、发完 Release 后，用新版本重建页面并部署 |
| 手动 | Actions →「宣传页」→ Run workflow | 首次上线、或改完站点想立刻看效果 |
| 改站点 | push 到 `main` 且改动在 `site/**` | 自动重建部署 |

`release.yml` 里的 `site` job 只在 `create_release=true 且 draft=false` 时执行。
用草稿发布的话，等人工点了「发布」之后再手动跑一次「宣传页」。

> 为什么不用 `on: release: published`：Release 是用默认 `GITHUB_TOKEN` 创建的，
> GitHub 不会因为 `GITHUB_TOKEN` 的动作再触发另一个 workflow。所以这一步必须
> 写在发布流程内部。

## 界面复刻区块（#ui）

页面里所有界面都不是截图，是 `site/replica.css` 按 Rust 源码里的绘制常量重画的 HTML/CSS。
首屏剪贴板面板 + 任务栏条，加上 `#ui` 里六张卡（设置面板 / 识别结果窗 / 元素识别 /
任务栏条 2× / 标注工具条 / 手势轨迹），全部可交互——不是"点一下换个颜色"，
是把那个功能真能干的事都做出来：

| 复刻件 | 数据属性 | 能干什么 |
| --- | --- | --- |
| 剪贴板面板 | `[data-zcb]` | 七个分组真过滤、搜索框真筛条目；↑↓ 换行、回车/双击真"粘贴"到底栏提示，`Ctrl+C` 复制选中行 |
| 识别结果窗 | `[data-zocr]` | 正文 `contenteditable` 能改；表格 / 整理 / 翻译（带 ▾ 语言菜单）/ AI 整理四个动作各自换一套正文与副标题；再点还原；「复制全部」真写剪贴板 |
| 元素识别 | `[data-zel]` | 悬停按 35% 压暗、框住光标下的元素；滚轮在「元素 → 行 → 内容区 → 窗口」四层循环，气泡跟着换名字/尺寸/动作；气泡里的 复制文本 / 复制信息 / 存图标 真能点，点完那格闪成「已复制」1.2 秒 |
| 任务栏监视条 | `[data-ztb]` | 六个数字每 900ms 走一格（CPU/内存/磁盘/显存/上下行），整行 hover 有底 |
| 设置面板 | `[data-zset-nav]` | **七页**真翻（外观/流量/剪贴管理/截图/图片转换/图标提取/关于），翻页滚回顶部；开关真拨；禁用的行点了置灰并联动父开关；`[data-seg]` 单选、`[data-chips]` 多选；`[data-order]` 的 ↑↓ 真换 DOM 顺序；禁止清单能加能撤、计数跟着走；`[data-toast]` 弹 1.9s；图片转换走进度条并出真实体积差；图标提取铺开七档尺寸 |
| 截图工具条 | `[data-za-bar]` | 六个工具单选；四角手柄真拖（拖左上角时左边缘跟着走、不许出画面），尺寸标签实时算；选矩形工具后在选区里能拖出一个红色标注框（3px，`default_width()`），且不会画出选区；撤销/重做管用 |
| 手势轨迹 | `[data-zgh]` | 点右边四个方向，折线路径、端点、胶囊气泡一起换；也能直接用鼠标在画布上拖一笔，松手按首末位移判方向 |

所有交互都只依赖键盘和鼠标，不联网、不引第三方脚本。改动后按下面的「复刻的规矩」核对。

### 复刻的规矩（改的时候别破坏）

- **1 CSS px = 1 DIP**。软件按 96 dpi 一比一画，所以这里写的 `1px` 就是源码里的
  `1.0`，不用换算；`crates/*/src/*.rs` 里所有尺寸常量都是 DIP。
- **每个数值都要能回溯**。写 `height: 46px` 就得能指出这是 `panel.rs` 的 `HEADER_H`；
  颜色取自 `zx-ui/src/theme.rs`（浅色 Palette）与 `capture/src/design.rs`（Tokens LIGHT）。
  估出来的数不算数——宁可留注释 `/* panel.rs: ROW_H */`。
- **要适配容器就用 `--z` 整体缩放**，不许改内部数值：

  ```css
  .ui-set-fit { --z: 0.82; }   /* 820px 的面板塞进窄栏 */
  ```

  `.zfit { zoom: var(--z, 1) }` 包在外层，里面 820 × 560 一个数都不动。
  窄屏断点 1100 / 960 / 760 只调 `--z`。
- **文案里的数字要和复刻一致**。卡片下面 `ui-note` 写的「任务栏条 232 × 52」
  必须等于 CSS 里的实际尺寸，改了 CSS 记得同步这句话。
- **不引外部依赖**：没有字体、没有图片、没有 CDN。字体栈写
  `"Microsoft YaHei UI", "Segoe UI", system-ui`——就是软件用的那个。
- 交互脚本是 `template.html` 末尾**单个 IIFE**，每个复刻件自己找自己，
  同一份窗口在页面上摆几份互不影响；
- **模板里不能出现双花括号开头的片段**：`verify()` 会把大写占位符当成没替换直接报错。
- **改完必须跑冒烟测试**：`python tools/site_smoke.py`。它会点分组、输搜索、切翻译、
  翻设置七页、拨开关、拖手柄、画矩形、悬停滚轮、拖手势，然后打印 `key=value`（40+ 项）。
  全部 `true` / 非 0 / 无 `ERROR` 才算过。
  它同时盯着两条底线：产物里不能出现 `shots/` 截图（`page.shots=0`）、不能横向溢出
  （`page.overflow=0`）。这一条不是走形式——复刻件的交互共用一个 IIFE，
  顶层 `var` 重名会**静默**互相覆盖，冒烟测试就是为了逮这个。
- 桌面预览用无头 Edge 截图核对：

```bash
"/c/Program Files (x86)/Microsoft/Edge/Application/msedge.exe" \
  --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
  --virtual-time-budget=2500 --window-size=1280,4400 \
  --screenshot=out.png "file:///E:/WorkBuddy/Zhuxia/_site/index.html"
```

  注意无头窗口有最小宽度（设 430 实际视口是 477），窄屏核对要用 `scrollWidth`
  判断有没有真溢出，别只看截图裁切。`--screenshot=` 必须给绝对路径，
  相对路径会被拒绝写入。

## 使用场景区块（#scenes）

`template.html` 里三张卡片，每张是「场景标签 + 标题 + 四步流程 + 一句收尾」。
步骤用 CSS 计数器画编号圆点和竖线，没有图片。文案里的动作要和 `#ui` 的复刻对得上——
改了一条流程，记得回头看一眼对应的界面还在不在。

## 各环节实现

```text
Cargo.toml 版本号 ─┐
gh api releases  ─┼─▶ site/build.py ─▶ _site/index.html ─▶ upload-pages-artifact ─▶ deploy-pages
git log 提交历史 ─┤            │
site/pay/*.png   ─┘            ├─▶ _site/pay/*.png
site/art.py      ─┘            ├─▶ _site/replica.css
                               └─▶ _site/assets/og.png
```

- **版本号**：只读 `Cargo.toml` 的 `[workspace.package] version`，和 exe 的 VERSIONINFO、
  界面显示同源，不存在第二处需要同步的地方。
- **下载渠道**：`gh api repos/{repo}/releases` 取发布列表，按标签最右位分流——
  `0` 归正式版、`1` 归预览版（规则见 `docs/ARCHITECTURE.md`「版本号」）。
  每个渠道取该渠道里版本最高的一个，链接指向 Release 里的
  `zhuxia-<版本>-win-x64.zip`；没有发布时显示「等待首次发布」占位。
- **更新日志**：`git log <上一个标签>..<本标签> --no-merges --pretty=%s`，
  逐版本汇总提交标题。没有标签时退化成「开发中」条目，列出当前分支最近提交。
- **界面**：`site/replica.css` 按 Rust 源码的绘制常量复刻（见上文「界面复刻区块」）。
  早先这里用真机截图，但截图会跟版本脱节（`site/shots/` 里那几张还停在 v0.0.1），
  换个主题色就得重拍一遍；改成复刻后，界面常量一变，构建出来的图跟着变。
- **文案**：`site/content.py`（功能清单、卖点、页脚），不随版本变化。
- **页面**：`site/template.html` 骨架 + `site/style.css` + `site/replica.css`，
  无外部字体与 CDN，响应式断点 1100 / 960 / 760。

## 需要的一次性配置

1. 仓库 **Settings → Pages → Build and deployment → Source** 选 **GitHub Actions**。
   没开这一步，`configure-pages` 会直接报错提示。
2. 工作流权限用默认的 `GITHUB_TOKEN` 即可，不需要额外 Secret：
   - `pages: write` + `id-token: write` 用于部署；
   - `contents: read` 用于读发布列表。
3. 自定义域名（当前是 `zhuxia.ztsite.com`）见下一节，**域名本身不靠仓库文件生效**。

## 自定义域名

线上域名：**https://zhuxia.ztsite.com/**（`adream2.github.io/Zhuxia/` 会 301 过来）。

域名有两个落点，别混：

| 落点 | 位置 | 说明 |
| --- | --- | --- |
| 页面地址（生效的那份） | 仓库 **Settings → Pages → Custom domain** | 用 Actions 发布时 GitHub **忽略**产物里的 CNAME 文件，域名存在这里 |
| DNS | 域名商后台 | `CNAME  zhuxia  →  adream2.github.io`（不要带仓库名） |

所以"部署后域名丢失"在 Actions 发布下不会发生：部署只换产物，不碰 Pages 设置。
真正会错的是**页面里的绝对地址**——那由 `SITE_DOMAIN` 决定。

`SITE_DOMAIN` 写在工作流顶层（唯一来源）：

```yaml
env:
  SITE_DOMAIN: zhuxia.ztsite.com
```

`.github/workflows/pages.yml` 和 `.github/workflows/release.yml` 的 site job 各有一份，
**改域名要同时改这两处**。构建脚本据此产出：

- `SITE_DOMAIN` 优先于 `configure-pages` 的 `base_url`：后者读的是 Pages 设置，
  没保存成功时会给出 `github.io` 甚至空串，照抄就会把 canonical 指到跳转前的旧地址；
- 产物根目录写一份 `CNAME`（纯域名、无协议、无斜杠）。Actions 发布下它被忽略，
  留着是为了"万一改成从分支发布"不用再补；
- 绑了域名后 `verify()` 会拦住两种情况：产物里还有 `github.io` 的绝对地址、
  `CNAME` 内容不是纯域名。

上线后自检（各返回 200 且内容为域名即正确）：

```bash
curl -s https://zhuxia.ztsite.com/ | grep -o 'rel="canonical" href="[^"]*"'
curl -s https://zhuxia.ztsite.com/sitemap.xml | head -4
curl -sI https://adream2.github.io/Zhuxia/ | grep -i location   # 应为 301 → 域名
```

HTTPS 证书由 GitHub 自动签发，Pages 设置里勾上 **Enforce HTTPS**；
若域名刚解析好，证书可能要等几分钟到一小时。

## 本地预览

```bash
python site/build.py --out _site      # 生成到 _site/
python -m http.server -d _site 8787   # 打开 http://127.0.0.1:8787/
```

本地没有 `GH_TOKEN` 时，发布列表退化成用 git 标签，链接按命名规则拼出来，
所以没发过版的仓库也能完整预览。

## 目录

```text
site/
  build.py        # 入口：取数据 → 生成素材 → 渲染 HTML
  art.py          # 只生成 og.png（标准库写 PNG）
  pay/            # 打赏二维码原图（wechat.png / alipay.png，400×400，原样拷进产物 pay/）
  content.py      # 文案与功能清单
  template.html   # 页面骨架（{{占位符}} 由 build.py 替换）
  style.css       # 站点自身的样式
  replica.css     # 界面复刻：软件 UI 的 1:1 CSS（1px = 1 DIP）
```

`pay/` 是页面里唯一"不是生成出来的"图片目录：换收款码直接替换这两个文件即可，
文件名保持小写（Linux CI 区分大小写），`verify()` 会检查它们在产物里存在且非空。

## SEO / GEO

页面除了给人看，也要让搜索引擎和生成式引擎读得懂。以下产物全部在构建时生成：

| 产物 | 作用 |
| --- | --- |
| title / description / canonical | 基础收录信息，canonical 用 SITE_URL 拼绝对地址 |
| Open Graph + Twitter Card | 分享卡片，配 `assets/og.png`（1200×630） |
| JSON-LD | `SoftwareApplication` / `WebSite` / `FAQPage` 三段结构化数据 |
| `robots.txt` | 显式放行 GPTBot、ClaudeBot、PerplexityBot、Google-Extended 等抓取器 |
| `sitemap.xml` | 单页站点地图，lastmod = 构建日期 |
| `llms.txt` | 给大模型看的站点摘要（llmstxt.org 约定）：基本信息、功能、下载、版本规则、FAQ |
| `feed.xml` | 每个版本一条 RSS，更新日志的机器可读版本 |
| `site.webmanifest` | 名称、主题色、图标，支持添加到桌面 |

GEO 的写法约定：每条 FAQ 都是「一句问 + 一段能直接摘走的事实陈述」，不写「可能」「或许」；
首屏摘要一句话讲清平台、功能范围、技术栈与授权，方便被整段引用。

`og.png` 由 `art.og_image()` 用标准库现场生成（渐变 + 网格 + 居中的应用图标），
不依赖 Pillow，也不为中文标题往仓库里塞字体——标题交给 `og:title`。

## 站点图标

直接用软件自己的图标，不另画一套，避免与 exe 图标不一致：

| 用途 | 文件 |
| --- | --- |
| 浏览器标签（多尺寸） | `favicon.ico` ← `assets/icons/zhuxia.ico` |
| 标签页 / 导航栏 | `assets/icon-32.png`、`assets/icon-64.png` |
| apple-touch-icon | `assets/icon-256.png` |
| manifest / 桌面图标 | `assets/icon-256.png`、`assets/icon-512.png` |

## 站点根地址

`SITE_DOMAIN`（绑了自定义域名）> `SITE_URL`（带协议的完整地址）> 按仓库推断
`https://<owner>.github.io/<repo>/`。它决定 canonical / og:url / og:image /
sitemap / robots / feed / llms.txt 里的绝对地址，**只在这一个函数里推导**，
各文件都只是把它拼进去，没有第二份硬编码。

`SITE_URL` 只认 `http(s)://` 开头，别的值（空串、`/`）一律回退到推断值——
CI 里 `configure-pages` 取不到配置时会给出这些值，照抄会把整页地址变成根路径。

## 界面复刻的对齐方式（replica.css）

改动界面复刻时按这个顺序核对，别凭印象：

1. **找常量**。`crates/<模块>/src/*.rs` 里 `const HEADER_H: i32 = 46;` 这类，
   单位是 DIP；`draw_*` 函数里的实参也是。窗口尺寸在 `fit_height` / `W` 之类的函数里算。
2. **找颜色**。浅色主题在 `crates/zx-ui/src/theme.rs`（`Palette`），
   截图/标注类的在 `crates/capture/src/design.rs`（`Tokens::LIGHT`）。
   半透明值写成 `rgba()`，源码里的 `0x1A000000` 就是 `rgba(0,0,0,.102)`。
3. **写进 replica.css**，按 `.z<模块>` 前缀分组，组头注释里写明出自哪个文件哪个常量。
4. **改完跑冒烟测试 + 截一张**：

```bash
python site/build.py && python tools/site_smoke.py
```

  冒烟只保证"点得动"，长得对不对得看截图。

### 已经踩过的坑

- **`.za-sel` 的背景不能是不透明的**。选区的遮罩靠
  `box-shadow: 0 0 0 9999px rgba(0,0,0,.6)` 画在外面，`background` 必须是
  `transparent`，否则正文被盖住，只剩一块白板。
- **舞台要有宽度**。`.za-scene` 只有 `height` 时，里面的绝对定位子元素没有内在尺寸
  可依，整块会塌成黑的。写 `width: 100%`，并让 `.ui-card:not(.wide) .ui-stage` 居中。
- **居中的浮层别用 `translateX(-50%)`**。工具条要缩（`zoom`）时 shrink-to-fit 宽度
  算错，会挤成两行。改成 `left:0; right:0; justify-content:center` + `white-space:nowrap`。
- **`44px` 以上的窗口要算总高**。设置面板原来写了三组卡片，560 装不下第三组，
  底部被静默裁掉——不报错，只是看不见。加内容前先手算 `44 + padding + 各行高`。
- **复刻件的交互脚本里别用宽泛的顶层 `var`**（`box`、`pad`、`el`）。一个 IIFE 里
  重名会静默覆盖，表现为"某一块点了没反应"。
- **定位父级不是舞台时别拿舞台的 rect 去减**。悬停框在 `.zel` 里（`.zel` 是
  `position:relative`），气泡在 `.ui-stage` 里。用舞台的 `left/top` 算框的位置，
  框会整体偏出去半个面板——不报错，只是框在错的地方。
- **气泡要跟着光标放，不能钉在元素上方**。层级一升到"内容区"，框顶上就是标题栏，
  `top = 元素顶 - 34` 变成负数，翻到下方又落在窗口下沿之外被 `overflow:hidden`
  吃掉——看起来就是"滚了一下气泡消失"。按 `overlay.rs` 的做法：
  `y - 24 - 6 > 0 ? 上方 : 下方`，再把 `x` 夹回可视区。
- **舞台顶部要留出角标的位置**。`.zel-lv`（第 n / 4 层）是 `top: -22px`，
  `.ui-desk` 的 `padding-top` 小于它就会被裁掉一半。

### 隐私

复刻里出现的所有文本都是手写的假数据：没有本机路径、没有显示器型号、
没有真实文件名 / 仓库名 / token。加条目时守住这条——这比截图时代省事，
但也更容易随手粘一段真的进去。

刷新完在本地看效果：

```bash
python3 site/build.py --out _site
```

为什么不再用截图：抓 GUI 要拉起 WebView2、要有交互式桌面会话，CI 里跑不了；
文件随仓库提交又必然和版本脱节（那几张停在 v0.0.1）。界面常量一改，
`replica.css` 跟着改，构建出来的图自动是对的。og 图仍然由 `art.py` 现场生成。
