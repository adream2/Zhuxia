// 官方 ContextObject.SetPreferredSizeFit 依赖这个 helper；
// 插件也常用 WindowHelper.GetCurrentDesktopSize() 来限制自己的初始尺寸。
// PoC 只覆盖这两个最常用的；其余方法缺失会在插件调用时直接抛出来（便于记录缺口）。

using System.Windows;

namespace QuickLook.Common.Helpers
{
    public static class WindowHelper
    {
        /// <summary>当前主显示器的可用尺寸（DIP）。</summary>
        public static Size GetCurrentDesktopSize()
        {
            return new Size(SystemParameters.PrimaryScreenWidth, SystemParameters.PrimaryScreenHeight);
        }

        /// <summary>当前主显示器的像素矩形。</summary>
        public static Rect GetCurrentDesktopRectInPixel()
        {
            return new Rect(0, 0, SystemParameters.PrimaryScreenWidth, SystemParameters.PrimaryScreenHeight);
        }
    }
}
