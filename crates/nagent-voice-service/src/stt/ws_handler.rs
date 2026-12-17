//! WebSocket upgrade handler and per-connection task for the voice
//! service.
//!
//! Ported from `nagent-server`'s `stt::ws_handler` (plan
//! 1791998742957). The wire protocol is identical; the only
//! differences are the auth source and the missing Origin/Host guard
//! of the main server:
//!
//! - auth is the `?token=<HS256 JWT>` query parameter, verified
//!   against `[auth].shared_secret` BEFORE the upgrade (a bad token
//!   is a plain HTTP 401, no WS handshake);
//! - the browser `Origin` header, when present, must be in
//!   `[auth].allowed_origins` (the same list the CORS layer uses);
//! - there is no trusted-proxy `X-Forwarded-For` resolution — the
//!   voice service is meant to sit behind TLS-terminating ingress.
//!
//! One Tokio task per active connection; the task owns the
//! `WebSocket` stream, the receiving end of the session's outbound
//! channel, and the sending end of the worker job channel.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::extract::{ConnectInfo, FromRequestParts, Query, State, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use futures_util::{SinkExt, StreamExt};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use stt_core::{InferRequest, InferenceJob};
use stt_proto::{BackendInfo, ErrorMessage, Payload, decode_frame, encode_frame};

use crate::config::LimitsSection;
use crate::rate_limit::RateLimitError;
use crate::state::{SttState, VoiceState};
use crate::stt::result_router::send_to_session;
use crate::stt::session::{OutboundMessage, register, unregister};
use crate::stt::validation::FrameError;
use crate::stt::ws_concurrency::AdmitDecision;

/// Peer socket address when the router was served through
/// `into_make_service_with_connect_info`, `None` otherwise (in-process
/// harnesses).
///
/// axum 0.8 narrowed `Option<T>` extractors to types implementing
/// `OptionalFromRequestParts`, which `ConnectInfo` does not — so the
/// optional peer address is read from the request extensions directly
/// instead of `Option<ConnectInfo<SocketAddr>>`.
#[derive(Debug)]
pub struct OptionalPeer(Option<SocketAddr>);

impl<S> FromRequestParts<S> for OptionalPeer
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(OptionalPeer(
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ci| ci.0),
        ))
    }
}

/// Handle a WebSocket upgrade request.
///
/// Auth order: `Origin` check (when the header is present) → JWT
/// `?token=` verification → STT rate limiter → concurrency caps.
/// Any failure is a plain HTTP error (401/403/429/503) so the
/// rejection is visible in normal HTTP logs without decoding a WS
/// close frame.
pub async fn ws_upgrade(
    ws: WebSocketUpgrade,
    Query(query): Query<HashMap<String, String>>,
    State(state): State<Arc<VoiceState>>,
    headers: HeaderMap,
    peer: OptionalPeer,
) -> impl IntoResponse {
    if !state.auth.origin_allowed(&headers) {
        warn!(
            event = "ws.upgrade.rejected",
            reason = "forbidden_origin",
            "ws upgrade rejected: origin not in [auth].allowed_origins"
        );
        return (
            StatusCode::FORBIDDEN,
            axum::Json(serde_json::json!({ "error": "origin not allowed" })),
        )
            .into_response();
    }

    let token = query.get("token").cloned();
    let Some(token) = token else {
        warn!(
            event = "ws.upgrade.rejected",
            reason = "missing_token",
            "ws upgrade rejected: no ?token="
        );
        return unauthorized();
    };
    if let Err(e) = state.auth.verify(&token) {
        warn!(event = "ws.upgrade.rejected", reason = "invalid_token", error = %e, "ws upgrade rejected: bad JWT");
        return unauthorized();
    }

    let peer_ip = peer.0.map(|addr| addr.ip());
    let Some(stt) = state.stt.clone().map(Arc::new) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(serde_json::json!({ "error": "STT disabled on this voice service ([stt].enabled = false)" })),
        )
            .into_response();
    };
    let limiter = stt.rate_limiter.clone();
    let ws_concurrency = stt.ws_concurrency.clone();
    let limits = Arc::new(state.config.server.limits.clone());

    match peer_ip {
        Some(ip) => match limiter.check(ip) {
            Ok(()) => admit(ws, stt, limits, ws_concurrency, Some(ip)),
            Err(RateLimitError::Limited { retry_after_ms, .. }) => {
                let secs = retry_after_ms.div_ceil(1000).max(1);
                warn!(event = "ws.upgrade.rejected", reason = "stt_rate_limit", peer_ip = %ip, retry_after_ms, "ws upgrade rejected: STT rate limit exceeded");
                let mut resp = (
                    StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(
                        serde_json::json!({ "error": "rate limit exceeded for STT pipeline" }),
                    ),
                )
                    .into_response();
                resp.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from_str(&secs.to_string())
                        .unwrap_or(axum::http::HeaderValue::from_static("1")),
                );
                resp
            }
        },
        // No peer address (in-process test harness): bypass the limiter.
        None => admit(ws, stt, limits, ws_concurrency, None),
    }
}

fn unauthorized() -> axum::response::Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(serde_json::json!({ "error": "invalid or missing voice token" })),
    )
        .into_response()
}

fn admit(
    ws: WebSocketUpgrade,
    stt: Arc<SttState>,
    limits: Arc<LimitsSection>,
    ws_concurrency: crate::stt::ws_concurrency::WsConcurrency,
    ip: Option<IpAddr>,
) -> axum::response::Response {
    match ws_concurrency.try_admit(ip) {
        AdmitDecision::Admitted => ws
            .on_upgrade(move |socket| ws_connection(socket, stt, limits, ip))
            .into_response(),
        AdmitDecision::GlobalFull => {
            warn!(
                event = "ws.upgrade.rejected",
                reason = "global_concurrency_cap",
                "ws upgrade rejected: global concurrency cap reached"
            );
            ws_concurrency_full_response()
        }
        AdmitDecision::PerIpFull => {
            warn!(
                event = "ws.upgrade.rejected",
                reason = "per_ip_concurrency_cap",
                ?ip,
                "ws upgrade rejected: per-IP concurrency cap reached"
            );
            ws_concurrency_full_response()
        }
    }
}

fn ws_concurrency_full_response() -> axum::response::Response {
    let mut resp = (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(
            serde_json::json!({ "error": "STT WebSocket concurrency cap reached; retry shortly" }),
        ),
    )
        .into_response();
    resp.headers_mut().insert(
        axum::http::header::RETRY_AFTER,
        axum::http::HeaderValue::from_static("1"),
    );
    resp
}

pub async fn ws_connection(
    socket: WebSocket,
    stt: Arc<SttState>,
    limits: Arc<LimitsSection>,
    peer_ip: Option<IpAddr>,
) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let limiter = stt.rate_limiter.clone();

    // Register BEFORE any send so we know our session ID and the outbound
    // channel is owned exclusively by this task.
    let (session_id, _state, mut outbound_rx) = register(&stt.sessions, 64);

    info!(%session_id, "ws connection opened");

    // Send BackendInfo immediately so the client knows which model/GPU is in use.
    let info = BackendInfo {
        model_id: stt.backend.model_id().to_string(),
        gpu_backend: stt.backend.backend_name().to_string(),
    };
    match encode_frame(&Payload::Backend(info)) {
        Ok(bytes) => {
            // axum 0.8 made `Message::Binary` carry `Bytes`, not `Vec<u8>`.
            if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                warn!(%session_id, "failed to send BackendInfo, closing");
                unregister(&stt.sessions, session_id);
                return;
            }
        }
        Err(e) => {
            error!(%session_id, "encode BackendInfo failed: {e}");
        }
    }

    loop {
        tokio::select! {
            inbound = ws_rx.next() => {
                match inbound {
                    Some(Ok(Message::Binary(buf))) => {
                        if let Err(e) = limiter.check_opt(peer_ip) {
                            warn!(
                                event = "ws.frame.rejected",
                                reason = "stt_per_frame_rate_limit",
                                session_id = %session_id,
                                peer_ip = ?peer_ip,
                                error = %e,
                                "ws inbound rate-limited"
                            );
                            let err_payload = Payload::Error(ErrorMessage {
                                code: 1,
                                message: format!("{e}"),
                            });
                            if let Ok(bytes) = encode_frame(&err_payload) {
                                let _ = ws_tx.send(Message::Binary(bytes.into())).await;
                            }
                            let close = CloseFrame {
                                code: axum::extract::ws::close_code::POLICY,
                                reason: "rate limit exceeded".into(),
                            };
                            let _ = ws_tx.send(Message::Close(Some(close))).await;
                            break;
                        }
                        if let Err(e) = handle_inbound(&stt, &limits, session_id, &buf).await {
                            let reason = match &e {
                                InboundError::Validation(_) => "frame_validation",
                                InboundError::Codec(_) => "codec_decode",
                                InboundError::ClientStop => "client_stop",
                                InboundError::WorkerUnavailable => "worker_unavailable",
                            };
                            warn!(
                                event = "ws.frame.rejected",
                                reason = reason,
                                session_id = %session_id,
                                error = %e,
                                "ws inbound frame rejected"
                            );
                            if matches!(e, InboundError::ClientStop) {
                                break;
                            }
                            let err_payload = Payload::Error(ErrorMessage {
                                code: 1,
                                message: format!("{e}"),
                            });
                            if let Ok(bytes) = encode_frame(&err_payload)
                                && ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                                    warn!(
                                        event = "ws.frame.send_failed",
                                        session_id = %session_id,
                                        "ws send error frame failed"
                                    );
                                }
                        }
                    }
                    Some(Ok(Message::Close(reason))) => {
                        debug!(%session_id, ?reason, "client sent Close");
                        break;
                    }
                    Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => {
                        // axum handles ping/pong automatically; nothing to do.
                    }
                    Some(Ok(Message::Text(_))) => {
                        warn!(
                            event = "ws.frame.rejected",
                            reason = "unexpected_text_frame",
                            session_id = %session_id,
                            "unexpected text frame"
                        );
                    }
                    Some(Err(e)) => {
                        warn!(%session_id, "ws error: {e}");
                        break;
                    }
                    None => break,
                }
            }

            outbound = outbound_rx.recv() => {
                match outbound {
                    Some(OutboundMessage::Payload(p)) => {
                        match encode_frame(&p) {
                            Ok(bytes) => {
                                if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                                    warn!(%session_id, "ws send failed");
                                    break;
                                }
                            }
                            Err(e) => {
                                error!(%session_id, "encode failed: {e}");
                            }
                        }
                    }
                    Some(OutboundMessage::Close) => {
                        let _ = ws_tx.send(Message::Close(None)).await;
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    unregister(&stt.sessions, session_id);
    match peer_ip {
        Some(ip) => stt.ws_concurrency.release_with_ip(ip),
        None => stt.ws_concurrency.release_global(),
    }
    info!(%session_id, "ws connection closed");
}

async fn handle_inbound(
    stt: &Arc<SttState>,
    limits: &Arc<LimitsSection>,
    session_id: Uuid,
    bytes: &[u8],
) -> Result<(), InboundError> {
    let payload = decode_frame(bytes).map_err(InboundError::Codec)?;

    match payload {
        Payload::Start(start) => {
            debug!(%session_id, ?start, "StartSession");
            FrameError::validate_start(limits, start.sample_rate, start.lang_hint.as_deref())
                .map_err(InboundError::Validation)?;
            let state_arc = stt.sessions.get(&session_id).map(|s| s.value().clone());
            if let Some(state) = state_arc {
                state.touch();
                state.set_language(normalize_lang_hint(start.lang_hint));
            }
        }
        Payload::Stop(_) => {
            debug!(%session_id, "StopSession");
            return Err(InboundError::ClientStop);
        }
        Payload::Config(cfg) => {
            debug!(%session_id, ?cfg, "Config");
            FrameError::validate_config(limits, cfg.language.as_deref())
                .map_err(InboundError::Validation)?;
            let state_arc = stt.sessions.get(&session_id).map(|s| s.value().clone());
            if let Some(state) = state_arc {
                state.touch();
                state.set_language(normalize_lang_hint(cfg.language));
                state.set_translate(cfg.translate);
            }
        }
        Payload::Audio(audio) => {
            FrameError::validate_audio(limits, &audio.samples).map_err(InboundError::Validation)?;
            // Snapshot config from the session before we send the job;
            // never hold a DashMap shard lock across an .await.
            let snapshot = stt.sessions.get(&session_id).map(|s| s.value().clone());
            let Some(state) = snapshot else {
                debug!(%session_id, "session already gone, dropping audio");
                return Ok(());
            };
            state.touch();
            let language = state.language();
            let translate = state.translate();

            let (resp_tx, resp_rx) = tokio::sync::oneshot::channel();
            let job = InferenceJob {
                request: InferRequest {
                    session_id,
                    samples: Arc::new(audio.samples),
                    language,
                    translate,
                },
                response_tx: resp_tx,
            };
            stt.job_tx
                .send(job)
                .await
                .map_err(|_| InboundError::WorkerUnavailable)?;

            let map = Arc::clone(&stt.sessions);
            tokio::spawn(async move {
                match resp_rx.await {
                    Ok(resp) => {
                        let payload = Payload::Final(stt_proto::FinalTranscript {
                            text: resp.text,
                            segments: resp.segments,
                            lang: resp.lang,
                        });
                        if !send_to_session(&map, resp.session_id, payload).await {
                            debug!(%resp.session_id, "session gone, result dropped");
                        }
                    }
                    Err(_) => {
                        debug!(session_id = %session_id, "oneshot dropped before response");
                    }
                }
            });
        }
        _ => {
            // The server ignores client-sent transcript/error/backend payloads.
            debug!(?payload, "ignoring server-only payload from client");
        }
    }
    Ok(())
}

/// Lower-case the language hint so the worker-side cache and the
/// wire-side `lang` field report a single canonical form.
fn normalize_lang_hint(hint: Option<String>) -> Option<String> {
    hint.map(|s| s.to_ascii_lowercase())
}

#[derive(Debug, thiserror::Error)]
enum InboundError {
    #[error("codec: {0}")]
    Codec(#[from] stt_proto::CodecError),
    #[error("client requested stop")]
    ClientStop,
    #[error("worker queue closed")]
    WorkerUnavailable,
    #[error("{0}")]
    Validation(#[from] FrameError),
}
