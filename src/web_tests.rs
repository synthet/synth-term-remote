use super::*;
use axum::body::to_bytes;

#[tokio::test]
async fn favicon_is_served_as_an_ico() {
    let response = asset(Path("favicon.ico".to_string())).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "image/x-icon");
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    // ICO header: reserved 0, type 1 (icon), then the frame count.
    assert_eq!(&body[..4], &[0, 0, 1, 0]);
    assert_eq!(body[4], 3, "16, 32 and 48 px frames");
}

#[test]
fn index_links_the_ico_for_the_tab_icon() {
    let html = include_str!("../web/index.html");
    assert!(html.contains(r#"<link rel="icon" href="/assets/favicon.ico""#));
    assert!(!html.contains(r#"rel="icon" href="/assets/icon.svg""#));
}

#[test]
fn service_worker_caches_the_favicon() {
    assert!(include_str!("../web/sw.js").contains(r#""/assets/favicon.ico""#));
}
