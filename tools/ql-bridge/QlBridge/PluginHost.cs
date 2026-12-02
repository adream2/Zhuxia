using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Reflection;
using QuickLook.Common.Plugin;

namespace QlBridge
{
    /// <summary>一个加载成功的插件实例。</summary>
    internal sealed class LoadedPlugin
    {
        public string Dll;
        public IViewer Instance;
        public int Priority;
        public override string ToString() => $"{Instance.GetType().FullName} (P={Priority})";
    }

    /// <summary>
    /// 扫描、加载、选择 QuickLook 插件。
    ///
    /// 与官方 PluginManager 的差别：官方用 AppDomain + 反射扫描 `QuickLook.Plugin.*.dll`，
    /// 这里同样按文件名扫描（插件的命名约定是硬性的），但**不做程序集卸载**——
    /// .NET Framework 的程序集一旦 Load 就卸载不掉，所以实例复用 + Cleanup 是唯一路子。
    /// </summary>
    internal sealed class PluginHost
    {
        public readonly List<LoadedPlugin> Plugins = new List<LoadedPlugin>();
        public readonly List<string> Failures = new List<string>();

        /// <summary>QuickLook 的默认插件目录（用户级 + 便携版）。</summary>
        public static IEnumerable<string> DefaultDirs()
        {
            var appData = Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData);
            yield return Path.Combine(appData, @"pooi.moe\QuickLook\QuickLook.Plugin");

            var exeDir = Path.GetDirectoryName(Assembly.GetExecutingAssembly().Location) ?? ".";
            yield return Path.Combine(exeDir, "QuickLook.Plugin");
            yield return Path.Combine(exeDir, "UserData", "QuickLook.Plugin");
        }

        private readonly Dictionary<string, string> _byAssemblyName =
            new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);

        private bool _resolveHooked;

        /// <summary>
        /// 插件之间存在依赖（例如 ChmViewer 引用 HtmlViewer.dll，但两者在不同目录）。
        /// 装载前先把所有 dll 建成「程序集名 → 路径」索引，靠 AssemblyResolve 兜住这类查找。
        /// </summary>
        private void IndexAssemblies(IEnumerable<string> dirs)
        {
            foreach (var dir in dirs)
            {
                if (!Directory.Exists(dir)) continue;
                try
                {
                    // 插件的原生依赖（例如 Magick.NET 的 Magick.Native-Q8-x64.dll）躺在
                    // 插件自己的目录里；不加进来 LoadLibrary 只按进程目录找，解码器会
                    // 报 "decoder returned no frame"。
                    foreach (var sub in Directory.GetDirectories(dir))
                    {
                        Native.AddDllDirectory(sub);
                    }
                    Native.AddDllDirectory(dir);

                    foreach (var f in Directory.GetFiles(dir, "*.dll", SearchOption.AllDirectories))
                    {
                        var name = Path.GetFileNameWithoutExtension(f);
                        if (!_byAssemblyName.ContainsKey(name)) _byAssemblyName[name] = f;
                    }
                }
                catch
                {
                    // 目录不可读就跳过
                }
            }

            if (_resolveHooked) return;
            _resolveHooked = true;
            AppDomain.CurrentDomain.AssemblyResolve += (sender, e) =>
            {
                string simple;
                try { simple = new AssemblyName(e.Name).Name; }
                catch { return null; }
                return _byAssemblyName.TryGetValue(simple, out var path) ? Assembly.LoadFrom(path) : null;
            };
        }

        public void LoadDirs(IEnumerable<string> dirs)
        {
            var list = dirs.ToList();
            IndexAssemblies(list);
            foreach (var dir in list)
            {
                if (!Directory.Exists(dir)) continue;
                string[] files;
                try
                {
                    files = Directory.GetFiles(dir, "QuickLook.Plugin.*.dll", SearchOption.AllDirectories);
                }
                catch (Exception e)
                {
                    Failures.Add($"扫描失败 {dir}: {e.Message}");
                    continue;
                }

                foreach (var file in files)
                {
                    try
                    {
                        LoadOne(file);
                    }
                    catch (Exception e)
                    {
                        Failures.Add($"{Path.GetFileName(file)}: {Describe(e)}");
                    }
                }
            }

            Plugins.Sort((a, b) => b.Priority.CompareTo(a.Priority));
        }

        private void LoadOne(string file)
        {
            var asm = Assembly.LoadFrom(file);
            Type[] types;
            try
            {
                types = asm.GetTypes();
            }
            catch (ReflectionTypeLoadException e)
            {
                // 依赖缺失时把 loader 异常写出来，这是排查插件"装了但没反应"的关键信息
                var inner = e.LoaderExceptions.Where(x => x != null).Select(x => x.Message).Distinct();
                Failures.Add($"{Path.GetFileName(file)} 类型加载失败: {string.Join(" | ", inner)}");
                types = e.Types.Where(t => t != null).ToArray();
            }

            foreach (var t in types)
            {
                if (!typeof(IViewer).IsAssignableFrom(t) || t.IsAbstract || !t.IsClass) continue;
                if (t.GetConstructor(Type.EmptyTypes) == null) continue;

                var instance = (IViewer)Activator.CreateInstance(t);
                try
                {
                    instance.Init();
                }
                catch (Exception e)
                {
                    Failures.Add($"{t.FullName}.Init(): {Describe(e)}");
                }

                Plugins.Add(new LoadedPlugin { Dll = file, Instance = instance, Priority = SafePriority(instance) });
            }
        }

        private static int SafePriority(IViewer p)
        {
            try { return p.Priority; } catch { return 0; }
        }

        /// <summary>按优先级找第一个能处理的插件。</summary>
        public LoadedPlugin Find(string path)
        {
            foreach (var p in Plugins)
            {
                try
                {
                    if (p.Instance.CanHandle(path)) return p;
                }
                catch (Exception e)
                {
                    Failures.Add($"{p.Instance.GetType().Name}.CanHandle(): {Describe(e)}");
                }
            }
            return null;
        }

        public static string Describe(Exception e)
        {
            while (e.InnerException != null) e = e.InnerException;
            return e.GetType().Name + ": " + e.Message;
        }
    }
}
