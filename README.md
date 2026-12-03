![Laravel Rust Page Cache](banners/laravel-rust-page-cache.png)

# Laravel Rust Page Cache

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-page-cache?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-page-cache/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-page-cache/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-page-cache/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-page-cache?style=flat-square)](LICENSE.md)

Full-page cache for guest `GET` requests in [Laravel for Rust](https://laravel.com/rust), with runtime controls: pause/resume, flush, forget one path, and hit/miss stats.

Rust port of [jeffersongoncalves/laravel-page-cache](https://github.com/jeffersongoncalves/laravel-page-cache). Pages are cached in process memory rather than a cache store.

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.

## Installation

```toml
[dependencies]
laravel-rust-page-cache = { git = "https://github.com/jeffersongoncalves/laravel-rust-page-cache" }
```

```rust
use laravel_rust_page_cache::{PageCacheServiceProvider, cache_page};

Application::configure()
    .with_providers(|providers| {
        providers.add(PageCacheServiceProvider);
    })
    .with_routing(|route, _| {
        route.web(|route| {
            route.get("/", home).middleware(cache_page);
            route.get("/blog/{slug}", post).middleware(cache_page);
        });
    })
```

## Configuration

| Env | Default | Meaning |
|---|---|---|
| `PAGE_CACHE_ENABLED` | `true` | |
| `PAGE_CACHE_TTL` | `3600` | Seconds, `0` = until flushed |
| `PAGE_CACHE_INCLUDE_QUERY_STRING` | `true` | Query is part of the key (sorted, so `?a&b` = `?b&a`) |
| `PAGE_CACHE_EARLY_S_MAXAGE` | `0` | When > 0, hits get `Cache-Control: public, s-maxage=N` for a CDN |

The key also varies by the `theme` cookie (`light` vs anything else) and by the normalized `Accept-Encoding`. Turn those off with `theme_cookie: None` and `vary_accept_encoding: false` on `PageCacheConfig`.

## What gets cached

- **Bypassed**: a request with an `Authorization` header, a `remember_*` cookie or a logged-in user (`request.authenticated()`, any guard; a failed lookup also bypasses). Guests with a plain session stay cacheable.
- **Stored**: only `200` responses with no `Cache-Control: no-store` and no cookies other than the session and `XSRF-TOKEN`. `Set-Cookie` and `Date` are dropped from the stored copy.
- **Hits**: served with `X-Page-Cache: HIT`.

## Runtime controls

```rust
use laravel::container::Inject;
use laravel_rust_page_cache::PageCache;

async fn admin(cache: Inject<PageCache>) {
    cache.forget("/blog/hello"); // every variant of one path
    cache.flush();               // everything + counters
    cache.pause();               // serve live while editing
    cache.resume();
    let stats = cache.stats();   // enabled, paused, version, hits, misses, hit_ratio
}
```

## Testing

```bash
cargo test
```

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
