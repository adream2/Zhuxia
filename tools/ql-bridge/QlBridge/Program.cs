using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Windows;
using QuickLook.Common.Plugin;

namespace QlBridge
{
    /// <summary>
    /// 命令行入口。输出是给 Rust 侧/脚本解析的，一行一条 `KEY value`。
    ///
    ///   QlBridge --list [--dir P]...
    ///   QlBridge --probe  &lt;file&gt; [--dir P]...
    ///   QlBridge --preview &lt;file&gt; [--dir P]...
    ///   QlBridge --embed  &lt;parentHwnd&gt; &lt;file&gt; [--dir P]...
    /// </summary>
    internal static class Program
    {
        private const string Usage =
            "QlBridge --list | --probe <file> | --preview <file> | --embed <hwnd> <file>  [--dir <pluginDir>]...";

        [STAThread]
        private static int Main(string[] argv)
        {
            Native.AttachToParentConsole();
            // 让 LoadLibrary 认 AddDllDirectory 加进来的插件目录（必须在加载任何原生库之前）
            Native.SetDefaultDllDirectories(Native.LOAD_LIBRARY_SEARCH_FLAGS);
            var opts = Options.Parse(argv);
            switch (opts.Mode)
            {
                case "list": return CmdList(opts);
                case "probe": return CmdProbe(opts);
                case "preview":
                case "embed": return CmdPreview(opts);
                default:
                    Console.WriteLine(Usage);
                    return 2;
            }
        }

        private static PluginHost Load(Options o)
        {
            var host = new PluginHost();
            host.LoadDirs(o.Dirs.Count > 0 ? o.Dirs : PluginHost.DefaultDirs());
            foreach (var f in host.Failures) Console.WriteLine("FAIL " + f);
            return host;
        }

        private static int CmdList(Options o)
        {
            var host = Load(o);
            Console.WriteLine("PLUGINS " + host.Plugins.Count);
            foreach (var p in host.Plugins)
            {
                Console.WriteLine($"PLUGIN {p.Priority} {p.Instance.GetType().FullName} {p.Dll}");
            }
            return host.Plugins.Count > 0 ? 0 : 1;
        }

        private static int CmdProbe(Options o)
        {
            EnsureApplication();
            if (string.IsNullOrEmpty(o.File) || !File.Exists(o.File))
            {
                Console.WriteLine("ERROR 文件不存在: " + o.File);
                return 2;
            }

            var host = Load(o);
            var plugin = host.Find(o.File);
            if (plugin == null)
            {
                Console.WriteLine("NO_MATCH");
                return 1;
            }
            Console.WriteLine($"MATCH {plugin.Priority} {plugin.Instance.GetType().FullName}");

            var ctx = new ContextObject();
            var sw = Stopwatch.StartNew();
            try
            {
                plugin.Instance.Prepare(o.File, ctx);
                Console.WriteLine($"PREPARE ok {sw.ElapsedMilliseconds}ms size={ctx.PreferredSize.Width}x{ctx.PreferredSize.Height}");

                sw.Restart();
                plugin.Instance.View(o.File, ctx);
                Console.WriteLine($"VIEW ok {sw.ElapsedMilliseconds}ms");

                var content = ctx.ViewerContent;
                Console.WriteLine(content == null
                    ? "CONTENT null"
                    : $"CONTENT {content.GetType().FullName}");

                plugin.Instance.Cleanup();
                return content != null ? 0 : 3;
            }
            catch (Exception e)
            {
                Console.WriteLine("ERROR " + PluginHost.Describe(e));
                return 4;
            }
        }

        private static int CmdPreview(Options o)
        {
            if (string.IsNullOrEmpty(o.File) || !File.Exists(o.File))
            {
                Console.WriteLine("ERROR 文件不存在: " + o.File);
                return 2;
            }

            var host = Load(o);
            var plugin = host.Find(o.File);
            if (plugin == null)
            {
                Console.WriteLine("NO_MATCH");
                return 1;
            }
            Console.WriteLine($"MATCH {plugin.Priority} {plugin.Instance.GetType().FullName}");

            var app = new Application { ShutdownMode = ShutdownMode.OnMainWindowClose };
            var ctx = new ContextObject();
            try
            {
                plugin.Instance.Prepare(o.File, ctx);
            }
            catch (Exception e)
            {
                Console.WriteLine("PREPARE_FAIL " + PluginHost.Describe(e));
                return 4;
            }

            var win = new PreviewWindow(plugin, o.File, ctx, o.Parent);
            Console.WriteLine("READY " + win.Width + "x" + win.Height);
            app.Run(win);
            Console.WriteLine("CLOSED view=" + win.ViewCalled + (win.LastError == null ? "" : " err=" + win.LastError));
            return win.ViewCalled ? 0 : 5;
        }

        private static void EnsureApplication()
        {
            // 有些插件在 View 里读 Application.Current.Resources，probe 也得给一个实例
            if (Application.Current == null)
            {
                var app = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown };
                _ = app;
            }
        }

        private sealed class Options
        {
            public string Mode = "";
            public string File = "";
            public IntPtr Parent = IntPtr.Zero;
            public readonly List<string> Dirs = new List<string>();

            public static Options Parse(string[] argv)
            {
                var o = new Options();
                for (var i = 0; i < argv.Length; i++)
                {
                    var a = argv[i];
                    switch (a)
                    {
                        case "--list": o.Mode = "list"; break;
                        case "--probe":
                            o.Mode = "probe";
                            if (i + 1 < argv.Length) o.File = argv[++i];
                            break;
                        case "--preview":
                            o.Mode = "preview";
                            if (i + 1 < argv.Length) o.File = argv[++i];
                            break;
                        case "--embed":
                            o.Mode = "embed";
                            if (i + 1 < argv.Length) o.Parent = new IntPtr(long.Parse(argv[++i]));
                            if (i + 1 < argv.Length) o.File = argv[++i];
                            break;
                        case "--dir":
                            if (i + 1 < argv.Length) o.Dirs.Add(argv[++i]);
                            break;
                        default:
                            if (!a.StartsWith("--") && string.IsNullOrEmpty(o.File)) o.File = a;
                            break;
                    }
                }
                return o;
            }
        }
    }
}
