//! BetterDiscord / Vencord CSS theme translator, `@import` & wallpaper fetcher, QuickCSS support,
//! and runtime colour/backdrop overlay for Gravecord (`dc_tokens`).

use gpui::{Image, ImageFormat, Rgba};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

const STORAGE_KEY: &str = "css_theme";
const MAX_IMPORT_FILES: usize = 8;
const MAX_CSS_BYTES: usize = 512 * 1024;
const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_RESOLVED: usize = 4096;
const MAX_SUBSTITUTIONS: u32 = 2000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeMeta {
    pub name: Option<String>,
    pub author: Option<String>,
    pub version: Option<String>,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedTheme {
    pub enabled: bool,
    pub source: String,
    pub raw_css: String,
    pub cached_imports_css: String,
    pub quick_css: String,
    pub imports_loaded: usize,
}

#[derive(Clone, Debug)]
pub struct MappedSlot {
    pub slot: &'static str,
    pub label: &'static str,
    pub variable: String,
    pub color: [u8; 4],
}

#[derive(Clone, Debug, Default)]
pub struct TranslationReport {
    pub meta: ThemeMeta,
    pub mapped: Vec<MappedSlot>,
    pub direct_overrides: usize,
    pub total_overrides: usize,
    pub variables_found: usize,
    pub imports_loaded: usize,
    pub backdrop_url: Option<String>,
    pub backdrop_loaded: bool,
    pub backdrop_shading: Option<[u8; 4]>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LoadedThemeBundle {
    pub source: String,
    pub raw_css: String,
    pub imports_css: String,
    pub imports_loaded: usize,
    pub backdrop_url: Option<String>,
    pub backdrop_image: Option<Arc<Image>>,
}

/// `(slot_id, human_label, css_var_candidates, target_dc_tokens)`
pub const SLOTS: &[(&str, &str, &[&str], &[&str])] = &[
    (
        "bg_primary",
        "Chat background",
        &[
            "--background-primary",
            "--background-base-lower",
            "--bg-base-primary",
            "--chat-background-default",
            "--background-shading",
        ],
        &[
            "--chat-background-default",
            "--chat-background",
            "--background-base-low",
        ],
    ),
    (
        "bg_secondary",
        "Channel list",
        &[
            "--background-secondary",
            "--background-base-lowest",
            "--bg-base-secondary",
            "--card-shading",
        ],
        &[
            "--channel-background-default",
            "--background-base-lower",
            "--card-background-default",
            "--panel-bg",
        ],
    ),
    (
        "bg_secondary_alt",
        "User panel",
        &["--background-secondary-alt", "--bg-base-tertiary", "--card-shading"],
        &["--background-secondary-alt"],
    ),
    (
        "bg_tertiary",
        "App frame & server rail",
        &[
            "--background-tertiary",
            "--app-frame-background",
            "--bg-base-tertiary",
            "--background-shading",
        ],
        &["--background-base-lowest", "--app-frame-background"],
    ),
    (
        "bg_floating",
        "Menus & popups",
        &[
            "--background-floating",
            "--background-surface-high",
            "--bg-surface-overlay",
            "--popout-shading",
            "--modal-shading",
        ],
        &[
            "--background-surface-high",
            "--background-surface-higher",
            "--background-surface-highest",
            "--modal-background",
            "--modal-footer-background",
            "--bg-surface-raised",
        ],
    ),
    (
        "bg_hover",
        "Hovered item",
        &["--background-modifier-hover", "--bg-mod-faint", "--background-mod-muted"],
        &["--background-mod-muted", "--background-mod-subtle"],
    ),
    (
        "bg_selected",
        "Selected item",
        &[
            "--background-modifier-selected",
            "--bg-mod-strong",
            "--background-mod-strong",
            "--channel-selected-bg",
        ],
        &[
            "--background-mod-strong",
            "--background-mod-normal",
            "--interactive-accent-background-selected",
        ],
    ),
    (
        "input_bg",
        "Message box",
        &[
            "--channeltextarea-background",
            "--input-background",
            "--input-background-default",
            "--input-shading",
        ],
        &["--channeltextarea-background", "--input-background-default"],
    ),
    (
        "text_normal",
        "Text",
        &["--text-normal", "--text-default", "--normal-text"],
        &["--text-default", "--input-text-default"],
    ),
    (
        "text_muted",
        "Muted text",
        &["--text-muted", "--muted-text", "--chat-text-muted"],
        &[
            "--text-muted",
            "--chat-text-muted",
            "--input-placeholder-text-default",
        ],
    ),
    (
        "header_primary",
        "Headings",
        &["--header-primary", "--text-strong", "--normal-text"],
        &["--text-strong"],
    ),
    (
        "header_secondary",
        "Subheadings",
        &["--header-secondary", "--text-subtle", "--muted-text"],
        &["--text-subtle"],
    ),
    (
        "interactive_normal",
        "Channel names",
        &[
            "--interactive-normal",
            "--interactive-text-default",
            "--interactive-icon-default",
            "--channel-normal",
            "--channels-default",
        ],
        &[
            "--interactive-text-default",
            "--interactive-icon-default",
            "--channels-default",
            "--icon-default",
        ],
    ),
    (
        "interactive_hover",
        "Hovered channel",
        &[
            "--interactive-hover",
            "--interactive-text-hover",
            "--interactive-icon-hover",
            "--channel-hover",
        ],
        &["--interactive-text-hover", "--interactive-icon-hover"],
    ),
    (
        "interactive_active",
        "Selected channel",
        &[
            "--interactive-active",
            "--interactive-text-active",
            "--interactive-icon-active",
            "--channel-selected",
        ],
        &["--interactive-text-active", "--interactive-icon-active"],
    ),
    (
        "interactive_muted",
        "Muted channel",
        &["--interactive-muted", "--channel-muted"],
        &["--interactive-muted"],
    ),
    (
        "text_link",
        "Links",
        &["--text-link", "--icon-link"],
        &["--text-link", "--icon-link"],
    ),
    (
        "accent",
        "Accent",
        &[
            "--brand-experiment",
            "--brand-500",
            "--main-color",
            "--bg-brand",
            "--brand-experiment-500",
            "--control-primary-background-default",
        ],
        &[
            "--brand-500",
            "--background-brand",
            "--control-primary-background-default",
            "--text-brand",
            "--icon-brand",
            "--border-focus",
            "--input-border-active",
        ],
    ),
    (
        "accent_hover",
        "Accent hover",
        &["--hover-color", "--brand-560", "--control-primary-background-hover"],
        &["--control-primary-background-hover", "--brand-560"],
    ),
    (
        "danger",
        "Danger",
        &["--status-danger", "--danger-color", "--text-danger", "--red-400"],
        &[
            "--status-danger",
            "--text-feedback-critical",
            "--border-feedback-critical",
            "--icon-feedback-critical",
        ],
    ),
    (
        "online",
        "Online status",
        &["--online-color", "--success-color", "--status-positive", "--status-online"],
        &[
            "--status-positive",
            "--status-online",
            "--icon-status-online",
            "--text-status-online",
        ],
    ),
    (
        "idle",
        "Idle status",
        &["--idle-color", "--status-warning", "--icon-status-idle"],
        &[
            "--status-warning",
            "--icon-status-idle",
            "--text-status-idle",
        ],
    ),
    (
        "dnd",
        "Do Not Disturb",
        &["--dnd-color", "--icon-status-dnd", "--text-status-dnd"],
        &["--icon-status-dnd", "--text-status-dnd"],
    ),
    (
        "offline",
        "Offline status",
        &["--offline-color", "--icon-status-offline", "--text-status-offline"],
        &["--icon-status-offline", "--text-status-offline"],
    ),
];

#[derive(Default)]
struct RuntimeState {
    persisted: PersistedTheme,
    theme_mode: Option<dc_tokens::Theme>,
    overrides: HashMap<String, Rgba>,
    report: Option<TranslationReport>,
    backdrop: Option<Arc<Image>>,
    backdrop_shading: Option<Rgba>,
}

static STATE: OnceLock<RwLock<RuntimeState>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(1);

fn state_lock() -> &'static RwLock<RuntimeState> {
    STATE.get_or_init(|| RwLock::new(RuntimeState::default()))
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn persisted() -> PersistedTheme {
    state_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .persisted
        .clone()
}

pub fn current_report() -> Option<TranslationReport> {
    state_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .report
        .clone()
}

pub fn has_backdrop() -> bool {
    state_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .backdrop
        .is_some()
}

pub fn backdrop_image() -> Option<Arc<Image>> {
    state_lock()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .backdrop
        .clone()
}

pub fn backdrop_shading(active_theme: dc_tokens::Theme) -> Option<Rgba> {
    {
        let guard = state_lock().read().unwrap_or_else(|e| e.into_inner());
        if guard.theme_mode == Some(active_theme) {
            return guard.backdrop_shading;
        }
        if !guard.persisted.enabled && guard.persisted.quick_css.trim().is_empty() {
            return None;
        }
    }
    let mut guard = state_lock().write().unwrap_or_else(|e| e.into_inner());
    if guard.theme_mode != Some(active_theme) {
        recompute_locked(&mut guard, active_theme);
    }
    guard.backdrop_shading
}

pub fn overlay(name: &str, active_theme: dc_tokens::Theme) -> Option<Rgba> {
    {
        let guard = state_lock().read().unwrap_or_else(|e| e.into_inner());
        if guard.theme_mode == Some(active_theme) {
            return guard.overrides.get(name).copied();
        }
        if !guard.persisted.enabled && guard.persisted.quick_css.trim().is_empty() {
            return None;
        }
    }
    let mut guard = state_lock().write().unwrap_or_else(|e| e.into_inner());
    if guard.theme_mode != Some(active_theme) {
        recompute_locked(&mut guard, active_theme);
    }
    guard.overrides.get(name).copied()
}

pub fn load_and_apply() {
    let loaded = crate::storage::get(STORAGE_KEY)
        .and_then(|v| serde_json::from_value::<PersistedTheme>(v).ok())
        .unwrap_or_default();
    let has_content = loaded.enabled || !loaded.quick_css.trim().is_empty();
    let mut guard = state_lock().write().unwrap_or_else(|e| e.into_inner());
    guard.persisted = loaded;
    if has_content {
        recompute_locked(&mut guard, dc_tokens::Theme::Darker);
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

fn persist_locked(persisted: &PersistedTheme) {
    if crate::storage::settings_writes_blocked() {
        return;
    }
    if let Ok(value) = serde_json::to_value(persisted) {
        crate::storage::set(STORAGE_KEY, value);
        crate::storage::flush();
    }
}

pub fn install_loaded(bundle: LoadedThemeBundle, quick_css: String) -> TranslationReport {
    let mut guard = state_lock().write().unwrap_or_else(|e| e.into_inner());
    guard.persisted = PersistedTheme {
        enabled: true,
        source: bundle.source,
        raw_css: bundle.raw_css,
        cached_imports_css: bundle.imports_css,
        quick_css,
        imports_loaded: bundle.imports_loaded,
    };
    guard.backdrop = bundle.backdrop_image;
    let active = guard.theme_mode.unwrap_or(dc_tokens::Theme::Darker);
    recompute_locked(&mut guard, active);
    persist_locked(&guard.persisted);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    guard.report.clone().unwrap_or_default()
}

pub fn apply_quick_css(quick_css: String) -> Option<TranslationReport> {
    let mut guard = state_lock().write().unwrap_or_else(|e| e.into_inner());
    guard.persisted.quick_css = quick_css;
    let active = guard.theme_mode.unwrap_or(dc_tokens::Theme::Darker);
    recompute_locked(&mut guard, active);
    persist_locked(&guard.persisted);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    guard.report.clone()
}

pub fn reset() {
    let mut guard = state_lock().write().unwrap_or_else(|e| e.into_inner());
    guard.persisted = PersistedTheme::default();
    guard.overrides.clear();
    guard.report = None;
    guard.backdrop = None;
    guard.backdrop_shading = None;
    guard.theme_mode = None;
    persist_locked(&guard.persisted);
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

fn recompute_locked(guard: &mut RuntimeState, active_theme: dc_tokens::Theme) {
    guard.theme_mode = Some(active_theme);
    guard.overrides.clear();
    guard.backdrop_shading = None;

    let has_theme = guard.persisted.enabled && !guard.persisted.raw_css.trim().is_empty();
    let has_quick = !guard.persisted.quick_css.trim().is_empty();
    if !has_theme && !has_quick {
        guard.report = None;
        return;
    }

    let mut combined = String::new();
    if has_theme {
        if !guard.persisted.cached_imports_css.is_empty() {
            combined.push_str(&guard.persisted.cached_imports_css);
            combined.push('\n');
        }
        combined.push_str(&guard.persisted.raw_css);
        combined.push('\n');
    }
    if has_quick {
        combined.push_str(&guard.persisted.quick_css);
    }

    let (overrides, mut report) = translate_for_theme(&combined, active_theme);
    report.imports_loaded = guard.persisted.imports_loaded;
    report.backdrop_loaded = guard.backdrop.is_some();
    if has_theme {
        report.meta = parse_metadata(&guard.persisted.raw_css);
    }
    guard.backdrop_shading = report.backdrop_shading.map(rgba_to_gpui).or_else(|| {
        guard
            .backdrop
            .as_ref()
            .and_then(|_| compute_backdrop_shading(&HashMap::new(), active_theme, true))
            .map(rgba_to_gpui)
    });
    guard.overrides = overrides;
    guard.report = Some(report);
}

fn rgba_to_gpui(c: [u8; 4]) -> Rgba {
    gpui::rgba(
        (u32::from(c[0]) << 24)
            | (u32::from(c[1]) << 16)
            | (u32::from(c[2]) << 8)
            | u32::from(c[3]),
    )
}

pub fn translate_for_theme(
    css: &str,
    active_theme: dc_tokens::Theme,
) -> (HashMap<String, Rgba>, TranslationReport) {
    let meta = parse_metadata(css);
    let clean = strip_comments(css);
    let vars = collect_vars(&clean, active_theme);
    let mut overrides: HashMap<String, Rgba> = HashMap::new();
    let mut warnings = Vec::new();
    let mut direct_overrides = 0usize;

    // Tier 1: Direct 1:1 token overrides for any CSS custom property matching `dc_tokens`.
    let mut direct_names: Vec<&String> = vars.keys().collect();
    direct_names.sort();
    for var_name in direct_names {
        if !active_theme.has(var_name) {
            continue;
        }
        let raw = &vars[var_name];
        let resolved = resolve(raw, &vars, 0);
        if let Some(c) = parse_color(&resolved) {
            overrides.insert(var_name.clone(), rgba_to_gpui(c));
            direct_overrides += 1;
        }
    }

    let backdrop_url = extract_backdrop_url(&vars);
    let backdrop_shading = compute_backdrop_shading(&vars, active_theme, backdrop_url.is_some());
    let card_shading = vars
        .get("--card-shading")
        .and_then(|raw| parse_color(&resolve(raw, &vars, 0)));

    // Tier 2: Semantic / BetterDiscord / Vencord / ClearVision V7 slot mapping.
    let mut mapped = Vec::new();
    for (slot, label, candidates, targets) in SLOTS {
        for candidate in *candidates {
            let Some(raw) = vars.get(*candidate) else {
                continue;
            };
            let resolved = resolve(raw, &vars, 0);
            match parse_color(&resolved) {
                Some(c) => {
                    if backdrop_url.is_some() && *candidate == "--background-shading" {
                        if *slot == "bg_primary" {
                            for target in ["--chat-background-default", "--chat-background"] {
                                if active_theme.has(target) {
                                    overrides.entry(target.to_owned()).or_insert(gpui::rgba(0));
                                }
                            }
                            if active_theme.has("--background-base-low") {
                                let panel_tint = card_shading.unwrap_or_else(|| {
                                    if active_theme == dc_tokens::Theme::Light {
                                        [255, 255, 255, 77]
                                    } else {
                                        [0, 0, 0, 77]
                                    }
                                });
                                overrides
                                    .entry("--background-base-low".to_owned())
                                    .or_insert_with(|| rgba_to_gpui(panel_tint));
                            }
                        } else if *slot == "bg_tertiary"
                            && let Some(card) = card_shading
                        {
                            let gpui_card = rgba_to_gpui(card);
                            for target in *targets {
                                if active_theme.has(target) {
                                    overrides.entry((*target).to_owned()).or_insert(gpui_card);
                                }
                            }
                        }
                    } else {
                        let gpui_color = rgba_to_gpui(c);
                        for target in *targets {
                            if active_theme.has(target) {
                                overrides.entry((*target).to_owned()).or_insert(gpui_color);
                            }
                        }
                    }
                    mapped.push(MappedSlot {
                        slot,
                        label,
                        variable: (*candidate).to_owned(),
                        color: c,
                    });
                    break;
                }
                None => {
                    warnings.push(format!("{candidate}: couldn't parse \"{}\"", raw.trim()));
                }
            }
        }
    }

    let total_overrides = overrides.len();
    let report = TranslationReport {
        meta,
        mapped,
        direct_overrides,
        total_overrides,
        variables_found: vars.len(),
        imports_loaded: 0,
        backdrop_url,
        backdrop_loaded: false,
        backdrop_shading,
        warnings,
    };
    (overrides, report)
}

fn parse_unit_ratio(raw: &str) -> Option<f64> {
    let s = eval_calcs(raw.trim()).to_ascii_lowercase();
    let s = s.trim();
    if let Some(pct) = s.strip_suffix('%') {
        Some((pct.trim().parse::<f64>().ok()? / 100.0).clamp(0.0, 1.0))
    } else {
        Some(s.parse::<f64>().ok()?.clamp(0.0, 1.0))
    }
}

fn extract_filter_brightness(vars: &HashMap<String, String>) -> Option<f64> {
    for key in ["--background-filter", "--backdrop-filter", "--bg-filter"] {
        let Some(raw) = vars.get(key) else {
            continue;
        };
        let resolved = resolve(raw, vars, 0);
        let lower = eval_calcs(&resolved).to_ascii_lowercase();
        if let Some(pos) = lower.find("brightness(")
            && let Some(end) = matching_paren(&lower, pos + "brightness(".len())
        {
            let inner = &lower[pos + "brightness(".len()..end];
            if let Some(ratio) = parse_unit_ratio(inner) {
                return Some(ratio);
            }
        }
    }
    None
}

fn composite_over(fg: [u8; 4], bg: [u8; 4]) -> [u8; 4] {
    let fa = f64::from(fg[3]) / 255.0;
    let ba = f64::from(bg[3]) / 255.0;
    let out_a = fa + ba * (1.0 - fa);
    if out_a <= 0.0 {
        return [0, 0, 0, 0];
    }
    let ch = |f: u8, b: u8| -> u8 {
        ((f64::from(f) * fa + f64::from(b) * ba * (1.0 - fa)) / out_a)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [
        ch(fg[0], bg[0]),
        ch(fg[1], bg[1]),
        ch(fg[2], bg[2]),
        (out_a * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

fn compute_backdrop_shading(
    vars: &HashMap<String, String>,
    active_theme: dc_tokens::Theme,
    has_backdrop: bool,
) -> Option<[u8; 4]> {
    if !has_backdrop {
        return None;
    }
    let filter_brightness = extract_filter_brightness(vars);
    let mut base = if let Some(raw) = vars.get("--background-shading")
        && let Some(mut color) = parse_color(&resolve(raw, vars, 0))
    {
        if let Some(pct_raw) = vars.get("--background-shading-percent")
            && let Some(pct) = parse_unit_ratio(&resolve(pct_raw, vars, 0))
        {
            color[3] = (f64::from(color[3]) * pct).round().clamp(0.0, 255.0) as u8;
        }
        color
    } else if let Some(color) = [
        "--background-overlay",
        "--backdrop-overlay",
        "--app-bg-overlay",
        "--window-tint",
        "--bg-overlay-app-frame",
        "--bg-overlay-chat",
    ]
    .iter()
    .find_map(|key| {
        vars.get(*key)
            .and_then(|raw| parse_color(&resolve(raw, vars, 0)))
    }) {
        color
    } else if let Some(ratio) = ["--middle-brightness", "--darkness", "--background-darkness"]
        .iter()
        .find_map(|key| {
            vars.get(*key)
                .and_then(|raw| parse_unit_ratio(&resolve(raw, vars, 0)))
        })
    {
        [0, 0, 0, (ratio * 255.0).round().clamp(0.0, 255.0) as u8]
    } else if let Some(raw) = vars.get("--background-brightness")
        && let Some(ratio) = parse_unit_ratio(&resolve(raw, vars, 0))
    {
        [
            0,
            0,
            0,
            ((1.0 - ratio) * 255.0).round().clamp(0.0, 255.0) as u8,
        ]
    } else if filter_brightness.is_some_and(|b| b < 1.0) {
        [0, 0, 0, 0]
    } else {
        match active_theme {
            dc_tokens::Theme::Light => [255, 255, 255, 77],
            dc_tokens::Theme::Dark => [0, 0, 0, 115],
            dc_tokens::Theme::Darker => [0, 0, 0, 153],
            dc_tokens::Theme::Midnight => [0, 0, 0, 204],
        }
    };

    if let Some(brightness) = filter_brightness
        && brightness < 1.0
    {
        let extra = [
            0,
            0,
            0,
            ((1.0 - brightness) * 255.0).round().clamp(0.0, 255.0) as u8,
        ];
        base = composite_over(extra, base);
    }

    Some(base)
}

pub fn parse_metadata(css: &str) -> ThemeMeta {
    let mut meta = ThemeMeta::default();
    let Some(start) = css.find("/*") else {
        return meta;
    };
    let Some(end) = css[start + 2..].find("*/") else {
        return meta;
    };
    let block = &css[start + 2..start + 2 + end];
    for line in block.lines() {
        let trimmed = line.trim().trim_start_matches('*').trim();
        if let Some(v) = trimmed.strip_prefix("@name").map(str::trim) {
            if !v.is_empty() {
                meta.name = Some(v.to_owned());
            }
        } else if let Some(v) = trimmed.strip_prefix("@author").map(str::trim) {
            if !v.is_empty() {
                meta.author = Some(v.to_owned());
            }
        } else if let Some(v) = trimmed.strip_prefix("@version").map(str::trim) {
            if !v.is_empty() {
                meta.version = Some(v.to_owned());
            }
        } else if let Some(v) = trimmed.strip_prefix("@description").map(str::trim) {
            if !v.is_empty() {
                meta.description = Some(v.to_owned());
            }
        }
    }
    meta
}

pub fn extract_imports(css: &str) -> Vec<String> {
    let clean = strip_comments(css);
    let mut out = Vec::new();
    for part in clean.split("@import").skip(1) {
        let part = part.trim_start();
        let rest = part.strip_prefix("url(").unwrap_or(part).trim_start();
        let quote = rest.chars().next();
        let url: String = match quote {
            Some(q @ ('"' | '\'')) => rest[1..].chars().take_while(|c| *c != q).collect(),
            _ => rest
                .chars()
                .take_while(|c| !matches!(c, ')' | ';' | ' '))
                .collect(),
        };
        if url.starts_with("https://") && !out.contains(&url) {
            out.push(url);
        }
    }
    out
}

pub fn extract_backdrop_url(vars: &HashMap<String, String>) -> Option<String> {
    for key in [
        "--background-image",
        "--app-bg",
        "--bg-image",
        "--custom-theme-background",
    ] {
        let Some(raw) = vars.get(key) else { continue };
        let resolved = resolve(raw, vars, 0);
        let trimmed = resolved.trim();
        let url = if let Some(inner) = trimmed
            .strip_prefix("url(")
            .and_then(|s| s.rsplit_once(')').map(|(a, _)| a))
        {
            inner.trim().trim_matches(|c| c == '"' || c == '\'')
        } else {
            trimmed.trim_matches(|c| c == '"' || c == '\'')
        };
        if url.starts_with("https://") || (!url.is_empty() && Path::new(url).is_file()) {
            return Some(url.to_owned());
        }
    }
    None
}

pub fn detect_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        Some(ImageFormat::Svg)
    } else {
        None
    }
}

async fn fetch_text_limited(url: &str, max_bytes: usize) -> Result<String, String> {
    let resp = dc_http::plain::client()
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch {url}: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {} for {url}", resp.status()));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed to read {url}: {e}"))?;
    if bytes.len() > max_bytes {
        return Err(format!("{url} exceeds size limit ({} bytes)", max_bytes));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn fetch_image_limited(url: &str) -> Result<Arc<Image>, String> {
    let bytes = if url.starts_with("https://") {
        let resp = dc_http::plain::client()
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Failed to fetch wallpaper {url}: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Wallpaper HTTP {} for {url}", resp.status()));
        }
        let data = resp
            .bytes()
            .await
            .map_err(|e| format!("Failed to read wallpaper {url}: {e}"))?;
        if data.len() > MAX_IMAGE_BYTES {
            return Err("Wallpaper image exceeds 16 MB limit".to_owned());
        }
        data.to_vec()
    } else {
        std::fs::read(url).map_err(|e| format!("Failed to read local wallpaper {url}: {e}"))?
    };
    let format =
        detect_image_format(&bytes).ok_or_else(|| "Unsupported wallpaper image format".to_owned())?;
    Ok(Arc::new(Image::from_bytes(format, bytes)))
}

pub async fn fetch_and_resolve(source: String) -> Result<LoadedThemeBundle, String> {
    let source = source.trim().trim_matches('"').to_owned();
    if source.is_empty() {
        return Err("Enter a .theme.css file path or HTTPS URL".to_owned());
    }
    let raw_css = if source.starts_with("https://") {
        fetch_text_limited(&source, MAX_CSS_BYTES).await?
    } else if source.starts_with("http://") {
        return Err("Only HTTPS URLs or local .css files are allowed".to_owned());
    } else {
        std::fs::read_to_string(&source)
            .map_err(|e| format!("Could not read {}: {e}", source))?
    };

    let mut queue: Vec<String> = extract_imports(&raw_css);
    let mut visited: HashSet<String> = HashSet::new();
    let mut imports_css = String::new();
    let mut imports_loaded = 0usize;

    while let Some(url) = queue.first().cloned() {
        queue.remove(0);
        if imports_loaded >= MAX_IMPORT_FILES || !visited.insert(url.clone()) {
            continue;
        }
        match fetch_text_limited(&url, MAX_CSS_BYTES).await {
            Ok(css) => {
                imports_loaded += 1;
                for nested in extract_imports(&css) {
                    if !visited.contains(&nested) && !queue.contains(&nested) {
                        queue.push(nested);
                    }
                }
                imports_css.push_str(&css);
                imports_css.push('\n');
            }
            Err(err) => {
                tracing::warn!(%url, %err, "css theme @import skipped");
            }
        }
    }

    let mut combined = String::with_capacity(imports_css.len() + raw_css.len() + 2);
    combined.push_str(&imports_css);
    combined.push('\n');
    combined.push_str(&raw_css);

    let clean = strip_comments(&combined);
    let vars = collect_vars(&clean, dc_tokens::Theme::Darker);
    let backdrop_url = extract_backdrop_url(&vars);
    let backdrop_image = match &backdrop_url {
        Some(url) => match fetch_image_limited(url).await {
            Ok(img) => Some(img),
            Err(err) => {
                tracing::warn!(%url, %err, "css theme wallpaper skipped");
                None
            }
        },
        None => None,
    };

    Ok(LoadedThemeBundle {
        source,
        raw_css,
        imports_css,
        imports_loaded,
        backdrop_url,
        backdrop_image,
    })
}

fn strip_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        match rest[start + 2..].find("*/") {
            Some(end) => rest = &rest[start + 2 + end + 2..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn matches_theme_selector(selector: &str, active: dc_tokens::Theme) -> bool {
    let s = selector.to_ascii_lowercase();
    let is_global = [":root", "html", "body", ".visual-refresh"]
        .iter()
        .any(|k| s.contains(k));
    if is_global {
        return true;
    }
    let has_light = s.contains(".theme-light");
    let has_dark = s.contains(".theme-dark") && !s.contains(".theme-darker");
    let has_darker = s.contains(".theme-darker");
    let has_midnight = s.contains(".theme-midnight");

    match active {
        dc_tokens::Theme::Light => {
            has_light
                && !s.contains(".theme-light .theme-dark")
                && !s.contains(".theme-light .theme-darker")
                && !s.contains(".theme-light .theme-midnight")
        }
        dc_tokens::Theme::Dark => {
            has_dark && !s.contains(".theme-dark .theme-light")
        }
        dc_tokens::Theme::Darker => {
            (has_darker || (has_dark && !has_light)) && !s.contains(".theme-dark .theme-light")
        }
        dc_tokens::Theme::Midnight => {
            (has_midnight || (has_dark && !has_light)) && !s.contains(".theme-dark .theme-light")
        }
    }
}

fn each_rule(css: &str, mut f: impl FnMut(&str, &str)) {
    let bytes = css.as_bytes();
    let mut i = 0;
    let mut selector_start = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let body_start = i + 1;
                let mut j = body_start;
                while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b'{' {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'}' {
                    f(&css[selector_start..i], &css[body_start..j]);
                    i = j + 1;
                    selector_start = i;
                    continue;
                }
                selector_start = i + 1;
            }
            b'}' => selector_start = i + 1,
            _ => {}
        }
        i += 1;
    }
}

fn declarations(body: &str) -> impl Iterator<Item = (&str, &str)> {
    body.split(';').filter_map(|decl| decl.split_once(':')).map(|(name, value)| {
        (
            name.trim(),
            value.trim().trim_end_matches("!important").trim(),
        )
    })
}

fn collect_vars(css: &str, active: dc_tokens::Theme) -> HashMap<String, String> {
    let mut vars = HashMap::new();
    each_rule(css, |selector, body| {
        if matches_theme_selector(selector, active) {
            for (name, value) in declarations(body).filter(|(name, _)| name.starts_with("--")) {
                vars.insert(name.to_string(), value.to_string());
            }
        }
    });
    vars
}

fn matching_paren(s: &str, start: usize) -> Option<usize> {
    let mut depth = 1;
    for (i, c) in s[start..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + i);
                }
            }
            _ => {}
        }
    }
    None
}

fn resolve(value: &str, vars: &HashMap<String, String>, depth: u8) -> String {
    let mut budget = MAX_SUBSTITUTIONS;
    resolve_in(value, vars, depth, &mut Vec::new(), &mut budget)
}

fn resolve_in<'a>(
    value: &str,
    vars: &'a HashMap<String, String>,
    depth: u8,
    stack: &mut Vec<&'a str>,
    budget: &mut u32,
) -> String {
    if depth > 12 {
        return String::new();
    }
    let mut out = value.to_string();
    while let Some(pos) = out.find("var(") {
        if out.len() > MAX_RESOLVED || *budget == 0 {
            return String::new();
        }
        *budget -= 1;
        let inner_start = pos + 4;
        let Some(end) = matching_paren(&out, inner_start) else {
            break;
        };
        let inner = &out[inner_start..end];
        let mut level = 0;
        let mut split = None;
        for (i, c) in inner.char_indices() {
            match c {
                '(' => level += 1,
                ')' => level -= 1,
                ',' if level == 0 => {
                    split = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let (name, fallback) = match split {
            Some(i) => (inner[..i].trim(), Some(inner[i + 1..].trim())),
            None => (inner.trim(), None),
        };
        let replacement = match vars.get_key_value(name) {
            Some(_) if stack.iter().any(|s| *s == name) => String::new(),
            Some((key, v)) => {
                stack.push(key.as_str());
                let r = resolve_in(v, vars, depth + 1, stack, budget);
                stack.pop();
                r
            }
            None => fallback
                .map(|f| resolve_in(f, vars, depth + 1, stack, budget))
                .unwrap_or_default(),
        };
        out.replace_range(pos..=end, &replacement);
    }
    out
}

fn eval_calcs(s: &str) -> String {
    let mut out = s.to_string();
    while let Some(pos) = out.find("calc(") {
        let Some(end) = matching_paren(&out, pos + 5) else {
            break;
        };
        let inner = out[pos + 5..end].to_string();
        let replacement = match Calc::new(&inner).eval() {
            Some((v, unit)) => format!("{v}{unit}"),
            None => inner,
        };
        out.replace_range(pos..=end, &replacement);
    }
    out
}

struct Calc<'a> {
    s: &'a [u8],
    i: usize,
    depth: u8,
}

impl<'a> Calc<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            s: s.as_bytes(),
            i: 0,
            depth: 0,
        }
    }

    fn eval(mut self) -> Option<(f64, &'static str)> {
        let v = self.expr()?;
        self.ws();
        (self.i == self.s.len()).then_some(v)
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn expr(&mut self) -> Option<(f64, &'static str)> {
        let (mut v, mut unit) = self.term()?;
        loop {
            self.ws();
            let Some(&op) = self.s.get(self.i) else {
                return Some((v, unit));
            };
            if op != b'+' && op != b'-' {
                return Some((v, unit));
            }
            self.i += 1;
            let (r, u) = self.term()?;
            v = if op == b'+' { v + r } else { v - r };
            if unit.is_empty() {
                unit = u;
            }
        }
    }

    fn term(&mut self) -> Option<(f64, &'static str)> {
        let (mut v, mut unit) = self.factor()?;
        loop {
            self.ws();
            let Some(&op) = self.s.get(self.i) else {
                return Some((v, unit));
            };
            if op != b'*' && op != b'/' {
                return Some((v, unit));
            }
            self.i += 1;
            let (r, u) = self.factor()?;
            v = if op == b'*' {
                v * r
            } else if r != 0.0 {
                v / r
            } else {
                return None;
            };
            if unit.is_empty() {
                unit = u;
            }
        }
    }

    fn factor(&mut self) -> Option<(f64, &'static str)> {
        self.ws();
        if self.s.get(self.i) == Some(&b'(') {
            if self.depth >= 32 {
                return None;
            }
            self.i += 1;
            self.depth += 1;
            let v = self.expr()?;
            self.depth -= 1;
            self.ws();
            if self.s.get(self.i) != Some(&b')') {
                return None;
            }
            self.i += 1;
            return Some(v);
        }
        let start = self.i;
        if matches!(self.s.get(self.i), Some(b'-' | b'+')) {
            self.i += 1;
        }
        while self.i < self.s.len() && (self.s[self.i].is_ascii_digit() || self.s[self.i] == b'.') {
            self.i += 1;
        }
        let num: f64 = std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()?;
        let unit_start = self.i;
        while self.i < self.s.len() && (self.s[self.i].is_ascii_alphabetic() || self.s[self.i] == b'%')
        {
            self.i += 1;
        }
        let unit = match &self.s[unit_start..self.i] {
            b"%" => "%",
            b"deg" => "deg",
            _ => "",
        };
        Some((num, unit))
    }
}

pub fn parse_color(input: &str) -> Option<[u8; 4]> {
    if input.len() > 1024 {
        return None;
    }
    let s = eval_calcs(input.trim()).to_ascii_lowercase();
    let s = s.trim();

    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    match s {
        "transparent" => return Some([0, 0, 0, 0]),
        "white" => return Some([255, 255, 255, 255]),
        "black" => return Some([0, 0, 0, 255]),
        _ => {}
    }

    let open = s.find('(')?;
    let func = s[..open].trim();
    let close = s.rfind(')')?;
    let body = &s[open + 1..close];

    if func == "color-mix" {
        return parse_color_mix(body);
    }

    let args: Vec<&str> = body
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .filter(|a| !a.is_empty())
        .collect();
    if args.len() < 3 {
        return None;
    }
    let alpha = match args.get(3) {
        Some(a) => parse_alpha(a)?,
        None => 255,
    };

    match func {
        "rgb" | "rgba" => {
            let ch = |a: &str| -> Option<u8> {
                Some(if let Some(p) = a.strip_suffix('%') {
                    (p.parse::<f64>().ok()? * 2.55).round().clamp(0.0, 255.0) as u8
                } else {
                    a.parse::<f64>().ok()?.round().clamp(0.0, 255.0) as u8
                })
            };
            Some([ch(args[0])?, ch(args[1])?, ch(args[2])?, alpha])
        }
        "hsl" | "hsla" => {
            let h = args[0].trim_end_matches("deg").parse::<f64>().ok()?;
            let pct = |a: &str| {
                a.trim_end_matches('%')
                    .parse::<f64>()
                    .ok()
                    .map(|v| (v / 100.0).clamp(0.0, 1.0))
            };
            let (r, g, b) = hsl_to_rgb(h, pct(args[1])?, pct(args[2])?);
            Some([r, g, b, alpha])
        }
        _ => None,
    }
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut level = 0i32;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => level += 1,
            ')' => level -= 1,
            ',' if level == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(s[start..].trim());
    parts
}

fn parse_mix_part(part: &str) -> Option<([u8; 4], Option<f64>)> {
    let tokens: Vec<&str> = part.split_whitespace().collect();
    if let Some(last) = tokens.last()
        && let Some(pct) = last.strip_suffix('%').and_then(|v| v.parse::<f64>().ok())
    {
        let color_str = part[..part.len() - last.len()].trim();
        return Some((parse_color(color_str)?, Some((pct / 100.0).clamp(0.0, 1.0))));
    }
    Some((parse_color(part)?, None))
}

fn parse_color_mix(body: &str) -> Option<[u8; 4]> {
    let parts = split_top_level_commas(body);
    if parts.len() != 3 {
        return None;
    }
    let (c1, p1) = parse_mix_part(parts[1])?;
    let (c2, p2) = parse_mix_part(parts[2])?;
    let (w1, w2) = match (p1, p2) {
        (Some(a), Some(b)) => {
            let sum = a + b;
            if sum <= 0.0 {
                return Some([0, 0, 0, 0]);
            }
            (a / sum, b / sum)
        }
        (Some(a), None) => (a, 1.0 - a),
        (None, Some(b)) => (1.0 - b, b),
        (None, None) => (0.5, 0.5),
    };
    let lerp = |a: u8, b: u8| -> u8 {
        (f64::from(a) * w1 + f64::from(b) * w2)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Some([
        lerp(c1[0], c2[0]),
        lerp(c1[1], c2[1]),
        lerp(c1[2], c2[2]),
        lerp(c1[3], c2[3]),
    ])
}

fn parse_alpha(a: &str) -> Option<u8> {
    let v = match a.strip_suffix('%') {
        Some(p) => p.parse::<f64>().ok()? / 100.0,
        None => a.parse::<f64>().ok()?,
    };
    Some((v.clamp(0.0, 1.0) * 255.0).round() as u8)
}

fn parse_hex(hex: &str) -> Option<[u8; 4]> {
    let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|d| d * 17);
    let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        3 => Some([digit(0)?, digit(1)?, digit(2)?, 255]),
        4 => Some([digit(0)?, digit(1)?, digit(2)?, digit(3)?]),
        6 => Some([pair(0)?, pair(2)?, pair(4)?, 255]),
        8 => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)?]),
        _ => None,
    }
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 360.0;
    if s == 0.0 {
        let v = (l * 255.0).round() as u8;
        return (v, v, v);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue = |mut t: f64| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    let c = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    (c(hue(h + 1.0 / 3.0)), c(hue(h)), c(hue(h - 1.0 / 3.0)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_and_color_mix() {
        assert_eq!(parse_color("#fff"), Some([255, 255, 255, 255]));
        assert_eq!(parse_color("#11223380"), Some([0x11, 0x22, 0x33, 0x80]));
        assert_eq!(parse_color("rgba(10, 20, 30, 0.5)"), Some([10, 20, 30, 128]));
        assert_eq!(parse_color("rgb(10 20 30 / 50%)"), Some([10, 20, 30, 128]));
        assert_eq!(parse_color("hsl(0, 100%, 50%)"), Some([255, 0, 0, 255]));
        assert_eq!(
            parse_color("color-mix(in srgb, #000000 50%, #ffffff 50%)"),
            Some([128, 128, 128, 255])
        );
    }

    #[test]
    fn hostile_vars_guard() {
        let mut vars: HashMap<String, String> = (0..12)
            .map(|i| {
                (
                    format!("--e{i}"),
                    format!("var(--e{}) ", i + 1).repeat(10).trim().to_string(),
                )
            })
            .collect();
        vars.insert("--e12".into(), String::new());
        assert_eq!(resolve("var(--e0)", &vars, 0).trim(), "");
        assert!(extract_imports("@import url('http://evil.example/x.css');").is_empty());
    }

    #[test]
    fn translates_clearvision_v7_betterdiscord_theme() {
        let css = r#"/**
 * @name ClearVision V7 for BetterDiscord
 * @author ClearVision Team
 * @version 7.0.1
 * @description Highly customizable theme for BetterDiscord.
 */
@import url("https://clearvision.github.io/ClearVision-v7/main.css");
@import url("https://clearvision.github.io/ClearVision-v7/betterdiscord.css");
:root {
  --main-color: #2780e6;
  --hover-color: #1e63b3;
  --danger-color: #982929;
  --online-color: #43b581;
  --idle-color: #faa61a;
  --dnd-color: #982929;
  --offline-color: #808080;
  --background-image: url(https://clearvision.github.io/images/sapphire.jpg);
  --user-popout-image: var(--background-image);
}
:is(.theme-light, .theme-dark .theme-light) {
  --background-shading: rgba(252, 252, 252, 0.3);
  --normal-text: #36363c;
}
:is(.theme-darker, .theme-light .theme-darker) {
  --background-shading: rgba(0, 0, 0, 0.6);
  --card-shading: rgba(0, 0, 0, 0.3);
  --popout-shading: rgba(0, 0, 0, 0.7);
  --normal-text: #fbfbfb;
  --muted-text: #94949c;
}
"#;
        let imports = extract_imports(css);
        assert_eq!(
            imports,
            vec![
                "https://clearvision.github.io/ClearVision-v7/main.css",
                "https://clearvision.github.io/ClearVision-v7/betterdiscord.css",
            ]
        );
        let (overrides, report) = translate_for_theme(css, dc_tokens::Theme::Darker);
        assert_eq!(report.meta.name.as_deref(), Some("ClearVision V7 for BetterDiscord"));
        assert_eq!(report.meta.author.as_deref(), Some("ClearVision Team"));
        assert_eq!(report.meta.version.as_deref(), Some("7.0.1"));
        assert_eq!(
            report.backdrop_url.as_deref(),
            Some("https://clearvision.github.io/images/sapphire.jpg")
        );
        assert_eq!(
            overrides.get("--control-primary-background-default"),
            Some(&rgba_to_gpui([0x27, 0x80, 0xe6, 0xff]))
        );
        assert_eq!(
            overrides.get("--text-default"),
            Some(&rgba_to_gpui([0xfb, 0xfb, 0xfb, 0xff]))
        );
        assert_eq!(
            overrides.get("--chat-background-default"),
            Some(&gpui::rgba(0))
        );
        assert_eq!(report.backdrop_shading, Some([0x00, 0x00, 0x00, 153]));
    }

    #[test]
    fn clearvision_backdrop_shading_respects_theme_and_percent() {
        let make_css = |pct: &str| {
            format!(
                r#"
:root {{
  --background-shading-percent: {pct};
  --background-image: url(https://clearvision.github.io/images/sapphire.jpg);
}}
:is(.theme-light, .theme-dark .theme-light) {{
  --background-shading: rgba(252, 252, 252, 0.3);
}}
:is(.theme-darker, .theme-light .theme-darker) {{
  --background-shading: rgba(0, 0, 0, 0.6);
}}
:is(.theme-midnight, .theme-light .theme-midnight) {{
  --background-shading: rgba(0, 0, 0, 0.8);
}}
"#
            )
        };
        let (_, r_darker_100) = translate_for_theme(&make_css("100%"), dc_tokens::Theme::Darker);
        assert_eq!(r_darker_100.backdrop_shading, Some([0, 0, 0, 153]));

        let (_, r_darker_50) = translate_for_theme(&make_css("50%"), dc_tokens::Theme::Darker);
        assert_eq!(r_darker_50.backdrop_shading, Some([0, 0, 0, 77]));

        let (_, r_darker_0) = translate_for_theme(&make_css("0%"), dc_tokens::Theme::Darker);
        assert_eq!(r_darker_0.backdrop_shading, Some([0, 0, 0, 0]));

        let (_, r_midnight) = translate_for_theme(&make_css("100%"), dc_tokens::Theme::Midnight);
        assert_eq!(r_midnight.backdrop_shading, Some([0, 0, 0, 204]));

        let (_, r_light) = translate_for_theme(&make_css("100%"), dc_tokens::Theme::Light);
        assert_eq!(r_light.backdrop_shading, Some([252, 252, 252, 77]));
    }

    #[test]
    fn backdrop_shading_supports_overlay_brightness_filter_and_fallback() {
        let overlay_css = r#"
:root {
  --background-image: url(https://example.com/bg.jpg);
  --background-overlay: rgba(10, 20, 30, 0.5);
}
"#;
        let (_, r_overlay) = translate_for_theme(overlay_css, dc_tokens::Theme::Darker);
        assert_eq!(r_overlay.backdrop_shading, Some([10, 20, 30, 128]));

        let filter_css = r#"
:root {
  --background-image: url(https://example.com/bg.jpg);
  --background-filter: saturate(1.1) brightness(50%);
}
"#;
        let (_, r_filter) = translate_for_theme(filter_css, dc_tokens::Theme::Darker);
        assert_eq!(r_filter.backdrop_shading, Some([0, 0, 0, 128]));

        let plain_bg_css = r#"
:root {
  --background-image: url(https://example.com/bg.jpg);
}
"#;
        let (_, r_fallback) = translate_for_theme(plain_bg_css, dc_tokens::Theme::Darker);
        assert_eq!(r_fallback.backdrop_shading, Some([0, 0, 0, 153]));
    }
}
