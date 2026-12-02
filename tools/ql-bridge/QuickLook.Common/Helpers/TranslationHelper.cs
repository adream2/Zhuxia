// 干净室实现：插件 UI 文案的翻译查找。
// 官方从 QuickLook.Plugin\<domain>\Translations.config 里按语言取；宿主里没这份配置时
// 直接返回 failsafe（再退回 key）。插件拿到的就是自己的英文/中文 key，不影响功能。

using System.Globalization;

namespace QuickLook.Common.Helpers
{
    public static class TranslationHelper
    {
        public static string Get(
            string id,
            string file = null,
            CultureInfo locale = null,
            string failsafe = null,
            string domain = "QuickLook")
        {
            return failsafe ?? id;
        }
    }
}
