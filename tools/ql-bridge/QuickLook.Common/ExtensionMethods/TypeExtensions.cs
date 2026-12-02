// 干净室实现：官方 QuickLook.Common.ExtensionMethods.TypeExtensions。

using System;

namespace QuickLook.Common.ExtensionMethods
{
    public static class TypeExtensions
    {
        public static T CreateInstance<T>(this Type t, params object[] paramArray)
        {
            return (T)Activator.CreateInstance(t, paramArray);
        }
    }
}
