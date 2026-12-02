// 官方用 JetBrains.Annotations 的 NotifyPropertyChangedInvocator，插件一般不会引用它；
// 这里给一个同名 attribute，避免个别插件在编译期/反射期找类型时失败。

using System;

namespace QuickLook.Common.Annotations
{
    [AttributeUsage(AttributeTargets.Method)]
    public sealed class NotifyPropertyChangedInvocatorAttribute : Attribute
    {
        public NotifyPropertyChangedInvocatorAttribute() { }

        public NotifyPropertyChangedInvocatorAttribute(string parameterName)
        {
            ParameterName = parameterName;
        }

        public string ParameterName { get; }
    }
}
