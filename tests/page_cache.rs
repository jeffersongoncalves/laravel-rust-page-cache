use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::config::Env;
use laravel::testing::MakesHttpRequests;
use laravel_rust_page_cache::{
    PageCache, PageCacheServiceProvider, cache_page, normalize_accept_encoding, normalize_path,
};

#[test]
fn normalizers() {
    assert_eq!(normalize_path("/"), "/");
    assert_eq!(normalize_path("/blog/post/?x=1"), "blog/post");
    assert_eq!(normalize_accept_encoding("gzip, br;q=0.9, GZIP"), "br+gzip");
    assert_eq!(normalize_accept_encoding(""), "identity");
}

fn app(renders: Arc<AtomicUsize>) -> Application {
    let env = Env::from_iter::<Vec<(String, String)>>(vec![(
        "APP_KEY".into(),
        "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into(),
    )]);
    Application::configure()
        .replace_env(env)
        .with_providers(|providers| {
            providers.add(PageCacheServiceProvider);
        })
        .with_routing(move |route, _| {
            route.web(move |route| {
                route
                    .get("/page", move || {
                        let n = renders.fetch_add(1, Ordering::SeqCst) + 1;
                        async move { format!("render {n}") }
                    })
                    .middleware(cache_page);
            });
        })
        .create()
}

#[tokio::test]
async fn caches_guest_pages_and_bypasses_visitors() {
    let renders = Arc::new(AtomicUsize::new(0));
    let app = app(Arc::clone(&renders));

    let first = app.get("/page").await;
    assert_eq!(first.text(), "render 1");
    let hit = app.get("/page").await;
    assert_eq!(hit.text(), "render 1");
    hit.assert_header("x-page-cache", "HIT");

    // Query order doesn't matter, but a different query is a different page.
    app.get("/page?b=2&a=1").await;
    assert_eq!(app.get("/page?a=1&b=2").await.text(), "render 2");

    // (A fake session cookie would be dropped by EncryptCookies before the middleware runs.)
    let visitor = app
        .get("/page")
        .header("authorization", "Bearer token")
        .await;
    assert_eq!(visitor.text(), "render 3");

    let cache = app.resolve::<PageCache>().await;
    cache.forget("/page");
    assert_eq!(app.get("/page").await.text(), "render 4");

    cache.pause();
    assert_eq!(app.get("/page").await.text(), "render 5");
    cache.resume();

    let stats = cache.stats();
    assert!(stats.hits >= 2 && stats.misses >= 3, "{stats:?}");
    cache.flush();
    assert_eq!(cache.stats().hits, 0);
    assert_eq!(renders.load(Ordering::SeqCst), 5);
}
