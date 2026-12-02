// 干净室实现：官方提供的一个扩展方法（ImageViewer 在 View 里用到）。

using System;
using System.Collections.Generic;

namespace QuickLook.Common.ExtensionMethods
{
    public static class EnumerableExtensions
    {
        public static void ForEach<T>(this IEnumerable<T> enumeration, Action<T> action)
        {
            if (enumeration == null || action == null) return;
            foreach (var item in enumeration) action(item);
        }
    }
}
