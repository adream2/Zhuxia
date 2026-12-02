// 干净室实现：枚举顺序必须与官方一致（None=0, Dark=1, Light=2），
// 插件可能按数值/名称引用，顺序错会让主题行为反掉。

namespace QuickLook.Common.Plugin
{
    public enum Themes
    {
        None,
        Dark,
        Light,
    }
}
