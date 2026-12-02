// 干净室实现：按公开 API 复刻 QuickLook.Common.Plugin.ContextObject 的成员与语义。
// 插件只会通过属性读写与 SetPreferredSizeFit / Reset，这些都是行为明确的公开契约。

using System;
using System.ComponentModel;
using System.Runtime.CompilerServices;
using System.Windows;

namespace QuickLook.Common.Plugin
{
    /// <summary>
    /// 插件与宿主之间的运行时对象：插件往 <see cref="ViewerContent"/> 里塞 WPF 元素，
    /// 通过 <see cref="PreferredSize"/> / <see cref="Title"/> / <see cref="IsBusy"/> 等告知宿主怎么显示。
    /// </summary>
    public class ContextObject : INotifyPropertyChanged
    {
        private bool _canResize = true;
        private bool _fullWindowDragging;
        private bool _isBusy;
        private string _title = string.Empty;
        private bool _titlebarAutoHide;
        private bool _titlebarBlurVisibility;
        private bool _titlebarColourVisibility = true;
        private bool _titlebarOverlap;
        private Themes _theme = Themes.None;
        private object _viewerContent;
        private string _colorProfileName;
        private bool _isBlocked;

        /// <summary>宿主窗口实例（插件极少用，给 null 也安全）。</summary>
        public object Source { get; set; }

        /// <summary>窗口标题。</summary>
        public string Title
        {
            get => _title;
            set { _title = value; OnPropertyChanged(); }
        }

        /// <summary>预览内容：插件把自己的 WPF 控件挂到这里。</summary>
        public object ViewerContent
        {
            get => _viewerContent;
            set { _viewerContent = value; OnPropertyChanged(); }
        }

        /// <summary>是否显示加载中指示。</summary>
        public bool IsBusy
        {
            get => _isBusy;
            set { _isBusy = value; OnPropertyChanged(); }
        }

        /// <summary>期望的窗口尺寸。</summary>
        public Size PreferredSize { get; set; } = new Size { Width = 800, Height = 600 };

        /// <summary>允许用户调整窗口大小。</summary>
        public bool CanResize
        {
            get => _canResize;
            set { _canResize = value; OnPropertyChanged(); }
        }

        /// <summary>整个窗口都可拖动。</summary>
        public bool FullWindowDragging
        {
            get => _fullWindowDragging;
            set { _fullWindowDragging = value; OnPropertyChanged(); }
        }

        /// <summary>内容是否被标题栏覆盖。</summary>
        public bool TitlebarOverlap
        {
            get => _titlebarOverlap;
            set { _titlebarOverlap = value; OnPropertyChanged(); }
        }

        /// <summary>标题栏是否显示模糊背景。</summary>
        public bool TitlebarBlurVisibility
        {
            get => _titlebarBlurVisibility;
            set { if (value == _titlebarBlurVisibility) return; _titlebarBlurVisibility = value; OnPropertyChanged(); }
        }

        /// <summary>标题栏是否显示颜色蒙层。</summary>
        public bool TitlebarColourVisibility
        {
            get => _titlebarColourVisibility;
            set { if (value == _titlebarColourVisibility) return; _titlebarColourVisibility = value; OnPropertyChanged(); }
        }

        /// <summary>标题栏闲置后自动隐藏。</summary>
        public bool TitlebarAutoHide
        {
            get => _titlebarAutoHide;
            set { if (value == _titlebarAutoHide) return; _titlebarAutoHide = value; OnPropertyChanged(); }
        }

        /// <summary>主题覆盖。</summary>
        public Themes Theme
        {
            get => _theme;
            set { _theme = value; OnPropertyChanged(); }
        }

        /// <summary>所在显示器的色彩配置文件。</summary>
        public string ColorProfileName
        {
            get => _colorProfileName;
            set { _colorProfileName = value; OnPropertyChanged(); }
        }

        /// <summary>置 true 可阻止窗口显示（显示"blocked"）。</summary>
        public bool IsBlocked
        {
            get => _isBlocked;
            set { _isBlocked = value; OnPropertyChanged(); }
        }

        public event PropertyChangedEventHandler PropertyChanged;

        /// <summary>
        /// 按桌面尺寸等比缩放期望尺寸，返回缩放比例。
        /// </summary>
        public double SetPreferredSizeFit(Size size, double maxRatio)
        {
            if (maxRatio > 1) maxRatio = 1;

            var maxWidth = SystemParameters.PrimaryScreenWidth;
            var maxHeight = SystemParameters.PrimaryScreenHeight;

            var widthRatio = maxWidth * maxRatio / size.Width;
            var heightRatio = maxHeight * maxRatio / size.Height;
            var ratio = Math.Min(widthRatio, heightRatio);
            if (ratio > 1) ratio = 1;

            PreferredSize = new Size { Width = size.Width * ratio, Height = size.Height * ratio };
            return ratio;
        }

        public void Reset()
        {
            Title = string.Empty;
            IsBusy = false;
            PreferredSize = new Size();
            CanResize = true;
            FullWindowDragging = false;
            Theme = Themes.None;
            TitlebarOverlap = false;
            TitlebarAutoHide = false;
            TitlebarBlurVisibility = false;
            TitlebarColourVisibility = true;
            ViewerContent = null;
            ColorProfileName = null;
            IsBlocked = false;
        }

        protected void OnPropertyChanged([CallerMemberName] string propertyName = null)
        {
            PropertyChanged?.Invoke(this, new PropertyChangedEventArgs(propertyName));
        }
    }
}
