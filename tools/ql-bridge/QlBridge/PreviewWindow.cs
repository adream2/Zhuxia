using System;
using System.ComponentModel;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Interop;
using System.Windows.Media;
using QuickLook.Common.Plugin;

namespace QlBridge
{
    /// <summary>
    /// 承载插件 <c>context.ViewerContent</c> 的窗口。
    ///
    /// 支持两种形态：
    /// 1. 独立窗口（--preview）：PoC 自测用；
    /// 2. 子窗口（--embed hwnd）：SetParent 到宿主内容区，鼠标键盘事件直接进插件自己的 WPF 控件，
    ///    宿主不需要转发输入——这是这个方案成立的关键。
    /// </summary>
    internal sealed class PreviewWindow : Window
    {
        private readonly ContentControl _host;
        private readonly ContextObject _context;
        private readonly LoadedPlugin _plugin;
        private readonly string _path;
        private readonly IntPtr _parent;

        public bool ViewCalled { get; private set; }
        public string LastError { get; private set; }

        public PreviewWindow(LoadedPlugin plugin, string path, ContextObject context, IntPtr parent)
        {
            _plugin = plugin;
            _path = path;
            _context = context;
            _parent = parent;

            Title = string.IsNullOrEmpty(context.Title) ? "QuickLook Bridge" : context.Title;
            WindowStyle = WindowStyle.None;
            ResizeMode = ResizeMode.CanResize;
            ShowInTaskbar = parent == IntPtr.Zero;
            Background = new SolidColorBrush(Color.FromRgb(0xF6, 0xF6, 0xF7));

            var size = context.PreferredSize;
            Width = size.Width > 40 ? size.Width : 800;
            Height = size.Height > 40 ? size.Height : 600;

            _host = new ContentControl
            {
                HorizontalContentAlignment = HorizontalAlignment.Stretch,
                VerticalContentAlignment = VerticalAlignment.Stretch,
                Content = BuildPlaceholder("插件正在加载…"),
            };
            Content = _host;

            _context.PropertyChanged += OnContextPropertyChanged;
            Loaded += OnLoaded;
        }

        private void OnLoaded(object sender, RoutedEventArgs e)
        {
            if (_parent != IntPtr.Zero)
            {
                EmbedIntoParent();
            }

            try
            {
                _plugin.Instance.View(_path, _context);
                ViewCalled = true;
            }
            catch (Exception ex)
            {
                LastError = PluginHost.Describe(ex);
                Console.WriteLine("VIEW_FAIL " + LastError);
                _host.Content = BuildPlaceholder("插件加载失败：\n" + LastError);
                return;
            }

            ApplyContent();
            if (string.IsNullOrEmpty(Title) || Title == "QuickLook Bridge")
            {
                Title = _context.Title;
            }
        }

        private void OnContextPropertyChanged(object sender, PropertyChangedEventArgs e)
        {
            if (e.PropertyName == nameof(ContextObject.ViewerContent))
            {
                Dispatcher.BeginInvoke(new Action(ApplyContent));
            }
            else if (e.PropertyName == nameof(ContextObject.Title))
            {
                Dispatcher.BeginInvoke(new Action(() => { Title = _context.Title; }));
            }
        }

        private void ApplyContent()
        {
            var content = _context.ViewerContent;
            if (content == null)
            {
                _host.Content = BuildPlaceholder("插件没有提供内容");
                return;
            }

            if (content is UIElement)
            {
                _host.Content = content;
            }
            else
            {
                _host.Content = BuildPlaceholder(content.ToString());
            }
        }

        private static UIElement BuildPlaceholder(string text)
        {
            return new TextBlock
            {
                Text = text,
                Margin = new Thickness(16),
                TextWrapping = TextWrapping.Wrap,
                Foreground = new SolidColorBrush(Color.FromRgb(0x6E, 0x6E, 0x73)),
            };
        }

        /// <summary>把本窗口变成父窗口的 WS_CHILD 子窗口，并铺满父客户区。</summary>
        private void EmbedIntoParent()
        {
            var hwnd = new WindowInteropHelper(this).Handle;
            if (hwnd == IntPtr.Zero || _parent == IntPtr.Zero) return;

            var style = Native.GetWindowLong(hwnd, Native.GWL_STYLE);
            style &= ~Native.WS_POPUP;
            style |= Native.WS_CHILD | Native.WS_VISIBLE;
            Native.SetWindowLong(hwnd, Native.GWL_STYLE, style);
            Native.SetParent(hwnd, _parent);

            Native.RECT rc;
            if (Native.GetClientRect(_parent, out rc))
            {
                Native.MoveWindow(hwnd, 0, 0, Math.Max(1, rc.Right - rc.Left), Math.Max(1, rc.Bottom - rc.Top), true);
            }
        }

        protected override void OnClosed(EventArgs e)
        {
            try
            {
                _plugin.Instance.Cleanup();
            }
            catch
            {
                // Cleanup 抛异常不能影响宿主退出
            }
            base.OnClosed(e);
        }
    }
}
