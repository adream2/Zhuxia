// 干净室实现：插件的设置读写。
// 官方语义：key → 值存在 %APPDATA%\pooi.moe\QuickLook\<domain>.config 的 XML 里，
// Get 读不到就返回 failsafe。插件常在 Init 里读自己的首选项（例如 ImageViewer），
// 缺这个类型会导致整个插件 Init 抛 TypeLoadException。

using System;
using System.Collections.Generic;
using System.IO;
using System.Xml;

namespace QuickLook.Common.Helpers
{
    public static class SettingHelper
    {
        public static readonly string LocalDataPath = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData),
            @"pooi.moe\QuickLook\");

        private static readonly Dictionary<string, XmlDocument> FileCache =
            new Dictionary<string, XmlDocument>(StringComparer.OrdinalIgnoreCase);

        private static readonly object Gate = new object();

        public static T Get<T>(string id, T failsafe = default(T), string domain = "QuickLook")
        {
            lock (Gate)
            {
                try
                {
                    var doc = GetConfigFile(Path.Combine(LocalDataPath, domain + ".config"));
                    var node = doc.SelectSingleNode("/Settings/" + id);
                    if (node == null) return failsafe;

                    var raw = node.InnerText;
                    if (typeof(T) == typeof(string)) return (T)(object)raw;
                    return (T)Convert.ChangeType(raw, typeof(T));
                }
                catch
                {
                    return failsafe;
                }
            }
        }

        public static void Set(string id, object value, string domain = "QuickLook")
        {
            lock (Gate)
            {
                try
                {
                    var doc = GetConfigFile(Path.Combine(LocalDataPath, domain + ".config"));
                    var node = doc.SelectSingleNode("/Settings/" + id);
                    if (node == null)
                    {
                        var root = doc.SelectSingleNode("/Settings");
                        if (root == null) return;
                        node = doc.CreateElement(id);
                        root.AppendChild(node);
                    }

                    node.InnerText = value == null ? string.Empty : value.ToString();
                    doc.Save(new Uri(doc.BaseURI).LocalPath);
                }
                catch
                {
                    // 设置写不进去不能影响预览
                }
            }
        }

        public static bool IsPortableVersion()
        {
            return false;
        }

        private static XmlDocument GetConfigFile(string file)
        {
            if (FileCache.TryGetValue(file, out var cached)) return cached;

            Directory.CreateDirectory(Path.GetDirectoryName(file));
            if (!File.Exists(file)) CreateNew(file);

            var doc = new XmlDocument();
            try
            {
                doc.Load(file);
                if (doc.SelectSingleNode("/Settings") == null)
                {
                    CreateNew(file);
                    doc.Load(file);
                }
            }
            catch
            {
                CreateNew(file);
                doc.Load(file);
            }

            FileCache[file] = doc;
            return doc;
        }

        private static void CreateNew(string file)
        {
            using (var writer = XmlWriter.Create(file))
            {
                writer.WriteStartDocument();
                writer.WriteStartElement("Settings");
                writer.WriteEndElement();
                writer.WriteEndDocument();
            }
        }
    }
}
