// 干净室实现：插件常用的进程/环境辅助。
// TextViewer 的 View 里会调用（缺了直接 TypeLoadException），其余按公开语义给最简实现。

using System;
using System.Diagnostics;
using System.IO;
using System.Threading.Tasks;

namespace QuickLook.Common.Helpers
{
    public static class ProcessHelper
    {
        /// <summary>延迟一会儿再强收，避免和窗口销毁抢时间。</summary>
        public static void PerformAggressiveGC()
        {
            Task.Delay(2000).ContinueWith(_ => GC.Collect(GC.MaxGeneration));
        }

        /// <summary>是否以 UWP 包身份运行（我们不是）。</summary>
        public static bool IsRunningAsUWP() => false;

        /// <summary>是否 Windows 10 S（我们不是）。</summary>
        public static bool IsOnWindows10S() => false;

        /// <summary>宿主是否正在退出。</summary>
        public static bool IsShuttingDown()
        {
            var app = System.Windows.Application.Current;
            return app == null;
        }

        public static void WriteLog(string msg)
        {
            try
            {
                Debug.WriteLine(msg);
                var path = Path.Combine(SettingHelper.LocalDataPath, "QuickLook.Exception.log");
                Directory.CreateDirectory(Path.GetDirectoryName(path));
                using (var writer = new StreamWriter(new FileStream(path, FileMode.Append, FileAccess.Write, FileShare.Read)))
                {
                    writer.WriteLine("========" + DateTime.Now + "========");
                    writer.WriteLine(msg);
                    writer.WriteLine();
                }
            }
            catch
            {
                // 日志失败不影响预览
            }
        }
    }
}
