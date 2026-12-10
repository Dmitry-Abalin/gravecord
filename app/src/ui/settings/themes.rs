//! Settings -> Themes page (Local `.theme.css`, Theme Store, Online Theme Links, QuickCSS)
//! and runtime hooks for remote `@import`/font/wallpaper fetches, hot-reload, and font registration.

use super::client_theme::solid;
use super::{ButtonKind, button, color, divider, render};
use crate::editor::{Editor, EditorEvent};
use crate::net::Request;
use crate::themes::{self, StoreEntry, StoreSource};
use crate::ui::{MONO, Root, editor_style};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Bounds, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, PathPromptOptions,
    Pixels, SharedString, StatefulInteractiveElement, Styled, StyledImage as _, Window, canvas, div,
    img, px, rgba,
};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

const STORE_FETCH_KEY: &str = "theme:store:bd";
const GITHUB_FETCH_KEY: &str = "theme:store:gh";
const STORE_INSTALL_PREFIX: &str = "theme:store:install:";
const GH_TREE_PREFIX: &str = "theme:gh-tree:";
const PREVIEW_FETCH_PREFIX: &str = "theme:preview:";
const THUMB_FETCH_PREFIX: &str = "theme:thumb:";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ThemesTab {
    #[default]
    Local,
    Store,
    Online,
    QuickCss,
}

impl ThemesTab {
    const ALL: &'static [Self] = &[Self::Local, Self::Store, Self::Online, Self::QuickCss];

    fn label(self) -> &'static str {
        match self {
            Self::Local => "Local Themes",
            Self::Store => "Theme Store",
            Self::Online => "Online Themes",
            Self::QuickCss => "QuickCSS",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum StoreFilter {
    #[default]
    All,
    Curated,
    BetterDiscord,
    GitHub,
}

impl StoreFilter {
    const ALL: &'static [Self] = &[Self::All, Self::Curated, Self::BetterDiscord, Self::GitHub];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Curated => "Verified",
            Self::BetterDiscord => "BetterDiscord",
            Self::GitHub => "GitHub",
        }
    }

    fn matches(self, source: StoreSource) -> bool {
        match self {
            Self::All => true,
            Self::Curated => source == StoreSource::Curated,
            Self::BetterDiscord => source == StoreSource::BetterDiscord,
            Self::GitHub => source == StoreSource::GitHub,
        }
    }
}

#[derive(Clone)]
struct ThemePreviewModal {
    id: String,
    name: String,
    author: String,
    download_url: Option<String>,
    repo: Option<(String, String)>,
    preview_url: Option<String>,
    css: Option<String>,
    loading: bool,
    error: Option<String>,
    is_local: bool,
}

#[derive(Clone)]
struct PendingGithubTarget {
    repo: String,
    branch: String,
    install_slug: Option<String>,
    preview_id: Option<String>,
}

struct ThemesUiState {
    tab: ThemesTab,
    store_filter: StoreFilter,
    store_search: Option<Entity<Editor>>,
    online_editor: Option<Entity<Editor>>,
    quick_css_editor: Option<Entity<Editor>>,
    installing_ids: HashSet<String>,
    pending_github: HashMap<String, PendingGithubTarget>,
    preview: Option<ThemePreviewModal>,
    darken_track: Rc<Cell<Bounds<Pixels>>>,
    last_hot_reload: Instant,
    fallback_fonts_requested: HashSet<String>,
    fallback_fonts_registered: HashSet<String>,
}

impl Default for ThemesUiState {
    fn default() -> Self {
        Self {
            tab: ThemesTab::Local,
            store_filter: StoreFilter::All,
            store_search: None,
            online_editor: None,
            quick_css_editor: None,
            installing_ids: HashSet::new(),
            pending_github: HashMap::new(),
            preview: None,
            darken_track: Rc::new(Cell::new(Bounds::default())),
            last_hot_reload: Instant::now() - Duration::from_secs(10),
            fallback_fonts_requested: HashSet::new(),
            fallback_fonts_registered: HashSet::new(),
        }
    }
}

thread_local! {
    static UI_STATE: RefCell<ThemesUiState> = RefCell::new(ThemesUiState::default());
}

fn open_themes_folder() {
    let Some(dir) = themes::themes_dir() else {
        return;
    };
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe").arg(&dir).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&dir).spawn();
    }
}

fn heading(text: &'static str) -> AnyElement {
    div()
        .text_size(px(20.))
        .line_height(px(24.))
        .font_weight(FontWeight(600.))
        .text_color(color("--text-strong"))
        .child(text)
        .into_any_element()
}

fn subtle(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(14.))
        .line_height(px(18.))
        .text_color(color("--text-subtle"))
        .child(text.into())
}

fn small_btn(
    id: impl Into<SharedString>,
    label: &'static str,
    kind: ButtonKind,
) -> gpui::Stateful<gpui::Div> {
    let elem_id: SharedString = id.into();
    let inner_id: SharedString = format!("{elem_id}-btn").into();
    div()
        .id(elem_id)
        .cursor_pointer()
        .child(button(inner_id, label, kind))
}

fn tag_chip(text: impl Into<SharedString>, accent: bool) -> AnyElement {
    div()
        .px(px(7.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(if accent {
            color("--background-brand")
        } else {
            color("--background-mod-subtle")
        })
        .text_size(px(11.))
        .line_height(px(14.))
        .font_weight(FontWeight(600.))
        .text_color(if accent {
            color("--white")
        } else {
            color("--text-muted")
        })
        .child(text.into())
        .into_any_element()
}

impl Root {
    /// Called each frame from `Root::render`: drives remote CSS/font/wallpaper fetches,
    /// registers newly downloaded `@font-face` fonts into GPUI, and hot-reloads local `.theme.css`
    /// files when the Themes page is open.
    pub(in crate::ui) fn themes_sync_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Hot-reload local `.theme.css` files every 1.5s while the Themes settings page is open.
        let on_themes_page = self
            .settings
            .as_ref()
            .is_some_and(|open| open.page == super::Page::Themes);
        if on_themes_page {
            let should_scan = UI_STATE.with(|s| {
                let mut st = s.borrow_mut();
                if st.last_hot_reload.elapsed() >= Duration::from_millis(1500) {
                    st.last_hot_reload = Instant::now();
                    true
                } else {
                    false
                }
            });
            if should_scan && themes::check_hot_reload() {
                cx.notify();
            }
        }

        if !themes::is_active() {
            return;
        }
        let base_theme = crate::ui::theme();

        // 1. Dispatch any pending remote CSS `@import` / Online URL / `@font-face` / wallpaper fetches
        for fetch in themes::take_pending_fetches(base_theme) {
            let key = fetch.request_key();
            let _ = self.requests.send(Request::PluginFetchBytes {
                key,
                url: fetch.url,
            });
        }

        // 2. Register any newly downloaded `@font-face` files into GPUI's DirectWrite/text system
        let new_fonts = themes::take_unregistered_font_bytes(base_theme);
        if !new_fonts.is_empty() {
            let cows: Vec<Cow<'static, [u8]>> = new_fonts.into_iter().map(Cow::Owned).collect();
            let _ = window.text_system().add_fonts(cows);
        }

        // 3. Fallback: if a theme sets `--font: 'Figtree'` or `--code-font: 'JetBrains Mono'` without
        //    an `@font-face` rule, reuse the built-in Google Fonts downloader & cache seamlessly!
        for maybe_family in [
            themes::active_ui_font(base_theme),
            themes::active_code_font(base_theme),
        ] {
            let Some(family) = maybe_family else {
                continue;
            };
            let already_reg = UI_STATE.with(|s| s.borrow().fallback_fonts_registered.contains(&family));
            if already_reg {
                continue;
            }
            let cached = crate::plugins::font_loader::load_cached_faces(&family);
            if !cached.is_empty() {
                let cows: Vec<Cow<'static, [u8]>> = cached.into_iter().map(Cow::Owned).collect();
                let _ = window.text_system().add_fonts(cows);
                UI_STATE.with(|s| {
                    s.borrow_mut().fallback_fonts_registered.insert(family);
                });
                continue;
            }
            let should_req = UI_STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.fallback_fonts_requested.insert(family.clone())
            });
            if should_req {
                let _ = self.requests.send(Request::PluginFontLoad {
                    key: format!("theme:gfont:{family}"),
                    family,
                });
            }
        }
    }

    /// Handles `Update::Fetched` responses belonging to custom themes, `@import`s, fonts, wallpapers, and Store.
    pub(in crate::ui) fn themes_fetched(
        &mut self,
        key: &str,
        body: &Value,
        cx: &mut Context<Self>,
    ) -> bool {
        if key == STORE_FETCH_KEY {
            let bytes = decode_b64_field(body);
            let err = body["error"].as_str();
            themes::apply_store_catalog_response(bytes.as_deref(), err);
            cx.notify();
            return true;
        }
        if key == GITHUB_FETCH_KEY {
            let bytes = decode_b64_field(body);
            let err = body["error"].as_str();
            themes::apply_github_catalog_response(bytes.as_deref(), err);
            cx.notify();
            return true;
        }
        if let Some(url) = key.strip_prefix(THUMB_FETCH_PREFIX) {
            let bytes = decode_b64_field(body);
            themes::handle_thumbnail_fetched(url, bytes.as_deref());
            cx.notify();
            return true;
        }
        if let Some(tree_id) = key.strip_prefix(GH_TREE_PREFIX) {
            let target = UI_STATE.with(|s| s.borrow_mut().pending_github.remove(tree_id));
            if let Some(target) = target {
                let resolved = decode_b64_field(body).and_then(|bytes| {
                    themes::pick_theme_css_from_github_tree(&bytes, &target.repo, &target.branch).ok()
                });
                match resolved {
                    Some(raw_url) => {
                        if let Some(slug) = target.install_slug {
                            let _ = self.requests.send(Request::PluginFetchBytes {
                                key: format!("{STORE_INSTALL_PREFIX}{slug}"),
                                url: raw_url.clone(),
                            });
                        }
                        if let Some(pid) = target.preview_id {
                            UI_STATE.with(|s| {
                                if let Some(p) = &mut s.borrow_mut().preview
                                    && p.id == pid
                                {
                                    p.download_url = Some(raw_url.clone());
                                }
                            });
                            let _ = self.requests.send(Request::PluginFetchBytes {
                                key: format!("{PREVIEW_FETCH_PREFIX}{pid}"),
                                url: raw_url,
                            });
                        }
                    }
                    None => {
                        let msg = format!("No .theme.css file found in {}", target.repo);
                        if let Some(slug) = target.install_slug {
                            UI_STATE.with(|s| {
                                s.borrow_mut().installing_ids.remove(&slug);
                            });
                            self.put_app_toast(msg.clone(), false, cx);
                        }
                        if let Some(pid) = target.preview_id {
                            UI_STATE.with(|s| {
                                if let Some(p) = &mut s.borrow_mut().preview
                                    && p.id == pid
                                {
                                    p.loading = false;
                                    p.error = Some(msg);
                                }
                            });
                        }
                    }
                }
            }
            cx.notify();
            return true;
        }
        if let Some(pid) = key.strip_prefix(PREVIEW_FETCH_PREFIX) {
            let bytes = decode_b64_field(body);
            let err = body["error"].as_str().map(str::to_owned);
            UI_STATE.with(|s| {
                let mut st = s.borrow_mut();
                if let Some(p) = &mut st.preview
                    && p.id == pid
                {
                    p.loading = false;
                    match bytes.and_then(|b| String::from_utf8(b).ok()) {
                        Some(css) => {
                            p.css = Some(css);
                            p.error = None;
                        }
                        None => {
                            p.error = Some(err.unwrap_or_else(|| "Failed to load theme CSS for preview.".to_owned()));
                        }
                    }
                }
            });
            cx.notify();
            return true;
        }
        if let Some(slug) = key.strip_prefix(STORE_INSTALL_PREFIX) {
            UI_STATE.with(|s| {
                s.borrow_mut().installing_ids.remove(slug);
            });
            let Some(bytes) = decode_b64_field(body) else {
                let msg = body["error"]
                    .as_str()
                    .unwrap_or("Failed to download theme file.");
                self.put_app_toast(msg.to_owned(), false, cx);
                cx.notify();
                return true;
            };
            match std::str::from_utf8(&bytes) {
                Ok(css) => match themes::install_local_theme(slug, css) {
                    Ok(filename) => {
                        let meta = dc_themes::parse_meta(css, slug);
                        self.show_success_toast(
                            format!("Installed & enabled {} ({filename})", meta.name),
                            cx,
                        );
                    }
                    Err(err) => {
                        self.put_app_toast(format!("Install failed: {err}"), false, cx);
                    }
                },
                Err(_) => {
                    self.put_app_toast("Downloaded theme is not valid UTF-8 CSS.".to_owned(), false, cx);
                }
            }
            cx.notify();
            return true;
        }
        if let Some(family) = key.strip_prefix("theme:gfont:") {
            if body["ok"].as_bool() == Some(true) {
                UI_STATE.with(|s| {
                    s.borrow_mut().fallback_fonts_registered.remove(family);
                });
                cx.notify();
            }
            return true;
        }
        if key.starts_with("theme:css:")
            || key.starts_with("theme:font:")
            || key.starts_with("theme:bg:")
        {
            let bytes = decode_b64_field(body);
            let err = body["error"].as_str();
            themes::handle_fetched_bytes(key, bytes.as_deref(), err);
            cx.notify();
            return true;
        }
        false
    }

    /// Settings -> Gravecord -> Themes page.
    pub(super) fn themes_page(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        themes::init();
        let cfg = themes::config_snapshot();
        let active_tab = UI_STATE.with(|s| s.borrow().tab);
        let base_theme = crate::ui::theme();
        let diag = themes::diagnostics(base_theme);

        // Master enable switch + top tab bar
        let master = render::plain_switch(
            "themes-master-switch".into(),
            cfg.enabled,
            |_, on| {
                themes::set_master_enabled(on);
            },
            cx,
        )
        .into_any_element();

        let master_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(px(16.))
                            .line_height(px(20.))
                            .font_weight(FontWeight(500.))
                            .text_color(color("--text-strong"))
                            .child("Enable Custom Themes & QuickCSS"),
                    )
                    .child(subtle(
                        "Load BetterDiscord & Vencord .theme.css files, Online Theme Links, Google Fonts, wallpapers, and live QuickCSS natively in GPUI.",
                    )),
            )
            .child(master);

        let tab_bar = div()
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .children(ThemesTab::ALL.iter().copied().map(|tab| {
                let selected = tab == active_tab;
                div()
                    .id(SharedString::from(format!("themes-tab-{tab:?}")))
                    .px(px(12.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(if selected {
                        color("--background-brand")
                    } else {
                        color("--background-mod-subtle")
                    })
                    .text_size(px(14.))
                    .line_height(px(18.))
                    .font_weight(FontWeight(500.))
                    .text_color(if selected {
                        color("--white")
                    } else {
                        color("--interactive-text-default")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        UI_STATE.with(|s| s.borrow_mut().tab = tab);
                        if tab == ThemesTab::Store {
                            this.ensure_store_loaded();
                        }
                        cx.notify();
                    }))
                    .child(tab.label())
            }));

        let backdrop_card = self.themes_backdrop_controls_card(&cfg, cx);
        let preview_panel = UI_STATE
            .with(|s| s.borrow().preview.clone())
            .map(|p| self.themes_preview_window(&p, &cfg, base_theme, cx));

        let mut out = vec![
            heading("Themes"),
            master_row.into_any_element(),
            backdrop_card,
            tab_bar.into_any_element(),
            divider(),
        ];

        if let Some(panel) = preview_panel {
            out.push(panel);
            out.push(divider());
        }

        match active_tab {
            ThemesTab::Local => out.extend(self.themes_local_tab(&cfg, &diag, cx)),
            ThemesTab::Store => out.extend(self.themes_store_tab(cx)),
            ThemesTab::Online => out.extend(self.themes_online_tab(&cfg, cx)),
            ThemesTab::QuickCss => out.extend(self.themes_quick_css_tab(&cfg, &diag, cx)),
        }

        // Diagnostics card whenever custom themes or QuickCSS are active
        if cfg.has_any_active() {
            out.push(divider());
            out.push(self.themes_diagnostics_card(base_theme, &diag));
        }

        out
    }

    fn themes_local_tab(
        &mut self,
        _cfg: &themes::ThemesConfig,
        _diag: &dc_themes::ThemeDiagnostics,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let local = themes::local_themes_snapshot();
        let dir_label = themes::themes_dir()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "%LOCALAPPDATA%\\gravecord\\themes".to_owned());

        let actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                small_btn("themes-open-folder", "Open Themes Folder", ButtonKind::Primary)
                    .on_click(cx.listener(|_, _, _, _| {
                        open_themes_folder();
                    })),
            )
            .child(
                small_btn("themes-reload-local", "Reload Themes", ButtonKind::Secondary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        themes::check_hot_reload();
                        this.show_success_toast("Reloaded local themes".to_owned(), cx);
                        cx.notify();
                    })),
            )
            .child(
                small_btn("themes-refresh-cache", "Refresh Imports", ButtonKind::Secondary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        themes::refresh_remote_cache();
                        this.show_success_toast("Refreshing remote @import cache...".to_owned(), cx);
                        cx.notify();
                    })),
            );

        let mut out = vec![
            subtle(format!(
                "Drop BetterDiscord or Vencord .theme.css files into {dir_label}. Edits hot-reload automatically."
            ))
            .into_any_element(),
            actions.into_any_element(),
        ];

        if local.is_empty() {
            out.push(
                div()
                    .p(px(16.))
                    .rounded(px(8.))
                    .bg(solid("--background-surface-high"))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-strong"))
                            .child("No local themes installed yet"),
                    )
                    .child(subtle(
                        "Drop a .theme.css file into the themes folder, or open the Theme Store tab to install popular themes in one click.",
                    ))
                    .child(
                        div().pt(px(4.)).child(
                            small_btn("themes-go-store", "Browse Theme Store", ButtonKind::Primary)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    UI_STATE.with(|s| s.borrow_mut().tab = ThemesTab::Store);
                                    this.ensure_store_loaded();
                                    cx.notify();
                                })),
                        ),
                    )
                    .into_any_element(),
            );
            return out;
        }

        let mut list = div().flex().flex_col().gap(px(10.));
        for item in local {
            let fname_toggle = item.filename.clone();
            let fname_preview = item.filename.clone();
            let fname_del = item.filename.clone();
            let preview_name = item.meta.name.clone();
            let preview_author = item.meta.author.clone();
            let toggle = render::plain_switch(
                SharedString::from(format!("theme-toggle-{}", item.filename)),
                item.enabled,
                move |_, on| {
                    themes::toggle_local_theme(&fname_toggle, on);
                },
                cx,
            )
            .into_any_element();
            let mut subtitle_parts = Vec::new();
            if !item.meta.author.is_empty() {
                subtitle_parts.push(format!("by {}", item.meta.author));
            }
            if !item.meta.version.is_empty() {
                subtitle_parts.push(format!("v{}", item.meta.version));
            }
            subtitle_parts.push(item.filename.clone());
            let subtitle_text = subtitle_parts.join(" · ");

            let card = div()
                .p(px(14.))
                .rounded(px(8.))
                .bg(solid("--background-surface-high"))
                .border_1()
                .border_color(if item.enabled {
                    color("--background-brand")
                } else {
                    color("--border-subtle")
                })
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight(600.))
                                .text_color(color("--text-strong"))
                                .child(item.meta.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(color("--text-muted"))
                                .child(subtitle_text),
                        )
                        .when(!item.meta.description.is_empty(), |d| {
                            d.child(subtle(item.meta.description.clone()))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            small_btn(
                                SharedString::from(format!("theme-preview-{}", item.filename)),
                                "Preview",
                                ButtonKind::Secondary,
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let css = themes::local_theme_css(&fname_preview);
                                UI_STATE.with(|s| {
                                    s.borrow_mut().preview = Some(ThemePreviewModal {
                                        id: format!("local:{}", fname_preview),
                                        name: preview_name.clone(),
                                        author: preview_author.clone(),
                                        download_url: None,
                                        repo: None,
                                        preview_url: None,
                                        css,
                                        loading: false,
                                        error: None,
                                        is_local: true,
                                    });
                                });
                                cx.notify();
                            })),
                        )
                        .child(
                            small_btn(
                                SharedString::from(format!("theme-del-{}", item.filename)),
                                "Delete",
                                ButtonKind::Secondary,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                match themes::delete_local_theme(&fname_del) {
                                    Ok(()) => {
                                        this.show_success_toast(
                                            format!("Deleted {fname_del}"),
                                            cx,
                                        );
                                    }
                                    Err(err) => {
                                        this.put_app_toast(format!("Delete failed: {err}"), false, cx);
                                    }
                                }
                                cx.notify();
                            })),
                        )
                        .child(toggle),
                );
            list = list.child(card);
        }
        out.push(list.into_any_element());
        out
    }

    fn ensure_store_loaded(&self) {
        if themes::mark_store_loading() {
            let _ = self.requests.send(Request::PluginFetchBytes {
                key: STORE_FETCH_KEY.to_owned(),
                url: themes::BETTERDISCORD_STORE_URL.to_owned(),
            });
        }
        if themes::mark_github_loading(false) {
            let _ = self.requests.send(Request::PluginFetchBytes {
                key: GITHUB_FETCH_KEY.to_owned(),
                url: themes::GITHUB_STORE_URL.to_owned(),
            });
        }
    }

    fn themes_backdrop_controls_card(
        &self,
        cfg: &themes::ThemesConfig,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let custom_photo_name = cfg.custom_backdrop_path.as_deref().and_then(|p| {
            std::path::Path::new(p)
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        });
        let darken_pct = cfg.backdrop_darken_percent;
        let darken_label = match darken_pct {
            Some(p) => format!("{p}%"),
            None => "Auto".to_owned(),
        };
        let slider_ratio = f32::from(darken_pct.unwrap_or(55)) / 95.0;
        let track = UI_STATE.with(|s| s.borrow().darken_track.clone());
        let track_for_canvas = track.clone();

        let on_slider = move |position: gpui::Point<Pixels>, cx: &mut Context<Root>| {
            let rect = track.get();
            if rect.size.width <= px(0.) {
                return;
            }
            let ratio = ((position.x - rect.origin.x) / rect.size.width).clamp(0., 1.);
            let pct = (ratio * 95.0).round() as u8;
            themes::set_backdrop_darken_percent(Some(pct));
            cx.notify();
        };
        let on_move = on_slider.clone();

        let slider_el = div()
            .id("themes-darken-slider")
            .relative()
            .flex_1()
            .min_w(px(140.))
            .h(px(24.))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .top(px(10.))
                    .left_0()
                    .w_full()
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(color("--slider-track-background")),
            )
            .when(slider_ratio > 0., |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(10.))
                        .left_0()
                        .w(gpui::relative(slider_ratio))
                        .h(px(4.))
                        .rounded(px(2.))
                        .bg(color("--background-brand")),
                )
            })
            .child(
                canvas(
                    move |bounds, _, _| track_for_canvas.set(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .left(gpui::relative(slider_ratio))
                    .ml(px(-7.))
                    .top(px(5.))
                    .size(px(14.))
                    .rounded_full()
                    .border_1()
                    .border_color(color("--border-normal"))
                    .bg(rgba(0xffffffff)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, event: &MouseDownEvent, _, cx| on_slider(event.position, cx)),
            )
            .on_mouse_move(cx.listener(move |_, event: &MouseMoveEvent, _, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    on_move(event.position, cx);
                }
            }));

        let tf = cfg.backdrop_transform;
        let bg_preview = themes::backdrop_image(crate::ui::theme(), 320.0, 180.0).map(|(pic, bg, fit)| {
            let obj_fit = match fit {
                themes::BackdropFit::Cover | themes::BackdropFit::Stretch => gpui::ObjectFit::Fill,
                themes::BackdropFit::Contain => gpui::ObjectFit::Contain,
            };
            let fit_btn = |id: &'static str, label: &'static str, target: themes::BackdropFit| {
                let selected = tf.fit == target;
                let mut next_tf = tf;
                next_tf.fit = target;
                div()
                    .id(id)
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(if selected {
                        color("--background-brand")
                    } else {
                        color("--background-mod-subtle")
                    })
                    .text_size(px(12.))
                    .font_weight(FontWeight(600.))
                    .text_color(if selected {
                        color("--white")
                    } else {
                        color("--text-muted")
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        themes::set_backdrop_transform(next_tf);
                        cx.notify();
                    }))
                    .child(label)
            };

            let preview_frame = div()
                .relative()
                .w(px(320.))
                .h(px(180.))
                .flex_none()
                .rounded(px(8.))
                .overflow_hidden()
                .border_1()
                .border_color(color("--border-normal"))
                .bg(solid("--background-base-lowest"))
                .child(
                    img(pic)
                        .size_full()
                        .object_fit(obj_fit)
                        .opacity(bg.opacity),
                )
                .when_some(bg.shading, |d, shade| {
                    d.child(div().absolute().inset_0().bg(rgba(shade)))
                })
                .child(
                    // Translucent Gravecord window layout wireframe so the crop/stretch framing is obvious
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .child(
                            div()
                                .w(px(26.))
                                .h_full()
                                .bg(rgba(0x0000_0048))
                                .border_r_1()
                                .border_color(rgba(0xffff_ff22)),
                        )
                        .child(
                            div()
                                .w(px(76.))
                                .h_full()
                                .bg(rgba(0x0000_0055))
                                .border_r_1()
                                .border_color(rgba(0xffff_ff22)),
                        )
                        .child(div().flex_1().h_full().bg(rgba(0x0000_0036))),
                );

            let controls_col = div()
                .flex_1()
                .min_w(px(220.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(subtle("Fit:"))
                        .child(fit_btn("themes-fit-cover", "Cover", themes::BackdropFit::Cover))
                        .child(fit_btn("themes-fit-stretch", "Stretch", themes::BackdropFit::Stretch))
                        .child(fit_btn("themes-fit-contain", "Contain", themes::BackdropFit::Contain)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(subtle(format!("Rotate ({}°):", tf.rotation_deg)))
                        .child(
                            small_btn("themes-bg-rot-l", "-90°", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.rotation_deg = (tf.rotation_deg + 270) % 360;
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            small_btn("themes-bg-rot-r", "+90°", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.rotation_deg = (tf.rotation_deg + 90) % 360;
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(subtle(format!("Zoom ({}%):", tf.zoom_percent)))
                        .child(
                            small_btn("themes-bg-zoom-out", "-10%", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.zoom_percent = tf.zoom_percent.saturating_sub(10).max(100);
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            small_btn("themes-bg-zoom-in", "+10%", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.zoom_percent = tf.zoom_percent.saturating_add(10).min(250);
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.))
                        .child(subtle(format!("Move ({}, {}):", tf.offset_x, tf.offset_y)))
                        .child(
                            small_btn("themes-bg-left", "←", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.offset_x = tf.offset_x.saturating_sub(10).max(-50);
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            small_btn("themes-bg-up", "↑", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.offset_y = tf.offset_y.saturating_sub(10).max(-50);
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            small_btn("themes-bg-down", "↓", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.offset_y = tf.offset_y.saturating_add(10).min(50);
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            small_btn("themes-bg-right", "→", ButtonKind::Secondary).on_click(
                                cx.listener(move |_, _, _, cx| {
                                    let mut next = tf;
                                    next.offset_x = tf.offset_x.saturating_add(10).min(50);
                                    themes::set_backdrop_transform(next);
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            small_btn("themes-bg-reset", "Reset", ButtonKind::Secondary).on_click(
                                cx.listener(|_, _, _, cx| {
                                    themes::reset_backdrop_transform();
                                    cx.notify();
                                }),
                            ),
                        ),
                );

            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap(px(12.))
                .child(preview_frame)
                .child(controls_col)
                .into_any_element()
        });

        div()
            .p(px(14.))
            .rounded(px(8.))
            .bg(solid("--background-surface-high"))
            .border_1()
            .border_color(color("--border-subtle"))
            .flex()
            .flex_col()
            .gap(px(12.))
            .when_some(bg_preview, |d, pv| d.child(pv))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(color("--text-strong"))
                                    .child("Custom Wallpaper"),
                            )
                            .child(subtle(
                                custom_photo_name
                                    .as_ref()
                                    .map(|n| format!("Active photo: {n}"))
                                    .unwrap_or_else(|| {
                                        "Override any theme backdrop with your own local image."
                                            .to_owned()
                                    }),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                small_btn(
                                    "themes-choose-photo",
                                    "Choose Photo...",
                                    ButtonKind::Secondary,
                                )
                                .on_click(cx.listener(|_, _, _, cx| {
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
                                            let res = themes::set_custom_backdrop_from_file(&path);
                                            let _ = this.update(cx, |this, cx| {
                                                match res {
                                                    Ok(name) => this.show_success_toast(
                                                        format!("Wallpaper set: {name}"),
                                                        cx,
                                                    ),
                                                    Err(err) => this.put_app_toast(
                                                        format!("Wallpaper failed: {err}"),
                                                        false,
                                                        cx,
                                                    ),
                                                }
                                                cx.notify();
                                            });
                                        }
                                    })
                                    .detach();
                                })),
                            )
                            .when(custom_photo_name.is_some(), |d| {
                                d.child(
                                    small_btn("themes-clear-photo", "Clear", ButtonKind::Secondary)
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            themes::clear_custom_backdrop();
                                            cx.notify();
                                        })),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight(600.))
                            .text_color(color("--text-strong"))
                            .child(format!("Backdrop Darkening: {darken_label}")),
                    )
                    .child(slider_el)
                    .child(
                        small_btn("themes-darken-minus", "-5%", ButtonKind::Secondary).on_click(
                            cx.listener(move |_, _, _, cx| {
                                let next = darken_pct.unwrap_or(55).saturating_sub(5);
                                themes::set_backdrop_darken_percent(Some(next));
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        small_btn("themes-darken-plus", "+5%", ButtonKind::Secondary).on_click(
                            cx.listener(move |_, _, _, cx| {
                                let next = darken_pct.unwrap_or(55).saturating_add(5).min(95);
                                themes::set_backdrop_darken_percent(Some(next));
                                cx.notify();
                            }),
                        ),
                    )
                    .child(
                        small_btn("themes-darken-auto", "Auto", ButtonKind::Secondary).on_click(
                            cx.listener(|_, _, _, cx| {
                                themes::set_backdrop_darken_percent(None);
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn themes_preview_window(
        &self,
        preview: &ThemePreviewModal,
        cfg: &themes::ThemesConfig,
        base_theme: dc_tokens::Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let thumb_img = preview
            .preview_url
            .as_deref()
            .and_then(themes::thumbnail_image);
        if let Some(url) = preview.preview_url.as_deref()
            && themes::request_thumbnail_if_needed(url)
        {
            let _ = self.requests.send(Request::PluginFetchBytes {
                key: format!("{THUMB_FETCH_PREFIX}{url}"),
                url: url.to_owned(),
            });
        }

        let live_active = themes::is_live_preview_active();
        let preview_css = preview.css.clone();
        let install_slug = preview.id.clone();
        let install_url = preview.download_url.clone();
        let install_repo = preview.repo.clone();

        let compiled = preview
            .css
            .as_deref()
            .map(|css| themes::compile_preview(css, base_theme));

        let tok = |name: &str, fallback: u32| -> gpui::Rgba {
            compiled
                .as_ref()
                .and_then(|r| r.tokens.get(name).copied())
                .map(rgba)
                .unwrap_or_else(|| rgba(base_theme.get(name).unwrap_or(fallback)))
        };

        let bg_lowest = tok("--background-base-lowest", 0x1112_14ff);
        let bg_lower = tok("--background-base-lower", 0x1e1f_22ff);
        let bg_low = tok("--background-base-low", 0x2b2d_31ff);
        let bg_brand = tok("--background-brand", 0x5865_f2ff);
        let text_strong = tok("--text-strong", 0xf2f3_f5ff);
        let text_default = tok("--text-default", 0xdbde_e1ff);
        let text_muted = tok("--text-muted", 0x949b_a4ff);
        let input_bg = tok("--input-background-default", 0x383a_40ff);

        let scrim = cfg
            .backdrop_darken_percent
            .map(|p| {
                let a = ((p.min(95) as f32 / 100.0) * 255.0).round() as u32;
                rgba(a)
            })
            .or_else(|| compiled.as_ref().and_then(|r| r.background.shading).map(rgba));

        let mini_window = div()
            .relative()
            .w(px(360.))
            .h(px(206.))
            .rounded(px(8.))
            .overflow_hidden()
            .border_1()
            .border_color(color("--border-normal"))
            .bg(bg_lowest)
            .when_some(thumb_img.clone(), |d, pic| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .opacity(0.35)
                        .child(img(pic).size_full().object_fit(gpui::ObjectFit::Cover)),
                )
            })
            .when_some(scrim, |d, shade| {
                d.child(div().absolute().inset_0().bg(shade))
            })
            .child(
                div()
                    .relative()
                    .size_full()
                    .flex()
                    // Server rail
                    .child(
                        div()
                            .w(px(34.))
                            .h_full()
                            .bg(bg_lowest)
                            .py(px(8.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(6.))
                            .child(div().size(px(20.)).rounded(px(6.)).bg(bg_brand))
                            .child(div().size(px(20.)).rounded_full().bg(bg_low))
                            .child(div().size(px(20.)).rounded_full().bg(bg_low)),
                    )
                    // Channel list
                    .child(
                        div()
                            .w(px(96.))
                            .h_full()
                            .bg(bg_lower)
                            .p(px(8.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .font_weight(FontWeight(700.))
                                    .text_color(text_strong)
                                    .child("Gravecord"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .bg(bg_low)
                                    .text_size(px(10.))
                                    .text_color(text_strong)
                                    .child("# general"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .text_size(px(10.))
                                    .text_color(text_muted)
                                    .child("# themes"),
                            )
                            .child(
                                div()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .text_size(px(10.))
                                    .text_color(text_muted)
                                    .child("Voice Lounge"),
                            ),
                    )
                    // Chat pane
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .bg(bg_low)
                            .p(px(8.))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(6.))
                                            .child(div().size(px(16.)).rounded_full().bg(bg_brand))
                                            .child(
                                                div()
                                                    .text_size(px(10.))
                                                    .font_weight(FontWeight(600.))
                                                    .text_color(text_strong)
                                                    .child("User"),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(9.))
                                                    .text_color(text_muted)
                                                    .child("Today at 23:30"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(text_default)
                                            .child("Live preview of colors, contrast and backdrop."),
                                    )
                                    .child(
                                        div()
                                            .px(px(8.))
                                            .py(px(3.))
                                            .rounded(px(4.))
                                            .bg(bg_brand)
                                            .w(px(74.))
                                            .text_size(px(9.))
                                            .font_weight(FontWeight(600.))
                                            .text_color(rgba(0xffff_ffff))
                                            .child("Accent Button"),
                                    ),
                            )
                            .child(
                                div()
                                    .h(px(24.))
                                    .px(px(8.))
                                    .rounded(px(6.))
                                    .bg(input_bg)
                                    .flex()
                                    .items_center()
                                    .text_size(px(9.))
                                    .text_color(text_muted)
                                    .child("Message #general"),
                            ),
                    ),
            );

        let swatches = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .children(
                [
                    ("Base", bg_low),
                    ("Sidebar", bg_lower),
                    ("Frame", bg_lowest),
                    ("Accent", bg_brand),
                    ("Text", text_default),
                    ("Input", input_bg),
                ]
                .into_iter()
                .map(|(label, c)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            div()
                                .size(px(12.))
                                .rounded(px(3.))
                                .border_1()
                                .border_color(color("--border-subtle"))
                                .bg(c),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(color("--text-muted"))
                                .child(label),
                        )
                }),
            );

        let header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight(700.))
                            .text_color(color("--text-strong"))
                            .child(format!("Preview: {}", preview.name)),
                    )
                    .when(!preview.author.is_empty(), |d| {
                        d.child(subtle(format!("by {}", preview.author)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .when_some(preview_css, |d, css| {
                        d.child(
                            small_btn(
                                "themes-preview-try-live",
                                if live_active { "Stop Live" } else { "Try Live" },
                                if live_active {
                                    ButtonKind::Primary
                                } else {
                                    ButtonKind::Secondary
                                },
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if themes::is_live_preview_active() {
                                    themes::set_live_preview_css(None);
                                } else {
                                    themes::set_live_preview_css(Some(css.clone()));
                                }
                                cx.notify();
                            })),
                        )
                    })
                    .when(!preview.is_local, |d| {
                        d.child(
                            small_btn(
                                "themes-preview-install",
                                "Install & Enable",
                                ButtonKind::Primary,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(url) = &install_url {
                                    UI_STATE.with(|s| {
                                        s.borrow_mut().installing_ids.insert(install_slug.clone());
                                    });
                                    let _ = this.requests.send(Request::PluginFetchBytes {
                                        key: format!("{STORE_INSTALL_PREFIX}{install_slug}"),
                                        url: url.clone(),
                                    });
                                } else if let Some((repo, branch)) = &install_repo {
                                    let tree_id = format!("inst:{install_slug}");
                                    UI_STATE.with(|s| {
                                        let mut st = s.borrow_mut();
                                        st.installing_ids.insert(install_slug.clone());
                                        st.pending_github.insert(
                                            tree_id.clone(),
                                            PendingGithubTarget {
                                                repo: repo.clone(),
                                                branch: branch.clone(),
                                                install_slug: Some(install_slug.clone()),
                                                preview_id: None,
                                            },
                                        );
                                    });
                                    let _ = this.requests.send(Request::PluginFetchBytes {
                                        key: format!("{GH_TREE_PREFIX}{tree_id}"),
                                        url: format!(
                                            "https://api.github.com/repos/{repo}/git/trees/{branch}?recursive=1"
                                        ),
                                    });
                                }
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        small_btn("themes-preview-close", "Close", ButtonKind::Secondary)
                            .on_click(cx.listener(|_, _, _, cx| {
                                themes::set_live_preview_css(None);
                                UI_STATE.with(|s| s.borrow_mut().preview = None);
                                cx.notify();
                            })),
                    ),
            );

        let body = if preview.loading {
            subtle("Loading theme CSS for live preview...").into_any_element()
        } else if let Some(err) = &preview.error {
            subtle(format!("Preview unavailable: {err}")).into_any_element()
        } else {
            div()
                .flex()
                .flex_wrap()
                .gap(px(12.))
                .items_start()
                .when_some(thumb_img, |d, pic| {
                    d.child(
                        div()
                            .w(px(260.))
                            .h(px(156.))
                            .rounded(px(8.))
                            .overflow_hidden()
                            .border_1()
                            .border_color(color("--border-subtle"))
                            .child(img(pic).size_full().object_fit(gpui::ObjectFit::Cover)),
                    )
                })
                .child(mini_window)
                .into_any_element()
        };

        div()
            .p(px(14.))
            .rounded(px(8.))
            .bg(solid("--background-surface-high"))
            .border_1()
            .border_color(color("--background-brand"))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(header)
            .child(body)
            .child(swatches)
            .into_any_element()
    }

    fn themes_store_tab(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let search_ed = UI_STATE.with(|s| {
            let mut st = s.borrow_mut();
            if let Some(ed) = &st.store_search {
                return ed.clone();
            }
            let ed = cx.new(|cx| {
                let mut e = Editor::new(editor_style(), cx);
                e.set_single_line(true);
                e.set_spellcheck(false);
                e.set_placeholder(
                    "Search themes or paste https://github.com/owner/repo".to_owned(),
                );
                e
            });
            cx.subscribe(&ed, |_, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Edited) {
                    cx.notify();
                }
            })
            .detach();
            st.store_search = Some(ed.clone());
            ed
        });

        let raw_query = search_ed.read(cx).text().trim().to_owned();
        let query = raw_query.to_lowercase();
        let active_filter = UI_STATE.with(|s| s.borrow().store_filter);
        let (all_entries, loading, store_err) = themes::store_snapshot();
        let local_files: HashSet<String> = themes::local_themes_snapshot()
            .into_iter()
            .map(|t| t.filename.to_ascii_lowercase())
            .collect();
        let installing = UI_STATE.with(|s| s.borrow().installing_ids.clone());

        let filtered: Vec<StoreEntry> = all_entries
            .into_iter()
            .filter(|e| active_filter.matches(e.source))
            .filter(|e| {
                if query.is_empty() {
                    return true;
                }
                e.name.to_lowercase().contains(&query)
                    || e.author.to_lowercase().contains(&query)
                    || e.description.to_lowercase().contains(&query)
                    || e.tags.iter().any(|t| t.to_lowercase().contains(&query))
            })
            .take(40)
            .collect();

        let query_for_gh = raw_query.clone();
        let search_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(200.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .bg(solid("--input-background-default"))
                    .border_1()
                    .border_color(color("--border-subtle"))
                    .child(search_ed),
            )
            .child(
                small_btn("themes-gh-search", "Search GitHub", ButtonKind::Primary).on_click(
                    cx.listener(move |this, _, _, cx| {
                        UI_STATE.with(|s| s.borrow_mut().store_filter = StoreFilter::GitHub);
                        if themes::mark_github_loading(true) {
                            let _ = this.requests.send(Request::PluginFetchBytes {
                                key: GITHUB_FETCH_KEY.to_owned(),
                                url: themes::github_search_url(&query_for_gh),
                            });
                        }
                        cx.notify();
                    }),
                ),
            )
            .child(
                small_btn(
                    "themes-store-refresh",
                    if loading { "Loading..." } else { "Reload Store" },
                    ButtonKind::Secondary,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    let _ = this.requests.send(Request::PluginFetchBytes {
                        key: STORE_FETCH_KEY.to_owned(),
                        url: themes::BETTERDISCORD_STORE_URL.to_owned(),
                    });
                    if themes::mark_github_loading(true) {
                        let _ = this.requests.send(Request::PluginFetchBytes {
                            key: GITHUB_FETCH_KEY.to_owned(),
                            url: themes::GITHUB_STORE_URL.to_owned(),
                        });
                    }
                    cx.notify();
                })),
            );

        let filter_row = div()
            .flex()
            .flex_wrap()
            .gap(px(6.))
            .children(StoreFilter::ALL.iter().copied().map(|flt| {
                let selected = flt == active_filter;
                div()
                    .id(SharedString::from(format!("themes-filter-{flt:?}")))
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .bg(if selected {
                        color("--background-brand")
                    } else {
                        color("--background-mod-subtle")
                    })
                    .text_size(px(12.))
                    .font_weight(FontWeight(600.))
                    .text_color(if selected {
                        color("--white")
                    } else {
                        color("--text-muted")
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        UI_STATE.with(|s| s.borrow_mut().store_filter = flt);
                        cx.notify();
                    }))
                    .child(flt.label())
            }));

        let mut out = vec![
            subtle(
                "One-click install from BetterDiscord v3 (110+ themes) & GitHub (topic:betterdiscord-theme), with thumbnails & live preview.",
            )
            .into_any_element(),
            search_row.into_any_element(),
            filter_row.into_any_element(),
        ];

        if let Some((owner, repo_name)) = themes::parse_github_repo_url(&raw_query) {
            let full = format!("{owner}/{repo_name}");
            let slug = format!("gh-{owner}-{repo_name}").to_ascii_lowercase();
            let repo_for_btn = full.clone();
            out.push(
                div()
                    .p(px(12.))
                    .rounded(px(8.))
                    .bg(solid("--background-surface-high"))
                    .border_1()
                    .border_color(color("--background-brand"))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(FontWeight(600.))
                                    .text_color(color("--text-strong"))
                                    .child(format!("GitHub Repo: {full}")),
                            )
                            .child(subtle("Automatically find and install .theme.css from this repository")),
                    )
                    .child(
                        small_btn("themes-install-direct-gh", "Install Repo Theme", ButtonKind::Primary)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let tree_id = format!("direct:{slug}");
                                UI_STATE.with(|s| {
                                    let mut st = s.borrow_mut();
                                    st.installing_ids.insert(slug.clone());
                                    st.pending_github.insert(
                                        tree_id.clone(),
                                        PendingGithubTarget {
                                            repo: repo_for_btn.clone(),
                                            branch: "HEAD".to_owned(),
                                            install_slug: Some(slug.clone()),
                                            preview_id: None,
                                        },
                                    );
                                });
                                let _ = this.requests.send(Request::PluginFetchBytes {
                                    key: format!("{GH_TREE_PREFIX}{tree_id}"),
                                    url: format!(
                                        "https://api.github.com/repos/{repo_for_btn}/git/trees/HEAD?recursive=1"
                                    ),
                                });
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }

        if let Some(err) = store_err {
            out.push(
                div()
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(6.))
                    .bg(color("--background-feedback-mod-warning"))
                    .text_size(px(13.))
                    .text_color(color("--text-default"))
                    .child(format!("Store notice: {err} (Curated catalog is still ready below.)"))
                    .into_any_element(),
            );
        }

        let mut grid = div().flex().flex_col().gap(px(10.));
        for entry in filtered {
            let slug = entry.id.clone();
            let dl_url = entry.download_url.clone();
            let repo = entry.repo.clone();
            let branch = entry.default_branch.clone().unwrap_or_else(|| "main".to_owned());
            let preview_url = entry.preview_url.clone();
            let entry_name = entry.name.clone();
            let entry_author = entry.author.clone();
            let expected_file = format!("{}.theme.css", slug.to_ascii_lowercase());
            let is_installed = local_files.contains(&expected_file);
            let is_installing = installing.contains(&slug);

            let thumb = preview_url
                .as_deref()
                .and_then(themes::thumbnail_image);
            if let Some(url) = preview_url.as_deref()
                && themes::request_thumbnail_if_needed(url)
            {
                let _ = self.requests.send(Request::PluginFetchBytes {
                    key: format!("{THUMB_FETCH_PREFIX}{url}"),
                    url: url.to_owned(),
                });
            }

            let btn_label = if is_installing {
                "Installing..."
            } else if is_installed {
                "Reinstall"
            } else {
                "Install & Enable"
            };
            let btn_kind = if is_installed {
                ButtonKind::Secondary
            } else {
                ButtonKind::Primary
            };

            let mut meta_line = format!("by {}", entry.author);
            if !entry.version.is_empty() {
                meta_line.push_str(&format!(" · v{}", entry.version));
            }
            if entry.downloads > 0 {
                meta_line.push_str(&format!(" · {} downloads", entry.downloads));
            }
            if entry.stars > 0 {
                meta_line.push_str(&format!(" · {} stars", entry.stars));
            }

            let mut tags_row = div().flex().flex_wrap().gap(px(4.));
            let badge = match entry.source {
                StoreSource::Curated => Some(("Verified", true)),
                StoreSource::BetterDiscord => Some(("BD v3", false)),
                StoreSource::GitHub => Some(("GitHub", false)),
            };
            if let Some((b_label, b_accent)) = badge {
                tags_row = tags_row.child(tag_chip(b_label, b_accent));
            }
            for t in &entry.tags {
                tags_row = tags_row.child(tag_chip(t.clone(), false));
            }

            let slug_preview = slug.clone();
            let dl_preview = dl_url.clone();
            let repo_preview = repo.clone();
            let branch_preview = branch.clone();
            let preview_url_modal = preview_url.clone();

            let slug_install = slug.clone();
            let dl_install = dl_url.clone();
            let repo_install = repo.clone();
            let branch_install = branch.clone();

            let thumb_box = div()
                .w(px(124.))
                .h(px(74.))
                .flex_none()
                .rounded(px(6.))
                .overflow_hidden()
                .border_1()
                .border_color(color("--border-subtle"))
                .bg(solid("--background-base-lowest"))
                .flex()
                .items_center()
                .justify_center()
                .map(|d| match thumb {
                    Some(pic) => d.child(img(pic).size_full().object_fit(gpui::ObjectFit::Cover)),
                    None => d.child(
                        div()
                            .text_size(px(11.))
                            .text_color(color("--text-muted"))
                            .child("Preview"),
                    ),
                });

            let card = div()
                .p(px(12.))
                .rounded(px(8.))
                .bg(solid("--background-surface-high"))
                .border_1()
                .border_color(color("--border-subtle"))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.))
                .child(thumb_box)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .text_size(px(15.))
                                        .font_weight(FontWeight(600.))
                                        .text_color(color("--text-strong"))
                                        .child(entry.name.clone()),
                                )
                                .child(tags_row),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(color("--text-muted"))
                                .child(meta_line),
                        )
                        .when(!entry.description.is_empty(), |d| {
                            d.child(subtle(entry.description.clone()))
                        }),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .items_end()
                        .child(
                            small_btn(
                                SharedString::from(format!("theme-store-preview-{}", entry.id)),
                                "Preview",
                                ButtonKind::Secondary,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                UI_STATE.with(|s| {
                                    s.borrow_mut().preview = Some(ThemePreviewModal {
                                        id: slug_preview.clone(),
                                        name: entry_name.clone(),
                                        author: entry_author.clone(),
                                        download_url: (!dl_preview.is_empty())
                                            .then(|| dl_preview.clone()),
                                        repo: repo_preview
                                            .as_ref()
                                            .map(|r| (r.clone(), branch_preview.clone())),
                                        preview_url: preview_url_modal.clone(),
                                        css: None,
                                        loading: true,
                                        error: None,
                                        is_local: false,
                                    });
                                });
                                if !dl_preview.is_empty() {
                                    let _ = this.requests.send(Request::PluginFetchBytes {
                                        key: format!("{PREVIEW_FETCH_PREFIX}{slug_preview}"),
                                        url: dl_preview.clone(),
                                    });
                                } else if let Some(r) = &repo_preview {
                                    let tree_id = format!("prev:{slug_preview}");
                                    UI_STATE.with(|s| {
                                        s.borrow_mut().pending_github.insert(
                                            tree_id.clone(),
                                            PendingGithubTarget {
                                                repo: r.clone(),
                                                branch: branch_preview.clone(),
                                                install_slug: None,
                                                preview_id: Some(slug_preview.clone()),
                                            },
                                        );
                                    });
                                    let _ = this.requests.send(Request::PluginFetchBytes {
                                        key: format!("{GH_TREE_PREFIX}{tree_id}"),
                                        url: format!(
                                            "https://api.github.com/repos/{r}/git/trees/{branch_preview}?recursive=1"
                                        ),
                                    });
                                }
                                cx.notify();
                            })),
                        )
                        .child(
                            small_btn(
                                SharedString::from(format!("theme-store-install-{}", entry.id)),
                                btn_label,
                                btn_kind,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let already = UI_STATE.with(|s| {
                                    !s.borrow_mut().installing_ids.insert(slug_install.clone())
                                });
                                if already {
                                    return;
                                }
                                if !dl_install.is_empty() {
                                    let _ = this.requests.send(Request::PluginFetchBytes {
                                        key: format!("{STORE_INSTALL_PREFIX}{slug_install}"),
                                        url: dl_install.clone(),
                                    });
                                } else if let Some(r) = &repo_install {
                                    let tree_id = format!("inst:{slug_install}");
                                    UI_STATE.with(|s| {
                                        s.borrow_mut().pending_github.insert(
                                            tree_id.clone(),
                                            PendingGithubTarget {
                                                repo: r.clone(),
                                                branch: branch_install.clone(),
                                                install_slug: Some(slug_install.clone()),
                                                preview_id: None,
                                            },
                                        );
                                    });
                                    let _ = this.requests.send(Request::PluginFetchBytes {
                                        key: format!("{GH_TREE_PREFIX}{tree_id}"),
                                        url: format!(
                                            "https://api.github.com/repos/{r}/git/trees/{branch_install}?recursive=1"
                                        ),
                                    });
                                }
                                cx.notify();
                            })),
                        ),
                );
            grid = grid.child(card);
        }
        out.push(grid.into_any_element());
        out
    }

    fn themes_online_tab(
        &mut self,
        cfg: &themes::ThemesConfig,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let initial = cfg.online_urls.join("\n");
        let ed = UI_STATE.with(|s| {
            let mut st = s.borrow_mut();
            if let Some(ed) = &st.online_editor {
                return ed.clone();
            }
            let ed = cx.new(|cx| {
                let mut e = Editor::new(editor_style(), cx);
                e.set_single_line(false);
                e.set_enter_inserts_newline(true);
                e.set_spellcheck(false);
                e.set_placeholder(
                    "Paste HTTPS theme URLs (one per line), e.g.\nhttps://catppuccin.github.io/discord/dist/catppuccin-mocha.theme.css".to_owned(),
                );
                e.set_text(&initial);
                e
            });
            st.online_editor = Some(ed.clone());
            ed
        });
        let ed_apply = ed.clone();
        let ed_clear = ed.clone();

        let actions = div()
            .flex()
            .gap(px(8.))
            .child(
                small_btn("themes-online-apply", "Apply Online Themes", ButtonKind::Primary)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let text = ed_apply.read(cx).text().to_owned();
                        themes::set_online_urls_text(&text);
                        this.show_success_toast("Saved online theme links".to_owned(), cx);
                        cx.notify();
                    })),
            )
            .child(
                small_btn("themes-online-refresh", "Refresh Cache", ButtonKind::Secondary)
                    .on_click(cx.listener(|this, _, _, cx| {
                        themes::refresh_remote_cache();
                        this.show_success_toast("Re-downloading online themes...".to_owned(), cx);
                        cx.notify();
                    })),
            )
            .child(
                small_btn("themes-online-clear", "Clear All", ButtonKind::Secondary).on_click(
                    cx.listener(move |_, _, _, cx| {
                        ed_clear.update(cx, |e, _| e.set_text(""));
                        themes::set_online_urls_text("");
                        cx.notify();
                    }),
                ),
            );

        vec![
            subtle(
                "Paste raw HTTPS links to Vencord or BetterDiscord .theme.css files (one per line). Links are fetched without Discord headers/cookies and cached locally.",
            )
            .into_any_element(),
            div()
                .p(px(10.))
                .min_h(px(140.))
                .rounded(px(8.))
                .bg(solid("--input-background-default"))
                .border_1()
                .border_color(color("--border-subtle"))
                .font_family(MONO)
                .child(ed)
                .into_any_element(),
            actions.into_any_element(),
        ]
    }

    fn themes_quick_css_tab(
        &mut self,
        cfg: &themes::ThemesConfig,
        _diag: &dc_themes::ThemeDiagnostics,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let initial = cfg.quick_css.clone();
        let ed = UI_STATE.with(|s| {
            let mut st = s.borrow_mut();
            if let Some(ed) = &st.quick_css_editor {
                return ed.clone();
            }
            let ed = cx.new(|cx| {
                let mut e = Editor::new(editor_style(), cx);
                e.set_single_line(false);
                e.set_enter_inserts_newline(true);
                e.set_spellcheck(false);
                e.set_reports_all_edits(true);
                e.set_placeholder(
                    "/* Live QuickCSS (overrides active themes) */\n:root {\n  --background-base-low: #1e1e2e;\n  --background-base-lower: #181825;\n  --background-base-lowest: #11111b;\n  --brand-500: #cba6f7;\n  --text-default: #cdd6f4;\n}".to_owned(),
                );
                e.set_text(&initial);
                e
            });
            cx.subscribe(&ed, |_, entity, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::Edited) {
                    let css = entity.read(cx).text().to_owned();
                    themes::set_quick_css(css);
                    cx.notify();
                }
            })
            .detach();
            st.quick_css_editor = Some(ed.clone());
            ed
        });
        let ed_clear = ed.clone();

        let toggle = render::plain_switch(
            "themes-quickcss-switch".into(),
            cfg.quick_css_enabled,
            |_, on| {
                themes::set_quick_css_enabled(on);
            },
            cx,
        )
        .into_any_element();

        let header_row = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(15.))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-strong"))
                    .child("Enable QuickCSS (live apply as you type)"),
            )
            .child(toggle);

        let actions = div()
            .flex()
            .gap(px(8.))
            .child(
                small_btn("themes-quickcss-clear", "Clear QuickCSS", ButtonKind::Secondary)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        ed_clear.update(cx, |e, _| e.set_text(""));
                        themes::set_quick_css(String::new());
                        cx.notify();
                    })),
            );

        vec![
            header_row.into_any_element(),
            div()
                .p(px(10.))
                .min_h(px(220.))
                .rounded(px(8.))
                .bg(solid("--input-background-default"))
                .border_1()
                .border_color(color("--border-subtle"))
                .font_family(MONO)
                .child(ed)
                .into_any_element(),
            actions.into_any_element(),
        ]
    }

    fn themes_diagnostics_card(
        &self,
        base_theme: dc_tokens::Theme,
        diag: &dc_themes::ThemeDiagnostics,
    ) -> AnyElement {
        let ui_font = themes::active_ui_font(base_theme).unwrap_or_else(|| "Default (gg sans)".to_owned());
        let code_font = themes::active_code_font(base_theme).unwrap_or_else(|| "Default (gg mono)".to_owned());
        let bg_label = match themes::active_background(base_theme) {
            Some(bg) if bg.image_url.is_some() => {
                if bg.blur_px > 0.5 {
                    format!("Wallpaper image (blur {:.0}px)", bg.blur_px)
                } else {
                    "Wallpaper image".to_owned()
                }
            }
            Some(bg) if bg.gradient.is_some() => "CSS linear-gradient".to_owned(),
            _ => "None".to_owned(),
        };

        let summary = format!(
            "{} color tokens applied · {} custom vars · {} @import(s) · {} @font-face(s)",
            diag.resolved_tokens,
            diag.custom_vars_count,
            diag.import_urls.len(),
            diag.font_faces_count,
        );

        let mut card = div()
            .p(px(14.))
            .rounded(px(8.))
            .bg(solid("--background-surface-high"))
            .border_1()
            .border_color(color("--border-subtle"))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(14.))
                    .font_weight(FontWeight(600.))
                    .text_color(color("--text-strong"))
                    .child("Active Theme Engine Status"),
            )
            .child(subtle(summary))
            .child(subtle(format!(
                "UI font: {ui_font} · Code font: {code_font} · Backdrop: {bg_label}"
            )));

        if diag.unsupported_rules > 0 {
            let sample_preview = if diag.unsupported_samples.is_empty() {
                String::new()
            } else {
                format!(
                    " (e.g. {})",
                    diag.unsupported_samples
                        .iter()
                        .take(3)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            card = card.child(subtle(format!(
                "{} Chromium-DOM structural CSS rules skipped (not applicable to native GPUI){sample_preview}",
                diag.unsupported_rules
            )));
        }

        card.into_any_element()
    }
}

fn decode_b64_field(body: &Value) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let b64 = body["b64"].as_str()?;
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}
