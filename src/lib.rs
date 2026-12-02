//! Full-page cache for guest `GET` requests in Laravel for Rust, with runtime controls:
//! pause/resume, flush (version bump), forget one path, and hit/miss stats.
//!
//! Requests carrying visitor state (an `Authorization` header, a `remember_*` cookie or a
//! logged-in session) always bypass the cache. Only `200` responses without `no-store` and without
//! non-routine cookies are stored.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use laravel::axum::body::{Body, to_bytes};
use laravel::axum::http::{HeaderMap, HeaderValue, Method, header};
use laravel::config::{Config, Env};
use laravel::container::{Inject, Registrar};
use laravel::foundation::ServiceProvider;
use laravel::http::{Next, Request, Response, middleware};

/// Package config, read from `PAGE_CACHE_*` env vars.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageCacheConfig {
    /// `PAGE_CACHE_ENABLED`, default true.
    pub enabled: bool,
    /// `PAGE_CACHE_TTL` (seconds), default 3600, 0 = until flushed.
    pub ttl: Duration,
    /// `PAGE_CACHE_INCLUDE_QUERY_STRING`, default true (sorted, so `?a&b` = `?b&a`).
    pub include_query_string: bool,
    /// Vary the key by the `theme` cookie (`light` vs anything else). Default `Some("theme")`.
    pub theme_cookie: Option<String>,
    /// Vary the key by normalized `Accept-Encoding`. Default true.
    pub vary_accept_encoding: bool,
    /// `PAGE_CACHE_EARLY_S_MAXAGE`: when > 0, hits get `Cache-Control: public, s-maxage=N`.
    pub s_maxage: u64,
}

impl Default for PageCacheConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            ttl: Duration::from_secs(3600),
            include_query_string: true,
            theme_cookie: Some("theme".into()),
            vary_accept_encoding: true,
            s_maxage: 0,
        }
    }
}

#[derive(Debug, Clone)]
struct Page {
    body: Bytes,
    headers: HeaderMap,
    stored: Instant,
}

/// Hit/miss counters and state.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    pub enabled: bool,
    pub paused: bool,
    pub version: u64,
    pub hits: u64,
    pub misses: u64,
    pub hit_ratio: Option<f64>,
}

/// The page cache (per process).
#[derive(Debug, Default)]
pub struct PageCache {
    config: PageCacheConfig,
    paused: AtomicBool,
    version: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    // ponytail: per-process memory; move to laravel cache to share pages across workers.
    pages: Mutex<HashMap<String, Page>>,
    path_versions: Mutex<HashMap<String, u64>>,
}

impl PageCache {
    #[must_use]
    pub fn new(config: PageCacheConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.config.enabled && !self.paused.load(Ordering::Relaxed)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
    }

    /// Drop every page and reset the counters.
    pub fn flush(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut pages) = self.pages.lock() {
            pages.clear();
        }
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
    }

    /// Invalidate one path (all its query/theme/encoding variants).
    pub fn forget(&self, path: &str) {
        if let Ok(mut versions) = self.path_versions.lock() {
            *versions.entry(normalize_path(path)).or_default() += 1;
        }
    }

    #[must_use]
    pub fn stats(&self) -> Stats {
        let hits = self.hits.load(Ordering::Relaxed);
        let misses = self.misses.load(Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss)]
        let hit_ratio = (hits + misses > 0).then(|| hits as f64 / (hits + misses) as f64);
        Stats {
            enabled: self.config.enabled,
            paused: self.paused.load(Ordering::Relaxed),
            version: self.version.load(Ordering::Relaxed),
            hits,
            misses,
            hit_ratio,
        }
    }

    fn key(&self, request: &Request) -> String {
        let path = normalize_path(request.path());
        let path_version = self
            .path_versions
            .lock()
            .ok()
            .and_then(|v| v.get(&path).copied())
            .unwrap_or(0);
        let mut key = format!("page:{}", self.version.load(Ordering::Relaxed));
        if let Some(cookie) = &self.config.theme_cookie {
            let theme = if request.cookie(cookie).as_deref() == Some("light") {
                "light"
            } else {
                "dark"
            };
            key.push(':');
            key.push_str(theme);
        }
        if self.config.vary_accept_encoding {
            key.push(':');
            key.push_str(&normalize_accept_encoding(
                request.header("accept-encoding").unwrap_or_default(),
            ));
        }
        key.push_str(&format!(":{path}.{path_version}"));
        if self.config.include_query_string
            && let Some(query) = request.uri().query().filter(|q| !q.is_empty())
        {
            let mut pairs: Vec<&str> = query.split('&').collect();
            pairs.sort_unstable();
            key.push('?');
            key.push_str(&pairs.join("&"));
        }
        key
    }

    fn get(&self, key: &str) -> Option<Page> {
        let page = self.pages.lock().ok()?.get(key).cloned()?;
        (self.config.ttl.is_zero() || page.stored.elapsed() < self.config.ttl).then_some(page)
    }
}

/// `/` for the root, else the path without slashes at the ends.
#[must_use]
pub fn normalize_path(path: &str) -> String {
    let path = path
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_matches('/');
    if path.is_empty() {
        "/".into()
    } else {
        path.into()
    }
}

/// Sorted, de-duplicated encodings without q-values (`br+gzip`), `identity` when empty.
#[must_use]
pub fn normalize_accept_encoding(value: &str) -> String {
    let mut tokens: Vec<String> = value
        .split(',')
        .map(|part| {
            part.split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_lowercase()
        })
        .filter(|t| !t.is_empty())
        .collect();
    tokens.sort();
    tokens.dedup();
    if tokens.is_empty() {
        "identity".into()
    } else {
        tokens.join("+")
    }
}

/// Session key the `web` guard stores the logged-in user under.
// ponytail: mirrors laravel-rust's private `auth::SESSION_KEY`; other guards aren't detected.
const AUTH_SESSION_KEY: &str = "_auth.web";

/// An `Authorization` header, a `remember_*` cookie or a logged-in session means a personal page.
/// Guests with a plain session (every `web` visitor after the first request) stay cacheable.
fn carries_visitor_state(request: &Request) -> bool {
    request.header("authorization").is_some()
        || request
            .header("cookie")
            .unwrap_or_default()
            .split(';')
            .filter_map(|pair| pair.split('=').next())
            .any(|name| name.trim().starts_with("remember_"))
        || request
            .session()
            .is_ok_and(|session| session.has(AUTH_SESSION_KEY))
}

/// Cookies other than the session and `XSRF-TOKEN` mean the response is personal.
fn only_routine_cookies(headers: &HeaderMap) -> bool {
    headers.get_all(header::SET_COOKIE).iter().all(|value| {
        let name = value
            .to_str()
            .unwrap_or_default()
            .split('=')
            .next()
            .unwrap_or_default()
            .trim();
        name.ends_with("_session") || name == "XSRF-TOKEN"
    })
}

/// Middleware: serve guest `GET` pages from the cache, storing cacheable misses.
#[middleware]
pub async fn cache_page(
    cache: Inject<PageCache>,
    request: Request,
    next: Next,
) -> laravel::Result<Response> {
    if !cache.is_active() || request.method() != Method::GET || carries_visitor_state(&request) {
        return Ok(next.run(request).await);
    }
    let key = cache.key(&request);
    if let Some(page) = cache.get(&key) {
        cache.hits.fetch_add(1, Ordering::Relaxed);
        let mut response = laravel::axum::http::Response::new(Body::from(page.body));
        *response.headers_mut() = page.headers;
        response
            .headers_mut()
            .insert("x-page-cache", HeaderValue::from_static("HIT"));
        if cache.config.s_maxage > 0
            && let Ok(value) = format!("public, s-maxage={}", cache.config.s_maxage).parse()
        {
            response.headers_mut().insert(header::CACHE_CONTROL, value);
        }
        return Ok(Response::from_http(response));
    }
    cache.misses.fetch_add(1, Ordering::Relaxed);

    let response = next.run(request).await.into_http();
    let no_store = response
        .headers()
        .get_all(header::CACHE_CONTROL)
        .iter()
        .any(|v| v.to_str().unwrap_or_default().contains("no-store"));
    if response.status() != 200 || no_store || !only_routine_cookies(response.headers()) {
        return Ok(Response::from_http(response));
    }
    let (parts, body) = response.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap_or_default();
    let mut headers = parts.headers.clone();
    headers.remove(header::SET_COOKIE);
    headers.remove(header::DATE);
    if let Ok(mut pages) = cache.pages.lock() {
        pages.insert(
            key,
            Page {
                body: body.clone(),
                headers,
                stored: Instant::now(),
            },
        );
    }
    Ok(Response::from_http(
        laravel::axum::http::Response::from_parts(parts, Body::from(body)),
    ))
}

/// Reads `PAGE_CACHE_*` env vars and registers a shared [`PageCache`].
pub struct PageCacheServiceProvider;

impl ServiceProvider for PageCacheServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        let defaults = PageCacheConfig::default();
        config.set(PageCacheConfig {
            enabled: env.get("PAGE_CACHE_ENABLED").unwrap_or(defaults.enabled),
            ttl: env
                .get::<u64>("PAGE_CACHE_TTL")
                .map_or(defaults.ttl, Duration::from_secs),
            include_query_string: env
                .get("PAGE_CACHE_INCLUDE_QUERY_STRING")
                .unwrap_or(defaults.include_query_string),
            s_maxage: env
                .get("PAGE_CACHE_EARLY_S_MAXAGE")
                .unwrap_or(defaults.s_maxage),
            ..defaults
        });
    }

    fn register(&self, app: &mut Registrar) {
        let config = app.config().section::<PageCacheConfig>().clone();
        app.instance(PageCache::new(config));
    }
}
