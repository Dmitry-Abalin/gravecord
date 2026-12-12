//! BetterDiscord / Vencord `.theme.css`, Online Theme Links, QuickCSS, Theme Store,
//! custom fonts (`@font-face` / Google Fonts), and wallpaper/gradient backdrop runtime.
//!
//! When no local theme, online theme URL, or QuickCSS is active, `color_override()` short-circuits
//! on a single relaxed `AtomicBool` load (zero per-frame overhead, zero extra RAM).

use dc_themes::{
    FontFaceSpec, GradientSpec, ResolvedTheme, ThemeBackground, ThemeDiagnostics, ThemeLayout,
    ThemeMeta, compile_stylesheets, extract_imports, parse_meta,
};
use dc_tokens::Theme;
use gpui::{RenderImage, Rgba, rgba};
use image::ImageDecoder as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

const STORAGE_KEY: &str = "custom_themes";
const MAX_IMPORT_DEPTH: usize = 4;
const MAX_IMPORTS_TOTAL: usize = 32;
const MAX_CSS_BYTES: usize = 2 * 1024 * 1024;
const MAX_FONT_BYTES: usize = 8 * 1024 * 1024;
const MAX_BG_BYTES: usize = 12 * 1024 * 1024;

pub const BETTERDISCORD_STORE_URL: &str = "https://api.betterdiscord.app/v3/store/themes";
pub const GITHUB_STORE_URL: &str =
    "https://api.github.com/search/repositories?q=topic:betterdiscord-theme&sort=stars&order=desc&per_page=30";

static ACTIVE: AtomicBool = AtomicBool::new(false);
static HAS_BACKDROP: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackdropFit {
    #[default]
    Cover,
    Stretch,
    Contain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackdropTransform {
    #[serde(default)]
    pub fit: BackdropFit,
    #[serde(default)]
    pub rotation_deg: u16,
    #[serde(default = "default_zoom")]
    pub zoom_percent: u16,
    #[serde(default)]
    pub offset_x: i8,
    #[serde(default)]
    pub offset_y: i8,
}

fn default_zoom() -> u16 {
    100
}

impl Default for BackdropTransform {
    fn default() -> Self {
        Self {
            fit: BackdropFit::Cover,
            rotation_deg: 0,
            zoom_percent: 100,
            offset_x: 0,
            offset_y: 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemesConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub enabled_files: Vec<String>,
    #[serde(default)]
    pub online_urls: Vec<String>,
    #[serde(default)]
    pub quick_css_enabled: bool,
    #[serde(default)]
    pub quick_css: String,
    #[serde(default)]
    pub custom_backdrop_path: Option<String>,
    #[serde(default)]
    pub backdrop_darken_percent: Option<u8>,
    #[serde(default)]
    pub backdrop_transform: BackdropTransform,
}

fn default_true() -> bool {
    true
}

impl ThemesConfig {
    pub fn has_any_active(&self) -> bool {
        self.enabled
            && (!self.enabled_files.is_empty()
                || !self.online_urls.is_empty()
                || (self.quick_css_enabled && !self.quick_css.trim().is_empty())
                || self
                    .custom_backdrop_path
                    .as_ref()
                    .is_some_and(|p| !p.trim().is_empty()))
    }
}

/// One `.theme.css` or `.css` file discovered inside `%LOCALAPPDATA%\gravecord\themes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalTheme {
    pub filename: String,
    pub path: PathBuf,
    pub meta: ThemeMeta,
    pub enabled: bool,
    pub mtime_secs: u64,
}

/// Kind of external resource the UI should fetch asynchronously via `Request::PluginFetchBytes`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FetchKind {
    Css,
    Font,
    Background,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PendingFetch {
    pub kind: FetchKind,
    pub url: String,
}

impl PendingFetch {
    pub fn request_key(&self) -> String {
        let prefix = match self.kind {
            FetchKind::Css => "theme:css:",
            FetchKind::Font => "theme:font:",
            FetchKind::Background => "theme:bg:",
        };
        format!("{prefix}{}", self.url)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreSource {
    Curated,
    BetterDiscord,
    GitHub,
}

/// One installable theme in Settings -> Themes -> Store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreEntry {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    pub download_url: String,
    pub preview_url: Option<String>,
    pub repo: Option<String>,
    pub default_branch: Option<String>,
    pub tags: Vec<String>,
    pub curated: bool,
    pub source: StoreSource,
    pub downloads: u64,
    pub stars: u64,
}

struct CompiledCache {
    generation: u64,
    base_theme: Theme,
    resolved: Arc<ResolvedTheme>,
    pending_fetches: Vec<PendingFetch>,
}

struct BackdropCache {
    key: String,
    image: Arc<RenderImage>,
}

struct ThemeRuntime {
    config: ThemesConfig,
    loaded_from_storage: bool,
    local_themes: Vec<LocalTheme>,
    local_fingerprint: u64,
    compiled: Option<CompiledCache>,
    preview_override: Option<String>,
    in_flight: HashSet<String>,
    failed_urls: HashMap<String, String>,
    registered_font_paths: HashSet<PathBuf>,
    backdrop_cache: Vec<BackdropCache>,
    thumb_cache: HashMap<String, Arc<RenderImage>>,
    thumb_in_flight: HashSet<String>,
    thumb_failed: HashSet<String>,
    store_remote: Vec<StoreEntry>,
    store_loading: bool,
    store_error: Option<String>,
    github_remote: Vec<StoreEntry>,
    github_loading: bool,
    github_error: Option<String>,
}

impl Default for ThemeRuntime {
    fn default() -> Self {
        Self {
            config: ThemesConfig {
                enabled: true,
                ..Default::default()
            },
            loaded_from_storage: false,
            local_themes: Vec::new(),
            local_fingerprint: 0,
            compiled: None,
            preview_override: None,
            in_flight: HashSet::new(),
            failed_urls: HashMap::new(),
            registered_font_paths: HashSet::new(),
            backdrop_cache: Vec::new(),
            thumb_cache: HashMap::new(),
            thumb_in_flight: HashSet::new(),
            thumb_failed: HashSet::new(),
            store_remote: Vec::new(),
            store_loading: false,
            store_error: None,
            github_remote: Vec::new(),
            github_loading: false,
            github_error: None,
        }
    }
}

fn runtime() -> &'static Mutex<ThemeRuntime> {
    static RT: OnceLock<Mutex<ThemeRuntime>> = OnceLock::new();
    RT.get_or_init(|| Mutex::new(ThemeRuntime::default()))
}

fn lock_rt() -> std::sync::MutexGuard<'static, ThemeRuntime> {
    runtime()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Directory storing user `.theme.css` files: `%LOCALAPPDATA%\gravecord\themes`.
pub fn themes_dir() -> Option<PathBuf> {
    let dir = crate::storage::data_dir()?.join("themes");
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

fn cache_subdir(sub: &str) -> Option<PathBuf> {
    let dir = themes_dir()?.join(".cache").join(sub);
    let _ = std::fs::create_dir_all(&dir);
    Some(dir)
}

fn url_hash(url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(url.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn cached_css_path(url: &str) -> Option<PathBuf> {
    Some(cache_subdir("css")?.join(format!("{}.css", url_hash(url))))
}

fn cached_font_path(url: &str) -> Option<PathBuf> {
    Some(cache_subdir("fonts")?.join(format!("{}.ttf", url_hash(url))))
}

fn cached_bg_path(url: &str) -> Option<PathBuf> {
    Some(cache_subdir("bg")?.join(format!("{}.img", url_hash(url))))
}

fn cached_thumb_path(url: &str) -> Option<PathBuf> {
    Some(cache_subdir("thumbs")?.join(format!("{}.img", url_hash(url))))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, bytes)?;
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Ensures persisted config + local themes directory are loaded once at startup.
pub fn init() {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
}

fn ensure_loaded_locked(rt: &mut ThemeRuntime) {
    if rt.loaded_from_storage {
        return;
    }
    rt.loaded_from_storage = true;
    if let Some(val) = crate::storage::get(STORAGE_KEY)
        && let Ok(cfg) = serde_json::from_value::<ThemesConfig>(val)
    {
        rt.config = cfg;
    }
    if !rt.config.has_any_active()
        && let Some(legacy_val) = crate::storage::get("css_theme")
        && let Ok(legacy) = serde_json::from_value::<LegacyCssTheme>(legacy_val)
        && migrate_legacy_css_theme_into(&legacy, &mut rt.config, themes_dir().as_deref())
    {
        persist_locked(rt);
        crate::storage::set("css_theme", serde_json::Value::Null);
    }
    rescan_local_locked(rt);
    sync_flags_locked(rt);
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LegacyCssTheme {
    enabled: bool,
    source: String,
    raw_css: String,
    quick_css: String,
}

fn migrate_legacy_css_theme_into(
    legacy: &LegacyCssTheme,
    cfg: &mut ThemesConfig,
    themes_dir: Option<&Path>,
) -> bool {
    let quick = legacy.quick_css.trim();
    let has_theme = legacy.enabled && (!legacy.source.trim().is_empty() || !legacy.raw_css.trim().is_empty());
    if !has_theme && quick.is_empty() {
        return false;
    }
    if has_theme {
        let source = legacy.source.trim();
        if is_safe_https_url(source) {
            if !cfg.online_urls.iter().any(|u| u == source) {
                cfg.online_urls.push(source.to_owned());
            }
        } else if !legacy.raw_css.trim().is_empty()
            && let Some(dir) = themes_dir
        {
            let _ = std::fs::create_dir_all(dir);
            let raw_name = Path::new(source)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| s.ends_with(".css"))
                .unwrap_or("migrated.theme.css");
            let sanitized: String = raw_name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let filename = if sanitized.is_empty() || sanitized.starts_with('.') {
                "migrated.theme.css".to_owned()
            } else {
                sanitized
            };
            if write_atomic(&dir.join(&filename), legacy.raw_css.as_bytes()).is_ok()
                && !cfg.enabled_files.iter().any(|f| f == &filename)
            {
                cfg.enabled_files.push(filename);
            }
        }
    }
    if !quick.is_empty() {
        cfg.quick_css = legacy.quick_css.clone();
        cfg.quick_css_enabled = true;
    }
    cfg.enabled = true;
    true
}

fn persist_locked(rt: &ThemeRuntime) {
    if let Ok(val) = serde_json::to_value(&rt.config) {
        crate::storage::set(STORAGE_KEY, val);
    }
}

fn bump_generation_locked(rt: &mut ThemeRuntime) {
    rt.compiled = None;
    rt.backdrop_cache.clear();
    GENERATION.fetch_add(1, Ordering::Relaxed);
    sync_flags_locked(rt);
}

fn sync_flags_locked(rt: &ThemeRuntime) {
    let active = rt.preview_override.is_some() || rt.config.has_any_active();
    ACTIVE.store(active, Ordering::Relaxed);
    if !active {
        HAS_BACKDROP.store(false, Ordering::Relaxed);
    }
}

pub fn release_backdrop_cache() {
    let mut rt = lock_rt();
    rt.backdrop_cache.clear();
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

pub fn has_backdrop() -> bool {
    ACTIVE.load(Ordering::Relaxed) && HAS_BACKDROP.load(Ordering::Relaxed)
}

pub fn config_snapshot() -> ThemesConfig {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    rt.config.clone()
}

pub fn local_themes_snapshot() -> Vec<LocalTheme> {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    rt.local_themes.clone()
}

pub fn set_master_enabled(enabled: bool) {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.enabled != enabled {
        rt.config.enabled = enabled;
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

pub fn toggle_local_theme(filename: &str, enable: bool) {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if enable {
        if !rt.config.enabled_files.iter().any(|f| f == filename) {
            rt.config.enabled_files.push(filename.to_owned());
        }
        rt.config.enabled = true;
    } else {
        rt.config.enabled_files.retain(|f| f != filename);
    }
    {
        let ThemeRuntime {
            config,
            local_themes,
            ..
        } = &mut *rt;
        for item in local_themes.iter_mut() {
            item.enabled = config.enabled_files.iter().any(|f| f == &item.filename);
        }
    }
    persist_locked(&rt);
    bump_generation_locked(&mut rt);
}

pub fn set_online_urls_text(raw: &str) {
    let urls: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|line| is_safe_https_url(line))
        .map(str::to_owned)
        .collect();
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.online_urls != urls {
        rt.config.online_urls = urls;
        if !rt.config.online_urls.is_empty() {
            rt.config.enabled = true;
        }
        rt.failed_urls.clear();
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

pub fn set_quick_css_enabled(enabled: bool) {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.quick_css_enabled != enabled {
        rt.config.quick_css_enabled = enabled;
        if enabled {
            rt.config.enabled = true;
        }
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

pub fn set_quick_css(css: String) {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.quick_css != css {
        rt.config.quick_css = css;
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

/// Copies a local image into the theme cache and sets it as the active custom wallpaper.
pub fn set_custom_backdrop_from_file(source: &Path) -> anyhow::Result<String> {
    let bytes = std::fs::read(source)?;
    if bytes.is_empty() || bytes.len() > MAX_BG_BYTES {
        anyhow::bail!("Image must be non-empty and under 12 MiB.");
    }
    decode_image_with_exif(&bytes)
        .ok_or_else(|| anyhow::anyhow!("Unsupported image format"))?;
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| matches!(e.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif"))
        .unwrap_or_else(|| "img".to_owned());
    let cache_dir = cache_subdir("bg").ok_or_else(|| anyhow::anyhow!("Cache dir unavailable"))?;
    let dest = cache_dir.join(format!("custom_backdrop.{ext}"));
    write_atomic(&dest, &bytes)?;

    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    rt.config.custom_backdrop_path = Some(dest.to_string_lossy().into_owned());
    rt.config.backdrop_transform = BackdropTransform::default();
    rt.config.enabled = true;
    persist_locked(&rt);
    bump_generation_locked(&mut rt);
    Ok(source
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("wallpaper")
        .to_owned())
}

pub fn set_backdrop_transform(mut transform: BackdropTransform) {
    transform.rotation_deg = ((transform.rotation_deg / 90) % 4) * 90;
    transform.zoom_percent = transform.zoom_percent.clamp(100, 250);
    transform.offset_x = transform.offset_x.clamp(-50, 50);
    transform.offset_y = transform.offset_y.clamp(-50, 50);

    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.backdrop_transform != transform {
        rt.config.backdrop_transform = transform;
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

pub fn reset_backdrop_transform() {
    set_backdrop_transform(BackdropTransform::default());
}

pub fn clear_custom_backdrop() {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.custom_backdrop_path.is_some() {
        rt.config.custom_backdrop_path = None;
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

pub fn set_backdrop_darken_percent(percent: Option<u8>) {
    let clamped = percent.map(|p| p.min(95));
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if rt.config.backdrop_darken_percent != clamped {
        rt.config.backdrop_darken_percent = clamped;
        persist_locked(&rt);
        bump_generation_locked(&mut rt);
    }
}

pub fn set_live_preview_css(css: Option<String>) {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    rt.preview_override = css;
    bump_generation_locked(&mut rt);
}

pub fn is_live_preview_active() -> bool {
    lock_rt().preview_override.is_some()
}

pub fn local_theme_css(filename: &str) -> Option<String> {
    let path = themes_dir()?.join(filename);
    std::fs::read_to_string(path).ok()
}

/// Compiles a standalone CSS snippet (including any already-cached `@import`s) for the mini-window preview.
pub fn compile_preview(css: &str, base_theme: Theme) -> ResolvedTheme {
    let rt = lock_rt();
    let mut sources = Vec::new();
    let mut visited = HashSet::new();
    let mut pending = Vec::new();
    collect_with_imports(
        css.to_owned(),
        None,
        0,
        &mut visited,
        &mut sources,
        &mut pending,
        &rt.failed_urls,
    );
    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
    let mut resolved = compile_stylesheets(&refs, base_theme);
    apply_backdrop_overrides(&rt.config, base_theme, false, &mut resolved);
    resolved
}

/// Clears cached remote stylesheets & triggers fresh re-downloads on the next tick.
pub fn refresh_remote_cache() {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if let Some(dir) = cache_subdir("css")
        && let Ok(entries) = std::fs::read_dir(dir)
    {
        for entry in entries.flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    rt.failed_urls.clear();
    rt.in_flight.clear();
    bump_generation_locked(&mut rt);
}

/// Installs CSS text as `<slug>.theme.css` into the local themes folder and enables it.
pub fn install_local_theme(slug: &str, css: &str) -> anyhow::Result<String> {
    let dir = themes_dir().ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set"))?;
    let clean: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let stem = clean.trim_matches('-');
    let stem = if stem.is_empty() { "theme" } else { stem };
    let filename = format!("{stem}.theme.css");
    let path = dir.join(&filename);
    write_atomic(&path, css.as_bytes())?;

    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if !rt.config.enabled_files.iter().any(|f| f == &filename) {
        rt.config.enabled_files.push(filename.clone());
    }
    rt.config.enabled = true;
    rescan_local_locked(&mut rt);
    persist_locked(&rt);
    bump_generation_locked(&mut rt);
    Ok(filename)
}

pub fn delete_local_theme(filename: &str) -> anyhow::Result<()> {
    let dir = themes_dir().ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set"))?;
    let safe_name = Path::new(filename)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| anyhow::anyhow!("invalid theme filename"))?;
    let path = dir.join(safe_name);
    if path.is_file() {
        std::fs::remove_file(&path)?;
    }
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    rt.config.enabled_files.retain(|f| f != safe_name);
    rescan_local_locked(&mut rt);
    persist_locked(&rt);
    bump_generation_locked(&mut rt);
    Ok(())
}

/// Scans `themes/` for `.theme.css` / `.css` files. Returns `true` if any file was added, removed, or modified.
pub fn check_hot_reload() -> bool {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    let prev = rt.local_fingerprint;
    rescan_local_locked(&mut rt);
    if rt.local_fingerprint != prev {
        bump_generation_locked(&mut rt);
        true
    } else {
        false
    }
}

fn rescan_local_locked(rt: &mut ThemeRuntime) {
    let Some(dir) = themes_dir() else {
        return;
    };
    let mut list = Vec::new();
    let mut fp: u64 = 0xcbf2_9ce4_8422_2325;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            if !lower.ends_with(".css") || lower.ends_with(".part") {
                continue;
            }
            let mtime_secs = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let fallback = name
                .strip_suffix(".theme.css")
                .or_else(|| name.strip_suffix(".css"))
                .unwrap_or(name);
            let meta = std::fs::read_to_string(&path)
                .map(|css| parse_meta(&css, fallback))
                .unwrap_or_else(|_| ThemeMeta {
                    name: fallback.to_owned(),
                    ..Default::default()
                });
            let enabled = rt.config.enabled_files.iter().any(|f| f == name);
            list.push(LocalTheme {
                filename: name.to_owned(),
                path,
                meta,
                enabled,
                mtime_secs,
            });
        }
    }
    list.sort_by_key(|a| a.meta.name.to_lowercase());
    for item in &list {
        for b in item.filename.as_bytes() {
            fp ^= u64::from(*b);
            fp = fp.wrapping_mul(0x0100_0000_01b3);
        }
        fp ^= item.mtime_secs;
        fp = fp.wrapping_mul(0x0100_0000_01b3);
    }
    rt.local_themes = list;
    rt.local_fingerprint = fp;
}

pub fn is_safe_https_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") && trimmed.len() <= 2048 && !trimmed.contains(char::is_whitespace)
}

fn resolve_import_url(raw: &str, parent_url: Option<&str>) -> Option<String> {
    let trimmed = raw.trim();
    if is_safe_https_url(trimmed) {
        return Some(trimmed.to_owned());
    }
    if let Some(base) = parent_url
        && let Ok(base_url) = url::Url::parse(base)
        && let Ok(joined) = base_url.join(trimmed)
        && joined.scheme() == "https"
    {
        return Some(joined.into());
    }
    None
}

fn collect_with_imports(
    css: String,
    source_url: Option<&str>,
    depth: usize,
    visited: &mut HashSet<String>,
    out_sources: &mut Vec<String>,
    pending: &mut Vec<PendingFetch>,
    failed: &HashMap<String, String>,
) {
    if depth < MAX_IMPORT_DEPTH && visited.len() < MAX_IMPORTS_TOTAL {
        for raw_imp in extract_imports(&css) {
            if visited.len() >= MAX_IMPORTS_TOTAL {
                break;
            }
            let Some(abs_url) = resolve_import_url(&raw_imp, source_url) else {
                continue;
            };
            if !visited.insert(abs_url.clone()) {
                continue;
            }
            if let Some(path) = cached_css_path(&abs_url)
                && let Ok(imported_css) = std::fs::read_to_string(&path)
            {
                collect_with_imports(
                    imported_css,
                    Some(&abs_url),
                    depth + 1,
                    visited,
                    out_sources,
                    pending,
                    failed,
                );
            } else if !failed.contains_key(&abs_url) {
                pending.push(PendingFetch {
                    kind: FetchKind::Css,
                    url: abs_url,
                });
            }
        }
    }
    out_sources.push(css);
}

fn ensure_compiled_locked(rt: &mut ThemeRuntime, base_theme: Theme) -> Arc<ResolvedTheme> {
    ensure_loaded_locked(rt);
    let current_gen = GENERATION.load(Ordering::Relaxed);
    if let Some(cache) = &rt.compiled
        && cache.generation == current_gen
        && cache.base_theme == base_theme
    {
        return cache.resolved.clone();
    }

    let mut sources: Vec<String> = Vec::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut pending: Vec<PendingFetch> = Vec::new();

    let is_live_preview = rt.preview_override.is_some();
    if let Some(preview_css) = &rt.preview_override {
        collect_with_imports(
            preview_css.clone(),
            None,
            0,
            &mut visited,
            &mut sources,
            &mut pending,
            &rt.failed_urls,
        );
    } else if rt.config.enabled {
        // 1. Enabled local `.theme.css` files in user order
        if let Some(dir) = themes_dir() {
            for filename in &rt.config.enabled_files {
                let path = dir.join(filename);
                if let Ok(css) = std::fs::read_to_string(&path) {
                    collect_with_imports(
                        css,
                        None,
                        0,
                        &mut visited,
                        &mut sources,
                        &mut pending,
                        &rt.failed_urls,
                    );
                }
            }
        }

        // 2. Online Theme Links (Vencord-style remote URLs)
        for url in &rt.config.online_urls {
            if !is_safe_https_url(url) || !visited.insert(url.clone()) {
                continue;
            }
            if let Some(path) = cached_css_path(url)
                && let Ok(css) = std::fs::read_to_string(&path)
            {
                collect_with_imports(
                    css,
                    Some(url),
                    0,
                    &mut visited,
                    &mut sources,
                    &mut pending,
                    &rt.failed_urls,
                );
            } else if !rt.failed_urls.contains_key(url) {
                pending.push(PendingFetch {
                    kind: FetchKind::Css,
                    url: url.clone(),
                });
            }
        }

        // 3. QuickCSS (always last so it overrides any enabled theme!)
        if rt.config.quick_css_enabled && !rt.config.quick_css.trim().is_empty() {
            collect_with_imports(
                rt.config.quick_css.clone(),
                None,
                0,
                &mut visited,
                &mut sources,
                &mut pending,
                &rt.failed_urls,
            );
        }
    }

    let refs: Vec<&str> = sources.iter().map(String::as_str).collect();
    let mut resolved = compile_stylesheets(&refs, base_theme);
    apply_backdrop_overrides(&rt.config, base_theme, !is_live_preview, &mut resolved);
    let resolved = Arc::new(resolved);

    // Queue missing `@font-face` files (Phase 4) and wallpaper images (Phase 5)
    for face in &resolved.font_faces {
        if is_safe_https_url(&face.url)
            && !rt.failed_urls.contains_key(&face.url)
            && cached_font_path(&face.url).is_some_and(|p| !p.is_file())
        {
            pending.push(PendingFetch {
                kind: FetchKind::Font,
                url: face.url.clone(),
            });
        }
    }
    if let Some(img_url) = &resolved.background.image_url
        && is_safe_https_url(img_url)
        && !rt.failed_urls.contains_key(img_url)
        && cached_bg_path(img_url).is_some_and(|p| !p.is_file())
    {
        pending.push(PendingFetch {
            kind: FetchKind::Background,
            url: img_url.clone(),
        });
    }

    HAS_BACKDROP.store(resolved.background.is_active(), Ordering::Relaxed);

    rt.compiled = Some(CompiledCache {
        generation: current_gen,
        base_theme,
        resolved: resolved.clone(),
        pending_fetches: pending,
    });
    resolved
}

/// Fast-path color override consulted by `ui::color(name)` on every styled element.
pub fn color_override(name: &str, base_theme: Theme) -> Option<Rgba> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut rt = lock_rt();
    let resolved = ensure_compiled_locked(&mut rt, base_theme);
    if let Some(&packed) = resolved.tokens.get(name) {
        return Some(rgba(packed));
    }
    // Phase 5: when a theme specifies a wallpaper/gradient backdrop without explicitly making
    // base surfaces translucent, gently open the main window/chat/sidebar surfaces so the wallpaper shows through!
    if resolved.background.is_active() {
        let base_packed = base_theme.get(name)?;
        let alpha_factor = match name {
            "--background-base-lowest" | "--app-frame-background" => Some(0.48_f32),
            "--background-base-lower" | "--channel-background-default" => Some(0.54_f32),
            "--background-base-low" | "--chat-background-default" | "--chat-background" => {
                Some(0.48_f32)
            }
            _ => None,
        }?;
        let mut c = rgba(base_packed);
        c.a = (c.a * alpha_factor).clamp(0.15, 0.92);
        return Some(c);
    }
    None
}

/// Active UI font override from CSS themes (`--font-primary`, `--font`, `body { font-family }`).
pub fn active_ui_font(base_theme: Theme) -> Option<String> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut rt = lock_rt();
    let resolved = ensure_compiled_locked(&mut rt, base_theme);
    resolved.ui_font.clone()
}

/// Active code/monospace font override from CSS themes (`--font-code`, `--code-font`).
pub fn active_code_font(base_theme: Theme) -> Option<String> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut rt = lock_rt();
    let resolved = ensure_compiled_locked(&mut rt, base_theme);
    resolved.code_font.clone()
}

/// Active wallpaper/gradient backdrop specification for `theme_backdrop`.
pub fn active_background(base_theme: Theme) -> Option<ThemeBackground> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut rt = lock_rt();
    let resolved = ensure_compiled_locked(&mut rt, base_theme);
    resolved
        .background
        .is_active()
        .then(|| resolved.background.clone())
}

/// Floating-panel geometry of the active CSS themes (`dc_themes::layout`), when they space the panels apart.
pub fn active_layout(base_theme: Theme) -> Option<ThemeLayout> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut rt = lock_rt();
    ensure_compiled_locked(&mut rt, base_theme).layout
}

/// Diagnostics for Settings -> Themes.
pub fn diagnostics(base_theme: Theme) -> ThemeDiagnostics {
    let mut rt = lock_rt();
    ensure_loaded_locked(&mut rt);
    if !rt.config.has_any_active() {
        return ThemeDiagnostics::default();
    }
    ensure_compiled_locked(&mut rt, base_theme)
        .diagnostics
        .clone()
}

/// Returns newly-needed remote fetches (deduped against `in_flight`) and marks them in-flight.
pub fn take_pending_fetches(base_theme: Theme) -> Vec<PendingFetch> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let mut rt = lock_rt();
    let _ = ensure_compiled_locked(&mut rt, base_theme);
    let pending = rt
        .compiled
        .as_ref()
        .map(|c| c.pending_fetches.clone())
        .unwrap_or_default();
    let mut to_send = Vec::new();
    for item in pending {
        let key = item.request_key();
        if rt.in_flight.insert(key) {
            to_send.push(item);
        }
    }
    to_send
}

/// Returns any cached `@font-face` files that haven't been registered into GPUI's `text_system` yet.
pub fn take_unregistered_font_bytes(base_theme: Theme) -> Vec<Vec<u8>> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let mut rt = lock_rt();
    let resolved = ensure_compiled_locked(&mut rt, base_theme);
    let faces: Vec<FontFaceSpec> = resolved.font_faces.clone();
    let mut out = Vec::new();
    for face in faces {
        let Some(path) = cached_font_path(&face.url) else {
            continue;
        };
        if !path.is_file() || rt.registered_font_paths.contains(&path) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(&path)
            && !bytes.is_empty()
        {
            rt.registered_font_paths.insert(path);
            out.push(bytes);
        }
    }
    out
}

/// Handles a completed `Request::PluginFetchBytes` response for `theme:css:`, `theme:font:`, or `theme:bg:`.
/// Returns `Ok(true)` if the key belonged to themes and updated state, `Ok(false)` if not a theme key.
pub fn handle_fetched_bytes(key: &str, bytes: Option<&[u8]>, err: Option<&str>) -> bool {
    let (kind, url) = if let Some(u) = key.strip_prefix("theme:css:") {
        (FetchKind::Css, u)
    } else if let Some(u) = key.strip_prefix("theme:font:") {
        (FetchKind::Font, u)
    } else if let Some(u) = key.strip_prefix("theme:bg:") {
        (FetchKind::Background, u)
    } else {
        return false;
    };

    let mut rt = lock_rt();
    rt.in_flight.remove(key);

    let Some(data) = bytes.filter(|b| !b.is_empty()) else {
        rt.failed_urls.insert(
            url.to_owned(),
            err.unwrap_or("Failed to fetch theme asset").to_owned(),
        );
        return true;
    };

    match kind {
        FetchKind::Css => {
            if data.len() <= MAX_CSS_BYTES
                && let Ok(text) = std::str::from_utf8(data)
                && let Some(path) = cached_css_path(url)
                && write_atomic(&path, text.as_bytes()).is_ok()
            {
                rt.failed_urls.remove(url);
                bump_generation_locked(&mut rt);
            } else {
                rt.failed_urls
                    .insert(url.to_owned(), "CSS file invalid or too large".to_owned());
            }
        }
        FetchKind::Font => {
            if data.len() <= MAX_FONT_BYTES
                && let Some(path) = cached_font_path(url)
            {
                // Decompress WOFF2 (`wOF2` magic) to TTF/OTF for DirectWrite / GPUI
                let decoded = if data.starts_with(b"wOF2") {
                    wuff::decompress_woff2(data).ok()
                } else {
                    Some(data.to_vec())
                };
                if let Some(font_bytes) = decoded
                    && !font_bytes.is_empty()
                    && write_atomic(&path, &font_bytes).is_ok()
                {
                    rt.failed_urls.remove(url);
                    bump_generation_locked(&mut rt);
                } else {
                    rt.failed_urls
                        .insert(url.to_owned(), "Font decode failed".to_owned());
                }
            }
        }
        FetchKind::Background => {
            if data.len() <= MAX_BG_BYTES
                && let Some(path) = cached_bg_path(url)
                && write_atomic(&path, data).is_ok()
            {
                rt.failed_urls.remove(url);
                rt.backdrop_cache.clear();
                bump_generation_locked(&mut rt);
            } else {
                rt.failed_urls
                    .insert(url.to_owned(), "Background image too large".to_owned());
            }
        }
    }
    true
}

/// Builds or returns the cached `RenderImage` for the active CSS wallpaper or `linear-gradient(...)`.
pub fn backdrop_image(
    base_theme: Theme,
    target_w: f32,
    target_h: f32,
) -> Option<(Arc<RenderImage>, ThemeBackground, BackdropFit)> {
    if !ACTIVE.load(Ordering::Relaxed) {
        return None;
    }
    let mut rt = lock_rt();
    let resolved = ensure_compiled_locked(&mut rt, base_theme);
    let bg = resolved.background.clone();
    if !bg.is_active() {
        return None;
    }

    let transform = rt.config.backdrop_transform;
    let aspect = if target_w > 1.0 && target_h > 1.0 {
        (target_w / target_h).clamp(0.3, 4.0)
    } else {
        16.0 / 9.0
    };
    let aspect_key = if transform.fit == BackdropFit::Cover {
        (aspect * 20.0).round() as i32
    } else {
        0
    };
    let blur_key = (bg.blur_px * 10.0).round() as i32;
    let transform_key = format!(
        "f{:?}:r{}:z{}:x{}:y{}:a{}",
        transform.fit,
        transform.rotation_deg,
        transform.zoom_percent,
        transform.offset_x,
        transform.offset_y,
        aspect_key
    );
    let cache_key = if let Some(ref url) = bg.image_url {
        if let Some(file_path) = url.strip_prefix("file://") {
            let meta = std::fs::metadata(file_path).ok();
            let stamp = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let len = meta.map(|m| m.len()).unwrap_or(0);
            format!("file:{file_path}:{len}:{stamp}:b{blur_key}:{transform_key}")
        } else {
            format!("img:{url}:b{blur_key}:{transform_key}")
        }
    } else {
        let grad = bg.gradient.as_ref()?;
        format!("grad:{:.1}:{:?}", grad.angle_deg, grad.stops)
    };

    if let Some(cache) = rt.backdrop_cache.iter().find(|c| c.key == cache_key) {
        return Some((cache.image.clone(), bg, transform.fit));
    }

    let rendered = if let Some(ref url) = bg.image_url {
        let bytes = if let Some(file_path) = url.strip_prefix("file://") {
            std::fs::read(file_path).ok()?
        } else {
            let path = cached_bg_path(url)?;
            std::fs::read(&path).ok()?
        };
        build_wallpaper_render_image(&bytes, bg.blur_px, transform, aspect)?
    } else {
        let grad = bg.gradient.as_ref()?;
        build_gradient_render_image(grad)?
    };

    rt.backdrop_cache.clear();
    rt.backdrop_cache.push(BackdropCache {
        key: cache_key,
        image: rendered.clone(),
    });
    Some((rendered, bg, transform.fit))
}

fn decode_image_with_exif(bytes: &[u8]) -> Option<image::DynamicImage> {
    let decoded = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut decoder| {
            let orientation = decoder
                .orientation()
                .unwrap_or(image::metadata::Orientation::NoTransforms);
            let mut img = image::DynamicImage::from_decoder(decoder).ok()?;
            img.apply_orientation(orientation);
            Some(img)
        });
    decoded.or_else(|| image::load_from_memory(bytes).ok())
}

fn crop_with_zoom_and_pan(
    img: image::DynamicImage,
    base_w: f32,
    base_h: f32,
    transform: BackdropTransform,
) -> image::DynamicImage {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let zoom = (transform.zoom_percent.clamp(100, 250) as f32) / 100.0;
    let crop_w = (base_w / zoom).round().clamp(1.0, w as f32) as u32;
    let crop_h = (base_h / zoom).round().clamp(1.0, h as f32) as u32;
    if crop_w == w && crop_h == h {
        return img;
    }
    let max_x = w.saturating_sub(crop_w);
    let max_y = h.saturating_sub(crop_h);
    let fx = (f32::from(transform.offset_x.clamp(-50, 50)) + 50.0) / 100.0;
    let fy = (f32::from(transform.offset_y.clamp(-50, 50)) + 50.0) / 100.0;
    let x = (max_x as f32 * fx).round().clamp(0.0, max_x as f32) as u32;
    let y = (max_y as f32 * fy).round().clamp(0.0, max_y as f32) as u32;
    img.crop_imm(x, y, crop_w, crop_h)
}

fn apply_backdrop_transform(
    mut img: image::DynamicImage,
    transform: BackdropTransform,
    target_aspect: f32,
) -> image::DynamicImage {
    img = match (transform.rotation_deg / 90) % 4 {
        1 => img.rotate90(),
        2 => img.rotate180(),
        3 => img.rotate270(),
        _ => img,
    };
    let w = img.width().max(1) as f32;
    let h = img.height().max(1) as f32;
    match transform.fit {
        BackdropFit::Cover => {
            let safe_aspect = if target_aspect.is_finite() && target_aspect > 0.1 {
                target_aspect
            } else {
                w / h
            };
            let img_aspect = w / h;
            let (base_w, base_h) = if img_aspect > safe_aspect {
                (h * safe_aspect, h)
            } else {
                (w, w / safe_aspect)
            };
            crop_with_zoom_and_pan(img, base_w.min(w), base_h.min(h), transform)
        }
        BackdropFit::Stretch => {
            if transform.zoom_percent > 100 {
                crop_with_zoom_and_pan(img, w, h, transform)
            } else {
                img
            }
        }
        BackdropFit::Contain => img,
    }
}

fn build_wallpaper_render_image(
    bytes: &[u8],
    blur_px: f32,
    transform: BackdropTransform,
    target_aspect: f32,
) -> Option<Arc<RenderImage>> {
    let img = decode_image_with_exif(bytes)?;
    let img = apply_backdrop_transform(img, transform, target_aspect);
    // Keep GPU/RAM footprint lean: cap wallpaper to 1920x1080
    let img = if img.width() > 1920 || img.height() > 1080 {
        img.resize(1920, 1080, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut rgba = img.to_rgba8();
    if blur_px > 0.5 {
        // Scale down slightly before Gaussian blur for crisp, instant real-time blur!
        let small_w = (rgba.width() / 2).max(16);
        let small_h = (rgba.height() / 2).max(16);
        let small = image::imageops::resize(
            &rgba,
            small_w,
            small_h,
            image::imageops::FilterType::Triangle,
        );
        rgba = image::imageops::blur(&small, (blur_px * 0.6).clamp(0.5, 20.0));
    }
    // GPUI `RenderImage` expects straight BGRA
    for px in rgba.as_mut().as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

fn build_gradient_render_image(grad: &GradientSpec) -> Option<Arc<RenderImage>> {
    if grad.stops.len() < 2 {
        return None;
    }
    const W: u32 = 256;
    const H: u32 = 256;
    let rad = (grad.angle_deg - 90.0).to_radians();
    let dx = rad.cos();
    let dy = rad.sin();
    let mut raw = vec![0u8; (W * H * 4) as usize];
    for y in 0..H {
        let ny = y as f32 / (H - 1) as f32 - 0.5;
        for x in 0..W {
            let nx = x as f32 / (W - 1) as f32 - 0.5;
            let t = (nx * dx + ny * dy + 0.5).clamp(0.0, 1.0);
            let [r, g, b, a] = sample_gradient(&grad.stops, t);
            let idx = ((y * W + x) * 4) as usize;
            // BGRA
            raw[idx] = b;
            raw[idx + 1] = g;
            raw[idx + 2] = r;
            raw[idx + 3] = a;
        }
    }
    let buf = image::RgbaImage::from_raw(W, H, raw)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

fn sample_gradient(stops: &[(u32, f32)], t: f32) -> [u8; 4] {
    if t <= stops[0].1 {
        return unpack_bytes(stops[0].0);
    }
    for win in stops.windows(2) {
        let (c0, p0) = win[0];
        let (c1, p1) = win[1];
        if t <= p1 {
            let span = (p1 - p0).max(1e-5);
            let f = ((t - p0) / span).clamp(0.0, 1.0);
            let a = unpack_bytes(c0);
            let b = unpack_bytes(c1);
            return [
                lerp_u8(a[0], b[0], f),
                lerp_u8(a[1], b[1], f),
                lerp_u8(a[2], b[2], f),
                lerp_u8(a[3], b[3], f),
            ];
        }
    }
    unpack_bytes(stops[stops.len() - 1].0)
}

fn unpack_bytes(packed: u32) -> [u8; 4] {
    [
        ((packed >> 24) & 0xff) as u8,
        ((packed >> 16) & 0xff) as u8,
        ((packed >> 8) & 0xff) as u8,
        (packed & 0xff) as u8,
    ]
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
}

// ---- Theme Store (Curated Vencord/GitHub Catalog + BetterDiscord v3 Store + GitHub Search + Thumbnails) ----

fn apply_backdrop_overrides(
    cfg: &ThemesConfig,
    base_theme: Theme,
    allow_custom_photo: bool,
    resolved: &mut ResolvedTheme,
) {
    if allow_custom_photo
        && cfg.enabled
        && let Some(path) = &cfg.custom_backdrop_path
        && !path.trim().is_empty()
        && Path::new(path).is_file()
    {
        resolved.background.image_url = Some(format!("file://{path}"));
        resolved.background.gradient = None;
    }
    if resolved.background.is_active() {
        if let Some(pct) = cfg.backdrop_darken_percent {
            resolved.background.shading = if pct == 0 {
                None
            } else {
                let a = ((pct.min(95) as f32 / 100.0) * 255.0).round() as u32;
                Some(a)
            };
        } else if resolved.background.shading.is_none() && resolved.background.opacity >= 0.99 {
            resolved.background.shading = Some(if base_theme == Theme::Light {
                0xffff_ff40
            } else {
                0x0000_008c
            });
        }
    }
}

pub fn github_search_url(query: &str) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return GITHUB_STORE_URL.to_owned();
    }
    let mut encoded = String::with_capacity(trimmed.len());
    for byte in trimmed.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.') {
            encoded.push(*byte as char);
        } else if *byte == b' ' {
            encoded.push('+');
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    format!(
        "https://api.github.com/search/repositories?q={encoded}+topic:betterdiscord-theme&sort=stars&order=desc&per_page=30"
    )
}

pub fn parse_github_repo_url(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("github.com") {
        return None;
    }
    let mut segs = parsed.path_segments()?.filter(|s| !s.is_empty());
    let owner = segs.next()?.trim();
    let repo = segs.next()?.trim().trim_end_matches(".git");
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    if segs.next().is_some_and(|s| s == "raw" || s == "blob")
        || parsed.path().to_ascii_lowercase().ends_with(".css")
    {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

pub fn thumbnail_image(url: &str) -> Option<Arc<RenderImage>> {
    if !is_safe_https_url(url) {
        return None;
    }
    {
        let rt = lock_rt();
        if let Some(img) = rt.thumb_cache.get(url) {
            return Some(img.clone());
        }
    }
    let path = cached_thumb_path(url)?;
    let bytes = std::fs::read(&path).ok()?;
    let rendered = build_thumbnail_render_image(&bytes)?;
    let mut rt = lock_rt();
    if rt.thumb_cache.len() >= 48 {
        rt.thumb_cache.clear();
    }
    rt.thumb_cache.insert(url.to_owned(), rendered.clone());
    Some(rendered)
}

pub fn request_thumbnail_if_needed(url: &str) -> bool {
    if !is_safe_https_url(url) {
        return false;
    }
    let mut rt = lock_rt();
    if rt.thumb_cache.contains_key(url)
        || rt.thumb_failed.contains(url)
        || rt.thumb_in_flight.contains(url)
        || rt.thumb_in_flight.len() >= 8
    {
        return false;
    }
    if cached_thumb_path(url).is_some_and(|p| p.is_file()) {
        return false;
    }
    rt.thumb_in_flight.insert(url.to_owned());
    true
}

pub fn handle_thumbnail_fetched(url: &str, bytes: Option<&[u8]>) {
    let Some(data) = bytes else {
        let mut rt = lock_rt();
        rt.thumb_in_flight.remove(url);
        rt.thumb_failed.insert(url.to_owned());
        return;
    };
    if data.len() > 4 * 1024 * 1024 {
        let mut rt = lock_rt();
        rt.thumb_in_flight.remove(url);
        rt.thumb_failed.insert(url.to_owned());
        return;
    }
    if let Some(rendered) = build_thumbnail_render_image(data) {
        if let Some(path) = cached_thumb_path(url) {
            let _ = write_atomic(&path, data);
        }
        let mut rt = lock_rt();
        rt.thumb_in_flight.remove(url);
        rt.thumb_failed.remove(url);
        if rt.thumb_cache.len() >= 48 {
            rt.thumb_cache.clear();
        }
        rt.thumb_cache.insert(url.to_owned(), rendered);
    } else {
        let mut rt = lock_rt();
        rt.thumb_in_flight.remove(url);
        rt.thumb_failed.insert(url.to_owned());
    }
}

fn build_thumbnail_render_image(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let img = decode_image_with_exif(bytes)?;
    let img = if img.width() > 320 || img.height() > 180 {
        img.resize(320, 180, image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let mut rgba = img.to_rgba8();
    for px in rgba.as_mut().as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}

pub fn curated_store_entries() -> Vec<StoreEntry> {
    type CuratedRow = (
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static str,
        &'static [&'static str],
    );
    let entries: &[CuratedRow] = &[
        (
            "catppuccin-mocha",
            "Catppuccin Mocha",
            "Catppuccin",
            "Soothing pastel dark theme for Discord (Mocha flavor).",
            "https://catppuccin.github.io/discord/dist/catppuccin-mocha.theme.css",
            "https://opengraph.githubassets.com/1/catppuccin/discord",
            &["Dark", "Pastel", "Vencord"],
        ),
        (
            "catppuccin-macchiato",
            "Catppuccin Macchiato",
            "Catppuccin",
            "Warm mid-dark pastel palette for Discord (Macchiato flavor).",
            "https://catppuccin.github.io/discord/dist/catppuccin-macchiato.theme.css",
            "https://opengraph.githubassets.com/1/catppuccin/discord",
            &["Dark", "Pastel", "Vencord"],
        ),
        (
            "catppuccin-frappe",
            "Catppuccin Frappe",
            "Catppuccin",
            "Muted, soft dark pastel palette for Discord (Frappe flavor).",
            "https://catppuccin.github.io/discord/dist/catppuccin-frappe.theme.css",
            "https://opengraph.githubassets.com/1/catppuccin/discord",
            &["Dark", "Pastel", "Vencord"],
        ),
        (
            "catppuccin-latte",
            "Catppuccin Latte",
            "Catppuccin",
            "Crisp pastel light theme for Discord (Latte flavor).",
            "https://catppuccin.github.io/discord/dist/catppuccin-latte.theme.css",
            "https://opengraph.githubassets.com/1/catppuccin/discord",
            &["Light", "Pastel", "Vencord"],
        ),
        (
            "midnight",
            "Midnight",
            "refact0r",
            "Modern customizable dark Discord theme with rounded accents.",
            "https://raw.githubusercontent.com/refact0r/midnight-discord/master/themes/midnight.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/midnight-discord",
            &["Dark", "Modern", "Vencord"],
        ),
        (
            "midnight-catppuccin-mocha",
            "Midnight (Catppuccin Mocha)",
            "refact0r",
            "Midnight theme flavored with the Catppuccin Mocha palette.",
            "https://raw.githubusercontent.com/refact0r/midnight-discord/master/themes/flavors/midnight-catppuccin-mocha.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/midnight-discord",
            &["Dark", "Pastel", "Vencord"],
        ),
        (
            "midnight-tokyo-night",
            "Midnight (Tokyo Night)",
            "refact0r",
            "Midnight theme flavored with deep Tokyo Night blues and purples.",
            "https://raw.githubusercontent.com/refact0r/midnight-discord/master/themes/flavors/midnight-tokyo-night.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/midnight-discord",
            &["Dark", "Blue", "Vencord"],
        ),
        (
            "midnight-rose-pine",
            "Midnight (Rose Pine)",
            "refact0r",
            "All natural pine, faux fur and a bit of soho vibes.",
            "https://raw.githubusercontent.com/refact0r/midnight-discord/master/themes/flavors/midnight-rose-pine.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/midnight-discord",
            &["Dark", "Minimal", "Vencord"],
        ),
        (
            "midnight-nord",
            "Midnight (Nord)",
            "refact0r",
            "Arctic, north-bluish clean dark color palette.",
            "https://raw.githubusercontent.com/refact0r/midnight-discord/master/themes/flavors/midnight-nord.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/midnight-discord",
            &["Dark", "Blue", "Vencord"],
        ),
        (
            "midnight-background",
            "Midnight (Wallpaper)",
            "refact0r",
            "Midnight theme with translucent panels over a custom background image.",
            "https://raw.githubusercontent.com/refact0r/midnight-discord/master/themes/flavors/midnight-background.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/midnight-discord",
            &["Dark", "Wallpaper", "Vencord"],
        ),
        (
            "system24",
            "System24",
            "refact0r",
            "TUI-inspired monospace dark theme with crisp contrast.",
            "https://raw.githubusercontent.com/refact0r/system24/main/theme/system24.theme.css",
            "https://opengraph.githubassets.com/1/refact0r/system24",
            &["Dark", "Minimal", "Vencord"],
        ),
        (
            "clearvision-v7",
            "ClearVision v7",
            "ClearVision Team",
            "Classic customizable translucent theme with wallpaper backdrop.",
            "https://raw.githubusercontent.com/ClearVision/ClearVision-v7/master/ClearVision-v7-BetterDiscord.theme.css",
            "https://opengraph.githubassets.com/1/ClearVision/ClearVision-v7",
            &["Wallpaper", "Glass", "BetterDiscord"],
        ),
        (
            "comfy",
            "Comfy",
            "Comfy-Themes",
            "Stay comfy while talking to your friends with soft rounded panels.",
            "https://raw.githubusercontent.com/Comfy-Themes/Discord/master/BetterDiscord/comfy.theme.css",
            "https://opengraph.githubassets.com/1/Comfy-Themes/Discord",
            &["Dark", "Cozy", "GitHub"],
        ),
        (
            "amoled-cord",
            "AMOLED-Cord",
            "LuckFire",
            "True black OLED-friendly Discord theme.",
            "https://raw.githubusercontent.com/LuckFire/amoled-cord/main/amoled-cord.theme.css",
            "https://opengraph.githubassets.com/1/LuckFire/amoled-cord",
            &["AMOLED", "Dark", "GitHub"],
        ),
        (
            "material-discord",
            "Material Discord",
            "CapnKitten",
            "Clean Google Material You inspired Discord theme.",
            "https://raw.githubusercontent.com/CapnKitten/Material-Discord/master/Material-Discord.theme.css",
            "https://opengraph.githubassets.com/1/CapnKitten/Material-Discord",
            &["Material", "Modern", "GitHub"],
        ),
        (
            "translucence",
            "Translucence",
            "CapnKitten",
            "Translucent glassmorphism Discord theme with wallpaper support.",
            "https://raw.githubusercontent.com/CapnKitten/BetterDiscord/master/Themes/Translucence/Translucence.theme.css",
            "https://opengraph.githubassets.com/1/CapnKitten/BetterDiscord",
            &["Wallpaper", "Glass", "GitHub"],
        ),
    ];
    entries
        .iter()
        .map(|&(id, name, author, desc, url, preview, tags)| StoreEntry {
            id: id.to_owned(),
            name: name.to_owned(),
            author: author.to_owned(),
            version: String::new(),
            description: desc.to_owned(),
            download_url: url.to_owned(),
            preview_url: Some(preview.to_owned()),
            repo: None,
            default_branch: None,
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
            curated: true,
            source: StoreSource::Curated,
            downloads: 0,
            stars: 0,
        })
        .collect()
}

pub fn store_snapshot() -> (Vec<StoreEntry>, bool, Option<String>) {
    let rt = lock_rt();
    let mut combined = curated_store_entries();
    let mut seen: HashSet<String> = combined
        .iter()
        .map(|e| e.name.to_ascii_lowercase())
        .collect();
    for remote in &rt.store_remote {
        if seen.insert(remote.name.to_ascii_lowercase()) {
            combined.push(remote.clone());
        }
    }
    for gh in &rt.github_remote {
        if seen.insert(gh.name.to_ascii_lowercase()) {
            combined.push(gh.clone());
        }
    }
    let loading = rt.store_loading || rt.github_loading;
    let err = rt.store_error.clone().or_else(|| rt.github_error.clone());
    (combined, loading, err)
}

pub fn mark_store_loading() -> bool {
    let mut rt = lock_rt();
    if rt.store_loading || !rt.store_remote.is_empty() {
        return false;
    }
    rt.store_loading = true;
    rt.store_error = None;
    true
}

pub fn mark_github_loading(force: bool) -> bool {
    let mut rt = lock_rt();
    if rt.github_loading || (!force && !rt.github_remote.is_empty()) {
        return false;
    }
    rt.github_loading = true;
    rt.github_error = None;
    true
}

pub fn parse_betterdiscord_store_json(bytes: &[u8]) -> anyhow::Result<Vec<StoreEntry>> {
    let list: Vec<serde_json::Value> = serde_json::from_slice(bytes)?;
    let mut out = Vec::new();
    for item in list {
        let Some(name) = item["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let id = item["id"]
            .as_i64()
            .map(|n| n.to_string())
            .or_else(|| item["id"].as_str().map(str::to_owned))
            .unwrap_or_else(|| name.to_ascii_lowercase().replace(' ', "-"));
        let author = item["author"]["display_name"]
            .as_str()
            .or_else(|| item["author"]["github_name"].as_str())
            .or_else(|| item["author"].as_str())
            .unwrap_or("Unknown")
            .to_owned();
        let version = item["version"].as_str().unwrap_or("").to_owned();
        let description = item["description"].as_str().unwrap_or("").to_owned();
        let download_url = item["latest_source_url"]
            .as_str()
            .filter(|u| is_safe_https_url(u))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("https://betterdiscord.app/Download?id={id}"));
        let preview_url = item["thumbnail_url"].as_str().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.starts_with('/') {
                Some(format!("https://betterdiscord.app{trimmed}"))
            } else if is_safe_https_url(trimmed) {
                Some(trimmed.to_owned())
            } else {
                None
            }
        });
        let downloads = item["downloads"].as_u64().unwrap_or(0);
        let tags: Vec<String> = item["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .take(4)
                    .collect()
            })
            .unwrap_or_else(|| vec!["BetterDiscord".to_owned()]);
        out.push(StoreEntry {
            id: format!("bd-{id}"),
            name: name.to_owned(),
            author,
            version,
            description,
            download_url,
            preview_url,
            repo: None,
            default_branch: None,
            tags,
            curated: false,
            source: StoreSource::BetterDiscord,
            downloads,
            stars: 0,
        });
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.downloads));
    Ok(out)
}

pub fn parse_github_store_json(bytes: &[u8]) -> anyhow::Result<Vec<StoreEntry>> {
    let val: serde_json::Value = serde_json::from_slice(bytes)?;
    let items = val["items"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("GitHub response has no items array"))?;
    let mut out = Vec::new();
    for item in items {
        let Some(full_name) = item["full_name"].as_str().filter(|s| s.contains('/')) else {
            continue;
        };
        let name = item["name"].as_str().unwrap_or(full_name).trim();
        let author = item["owner"]["login"]
            .as_str()
            .unwrap_or("GitHub")
            .to_owned();
        let description = item["description"].as_str().unwrap_or("").to_owned();
        let default_branch = item["default_branch"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("main")
            .to_owned();
        let stars = item["stargazers_count"].as_u64().unwrap_or(0);
        let mut tags: Vec<String> = item["topics"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .filter(|t| t != "betterdiscord-theme" && t != "vencord-theme" && t != "discord")
                    .take(3)
                    .collect()
            })
            .unwrap_or_default();
        if tags.is_empty() {
            tags.push("GitHub".to_owned());
        }
        out.push(StoreEntry {
            id: format!("gh-{}", full_name.replace('/', "-").to_ascii_lowercase()),
            name: name.to_owned(),
            author,
            version: String::new(),
            description,
            download_url: String::new(),
            preview_url: Some(format!("https://opengraph.githubassets.com/1/{full_name}")),
            repo: Some(full_name.to_owned()),
            default_branch: Some(default_branch),
            tags,
            curated: false,
            source: StoreSource::GitHub,
            downloads: 0,
            stars,
        });
    }
    Ok(out)
}

pub fn pick_theme_css_from_github_tree(
    bytes: &[u8],
    repo: &str,
    branch: &str,
) -> anyhow::Result<String> {
    let val: serde_json::Value = serde_json::from_slice(bytes)?;
    let tree = val["tree"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("GitHub tree response has no tree array"))?;
    let repo_short = repo.rsplit('/').next().unwrap_or(repo).to_ascii_lowercase();
    let mut candidates: Vec<&str> = tree
        .iter()
        .filter(|e| e["type"].as_str() == Some("blob"))
        .filter_map(|e| e["path"].as_str())
        .filter(|p| p.to_ascii_lowercase().ends_with(".theme.css"))
        .collect();
    if candidates.is_empty() {
        anyhow::bail!("No .theme.css file found in {repo}");
    }
    candidates.sort_by_key(|p| {
        let lower = p.to_ascii_lowercase();
        let depth = p.matches('/').count();
        let penalty = usize::from(lower.contains("legacy") || lower.contains("old"));
        let matches_repo = usize::from(!lower.contains(&repo_short));
        (penalty, matches_repo, depth, p.len())
    });
    let chosen = candidates[0];
    Ok(format!(
        "https://raw.githubusercontent.com/{repo}/{branch}/{chosen}"
    ))
}

pub fn apply_store_catalog_response(bytes: Option<&[u8]>, err: Option<&str>) {
    let mut rt = lock_rt();
    rt.store_loading = false;
    let Some(data) = bytes else {
        rt.store_error = Some(
            err.unwrap_or("Could not load BetterDiscord Theme Store.")
                .to_owned(),
        );
        return;
    };
    match parse_betterdiscord_store_json(data) {
        Ok(entries) => {
            rt.store_remote = entries;
            rt.store_error = None;
        }
        Err(e) => {
            rt.store_error = Some(format!("Failed to parse Theme Store catalog: {e}"));
        }
    }
}

pub fn apply_github_catalog_response(bytes: Option<&[u8]>, err: Option<&str>) {
    let mut rt = lock_rt();
    rt.github_loading = false;
    let Some(data) = bytes else {
        rt.github_error = Some(
            err.unwrap_or("Could not load GitHub themes.")
                .to_owned(),
        );
        return;
    };
    match parse_github_store_json(data) {
        Ok(entries) => {
            rt.github_remote = entries;
            rt.github_error = None;
        }
        Err(e) => {
            rt.github_error = Some(format!("Failed to parse GitHub catalog: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_betterdiscord_store_payload_sorted_by_downloads() {
        let json = br#"[
            {"id": 10, "name": "Alpha", "author": {"display_name": "DevA"}, "version": "1.0", "description": "Desc A", "downloads": 500, "tags": ["Dark"], "latest_source_url": "https://raw.githubusercontent.com/a/b/main/alpha.theme.css", "thumbnail_url": "/image/1617"},
            {"id": 20, "name": "Beta", "author": {"github_name": "DevB"}, "version": "2.1", "description": "Desc B", "downloads": 2500, "tags": ["Light"]}
        ]"#;
        let entries = parse_betterdiscord_store_json(json).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "Beta");
        assert_eq!(entries[0].author, "DevB");
        assert_eq!(entries[0].download_url, "https://betterdiscord.app/Download?id=20");
        assert_eq!(entries[1].name, "Alpha");
        assert_eq!(
            entries[1].download_url,
            "https://raw.githubusercontent.com/a/b/main/alpha.theme.css"
        );
        assert_eq!(
            entries[1].preview_url.as_deref(),
            Some("https://betterdiscord.app/image/1617")
        );
    }

    #[test]
    fn parses_github_store_and_picks_theme_css_from_tree() {
        let search_json = br#"{
            "items": [{
                "name": "system24",
                "full_name": "refact0r/system24",
                "owner": {"login": "refact0r"},
                "description": "TUI theme",
                "default_branch": "main",
                "stargazers_count": 2482,
                "topics": ["betterdiscord-theme", "tui"]
            }]
        }"#;
        let entries = parse_github_store_json(search_json).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].repo.as_deref(), Some("refact0r/system24"));
        assert_eq!(entries[0].stars, 2482);
        assert_eq!(
            entries[0].preview_url.as_deref(),
            Some("https://opengraph.githubassets.com/1/refact0r/system24")
        );

        let tree_json = br#"{
            "tree": [
                {"path": "README.md", "type": "blob"},
                {"path": "legacy/old.theme.css", "type": "blob"},
                {"path": "theme/system24.theme.css", "type": "blob"}
            ]
        }"#;
        let raw_url = pick_theme_css_from_github_tree(tree_json, "refact0r/system24", "main").unwrap();
        assert_eq!(
            raw_url,
            "https://raw.githubusercontent.com/refact0r/system24/main/theme/system24.theme.css"
        );
        assert_eq!(
            parse_github_repo_url("https://github.com/refact0r/system24"),
            Some(("refact0r".to_owned(), "system24".to_owned()))
        );
        assert_eq!(
            parse_github_repo_url("https://github.com/refact0r/system24/raw/main/theme/system24.theme.css"),
            None
        );
    }

    #[test]
    fn backdrop_darken_percent_and_default_scrim_apply_cleanly() {
        let mut resolved = compile_stylesheets(
            &[":root { --background-image: url('https://example.com/bg.jpg'); }"],
            Theme::Darker,
        );
        let auto_cfg = ThemesConfig::default();
        apply_backdrop_overrides(&auto_cfg, Theme::Darker, false, &mut resolved);
        assert_eq!(resolved.background.shading, Some(0x0000_008c));

        let custom_cfg = ThemesConfig {
            backdrop_darken_percent: Some(70),
            ..Default::default()
        };
        apply_backdrop_overrides(&custom_cfg, Theme::Darker, false, &mut resolved);
        assert_eq!(resolved.background.shading, Some(179));

        let zero_cfg = ThemesConfig {
            backdrop_darken_percent: Some(0),
            ..Default::default()
        };
        apply_backdrop_overrides(&zero_cfg, Theme::Darker, false, &mut resolved);
        assert_eq!(resolved.background.shading, None);
    }

    #[test]
    fn curated_store_catalog_has_valid_https_urls() {
        let entries = curated_store_entries();
        assert!(entries.len() >= 10);
        for e in &entries {
            assert!(is_safe_https_url(&e.download_url), "bad url: {}", e.download_url);
        }
    }

    #[test]
    fn gradient_render_image_builds_clean_bgra_frame() {
        let grad = GradientSpec {
            angle_deg: 135.0,
            stops: vec![(0x1e1e_2eff, 0.0), (0xcba6_f7ff, 1.0)],
        };
        let img = build_gradient_render_image(&grad);
        assert!(img.is_some());
    }

    #[test]
    fn migrates_legacy_css_theme_url_and_quick_css() {
        let legacy = LegacyCssTheme {
            enabled: true,
            source: "https://clearvision.github.io/ClearVision-v7/ClearVision_v7.theme.css".into(),
            raw_css: String::new(),
            quick_css: ":root { --main-color: #ff0000; }".into(),
        };
        let mut cfg = ThemesConfig::default();
        assert!(migrate_legacy_css_theme_into(&legacy, &mut cfg, None));
        assert!(cfg.enabled);
        assert_eq!(
            cfg.online_urls,
            vec!["https://clearvision.github.io/ClearVision-v7/ClearVision_v7.theme.css"]
        );
        assert!(cfg.quick_css_enabled);
        assert_eq!(cfg.quick_css, ":root { --main-color: #ff0000; }");
    }

    #[test]
    fn migrates_legacy_local_css_theme_to_themes_dir() {
        let dir = std::env::temp_dir().join(format!("gc-legacy-theme-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let legacy = LegacyCssTheme {
            enabled: true,
            source: r"C:\Users\Test\ClearVision.theme.css".into(),
            raw_css: ":root { --main-color: #2780e6; }".into(),
            quick_css: String::new(),
        };
        let mut cfg = ThemesConfig::default();
        assert!(migrate_legacy_css_theme_into(&legacy, &mut cfg, Some(&dir)));
        assert_eq!(cfg.enabled_files, vec!["ClearVision.theme.css"]);
        assert_eq!(
            std::fs::read_to_string(dir.join("ClearVision.theme.css")).unwrap(),
            ":root { --main-color: #2780e6; }"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backdrop_transform_rotates_crops_and_deserializes_legacy_config() {
        let legacy_json = br#"{"enabled":true,"enabled_files":[],"online_urls":[]}"#;
        let parsed: ThemesConfig = serde_json::from_slice(legacy_json).unwrap();
        assert_eq!(parsed.backdrop_transform, BackdropTransform::default());

        let img = image::DynamicImage::new_rgba8(200, 100);
        let rotated = apply_backdrop_transform(
            img.clone(),
            BackdropTransform {
                fit: BackdropFit::Stretch,
                rotation_deg: 90,
                ..Default::default()
            },
            16.0 / 9.0,
        );
        assert_eq!((rotated.width(), rotated.height()), (100, 200));

        let covered = apply_backdrop_transform(
            img.clone(),
            BackdropTransform {
                fit: BackdropFit::Cover,
                ..Default::default()
            },
            1.0,
        );
        assert_eq!((covered.width(), covered.height()), (100, 100));

        let zoomed = apply_backdrop_transform(
            img,
            BackdropTransform {
                fit: BackdropFit::Cover,
                zoom_percent: 200,
                offset_x: 50,
                offset_y: -50,
                ..Default::default()
            },
            1.0,
        );
        assert_eq!((zoomed.width(), zoomed.height()), (50, 50));
    }
}
