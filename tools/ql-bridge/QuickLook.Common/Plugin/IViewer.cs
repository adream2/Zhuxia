// 干净室实现：只对齐 QuickLook 公开的插件契约签名，不拷贝其实现。
// 参考的公开契约：QuickLook.Common.Plugin.IViewer（Priority / Init / CanHandle / Prepare / View / Cleanup）。

namespace QuickLook.Common.Plugin
{
    /// <summary>
    /// 每个 QuickLook 预览插件都要实现的接口。
    /// 生命周期：Init（应用启动一次）→ CanHandle（每次按键）→ Prepare（窗口显示前）
    /// → View（真正加载并挂上 ViewerContent）→ Cleanup（预览结束）。
    /// </summary>
    public interface IViewer
    {
        /// <summary>优先级，数值越大越优先。</summary>
        int Priority { get; }

        /// <summary>一次性的初始化（解压资源等），应用启动时调用。</summary>
        void Init();

        /// <summary>能否处理这个文件。插件常在这里看扩展名或文件头。</summary>
        bool CanHandle(string path);

        /// <summary>窗口显示前的轻量准备，不要在这里做耗时工作。</summary>
        void Prepare(string path, ContextObject context);

        /// <summary>开始加载。结束后应把 context.IsBusy 置 false，并把内容挂到 context.ViewerContent。</summary>
        void View(string path, ContextObject context);

        /// <summary>释放非托管资源。</summary>
        void Cleanup();
    }
}
