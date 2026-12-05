//! 单例状态的「互斥借用」守卫。
//!
//! 界面状态（剪贴板面板、任务栏详情页、录屏缓存）都挂在 thread_local 的裸指针上，
//! 访问器以前直接返回 `&'static mut T`。这在**同一个函数里嵌套取两次**时就是
//! 未定义行为——两个 `&mut` 同时存活。类型系统拦不住（`'static` 让它看起来
//! 永远合法），只能靠约定；约定迟早会破。
//!
//! 这里把约定变成可检查的东西：返回值是一个守卫，构造时给线程本地的计数器加一、
//! `Drop` 时减一。**同时存活两个就会在 debug 构建里炸掉**，而不是变成偶发崩溃。
//!
//! 为什么计数能分清「嵌套」和「先后」：守卫的生命周期就是借用的生命周期。
//! `if let Some(p) = get(h) { ... }` 结束时守卫就 Drop 了，所以先后两次取是
//! 1 → 0 → 1，不会累积；只有真正嵌套才会变成 2。
//!
//! 注意：守卫是 `!Send` 的（借的东西是线程局部的），别想着把它传给别的线程。
//!
//! # 两个入口，看你面对的是哪种「第二次」
//!
//! - [`Ref::new`]：同一个函数里连写两次访问 = 写错了，debug 构建直接断言。
//! - [`Ref::try_new`]：Win32 消息回调里的同步重入 = 无法避免的（`ShowWindow`、
//!   菜单、对话框都会在内部把消息派发回自己），这时内层应当拿到 `None`、
//!   什么都不做，把状态留给外层。

use std::cell::Cell;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::thread::LocalKey;

/// 同一份状态的借用守卫。用 `Deref` 让调用点看起来还像在用一个 `&mut T`。
pub struct Ref<T> {
    ptr: *mut T,
    depth: &'static LocalKey<Cell<u32>>,
    what: &'static str,
    /// 守卫不能跨线程：借的是 thread_local 里的东西。
    _not_send: PhantomData<*mut ()>,
}

impl<T> Ref<T> {
    /// # Safety
    ///
    /// `ptr` 必须指向一个活的 `T`，并且在守卫存活期间没有别的路径会移动/销毁它。
    /// 这是访问器自己的责任——它从 thread_local 里取指针，只有窗口销毁时才会释放。
    pub unsafe fn new(
        ptr: *mut T,
        depth: &'static LocalKey<Cell<u32>>,
        what: &'static str,
    ) -> Ref<T> {
        let n = depth.with(|c| {
            let n = c.get() + 1;
            c.set(n);
            n
        });
        if n != 1 {
            // 先把计数退回去，再报错。
            //
            // 这一步不能省：`debug_assert!` 触发 panic 的时候守卫还没造出来，`Drop`
            // 也就不会执行——计数会**永久留在 +1 的状态**。之后每一次访问都变成
            // 嵌套、每一次都 panic、每一次再泄漏一个，界面看起来就是"整个死掉"：
            // 窗口还在、内容还在，但点击/键盘/悬停全部没反应（每个消息都在访问
            // 状态时炸掉，被 `guard_proc` 吞掉）。
            //
            // 真正该修的是嵌套本身；这里只是保证一次嵌套不会把整块状态拖下水。
            depth.with(|c| c.set(n - 1));
            debug_assert!(
                false,
                "{what} 被同时借用了 {n} 次：同一个函数里嵌套取状态会产生两个 &mut，是 UB"
            );
        }
        Ref { ptr, depth, what, _not_send: PhantomData }
    }

    /// 试探性借用：**已经有人在借就返回 `None`**，不构造第二个 `&mut`。
    ///
    /// 给 Win32 消息回调这类天然存在同步重入的地方用。`ShowWindow`、
    /// `SetWindowText`、`InvalidateRect`+`UpdateWindow`、`TrackPopupMenu`、
    /// 模态对话框，全都会在**调用点内部**把消息派发回来，于是同一份状态被第二次
    /// 请求。这不是写错了，是消息循环的工作方式；这时候正确的做法是让内层这一轮
    /// 什么都不做，把状态留给外层——外层本来就会把该画的画完、该改的改完。
    ///
    /// 和 [`Ref::new`] 的分工：
    /// - 一个函数里连着写两次访问（真写错了）→ [`Ref::new`]，debug 直接炸；
    /// - 消息回调的入口 → 这里，重入即让路。
    ///
    /// # Safety
    ///
    /// 同 [`Ref::new`]。
    pub unsafe fn try_new(
        ptr: *mut T,
        depth: &'static LocalKey<Cell<u32>>,
        what: &'static str,
    ) -> Option<Ref<T>> {
        // 检查与自增必须在同一个 `with` 里完成，中间不能放别的代码——虽然
        // 回调是单线程的，但同线程里 `depth` 也可能被别的访问器动到。
        let free = depth.with(|c| {
            if c.get() != 0 {
                false
            } else {
                c.set(1);
                true
            }
        });
        if !free {
            return None;
        }
        Some(Ref { ptr, depth, what, _not_send: PhantomData })
    }

    /// 借用的名字（`debug_assert` 里用，也方便日志）。
    pub fn what(&self) -> &'static str {
        self.what
    }
}

/// 这份状态现在是否正被某个守卫握着。
///
/// 只读计数，不碰指针，所以在外层持有 `&mut` 的时候调用它完全安全——用来判断
/// 「我拿不到状态，是因为根本不存在，还是因为外层正在用」。
pub fn is_borrowed(depth: &'static LocalKey<Cell<u32>>) -> bool {
    depth.with(|c| c.get() != 0)
}

impl<T> Deref for Ref<T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.ptr }
    }
}

impl<T> DerefMut for Ref<T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.ptr }
    }
}

impl<T> Drop for Ref<T> {
    fn drop(&mut self) {
        self.depth.with(|c| c.set(c.get().saturating_sub(1)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    thread_local! {
        static D: Cell<u32> = const { Cell::new(0) };
    }

    fn depth() -> u32 {
        D.with(|c| c.get())
    }

    #[test]
    fn sequential_borrows_do_not_accumulate() {
        let mut v = 7i32;
        for _ in 0..3 {
            {
                let mut g = unsafe { Ref::new(&mut v as *mut i32, &D, "测试值") };
                *g += 1;
                assert_eq!(depth(), 1, "只该有一个借用");
            }
            assert_eq!(depth(), 0, "守卫 Drop 之后额度要还回去");
        }
        assert_eq!(v, 10);
    }

    #[test]
    fn deref_works_like_a_reference() {
        let mut v = 41i32;
        let mut g = unsafe { Ref::new(&mut v as *mut i32, &D, "测试值") };
        *g += 1;
        assert_eq!(*g, 42);
        assert_eq!(g.what(), "测试值");
        drop(g);
        assert_eq!(v, 42);
    }

    // 嵌套是 UB，debug 下一律炸掉——这条测试就是那个断言的回归。
    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "被同时借用了 2 次")]
    fn nested_borrow_is_caught_in_debug() {
        let mut v = 0i32;
        let _outer = unsafe { Ref::new(&mut v as *mut i32, &D, "测试值") };
        let _inner = unsafe { Ref::new(&mut v as *mut i32, &D, "测试值") };
    }

    // `try_new` 是给消息回调用的：重入的时候内层让路，不许炸。
    #[test]
    fn try_new_gives_way_instead_of_panicking() {
        let mut v = 1i32;
        let outer = unsafe { Ref::try_new(&mut v as *mut i32, &D, "测试值") };
        assert!(outer.is_some(), "第一个借用应该拿得到");
        assert!(is_borrowed(&D));

        let inner = unsafe { Ref::try_new(&mut v as *mut i32, &D, "测试值") };
        assert!(inner.is_none(), "重入的时候内层必须拿到 None");
        assert_eq!(depth(), 1, "被拒的那次不该把计数改坏");

        drop(outer);
        assert!(!is_borrowed(&D));
        assert_eq!(depth(), 0);
        // 外层放掉之后又能借了。
        assert!(unsafe { Ref::try_new(&mut v as *mut i32, &D, "测试值") }.is_some());
    }
}
