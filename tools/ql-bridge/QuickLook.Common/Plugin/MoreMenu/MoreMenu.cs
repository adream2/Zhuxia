// 干净室实现：QuickLook 的「更多菜单」扩展点。
//
// 实测缺口：官方 26 个插件里有 14 个在类型加载阶段就失败，报的都是
// "未能从程序集 QuickLook.Common 中加载类型 QuickLook.Common.Plugin.MoreMenu.IMoreMenu/IMenuItem"。
// 这些接口本身不难，缺了插件连类都定义不出来。

using System.Collections.Generic;
using System.ComponentModel;
using System.Windows.Input;

namespace QuickLook.Common.Plugin.MoreMenu
{
    /// <summary>插件可向查看器标题栏的菜单里注入自定义项。</summary>
    public interface IMoreMenu
    {
        /// <summary>菜单项集合。宿主在 Prepare 之后读取。</summary>
        IEnumerable<IMenuItem> MenuItems { get; }
    }

    /// <summary>
    /// 扩展版：不论是否是「匹配的插件」都会执行插入操作。
    /// 定义上就是 IMoreMenu 的别名接口。
    /// </summary>
    public interface IMoreMenuExtended : IMoreMenu
    {
    }

    /// <summary>一个菜单项（也可以是分隔线）。</summary>
    public interface IMenuItem : INotifyPropertyChanged
    {
        /// <summary>图标：string（Segoe Fluent 图标字符）、ImageSource 或 null。</summary>
        object Icon { get; set; }

        /// <summary>显示文字。</summary>
        object Header { get; set; }

        /// <summary>子菜单项。</summary>
        IEnumerable<IMenuItem> MenuItems { get; set; }

        bool IsVisible { get; set; }

        bool IsEnabled { get; set; }

        ICommand Command { get; set; }

        object CommandParameter { get; set; }

        string ToolTip { get; set; }

        /// <summary>true 表示这是分隔线，其余属性忽略。</summary>
        bool IsSeparator { get; set; }
    }
}
