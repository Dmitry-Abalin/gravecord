//! Themes settings page under Gravecord > Themes:
//! BetterDiscord / Vencord `.theme.css` loader (with `@import` & `--background-image`),
//! live token mapping report, and QuickCSS editor.

use super::{ButtonKind, button, color, divider, info_notice};
use crate::editor::Editor;
use crate::theme_css::{self, LoadedThemeBundle, MappedSlot};
use crate::ui::{Root, editor_style};
use gpui::{
    AnyElement, Context, Entity, Focusable as _, FontWeight, PathPromptOptions, SharedString,
    Window, div, prelude::*, px, rgba,
};

pub(in crate::ui) struct ThemesSettingsState {
    source: Entity<Editor>,
    quick_css: Entity<Editor>,
    loading: bool,
    error: Option<String>,
    notice: Option<String>,
}

impl ThemesSettingsState {
    fn from_runtime(cx: &mut Context<Root>) -> Self {
        let saved = theme_css::persisted();
        let make = |text: &str, single_line: bool, cx: &mut Context<Root>| {
            cx.new(|cx| {
                let mut editor = Editor::new(editor_style(), cx);
                editor.set_keeps_text(true);
                editor.set_single_line(single_line);
                editor.set_text(text);
                editor
            })
        };
        Self {
            source: make(&saved.source, true, cx),
            quick_css: make(&saved.quick_css, false, cx),
            loading: false,
            error: None,
            notice: None,
        }
    }
}

fn heading(text: &'static str) -> AnyElement {
    div()
        .pb(px(20.))
        .text_size(px(24.))
        .line_height(px(32.))
        .font_weight(FontWeight(500.))
        .text_color(color("--text-strong"))
        .child(text)
        .into_any_element()
}

fn field_label(text: &'static str) -> AnyElement {
    div()
        .text_size(px(12.))
        .font_weight(FontWeight(700.))
        .text_color(color("--text-muted"))
        .child(text.to_ascii_uppercase())
        .into_any_element()
}

fn input_box(editor: &Entity<Editor>, focused: bool) -> gpui::Div {
    div()
        .relative()
        .w_full()
        .h(px(38.))
        .rounded(px(8.))
        .border_1()
        .border_color(if focused {
            color("--text-link")
        } else {
            color("--input-border-default")
        })
        .bg(color("--input-background-default"))
        .flex()
        .items_center()
        .px(px(10.))
        .child(div().flex_1().min_w(px(0.)).child(editor.clone()))
}

fn pressable(id: &'static str, text: &'static str, kind: ButtonKind) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .child(button(SharedString::from(format!("{id}-btn")), text, kind))
}

fn swatch_row(slot: &MappedSlot) -> AnyElement {
    let rgba_u32 = (u32::from(slot.color[0]) << 24)
        | (u32::from(slot.color[1]) << 16)
        | (u32::from(slot.color[2]) << 8)
        | u32::from(slot.color[3]);
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(4.))
        .child(
            div()
                .size(px(18.))
                .rounded(px(4.))
                .border_1()
                .border_color(color("--border-subtle"))
                .bg(rgba(rgba_u32)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(13.))
                .text_color(color("--text-default"))
                .child(slot.label),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(color("--text-muted"))
                .child(SharedString::from(slot.variable.clone())),
        )
        .into_any_element()
}

impl Root {
    pub(in crate::ui) fn handle_css_theme_loaded(
        &mut self,
        result: Result<LoadedThemeBundle, String>,
        cx: &mut Context<Self>,
    ) {
        let quick_css = self
            .theme_css_settings
            .as_ref()
            .map(|s| s.quick_css.read(cx).text().to_owned())
            .unwrap_or_else(|| theme_css::persisted().quick_css);
        match result {
            Ok(bundle) => {
                let report = theme_css::install_loaded(bundle, quick_css);
                let title = report
                    .meta
                    .name
                    .as_deref()
                    .unwrap_or("CSS Theme");
                if let Some(state) = &mut self.theme_css_settings {
                    state.loading = false;
                    state.error = None;
                    state.notice = Some(format!(
                        "Loaded {title}: {} slots ({} token overrides, {} CSS vars, {} @imports).",
                        report.mapped.len(),
                        report.total_overrides,
                        report.variables_found,
                        report.imports_loaded,
                    ));
                }
            }
            Err(err) => {
                if let Some(state) = &mut self.theme_css_settings {
                    state.loading = false;
                    state.notice = None;
                    state.error = Some(err);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn themes_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let state = self
            .theme_css_settings
            .get_or_insert_with(|| ThemesSettingsState::from_runtime(cx));
        let source = state.source.clone();
        let quick_css = state.quick_css.clone();
        let loading = state.loading;
        let error = state.error.clone();
        let notice = state.notice.clone();

        let source_focused = source.read(cx).focus_handle(cx).is_focused(window);
        let quick_focused = quick_css.read(cx).focus_handle(cx).is_focused(window);
        let report = theme_css::current_report();

        let mut out = vec![
            heading("Themes"),
            info_notice(
                "settings-themes-info",
                &[(
                    "Load a BetterDiscord or Vencord .theme.css file from disk or HTTPS URL. \
                     Supports @import stylesheets, CSS variables, ClearVision V7 tokens, wallpaper backgrounds, and QuickCSS.",
                    false,
                )],
                None,
                None,
            )
            .into_any_element(),
            div()
                .pt(px(16.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(field_label("Theme File Path or HTTPS URL"))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().flex_1().child(input_box(&source, source_focused)))
                        .child(
                            pressable("settings-themes-browse", "Browse...", ButtonKind::Secondary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    let picked = super::super::native_dialog::open_paths(
                                        PathPromptOptions {
                                            files: true,
                                            directories: false,
                                            multiple: false,
                                            prompt: None,
                                        },
                                        super::super::native_dialog::ALL_FILTERS,
                                        cx,
                                    );
                                    cx.spawn(async move |this, cx| {
                                        if let Ok(Ok(Some(paths))) = picked.await
                                            && let Some(path) = paths.into_iter().next()
                                        {
                                            let path_str = path.to_string_lossy().into_owned();
                                            let _ = this.update(cx, |this, cx| {
                                                if let Some(state) = &mut this.theme_css_settings {
                                                    state.source.update(cx, |ed, cx| {
                                                        ed.set_text(&path_str);
                                                        cx.notify();
                                                    });
                                                    state.loading = true;
                                                    state.error = None;
                                                    state.notice =
                                                        Some("Loading theme and @imports...".to_owned());
                                                }
                                                let _ = this.requests.send(
                                                    crate::net::Request::LoadCssTheme(path_str),
                                                );
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                })),
                        )
                        .child(
                            pressable(
                                "settings-themes-load",
                                if loading { "Loading..." } else { "Load" },
                                ButtonKind::Primary,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                let src = this
                                    .theme_css_settings
                                    .as_ref()
                                    .map(|s| s.source.read(cx).text().trim().to_owned())
                                    .unwrap_or_default();
                                if let Some(state) = &mut this.theme_css_settings {
                                    state.loading = true;
                                    state.error = None;
                                    state.notice =
                                        Some("Loading theme and @imports...".to_owned());
                                }
                                let _ = this
                                    .requests
                                    .send(crate::net::Request::LoadCssTheme(src));
                                cx.notify();
                            })),
                        )
                        .child(
                            pressable("settings-themes-reset", "Reset", ButtonKind::Secondary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    theme_css::reset();
                                    this.theme_css_settings =
                                        Some(ThemesSettingsState::from_runtime(cx));
                                    if let Some(state) = &mut this.theme_css_settings {
                                        state.notice =
                                            Some("Custom CSS theme and QuickCSS cleared.".to_owned());
                                    }
                                    cx.notify();
                                })),
                        ),
                )
                .children(error.map(|err| {
                    div()
                        .pt(px(4.))
                        .text_size(px(13.))
                        .text_color(color("--text-feedback-critical"))
                        .child(err)
                }))
                .children(notice.map(|msg| {
                    div()
                        .pt(px(4.))
                        .text_size(px(13.))
                        .text_color(color("--status-positive"))
                        .child(msg)
                }))
                .into_any_element(),
        ];

        if let Some(report) = report {
            let title = report
                .meta
                .name
                .clone()
                .unwrap_or_else(|| "Custom CSS / QuickCSS".to_owned());
            let mut subtitle_parts = Vec::new();
            if let Some(author) = &report.meta.author {
                subtitle_parts.push(format!("by {author}"));
            }
            if let Some(version) = &report.meta.version {
                subtitle_parts.push(format!("v{version}"));
            }
            subtitle_parts.push(format!(
                "{} mapped slots · {} token overrides · {} CSS vars · {} @imports",
                report.mapped.len(),
                report.total_overrides,
                report.variables_found,
                report.imports_loaded
            ));
            if let Some(url) = &report.backdrop_url {
                subtitle_parts.push(if report.backdrop_loaded {
                    format!("Wallpaper active ({url})")
                } else {
                    format!("Wallpaper unavailable ({url})")
                });
            }

            let mut card = div()
                .mt(px(16.))
                .p(px(14.))
                .rounded(px(8.))
                .bg(color("--background-base-low"))
                .border_1()
                .border_color(color("--border-subtle"))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(16.))
                        .font_weight(FontWeight(600.))
                        .text_color(color("--text-strong"))
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(color("--text-muted"))
                        .child(subtitle_parts.join(" · ")),
                );

            if let Some(desc) = &report.meta.description {
                card = card.child(
                    div()
                        .text_size(px(13.))
                        .text_color(color("--text-default"))
                        .child(desc.clone()),
                );
            }

            for slot in &report.mapped {
                card = card.child(swatch_row(slot));
            }

            if !report.warnings.is_empty() {
                let preview: Vec<String> = report.warnings.iter().take(6).cloned().collect();
                card = card.child(
                    div()
                        .pt(px(6.))
                        .text_size(px(12.))
                        .text_color(color("--text-muted"))
                        .child(format!(
                            "{} variables skipped (e.g. {})",
                            report.warnings.len(),
                            preview.join("; ")
                        )),
                );
            }

            out.push(card.into_any_element());
        }

        out.push(divider());
        out.push(
            div()
                .pt(px(12.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(field_label("QuickCSS"))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(color("--text-muted"))
                        .child("CSS variables set here override the loaded theme, e.g. :root { --main-color: #e8590c; --background-primary: #1a1b26; }"),
                )
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(180.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if quick_focused {
                            color("--text-link")
                        } else {
                            color("--input-border-default")
                        })
                        .bg(color("--input-background-default"))
                        .p(px(10.))
                        .overflow_hidden()
                        .child(quick_css),
                )
                .child(
                    div()
                        .pt(px(4.))
                        .flex()
                        .justify_end()
                        .child(
                            pressable(
                                "settings-themes-apply-quickcss",
                                "Apply QuickCSS",
                                ButtonKind::Primary,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                let text = this
                                    .theme_css_settings
                                    .as_ref()
                                    .map(|s| s.quick_css.read(cx).text().to_owned())
                                    .unwrap_or_default();
                                let report = theme_css::apply_quick_css(text);
                                if let Some(state) = &mut this.theme_css_settings {
                                    state.error = None;
                                    state.notice = Some(match report {
                                        Some(r) => format!(
                                            "QuickCSS applied ({} token overrides).",
                                            r.total_overrides
                                        ),
                                        None => "QuickCSS cleared.".to_owned(),
                                    });
                                }
                                cx.notify();
                            })),
                        ),
                )
                .into_any_element(),
        );

        out
    }
}
