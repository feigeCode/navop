//! `navop.json`：在扩展页面复用同一个原生 JSON 编辑器与树形视图。

#[cfg(feature = "nsh-native")]
use gpui::{App, AppContext as _, Focusable as _, IntoElement as _, Window};
#[cfg(feature = "nsh-native")]
use nsh_platform_gpui::NativeComponent;
#[cfg(feature = "nsh-native")]
use serde_json::Value;

#[cfg(feature = "nsh-native")]
pub const NATIVE_COMPONENT: &str = "navop.json";

#[cfg(feature = "nsh-native")]
pub fn component(context: nsh_platform_gpui::ComponentContext) -> Box<dyn NativeComponent> {
    Box::new(JsonComponent {
        context: Some(context),
        view: None,
        focus: None,
    })
}

struct JsonComponent {
    context: Option<nsh_platform_gpui::ComponentContext>,
    view: Option<gpui::Entity<crate::JsonFormatterView>>,
    focus: Option<gpui::FocusHandle>,
}

impl NativeComponent for JsonComponent {
    fn render(&mut self, window: &mut Window, cx: &mut App) -> Option<gpui::AnyElement> {
        if self.view.is_none() {
            let view = cx.new(|cx| crate::JsonFormatterView::new(window, cx));
            self.focus = Some(view.read(cx).focus_handle(cx));
            self.view = Some(view);
            if let Some(context) = &self.context {
                context.redraw();
            }
        }
        self.view
            .as_ref()
            .map(|view| view.clone().into_any_element())
    }

    fn focus_handle(&self) -> Option<gpui::FocusHandle> {
        self.focus.clone()
    }

    fn set_prop(&mut self, _: &str, _: Option<&Value>, _: &mut Window, _: &mut App) {}
}

#[cfg(all(test, feature = "nsh-native"))]
mod tests {
    #[gpui::test]
    fn native_component_creates_and_rerenders_the_real_json_view(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext as _, Focusable as _};
        use nsh_platform_gpui::NativeComponent as _;

        cx.update(|cx| {
            cx.set_global(one_core::settings::AppSettings::default());
            gpui_component::init(cx);
        });
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| {
                        gpui_component::Root::new(
                            cx.new(|cx| crate::JsonFormatterView::new(window, cx)),
                            window,
                            cx,
                        )
                    })
                })
            })
            .expect("打开原生组件测试窗口");
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| {
            let mut component = super::JsonComponent {
                context: None,
                view: None,
                focus: None,
            };
            assert!(component.render(window, cx).is_some());
            let view = component.view.clone().expect("原生组件创建真实 JSON View");
            let focus = view.read(cx).focus_handle(cx);
            assert_eq!(component.focus.as_ref(), Some(&focus));
            view.update(cx, |view, cx| {
                view.minify(window, cx);
            });
            assert!(component.render(window, cx).is_some());
            assert_eq!(component.view.as_ref(), Some(&view));
        });
    }

    #[test]
    fn native_name_is_stable() {
        assert_eq!(super::NATIVE_COMPONENT, "navop.json");
    }
}
