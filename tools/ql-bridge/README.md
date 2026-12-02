# QuickLook 插件兼容 PoC

验证「驻匣能不能直接跑 QuickLook 的插件」。结论：**能，但必须在独立进程里宿主 .NET + WPF**，
并且要自己实现一份 `QuickLook.Common` 兼容程序集。本目录是这个验证的完整实现。

## 结构

```
tools/ql-bridge/
├── QuickLook.Common/     # 干净室兼容程序集（AssemblyName=QuickLook.Common，net48）
│   ├── Plugin/IViewer.cs            # 插件契约（Priority/Init/CanHandle/Prepare/View/Cleanup）
│   ├── Plugin/ContextObject.cs      # ViewerContent / PreferredSize / Title / Theme / IsBusy…
│   ├── Plugin/Themes.cs             # None, Dark, Light（顺序必须与官方一致）
│   ├── Plugin/MoreMenu/             # IMoreMenu / IMoreMenuExtended / IMenuItem
│   ├── Commands/RelayCommand.cs     # RelayCommand / AsyncRelayCommand
│   ├── Helpers/                     # SettingHelper / TranslationHelper / ProcessHelper / OSThemeHelper / WindowHelper
│   ├── ExtensionMethods/            # EnumerableExtensions / TypeExtensions
│   └── Styles/                      # MainWindowStyles.xaml（插件按 URI 引用，含 19 个资源 key）
├── QlBridge/             # 宿主：扫描插件、反射加载、承载 ViewerContent、可 SetParent 嵌入
└── DemoViewer/           # 自写插件（.demo），用于验证「外部插件」链路
```

## 用法

```bash
# 构建（需要 .NET SDK 8；net48 引用程序集由 NuGet 包提供）
cd tools/ql-bridge
dotnet build QlBridge/QlBridge.csproj -c Debug

# 列出能加载的插件（默认扫 %APPDATA%\pooi.moe\QuickLook\QuickLook.Plugin，可 --dir 覆盖）
QlBridge/bin/Debug/net48/QlBridge.exe --list --dir "<QuickLook.Plugin 目录>"

# 只跑生命周期，不建窗口（给脚本/Rust 侧解析，一行一条 KEY value）
QlBridge.exe --probe <file> --dir <dir>

# 独立窗口显示
QlBridge.exe --preview <file> --dir <dir>

# 嵌进宿主窗口（父窗口句柄用十进制）
QlBridge.exe --embed <hwnd> <file> --dir <dir>
```

`--embed` 会把桥窗口 `SetParent` 到目标窗口并改 `WS_CHILD`，铺满父客户区；
鼠标/滚轮/键盘事件直接进插件自己的 WPF 控件，宿主不需要转发输入。

## 实测结果（QuickLook 4.6.0 官方包，26 个插件）

| 指标 | 结果 |
|---|---|
| 插件加载（实例化 + Init） | **26 / 26** |
| 加载耗时 | 320 ms（26 个） |
| 桥体积 | exe 20 KB，整个目录 61 KB（.NET Framework 4.8 系统自带，不打包 CLR） |
| TextViewer（.txt） | `VIEW ok 367ms` → `TextViewerPanel`，**界面完整渲染**（行号/滚动条/状态栏） |
| ArchiveViewer（.zip） | `VIEW ok 114ms` → `ArchiveInfoPanel` |
| MarkdownViewer（.md） | `VIEW ok 76ms` → `MarkdownPanel` |
| ImageViewer（.png/.jpg） | 面板创建成功，但运行时报 `decoder returned no frame`（Magick.NET 原生解码，待查） |

## 兼容层必须补的东西（本轮逐个踩出来的）

1. **`MoreMenu` 三接口**（`IMoreMenu` / `IMoreMenuExtended` / `IMenuItem`）——
   缺了 14 个插件连类型都加载不了。
2. **`RelayCommand` / `AsyncRelayCommand`**——卡住 ArchiveViewer、MediaInfoViewer。
3. **`SettingHelper`**——卡住 ImageViewer、PluginInstaller 的 `Init()`。
4. **`ProcessHelper` / `OSThemeHelper` / `TranslationHelper`**——卡住 TextViewer、MarkdownViewer。
5. **`EnumerableExtensions.ForEach` / `TypeExtensions.CreateInstance`**——卡住 ImageViewer 的 `View()`。
6. **XAML 资源**：插件会 `Source="/QuickLook.Common;component/Styles/MainWindowStyles.xaml"`，
   程序集里没有这个 BAML 就抛「找不到资源」。且里面要含 19 个 key
   （`CaptionButtonStyle`、`MainWindowBackground`、`CaptionButtonStyle`…），否则 `StaticResource` 失败。
   注意：net48 工程默认不编译 XAML，必须用 `Microsoft.NET.Sdk.WindowsDesktop` + `UseWPF=true`。
7. **插件间依赖**：`ChmViewer` 引用 `HtmlViewer.dll`，两者在不同目录 →
   需要把所有插件 dll 建成索引并挂 `AppDomain.AssemblyResolve`。
8. **原生依赖**：插件目录里有 `Magick.Native-Q8-x64.dll` 这类原生库，
   需要 `SetDefaultDllDirectories` + `AddDllDirectory(插件目录)`，否则 LoadLibrary 找不到。

> 结论：官方的公开面远不止 `IViewer` 六个成员。要做「大部分插件能用」，
> 应该改为**按官方 `QuickLook.Common.dll` 的公开类型清单系统性补齐**，而不是遇到一个补一个。

## 正式接入还需要什么（Rust 侧）

1. 生命周期：常驻桥进程（单例）、按需 feed 文件路径、空闲超时退出、崩溃自动重启。
2. 子窗口占位：预览窗内容区留一块普通子窗口给 `--embed`，尺寸变化时 `MoveWindow`。
3. 兜底：桥起不来 / 插件 View 失败 → 回落内置渲染或信息卡（不能白屏）。
4. 交互衔接：空格/Esc/方向键在宿主侧拦截后，需要转发给桥（或让桥窗口自己处理，宿主不抢）。
5. 打包：桥目录 + `QuickLook.Common.dll` 随包分发（几十 KB）。
6. 插件发现：用户已装 QuickLook 就直接复用其插件目录；否则提供「打开插件目录」引导。

## 许可

QuickLook 本体是 **GPL-3.0-or-later**。本目录的 `QuickLook.Common` 是**按公开签名重写的干净室实现**，
不拷贝其源码与资源（`Styles/*.xaml` 只对齐 key 名与类型，样式体是本项目自写）。
分发时不要打包官方 `QuickLook.Common.dll`；插件本身由用户自行安装，属于「用户软件调用」。
正式商用前建议让法务确认这一边界。
