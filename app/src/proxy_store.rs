//! Persistence for the user's proxy configuration in `storage.json`.

use dc_http::proxy::{self, ProxyConfig};

const STORAGE_KEY: &str = "proxy";

pub fn load() -> ProxyConfig {
    crate::storage::get(STORAGE_KEY)
        .and_then(|value| serde_json::from_value::<ProxyConfig>(value).ok())
        .unwrap_or_default()
}

pub fn load_and_apply() {
    let config = load();
    if config.enabled {
        tracing::info!(
            scheme = config.scheme.label(),
            host = config.host.trim(),
            port = config.port,
            fallback_to_direct = config.fallback_to_direct,
            "loaded proxy configuration"
        );
    }
    proxy::set(config);
}

pub fn save_and_apply(config: ProxyConfig) -> u64 {
    let gen_id = proxy::set(config.clone());
    if !crate::storage::settings_writes_blocked()
        && let Ok(value) = serde_json::to_value(&config)
    {
        crate::storage::set(STORAGE_KEY, value);
        crate::storage::flush();
    }
    gen_id
}
