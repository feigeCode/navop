//! 原生 RDP 合成层按需 cloak 的前提：空闲窗口不得报告延后绘制内容。
//!
//! Windows 原生 RDP 把 mstscax 的宿主子窗口合进 GPUI 的 DirectComposition 视觉树，
//! 只有 GPUI 确实存在延后绘制内容（菜单、对话框、通知等浮层）时才用
//! `DWMWA_CLOAK` 让子窗口让位，好让浮层浮在远端画面之上。cloak 会同时夺走命中
//! 测试：远端画面照常刷新、键盘焦点也还在，但鼠标永远落不到子窗口上。
//!
//! 因此常驻挂载的浮层一旦自带 deferred 绘制条目，`Window::has_deferred_content()`
//! 就会恒真，宿主窗口永久 cloak，原生 RDP 连接便只剩键盘可用（0.26.0 回归）。
//! 见 docs/windows-native-rdp-cloak-ordering.md：空闲窗口里的
//! `gpui_component::Root`（含通知层）不能报告 deferred 内容。

use gpui::{
    AppContext, Context, IntoElement, Render, Styled, TestAppContext, Window, div, px, size,
};

struct IdleDemo;

impl Render for IdleDemo {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

#[gpui::test]
fn idle_component_root_window_reports_no_deferred_content(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|_| IdleDemo);
        gpui_component::Root::new(view, window, cx)
    });
    cx.simulate_resize(size(px(800.), px(600.)));

    let has_deferred = cx.update(|window, _: &mut gpui::App| window.has_deferred_content());
    assert!(
        !has_deferred,
        "空闲窗口不应报告延后绘制内容：常驻浮层自带 deferred 条目会让原生 RDP 子窗口\
         永久 cloak，从而丢失鼠标命中测试（键盘仍可用）"
    );
}
