//! End-to-end tests for the S-2 Origin/Host guard middleware
//! (`http::origin_guard`) as wired in `http::build_router`.
//!
//! The regression covered here: with the default `BIND_ADDR =
//! 0.0.0.0:8080` and no `[server].allowed_origins` override, the
//! derived allow-list used to contain only `0.0.0.0` and
//! `localhost` — never `127.0.0.1`. A browser opening
//! `http://127.0.0.1:8080` sends `Host: 127.0.0.1:8080`, matched
//! nothing, and every protected route answered `421 Misdirected
//! Request` (while `http://localhost:8080` kept working). The
//! wildcard bind covers loopback, so the derivation now adds the
//! loopback literals with the `http` scheme.

use std::sync::Arc;

use axum::http::{StatusCode, header};
use nagent_server::config::AllowedOriginsConfig;
use nagent_server::http::build_router;
use nagent_server::testing::app_state;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// Start a test server whose *config* says `bind_addr =
/// 0.0.0.0:8080` with an empty operator allow-list (the
/// `BIND_ADDR` default). The listener itself binds loopback on an
/// ephemeral port — the guard reads the config, not the socket.
async fn start_wildcard_bind_server() -> String {
    let mut builder = app_state();
    {
        let cfg = Arc::make_mut(&mut builder.config);
        cfg.bind_addr = "0.0.0.0:8080".parse().unwrap();
        cfg.allowed_origins = AllowedOriginsConfig::default();
    }
    let state = builder.build();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
    });
    std::mem::forget(tx);
    format!("http://{addr}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wildcard_bind_accepts_loopback_host_header() {
    let url = start_wildcard_bind_server().await;
    let client = reqwest::Client::new();

    // `Host: 127.0.0.1:8080` — what a browser on
    // http://127.0.0.1:8080 sends. Must NOT be 421.
    let resp = client
        .get(format!("{url}/api/features"))
        .header(header::HOST, "127.0.0.1:8080")
        .send()
        .await
        .expect("get /api/features");
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "wildcard bind must accept the loopback Host header, got {}",
        resp.status()
    );

    // `Host: localhost:8080` keeps working as before.
    let resp = client
        .get(format!("{url}/api/features"))
        .header(header::HOST, "localhost:8080")
        .send()
        .await
        .expect("get /api/features");
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wildcard_bind_still_rejects_foreign_host() {
    let url = start_wildcard_bind_server().await;
    let resp = reqwest::Client::new()
        .get(format!("{url}/api/features"))
        .header(header::HOST, "evil.example:8080")
        .send()
        .await
        .expect("get /api/features");
    assert_eq!(
        resp.status(),
        StatusCode::MISDIRECTED_REQUEST,
        "a foreign Host header is still a DNS-rebinding signal and must stay 421"
    );
}
