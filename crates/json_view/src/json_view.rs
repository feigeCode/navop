//! JSON 格式化器视图(可折叠树形)。
//!
//! 移植自 verve 的 `src/ui/json_panel.rs`:左栏粘贴 JSON,右栏以可折叠的树形
//! 展示。树模型与行渲染复用 `tree.rs`;通用值视图见 `JsonValueView`。

use std::collections::HashSet;
use std::sync::Arc;

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_component::button::Button;
use gpui_component::input::{Editor, EditorState, Input, InputEvent, InputState};
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::{ActiveTheme, Disableable, Sizable as _, h_flex, v_flex};
use rust_i18n::t;

use crate::search::{FieldSearch, search_fields, step_match};
use crate::transform::{escape_json_string, minify_json, unescape_json_string};
use crate::tree::{
    FlatRow, NodePath, TreeCallbacks, collect_all_paths, flatten_filtered, render_flat_row,
    seed_default_expanded, simplify,
};

pub struct JsonFormatterView {
    input: Entity<EditorState>,
    value: Option<serde_json::Value>,
    parsing: bool,
    error: Option<String>,
    notice: Option<String>,
    simplified_arrays: bool,
    search_input: Entity<InputState>,
    search_query: String,
    search: FieldSearch,
    current_match: usize,
    search_collapsed: HashSet<NodePath>,
    rows: Arc<Vec<FlatRow>>,
    list_state: ListState,
    expanded: HashSet<NodePath>,
    format_timer: Option<Task<()>>,
    parse_generation: u64,
    pub(crate) focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl JsonFormatterView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            let mut s = EditorState::new(window, cx)
                .language("json")
                .soft_wrap(true)
                .line_number(false)
                .placeholder(t!("JsonFormatter.input_placeholder").to_string());
            s.set_value(String::new(), window, cx);
            s
        });

        let input_clone = input.clone();
        let input_sub = cx.subscribe(&input, move |this: &mut Self, _src, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Blur) {
                let raw = input_clone.read(cx).value().to_string();
                this.simplified_arrays = false;
                this.cancel_format_timer();
                this.do_format(&raw, false, cx);
            } else if matches!(ev, InputEvent::Change) {
                this.simplified_arrays = false;
                let raw = input_clone.read(cx).value().to_string();
                this.schedule_format(raw, cx);
            }
        });
        let search_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("JsonFormatter.search_placeholder").to_string())
                .clean_on_escape()
        });
        let search_sub = cx.subscribe(
            &search_input,
            |this: &mut Self, input, event: &InputEvent, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).text().to_string();
                    this.set_search_query(query, cx);
                }
                InputEvent::PressEnter { shift, .. } => this.step_search(!shift, cx),
                _ => {}
            },
        );

        Self {
            input,
            value: None,
            parsing: false,
            error: None,
            notice: None,
            simplified_arrays: false,
            search_input,
            search_query: String::new(),
            search: FieldSearch::default(),
            current_match: 0,
            search_collapsed: HashSet::new(),
            rows: Arc::new(Vec::new()),
            list_state: ListState::new(0, ListAlignment::Top, px(200.)),
            expanded: HashSet::new(),
            format_timer: None,
            parse_generation: 0,
            focus_handle: cx.focus_handle(),
            _subs: vec![input_sub, search_sub],
        }
    }

    pub fn is_simplify_arrays_active(&self) -> bool {
        self.simplified_arrays
    }

    pub fn toggle_simplify_arrays(&mut self, cx: &mut Context<Self>) {
        self.simplified_arrays = !self.simplified_arrays;
        let raw = self.input.read(cx).value().to_string();
        self.do_format(&raw, self.simplified_arrays, cx);
    }

    pub fn minify(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_format_timer();
        let raw = self.input.read(cx).value().to_string();
        match minify_json(&raw) {
            Ok(minified) => self.replace_input(minified, window, cx),
            Err(error) => {
                self.error =
                    Some(t!("JsonFormatter.invalid_json", error = error.to_string()).to_string());
                cx.notify();
            }
        }
    }

    pub fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_format_timer();
        let raw = self.input.read(cx).value().to_string();
        match escape_json_string(&raw) {
            Ok(escaped) => self.replace_input(escaped, window, cx),
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    pub fn unescape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_format_timer();
        let raw = self.input.read(cx).value().to_string();
        match unescape_json_string(&raw) {
            Ok(unescaped) => self.replace_input(unescaped, window, cx),
            Err(error) => {
                // 失败时不碰输入，也不把旧解析树伪装成反转义结果。
                self.error = Some(t!("JsonFormatter.invalid_string", error = error).to_string());
                cx.notify();
            }
        }
    }

    fn replace_input(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.simplified_arrays = false;
        self.input.update(cx, |input, cx| {
            input.set_value(value.clone(), window, cx);
        });
        self.do_format(&value, false, cx);
    }

    pub fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        self.set_search_query(String::new(), cx);
    }

    fn set_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_query = query;
        self.current_match = 0;
        self.search_collapsed.clear();
        self.recompute_search();
        self.rebuild_rows();
        self.scroll_to_current_match();
        cx.notify();
    }

    fn recompute_search(&mut self) {
        self.search = self
            .value
            .as_ref()
            .map_or_else(FieldSearch::default, |value| {
                search_fields(value, &self.search_query)
            });
    }

    fn step_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(next) = step_match(self.current_match, self.search.matches.len(), forward) else {
            return;
        };
        self.current_match = next;
        self.scroll_to_current_match();
        cx.notify();
    }

    fn scroll_to_current_match(&mut self) {
        let Some(path) = self
            .search
            .matches
            .get(self.current_match)
            .map(|hit| hit.path.clone())
        else {
            return;
        };
        // 显式跳转只重开命中所需的祖先链，不展开命中的整个子树。
        for depth in 0..path.len() {
            self.search_collapsed.remove(&path[..depth]);
        }
        self.rebuild_rows();
        if let Some(row) = self.rows.iter().position(|row| row.path == path) {
            self.list_state.scroll_to_reveal_item(row);
        }
    }

    pub fn expand_all(&mut self, cx: &mut Context<Self>) {
        if let Some(ref value) = self.value {
            self.expanded.clear();
            collect_all_paths(value, &mut Vec::new(), &mut self.expanded);
            self.rebuild_rows();
            cx.notify();
        }
    }

    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded.clear();
        if self.search_query.trim().is_empty() {
            self.search_collapsed.clear();
        } else {
            self.search_collapsed = self.search.auto_expand_paths.clone();
            self.search_collapsed.insert(Vec::new());
        }
        self.rebuild_rows();
        cx.notify();
    }

    pub fn copy_result(&mut self, cx: &mut Context<Self>) {
        let Some(ref value) = self.value else { return };
        if let Ok(json_str) = serde_json::to_string_pretty(value) {
            cx.write_to_clipboard(ClipboardItem::new_string(json_str));
            self.notice = Some(t!("JsonFormatter.copy_success").to_string());
            cx.notify();
        }
    }

    pub fn copy_value(&mut self, raw: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(raw));
        self.notice = Some(t!("JsonFormatter.copy_success").to_string());
        cx.notify();
    }

    fn schedule_format(&mut self, raw: String, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let timer = cx.spawn(async move |_this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(300))
                .await;
            let _ = weak.update(cx, |this, cx| this.do_format(&raw, false, cx));
        });
        self.format_timer = Some(timer);
    }

    fn cancel_format_timer(&mut self) {
        self.format_timer.take();
    }

    fn do_format(&mut self, raw: &str, simplified_arrays: bool, cx: &mut Context<Self>) {
        self.parse_generation += 1;
        let generation = self.parse_generation;
        if raw.trim().is_empty() {
            self.error = None;
            self.value = None;
            self.parsing = false;
            self.rows = Arc::new(Vec::new());
            self.list_state.reset(0);
            self.expanded.clear();
            self.recompute_search();
            cx.notify();
            return;
        }

        self.error = None;
        self.notice = None;
        self.parsing = true;
        self.value = None;
        self.rows = Arc::new(Vec::new());
        self.list_state.reset(0);
        cx.notify();

        let raw_owned = raw.to_string();
        let weak = cx.weak_entity();
        cx.spawn(async move |_this, cx| {
            let parsed = cx
                .background_executor()
                .spawn(async move {
                    match serde_json::from_str::<serde_json::Value>(&raw_owned) {
                        Ok(value) => Ok(if simplified_arrays {
                            simplify(&value)
                        } else {
                            value
                        }),
                        Err(e) => Err(e),
                    }
                })
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this.parse_generation == generation {
                    this.apply_format_result(parsed, cx);
                }
            });
        })
        .detach();
    }

    fn apply_format_result(
        &mut self,
        parsed: Result<serde_json::Value, serde_json::Error>,
        cx: &mut Context<Self>,
    ) {
        match parsed {
            Ok(value) => {
                self.value = Some(value);
                self.error = None;
                self.parsing = false;
                self.expanded.clear();
                if let Some(ref v) = self.value {
                    seed_default_expanded(v, &mut Vec::new(), &mut self.expanded);
                }
                self.recompute_search();
                self.current_match = self
                    .current_match
                    .min(self.search.matches.len().saturating_sub(1));
                self.rebuild_rows();
            }
            Err(e) => {
                self.error =
                    Some(t!("JsonFormatter.invalid_json", error = e.to_string()).to_string());
                self.value = None;
                self.parsing = false;
                self.rows = Arc::new(Vec::new());
                self.list_state.reset(0);
                self.recompute_search();
            }
        }
        self.notice = None;
        cx.notify();
    }

    fn toggle_path(&mut self, path: &[u32], cx: &mut Context<Self>) {
        if self.search_query.trim().is_empty() {
            if self.expanded.contains(path) {
                self.expanded.remove(path);
            } else {
                self.expanded.insert(path.to_vec());
            }
        } else {
            let auto_expanded = self.search.auto_expand_paths.contains(path);
            let effective_expanded = !self.search_collapsed.contains(path)
                && (self.expanded.contains(path) || auto_expanded);
            if effective_expanded {
                self.search_collapsed.insert(path.to_vec());
                self.expanded.remove(path);
            } else {
                self.search_collapsed.remove(path);
                self.expanded.insert(path.to_vec());
            }
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        let Some(value) = &self.value else {
            self.rows = Arc::new(Vec::new());
            self.list_state.reset(0);
            return;
        };
        let mut rows = Vec::new();
        if self.search_query.trim().is_empty() {
            crate::tree::flatten(
                value,
                "",
                0,
                true,
                &self.expanded,
                &mut Vec::new(),
                &mut rows,
            );
        } else {
            flatten_filtered(
                value,
                &self.expanded,
                &self.search.visible_paths,
                &self.search.auto_expand_paths,
                &self.search_collapsed,
                &mut rows,
            );
            for row in &mut rows {
                if let Some(index) = self
                    .search
                    .matches
                    .iter()
                    .position(|item| item.path == row.path)
                {
                    row.is_match = true;
                    row.is_current_match = index == self.current_match;
                }
            }
        }
        self.rows = Arc::new(rows);
        self.list_state.reset(self.rows.len());
    }
}

impl Render for JsonFormatterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();

        let toolbar = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("JsonFormatter.formatted").to_string()),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(
                        Button::new("json-expand-all")
                            .small()
                            .label(t!("JsonFormatter.expand_all"))
                            .on_click(cx.listener(|this, _ev, _window, cx| this.expand_all(cx))),
                    )
                    .child(
                        Button::new("json-collapse-all")
                            .small()
                            .label(t!("JsonFormatter.collapse_all"))
                            .on_click(cx.listener(|this, _ev, _window, cx| this.collapse_all(cx))),
                    )
                    .child(
                        Button::new("json-minify")
                            .small()
                            .label(t!("JsonFormatter.minify"))
                            .tooltip(t!("JsonFormatter.minify_help").to_string())
                            .on_click(cx.listener(|this, _ev, window, cx| this.minify(window, cx))),
                    )
                    .child(
                        Button::new("json-simplify-arrays")
                            .small()
                            .label(t!("JsonFormatter.simplify_arrays"))
                            .tooltip(t!("JsonFormatter.simplify_arrays_help").to_string())
                            .on_click(cx.listener(|this, _ev, _window, cx| {
                                this.toggle_simplify_arrays(cx)
                            })),
                    )
                    .child(
                        Button::new("json-escape")
                            .small()
                            .label(t!("JsonFormatter.escape"))
                            .on_click(cx.listener(|this, _ev, window, cx| this.escape(window, cx))),
                    )
                    .child(
                        Button::new("json-unescape")
                            .small()
                            .label(t!("JsonFormatter.unescape"))
                            .on_click(
                                cx.listener(|this, _ev, window, cx| this.unescape(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("json-copy")
                            .small()
                            .label(t!("JsonFormatter.copy_result"))
                            .on_click(cx.listener(|this, _ev, _window, cx| this.copy_result(cx))),
                    )
                    .when_some(self.notice.clone(), |flex, notice| {
                        flex.child(div().text_xs().text_color(theme.success).child(notice))
                    }),
            );

        let search_status = if self.search.matches.is_empty() {
            t!("JsonFormatter.search_count_zero").to_string()
        } else {
            t!(
                "JsonFormatter.search_count",
                current = self.current_match + 1,
                total = self.search.matches.len()
            )
            .to_string()
        };
        let search_bar = h_flex()
            .w_full()
            .gap_1()
            .items_center()
            .child(
                div()
                    .id("json-search-box")
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(&self.search_input).small()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(search_status),
            )
            .child(
                Button::new("json-search-previous")
                    .small()
                    .label(t!("JsonFormatter.search_previous"))
                    .disabled(self.search.matches.is_empty())
                    .on_click(cx.listener(|this, _ev, _window, cx| this.step_search(false, cx))),
            )
            .child(
                Button::new("json-search-next")
                    .small()
                    .label(t!("JsonFormatter.search_next"))
                    .disabled(self.search.matches.is_empty())
                    .on_click(cx.listener(|this, _ev, _window, cx| this.step_search(true, cx))),
            )
            .child(
                Button::new("json-search-clear")
                    .small()
                    .label(t!("JsonFormatter.search_clear"))
                    .disabled(self.search_query.is_empty())
                    .on_click(cx.listener(|this, _ev, window, cx| this.clear_search(window, cx))),
            );
        let current_path = self
            .search
            .matches
            .get(self.current_match)
            .map(|item| item.display_path.clone());

        let input_el = v_flex()
            .size_full()
            .gap_2()
            .p_2()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t!("JsonFormatter.input_placeholder")),
            )
            .child(
                div()
                    .id("json-input-box")
                    .flex_1()
                    .min_h_0()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(4.))
                    .overflow_hidden()
                    .child(Editor::new(&self.input).h_full()),
            )
            .when_some(self.error.clone(), |flex, err| {
                flex.child(div().text_sm().text_color(theme.danger).child(err))
            });

        let rows = self.rows.clone();
        let has_output = !rows.is_empty();
        let parsing = self.parsing;
        let mono_font = theme.mono_font_family.clone();
        let fg = theme.foreground;
        let warn = theme.warning;
        let muted_fg = theme.muted_foreground;
        let success = theme.success;
        let info = theme.info;
        let callbacks = TreeCallbacks {
            toggle: Arc::new({
                let weak = cx.weak_entity();
                move |path: &NodePath, _window, cx| {
                    let path = path.clone();
                    let _ = weak.update(cx, |panel, cx| panel.toggle_path(&path, cx));
                }
            }),
            copy_value: Arc::new({
                let weak = cx.weak_entity();
                move |raw: String, _window, cx| {
                    let _ = weak.update(cx, |panel, cx| panel.copy_value(raw, cx));
                }
            }),
        };

        let output_el = v_flex()
            .size_full()
            .gap_2()
            .p_2()
            .child(toolbar)
            .child(search_bar)
            .when_some(current_path, |flex, path| {
                flex.child(
                    div()
                        .id("json-current-match-path")
                        .text_xs()
                        .text_color(theme.info)
                        .child(path),
                )
            })
            .child(
                div()
                    .id("json-output-list")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme.border)
                    .rounded(px(4.))
                    .p_1()
                    .bg(theme.muted.opacity(0.3))
                    .child(
                        list(self.list_state.clone(), move |ix, _window, _cx| {
                            let Some(row) = rows.get(ix) else {
                                return div().h(px(0.)).into_any_element();
                            };
                            render_flat_row(
                                ix, row, &mono_font, fg, warn, muted_fg, success, info, &callbacks,
                            )
                        })
                        .flex_grow_1()
                        .size_full(),
                    )
                    .when(parsing, |c| {
                        c.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .bottom_0()
                                .left_0()
                                .child(
                                    v_flex()
                                        .size_full()
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .text_color(theme.muted_foreground)
                                        .child(
                                            div()
                                                .text_sm()
                                                .child(t!("JsonFormatter.parsing").to_string()),
                                        ),
                                ),
                        )
                    })
                    .when(!has_output && !parsing, |c| {
                        c.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .bottom_0()
                                .left_0()
                                .child(
                                    v_flex()
                                        .size_full()
                                        .items_center()
                                        .justify_center()
                                        .text_color(theme.muted_foreground)
                                        .text_sm()
                                        .child(if self.value.is_none() {
                                            t!("JsonFormatter.input_placeholder").to_string()
                                        } else {
                                            t!("JsonFormatter.search_no_results").to_string()
                                        }),
                                ),
                        )
                    }),
            );

        h_resizable("api-json-split")
            .child(
                resizable_panel()
                    .size(px(420.))
                    .size_range(px(240.)..px(900.))
                    .overflow_hidden()
                    .child(
                        div()
                            .id("json-input-pane")
                            .size_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(input_el),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(320.)..px(2000.))
                    .overflow_hidden()
                    .child(
                        div()
                            .id("json-output-pane")
                            .size_full()
                            .min_w_0()
                            .min_h_0()
                            .overflow_hidden()
                            .child(output_el),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui::AppContext as _;

    /// 输入框高亮契约:JSON 语法必须能在注册表中解析并产出带颜色的样式。
    ///
    /// 若此测试失败,说明 gpui-component 的 `tree-sitter` feature 未在构建中
    /// 启用(feature unification 由 extension-runtime / notes 等 crate 提供),
    /// 或上游 LanguageRegistry 的内置 json 语法注册发生变化。
    #[test]
    fn json_input_grammar_produces_colored_spans() {
        use gpui_component::highlighter::{HighlightTheme, SyntaxHighlighter};

        let source = r#"{"name": "navop", "count": 42, "ok": true, "nested": {"a": [1, 2]}}"#;
        let mut highlighter = SyntaxHighlighter::new("json");
        assert_eq!(
            "json",
            highlighter.language().as_ref(),
            "json grammar must be registered in the LanguageRegistry"
        );
        assert!(
            highlighter.update(None, &ropey::Rope::from_str(source), None),
            "small JSON input must parse synchronously"
        );
        let styles = highlighter.styles(&(0..source.len()), &*HighlightTheme::default_light());
        assert!(
            styles.iter().any(|(_, style)| style.color.is_some()),
            "json highlights.scm must produce colored spans for keys/strings/numbers"
        );
    }

    #[gpui::test]
    fn real_view_minifies_searches_and_preserves_invalid_unescape_input(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.set_global(one_core::settings::AppSettings::default());
            gpui_component::init(cx);
        });
        let window = cx
            .update(|cx| {
                cx.open_window(gpui::WindowOptions::default(), |window, cx| {
                    cx.new(|cx| super::JsonFormatterView::new(window, cx))
                })
            })
            .expect("打开真实 JSON 窗口");
        let view = window.root(cx).expect("JSON View");
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.update(|window, cx| {
            window.refresh();
            view.update(cx, |view, cx| {
                view.input.update(cx, |input, cx| {
                    input.set_value(
                        r#"{ "outer": { "Name": 1, "items": [1, 2] }, "name": 2 }"#,
                        window,
                        cx,
                    );
                });
                view.do_format(&view.input.read(cx).value(), false, cx);
            });
        });
        visual.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.value,
                Some(serde_json::json!({"outer": {"Name": 1, "items": [1, 2]}, "name": 2}))
            );
            assert!(!view.rows.is_empty(), "解析后的树必须真实产出可见行");
        });
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.minify(window, cx);
                assert_eq!(
                    view.input.read(cx).value(),
                    r#"{"outer":{"Name":1,"items":[1,2]},"name":2}"#
                );
                view.set_search_query("name".into(), cx);
            });
        });
        visual.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.search.matches.len(), 2);
            assert!(view.rows.iter().any(|row| row.is_current_match));
            assert!(view.rows.iter().all(|row| {
                row.is_match
                    || view.search.visible_paths.contains(&row.path)
                    || row.path.last() == Some(&u32::MAX)
            }));
        });
        visual.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.step_search(true, cx);
                assert_eq!(view.current_match, 1);
                view.input
                    .update(cx, |input, cx| input.set_value(r#""bad\"#, window, cx));
                view.unescape(window, cx);
                assert_eq!(
                    view.input.read(cx).value(),
                    r#""bad\"#,
                    "错误反转义不能改变原文"
                );
                assert!(
                    view.error
                        .as_deref()
                        .is_some_and(|error| error.contains("Invalid JSON string literal"))
                );
            });
        });
    }

    #[test]
    fn renderer_keeps_tree_list_full_size_and_input_resizable() {
        let source = include_str!("json_view.rs");
        let render = source
            .find("impl Render for JsonFormatterView")
            .map(|start| &source[start..])
            .expect("json formatter render impl");

        assert!(
            render.contains("h_resizable(\"api-json-split\")"),
            "JSON formatter must use a resizable horizontal split"
        );
        assert!(
            render.contains(".flex_grow_1()") && render.contains(".size_full()"),
            "the virtualized JSON tree must keep growing to fill its pane"
        );
        assert!(
            render.contains(".size_range(px(240.)"),
            "the input pane must have a minimum width so it cannot be squeezed"
        );
    }
}
