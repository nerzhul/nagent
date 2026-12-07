//! End-to-end contract tests for `nagent-voice-service` (plan
//! 1791998742957): JWT-gated `/v1/audio/*`, CORS preflight,
//! `/healthz`, and the `/ws?token=` upgrade with the mock backend.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use nagent_support::jwt::{self, JwtClaims};
use nagent_voice_service::auth::AuthState;
use nagent_voice_service::config::{
    AuthSection, RateLimitsSection, ServerSection, SttBackendKind, SttSection, TtsSection,
    VoiceServiceConfig,
};
use nagent_voice_service::router::build_router;
use nagent_voice_service::state::{TtsState, VoiceState};
use nagent_voice_service::{build_stt_state, stt};

const SECRET: &str = "integration-test-secret-0123456789abcdef0123456789";

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn test_config() -> VoiceServiceConfig {
    VoiceServiceConfig {
        bind_addr: "127.0.0.1:0".into(),
        auth: AuthSection {
            shared_secret: Some(SECRET.into()),
            token_audience: "nagent-voice".into(),
            expected_issuer: "nagent-server".into(),
            leeway_seconds: 30,
            allowed_origins: vec!["http://localhost:8080".into()],
        },
        stt: SttSection {
            enabled: true,
            backend: SttBackendKind::Mock,
            whisper_model_path: "/tmp/fake-model.bin".into(),
        },
        tts: TtsSection {
            enabled: true,
            ..Default::default()
        },
        server: ServerSection {
            rate_limits: RateLimitsSection { stt_per_min: 120 },
            ..Default::default()
        },
    }
}

fn mint(aud: &str, iss: &str, exp_offset: i64) -> String {
    let claims = JwtClaims {
        iss: Some(iss.into()),
        aud: Some(aud.into()),
        sub: Some("test-session".into()),
        iat: Some(now()),
        exp: Some((now() as i64 + exp_offset) as u64),
    };
    jwt::encode_hs256(&claims, SECRET.as_bytes()).unwrap()
}

async fn spawn_test_server() -> (SocketAddr, Arc<VoiceState>) {
    let cfg = test_config();
    let auth = Arc::new(AuthState::from_section(&cfg.auth));
    let stt_state = build_stt_state(&cfg).await.unwrap();
    let synth: Arc<dyn nagent_tts::Synthesizer> = Arc::new(nagent_tts::MockSynthesizer::new(
        vec![("en_US-test".to_string(), Some("en".to_string()))],
        22_050,
    ));
    let engine = Arc::new(nagent_tts::TtsEngine::from_synth(
        synth,
        "en_US-test",
        "fr_FR-test",
        "en",
        2_000,
    ));
    let state = Arc::new(VoiceState {
        auth,
        stt: stt_state,
        tts: Some(TtsState { engine }),
        config: Arc::new(cfg),
    });
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (addr, state)
}

#[tokio::test]
async fn healthz_is_public() {
    let (addr, _state) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let resp = client
        .get(format!("http://{addr}/healthz"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "ok");
}

#[tokio::test]
async fn voices_requires_a_valid_token() {
    let (addr, _state) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/v1/audio/voices");

    // No token → 401.
    let resp = client.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), 401);

    // Garbage token → 401.
    let resp = client
        .get(&url)
        .bearer_auth("not.a.jwt")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);

    // Wrong audience → 401.
    let bad_aud = mint("other-audience", "nagent-server", 3600);
    let resp = client.get(&url).bearer_auth(bad_aud).send().await.unwrap();
    assert_eq!(resp.status(), 401);

    // Expired → 401 (leeway 30 s, token expired an hour ago).
    let expired = mint("nagent-voice", "nagent-server", -3600);
    let resp = client.get(&url).bearer_auth(expired).send().await.unwrap();
    assert_eq!(resp.status(), 401);

    // Valid → 200 + JSON voices list.
    let token = mint("nagent-voice", "nagent-server", 3600);
    let resp = client.get(&url).bearer_auth(token).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    let voices = body["voices"].as_array().unwrap();
    assert_eq!(voices[0]["id"], "en_US-test");
    assert_eq!(body["default_voice_en"], "en_US-test");
}

#[tokio::test]
async fn speech_returns_wav_with_valid_token() {
    let (addr, _state) = spawn_test_server().await;
    let client = reqwest::Client::new();
    let token = mint("nagent-voice", "nagent-server", 3600);

    let resp = client
        .post(format!("http://{addr}/v1/audio/speech"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "input": "hello world", "lang": "en" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("content-type").unwrap(), "audio/wav");
    let bytes = resp.bytes().await.unwrap();
    assert!(bytes.starts_with(b"RIFF"), "WAV magic missing");

    // Empty input → 400.
    let resp = client
        .post(format!("http://{addr}/v1/audio/speech"))
        .bearer_auth(&token)
        .json(&serde_json::json!({ "input": "" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);

    // No token → 401.
    let resp = client
        .post(format!("http://{addr}/v1/audio/speech"))
        .json(&serde_json::json!({ "input": "hi" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 401);
}

#[tokio::test]
async fn cors_preflight_honours_the_allowlist() {
    let (addr, _state) = spawn_test_server().await;
    let client = reqwest::Client::new();

    // Allowed origin → preflight succeeds with ACAO header.
    let resp = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/v1/audio/speech"),
        )
        .header("Origin", "http://localhost:8080")
        .header("Access-Control-Request-Method", "POST")
        .header(
            "Access-Control-Request-Headers",
            "authorization,content-type",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(
        resp.headers().get("access-control-allow-origin").unwrap(),
        "http://localhost:8080"
    );

    // Disallowed origin → no ACAO header (browser blocks the call).
    let resp = client
        .request(
            reqwest::Method::OPTIONS,
            format!("http://{addr}/v1/audio/speech"),
        )
        .header("Origin", "https://evil.example.com")
        .header("Access-Control-Request-Method", "POST")
        .send()
        .await
        .unwrap();
    assert!(resp.headers().get("access-control-allow-origin").is_none());
}

#[tokio::test]
async fn ws_upgrade_requires_token_and_then_speaks_the_wire_protocol() {
    let (addr, _state) = spawn_test_server().await;

    // No token → the upgrade is rejected with HTTP 401.
    let url = format!("ws://{addr}/ws");
    let err = tokio_tungstenite::connect_async(&url).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("401"), "expected 401, got: {msg}");

    // Bad token → 401 too.
    let url = format!("ws://{addr}/ws?token=garbage");
    let err = tokio_tungstenite::connect_async(&url).await.unwrap_err();
    assert!(err.to_string().contains("401"));

    // Valid token → upgrade succeeds, first frame is BackendInfo.
    let token = mint("nagent-voice", "nagent-server", 3600);
    let url = format!("ws://{addr}/ws?token={token}");
    let (mut ws, _resp) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let first = ws.next().await.unwrap().unwrap();
    let bytes = first.into_data();
    let payload = stt_proto::decode_frame(&bytes).unwrap();
    assert!(
        matches!(payload, stt_proto::Payload::Backend(_)),
        "expected BackendInfo first, got {payload:?}"
    );

    // Disallowed Origin header on the upgrade → 403.
    let token = mint("nagent-voice", "nagent-server", 3600);
    let url = format!("ws://{addr}/ws?token={token}");
    let req = tokio_tungstenite::tungstenite::handshake::client::Request::builder()
        .uri(&url)
        .header("Host", addr.to_string())
        .header("Origin", "https://evil.example.com")
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Sec-WebSocket-Version", "13")
        .body(())
        .unwrap();
    let err = tokio_tungstenite::connect_async(req).await.unwrap_err();
    assert!(err.to_string().contains("403"), "expected 403, got: {err}");

    // Send a StartSession + Audio frame through the open socket and get
    // a Final back (mock backend).
    let start = stt_proto::encode_frame(&stt_proto::Payload::Start(stt_proto::StartSession {
        sample_rate: 16_000,
        lang_hint: Some("en".into()),
    }))
    .unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(
        start.into(),
    ))
    .await
    .unwrap();
    let audio = stt_proto::encode_frame(&stt_proto::Payload::Audio(stt_proto::AudioFrame {
        samples: vec![0.0; 1600],
    }))
    .unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::Binary(
        audio.into(),
    ))
    .await
    .unwrap();
    // Drain until a Final transcript arrives.
    let mut got_final = false;
    for _ in 0..10 {
        let Some(Ok(msg)) = ws.next().await else {
            break;
        };
        if let Ok(payload) = stt_proto::decode_frame(&msg.into_data())
            && matches!(payload, stt_proto::Payload::Final(_))
        {
            got_final = true;
            break;
        }
    }
    assert!(
        got_final,
        "mock backend should answer with a Final transcript"
    );

    // silence the unused-import lint for stt when only some tests use it
    let _ = stt::session::new_session_map;
}
