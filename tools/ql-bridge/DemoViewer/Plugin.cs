using System;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using QuickLook.Common.Plugin;

namespace QuickLook.Plugin.DemoViewer
{
    /// <summary>
    /// 演示插件：处理 .demo 文件，把文件大小和一段说明画成 WPF 界面。
    /// 结构与真实插件一致（Priority / Init / CanHandle / Prepare / View / Cleanup）。
    /// </summary>
    public sealed class Plugin : IViewer
    {
        public int Priority => 1;

        public void Init()
        {
            // 真实插件常在这里解压资源/注册解码器
        }

        public bool CanHandle(string path)
        {
            return File.Exists(path) && path.EndsWith(".demo", StringComparison.OrdinalIgnoreCase);
        }

        public void Prepare(string path, ContextObject context)
        {
            context.Title = Path.GetFileName(path);
            context.PreferredSize = new Size(560, 340);
        }

        public void View(string path, ContextObject context)
        {
            var panel = new StackPanel { Margin = new Thickness(24) };

            panel.Children.Add(new TextBlock
            {
                Text = "来自 QuickLook 插件的预览",
                FontSize = 18,
                FontWeight = FontWeights.SemiBold,
                Foreground = new SolidColorBrush(Color.FromRgb(0x1D, 0x1D, 0x1F)),
            });

            panel.Children.Add(new TextBlock
            {
                Text = Path.GetFileName(path),
                Margin = new Thickness(0, 10, 0, 2),
                FontSize = 13,
                Foreground = new SolidColorBrush(Color.FromRgb(0x00, 0x71, 0xE3)),
            });

            var info = new FileInfo(path);
            panel.Children.Add(new TextBlock
            {
                Text = info.Exists ? $"{info.Length} 字节 · {info.LastWriteTime:yyyy-MM-dd HH:mm}" : "文件不存在",
                FontSize = 12,
                Foreground = new SolidColorBrush(Color.FromRgb(0x6E, 0x6E, 0x73)),
            });

            panel.Children.Add(new Border
            {
                Margin = new Thickness(0, 18, 0, 0),
                Padding = new Thickness(14),
                CornerRadius = new CornerRadius(8),
                Background = new SolidColorBrush(Color.FromRgb(0xEE, 0xF3, 0xFB)),
                Child = new TextBlock
                {
                    Text = "这段界面是插件自己 new 出来的 WPF 控件，宿主只做了承载。\n"
                         + "真实插件（PDF、Office、压缩包…）同样走这条路径。",
                    FontSize = 12,
                    LineHeight = 20,
                    TextWrapping = TextWrapping.Wrap,
                    Foreground = new SolidColorBrush(Color.FromRgb(0x3A, 0x3A, 0x3C)),
                },
            });

            context.ViewerContent = panel;
            context.IsBusy = false;
        }

        public void Cleanup()
        {
        }
    }
}
