// 干净室实现：读系统深浅色偏好。MarkdownViewer 等插件按它选样式。

using Microsoft.Win32;

namespace QuickLook.Common.Helpers
{
    public static class OSThemeHelper
    {
        public static bool AppsUseDarkTheme()
        {
            var value = Registry.GetValue(
                @"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "AppsUseLightTheme",
                1);
            return value != null && (int)value == 0;
        }

        public static bool SystemUsesDarkTheme()
        {
            var value = Registry.GetValue(
                @"HKEY_CURRENT_USER\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
                "SystemUsesLightTheme",
                0);
            return value == null || (int)value == 0;
        }
    }
}
