//! A file from an address outside the API routes (an attachment to save, a sound, a video): through the Discord
//! client ([`crate::chromium`]) for a Discord host, the plain client ([`crate::plain`]) for any other.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// How a file is fetched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Fetch {
    /// The largest body read; a longer one fails with [`Failure::TooLarge`].
    pub max_bytes: usize,
    pub timeout: Option<Duration>,
    /// The redirects followed (0: none).
    pub redirects: usize,
    /// Whether a redirect must stay on `https`.
    pub https_redirects: bool,
}

impl Default for Fetch {
    /// Up to ten redirects, as a browser follows them, no timeout and no size limit.
    fn default() -> Self {
        Self {
            max_bytes: usize::MAX,
            timeout: None,
            redirects: 10,
            https_redirects: false,
        }
    }
}

/// A fetched file and its `Content-Type` (empty when the answer names none).
#[derive(Debug)]
pub struct File {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Failure {
    #[error("status {0}")]
    Status(u16),
    #[error("file too large")]
    TooLarge,
    /// The request failed on the wire; the text shows no query of the address.
    #[error("{0}")]
    Transport(String),
}

#[derive(Clone)]
enum Http {
    Chromium(wreq::Client),
    Plain(reqwest::Client),
}

fn chromium_with(fetch: Fetch, compact: bool, use_proxy: bool) -> Result<wreq::Client, Failure> {
    let https = fetch.https_redirects;
    let limit = fetch.redirects;
    let base = if use_proxy {
        crate::chromium::builder_for(compact)
    } else {
        crate::chromium::builder_for_direct(compact)
    };
    let mut builder = base.redirect(if limit == 0 {
        wreq::redirect::Policy::none()
    } else {
        wreq::redirect::Policy::custom(move |attempt| {
            if attempt.previous.len() > limit {
                attempt.error("too many redirects")
            } else if https && attempt.uri.scheme_str() != Some("https") {
                attempt.error("refusing non-HTTPS redirect")
            } else if attempt
                .previous
                .last()
                .is_some_and(|previous| crate::chromium::may_follow(previous, &attempt.uri))
            {
                attempt.follow()
            } else {
                attempt.error("redirect away from Discord refused")
            }
        })
    });
    if let Some(timeout) = fetch.timeout {
        builder = builder.timeout(timeout);
    }
    builder
        .build()
        .map_err(|error| Failure::Transport(crate::redact::text(&error.to_string()).into_owned()))
}

fn plain_with(fetch: Fetch, use_proxy: bool) -> Result<reqwest::Client, Failure> {
    let https = fetch.https_redirects;
    let limit = fetch.redirects;
    let base = if use_proxy {
        crate::plain::builder()
    } else {
        crate::plain::direct_builder()
    };
    let mut builder = base.redirect(if limit == 0 {
        reqwest::redirect::Policy::none()
    } else {
        reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() > limit {
                attempt.error("too many redirects")
            } else if https && attempt.url().scheme() != "https" {
                attempt.error("refusing non-HTTPS redirect")
            } else {
                attempt.follow()
            }
        })
    });
    if let Some(timeout) = fetch.timeout {
        builder = builder.timeout(timeout);
    }
    builder
        .build()
        .map_err(|error| Failure::Transport(crate::redact::text(&error.to_string()).into_owned()))
}

type ClientCache = Mutex<HashMap<(bool, bool, u64, Fetch), Http>>;

/// One client per `(discord, compact, proxy_gen, Fetch)`, kept for the run so downloads pick up compact TLS and
/// proxy changes immediately.
fn client_for(url: &str, fetch: Fetch, compact: bool) -> Result<Http, Failure> {
    static CLIENTS: OnceLock<ClientCache> = OnceLock::new();
    let discord = crate::plain::is_discord_url(url);
    let compact = discord && (compact || crate::chromium::compact_tls_active());
    let pgen = crate::proxy::generation();
    let mut clients = CLIENTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, _, gen_id, _), _| *gen_id == pgen);
    if let Some(known) = clients.get(&(discord, compact, pgen, fetch)) {
        return Ok(known.clone());
    }
    let made = if discord {
        Http::Chromium(chromium_with(fetch, compact, true)?)
    } else {
        Http::Plain(plain_with(fetch, true)?)
    };
    clients.insert((discord, compact, pgen, fetch), made.clone());
    Ok(made)
}

fn direct_client_for(url: &str, fetch: Fetch) -> Result<Http, Failure> {
    let discord = crate::plain::is_discord_url(url);
    if discord {
        Ok(Http::Chromium(chromium_with(
            fetch,
            crate::chromium::compact_tls_active(),
            false,
        )?))
    } else {
        Ok(Http::Plain(plain_with(fetch, false)?))
    }
}

fn transport(error: impl std::fmt::Display) -> Failure {
    Failure::Transport(crate::redact::text(&error.to_string()).into_owned())
}

async fn read_wreq_file(response: wreq::Response, fetch: Fetch) -> Result<File, Failure> {
    let content_length = response.content_length();
    let content_type = check(
        response.status(),
        response.headers(),
        content_length,
        fetch,
    )?;
    let mut stream = std::pin::pin!(response.bytes_stream());
    let cap = content_length
        .map(|len| (len as usize).min(fetch.max_bytes))
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(cap);
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        append(&mut bytes, &chunk.map_err(transport)?, fetch)?;
    }
    Ok(File {
        bytes,
        content_type,
    })
}

/// `GET url` (rewritten onto the replay server in a replay run), its body read up to `fetch.max_bytes`. The client is
/// chosen on the address the app asked for.
pub async fn get(url: &str, fetch: Fetch) -> Result<File, Failure> {
    let target = dc_proto::replay::rewrite(url).into_owned();
    let primary_compact = crate::chromium::compact_tls_active();
    let http = client_for(url, fetch, primary_compact)?;
    match get_with_client(url, &target, fetch, http, primary_compact, true).await {
        Ok(file) => Ok(file),
        Err(Failure::Transport(err))
            if crate::proxy::is_enabled()
                && crate::proxy::fallback_to_direct()
                && !crate::proxy::is_loopback_url(url) =>
        {
            tracing::warn!("proxy download failed ({err}); falling back to direct connection");
            let direct = direct_client_for(url, fetch)?;
            get_with_client(url, &target, fetch, direct, primary_compact, false).await
        }
        Err(err) => Err(err),
    }
}

async fn get_with_client(
    url: &str,
    target: &str,
    fetch: Fetch,
    http: Http,
    primary_compact: bool,
    allow_cache_hedge: bool,
) -> Result<File, Failure> {
    const COMPACT_HEDGE_AFTER: Duration = Duration::from_millis(1000);
    match http {
        Http::Chromium(client) => {
            if !target.starts_with("https://") || primary_compact {
                let response = client.get(target).send().await.map_err(transport)?;
                return read_wreq_file(response, fetch).await;
            }
            let first = client.get(target).send();
            tokio::pin!(first);
            let first_err = tokio::select! {
                res = &mut first => match res {
                    Ok(response) => return read_wreq_file(response, fetch).await,
                    Err(err) if !(err.is_connect() || err.is_timeout()) => {
                        return Err(transport(err));
                    }
                    Err(err) => Some(err),
                },
                () = tokio::time::sleep(COMPACT_HEDGE_AFTER) => None,
            };
            let compact_client = if allow_cache_hedge {
                let Http::Chromium(c) = client_for(url, fetch, true)? else {
                    unreachable!("discord url uses chromium client");
                };
                c
            } else {
                chromium_with(fetch, true, false)?
            };
            let second = compact_client.get(target).send();
            if let Some(err) = first_err {
                return match second.await {
                    Ok(response) => {
                        crate::chromium::enable_compact_tls_fallback();
                        read_wreq_file(response, fetch).await
                    }
                    Err(_) => Err(transport(err)),
                };
            }
            tokio::pin!(second);
            let response = tokio::select! {
                res = &mut first => match res {
                    Ok(response) => response,
                    Err(_) => {
                        let response = second.await.map_err(transport)?;
                        crate::chromium::enable_compact_tls_fallback();
                        response
                    }
                },
                res = &mut second => match res {
                    Ok(response) => {
                        crate::chromium::enable_compact_tls_fallback();
                        response
                    }
                    Err(_) => first.await.map_err(transport)?,
                },
            };
            read_wreq_file(response, fetch).await
        }
        Http::Plain(client) => {
            let mut response = client.get(target).send().await.map_err(transport)?;
            let content_length = response.content_length();
            let content_type = check(
                response.status(),
                response.headers(),
                content_length,
                fetch,
            )?;
            let cap = content_length
                .map(|len| (len as usize).min(fetch.max_bytes))
                .unwrap_or(0);
            let mut bytes = Vec::with_capacity(cap);
            while let Some(chunk) = response.chunk().await.map_err(transport)? {
                append(&mut bytes, &chunk, fetch)?;
            }
            Ok(File {
                bytes,
                content_type,
            })
        }
    }
}

/// The answer's status and announced length checked, its `Content-Type` read.
fn check(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    length: Option<u64>,
    fetch: Fetch,
) -> Result<String, Failure> {
    if !status.is_success() {
        return Err(Failure::Status(status.as_u16()));
    }
    if length.is_some_and(|size| size > fetch.max_bytes as u64) {
        return Err(Failure::TooLarge);
    }
    Ok(headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned())
}

fn append(bytes: &mut Vec<u8>, chunk: &[u8], fetch: Fetch) -> Result<(), Failure> {
    if chunk.len() > fetch.max_bytes - bytes.len() {
        return Err(Failure::TooLarge);
    }
    bytes.extend_from_slice(chunk);
    Ok(())
}
