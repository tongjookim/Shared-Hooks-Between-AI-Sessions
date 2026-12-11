//! AI 세션 간 공유 훅 — CODA 웹 서버(coda-web)의 `robots` 인박스.
//!
//! 이 파일은 실행 중인 CODA 의 `coda-web/src/main.rs` 에서 인박스 엔드포인트와
//! 전용 수신 포트 기동 코드만 떼어 낸 **참조 구현**이다(단독 크레이트 아님).
//! 그대로 쓰려면 아래 '호스트 계약' 항목을 제공하는 axum 앱에 붙인다.
//!
//! # 호스트 계약
//!
//! - `crate::AppState` (axum state, `Arc<AppState>`)
//!   - `cfg.robots_port: u16`  — 전용 수신 포트(0 이면 끔). 기본 8090.
//!   - `cfg.robots_token: String` — 인박스 인증 토큰(비면 503).
//!   - `cfg.port: u16` — 메인 웹 포트. 전용 포트와 같으면 따로 열지 않는다.
//!   - `api: CodaApiClient` with `post_json(path, body) -> Result<Value, String>`
//!   - `sessions: SessionManager` with `load`, `create_session`, `append_exchange`
//! - `crate::oauth::SessionUser`
//! - `crate::sessions::ChatMessage`
//! - `crate::format_reply(mode: &str, data: &Value) -> String`
//! - `crate::parse_todo_intent(msg: &str) -> Option<(String, String, Option<String>)>`
//!
//! 의존 크레이트: axum, chrono, serde, serde_json, tokio, tracing.

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::Local;
use serde::Deserialize;
use std::sync::Arc;

use crate::oauth::SessionUser;
use crate::sessions::ChatMessage;
use crate::{format_reply, parse_todo_intent, AppState};

#[derive(Deserialize)]
pub struct RobotsInboxReq {
    pub action: Option<String>, // "data" | "chat" | "summarize" | "search" | "article" | "web_search" | "todo" | "ingest"
    pub source: Option<String>,
    pub title: Option<String>,
    pub message: Option<String>,
    pub data: Option<serde_json::Value>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub max_sentences: Option<u32>,
    pub top_k: Option<u32>,
}

fn robots_account_user() -> SessionUser {
    SessionUser {
        user_login: "robots".into(),
        display_name: "robots".into(),
        email: String::new(),
        roles: Vec::new(),
        is_admin: false,
        exp: 0,
    }
}

/// `Authorization: Bearer <TOKEN>` 또는 `X-API-Key: <TOKEN>` 를 검증한다.
pub fn verify_robots_token(state: &AppState, headers: &HeaderMap) -> Result<(), Response> {
    let expected = state.cfg.robots_token.trim();
    if expected.is_empty() {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"ok": false, "error": "robots 전용 토큰이 설정되지 않았습니다."})),
        )
            .into_response());
    }
    let provided = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .or_else(|| {
            headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
                .map(|s| s.trim().to_string())
        })
        .unwrap_or_default();
    if provided != expected {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"ok": false, "error": "인증 토큰이 올바르지 않습니다. (Authorization: Bearer <TOKEN> 또는 X-API-Key 헤더 필요)"})),
        )
            .into_response());
    }
    Ok(())
}

/// `GET /api/robots/inbox` — `robots` 계정의 최근 세션 요약.
pub async fn api_robots_inbox_get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = verify_robots_token(&state, &headers) {
        return r;
    }
    let user = robots_account_user();
    let store = state.sessions.load(&user).await;
    let recent: Vec<serde_json::Value> = store
        .sessions
        .iter()
        .take(20)
        .map(|s| {
            serde_json::json!({
                "id": s.id,
                "title": s.title,
                "updated": s.updated,
                "message_count": s.messages.len(),
                "last_reply": s.messages.last().map(|m| m.content.clone()),
            })
        })
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "account": "robots",
        "session_count": store.sessions.len(),
        "recent": recent,
    }))
    .into_response()
}

/// `POST /api/robots/inbox` (별칭 `/robots/inbox`, `/inbox`)
/// — 외부 데이터를 `robots` 계정 세션에 기록하거나, action 에 따라 엔진 작업을 실행한다.
pub async fn api_robots_inbox_post(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<RobotsInboxReq>,
) -> Response {
    if let Err(r) = verify_robots_token(&state, &headers) {
        return r;
    }
    let user = robots_account_user();
    let action = req
        .action
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "data".into());
    let source = req
        .source
        .as_deref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("external")
        .to_string();
    let msg_raw = req.message.unwrap_or_default().trim().to_string();
    let data_str = req
        .data
        .as_ref()
        .map(|v| serde_json::to_string_pretty(v).unwrap_or_default())
        .unwrap_or_default();
    if msg_raw.is_empty() && data_str.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({"ok": false, "error": "'message' 또는 'data' 중 하나는 필요합니다."})),
        )
            .into_response();
    }

    let user_content = if !msg_raw.is_empty() && !data_str.is_empty() {
        format!("[{source}] {msg_raw}\n\n```json\n{data_str}\n```")
    } else if !msg_raw.is_empty() {
        format!("[{source}] {msg_raw}")
    } else {
        format!("[{source}] 데이터 수신\n\n```json\n{data_str}\n```")
    };

    let default_title = req
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("[{source}] {}", if msg_raw.is_empty() { "수신 데이터".into() } else { msg_raw.chars().take(24).collect::<String>() }));

    let session_id = match req.session_id.filter(|s| !s.trim().is_empty()) {
        Some(id) => {
            let store = state.sessions.load(&user).await;
            if store.sessions.iter().any(|s| s.id == id) {
                id
            } else {
                state.sessions.create_session(&user, Some(default_title)).await.id
            }
        }
        None => state.sessions.create_session(&user, Some(default_title)).await.id,
    };

    let model = req.model.unwrap_or_else(|| "coda".into());
    let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

    let (reply_text, rag_path, sources, todo_action, ai_generated, raw_data) = match action.as_str() {
        "data" => {
            let ack = format!("**{source}**에서 보낸 데이터를 `robots` 계정에 저장했습니다. ({now})");
            (ack, Some("robots:inbox".into()), None, None, false, serde_json::json!({"received": true, "source": source}))
        }
        "todo" => {
            if let Some((t_title, t_date, t_time)) = parse_todo_intent(&msg_raw) {
                let when_label = match &t_time {
                    Some(t) => format!("{t_date} {t}"),
                    None => format!("{t_date} (종일)"),
                };
                let act = serde_json::json!({"title": t_title, "date": t_date, "time": t_time, "when_label": when_label});
                let txt = format!("**{when_label}**에 **‘{t_title}’** 일정을 `robots` 계정에 등록했습니다.");
                (txt, Some("todo".into()), None, Some(act.clone()), false, act)
            } else {
                let d = Local::now().format("%Y-%m-%d").to_string();
                let t_title = if msg_raw.is_empty() { "새 작업".into() } else { msg_raw.clone() };
                let act = serde_json::json!({"title": t_title, "date": d, "time": null, "when_label": format!("{d} (종일)")});
                let txt = format!("**{d} (종일)**에 **‘{t_title}’** 작업을 `robots` 계정에 등록했습니다.");
                (txt, Some("todo".into()), None, Some(act.clone()), false, act)
            }
        }
        "ingest" => {
            let text_to_ingest = if !msg_raw.is_empty() { msg_raw.clone() } else { data_str.clone() };
            match state
                .api
                .post_json("/v1/ingest", serde_json::json!({"text": text_to_ingest, "source": source}))
                .await
            {
                Ok(v) => {
                    let d = v.get("data").cloned().unwrap_or(v);
                    let txt = format!("**{source}** 데이터를 학습 색인에 주입했습니다.\n```json\n{}\n```", serde_json::to_string_pretty(&d).unwrap_or_default());
                    (txt, Some("robots:ingest".into()), None, None, false, d)
                }
                Err(e) => {
                    return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({"ok": false, "error": e}))).into_response();
                }
            }
        }
        mode_str => {
            let engine_text = if !msg_raw.is_empty() { msg_raw.clone() } else { data_str.clone() };
            let api_res = match mode_str {
                "summarize" => state.api.post_json("/v1/summarize", serde_json::json!({"text": engine_text, "max_sentences": req.max_sentences.unwrap_or(3)})).await,
                "search" => state.api.post_json("/v1/search", serde_json::json!({"query": engine_text, "top_k": req.top_k.unwrap_or(5)})).await,
                "article" => state.api.post_json("/v1/article", serde_json::json!({"prompt": engine_text, "user": "robots"})).await,
                "web_search" => state.api.post_json("/v1/web-search", serde_json::json!({"query": engine_text})).await,
                _ => state.api.post_json("/v1/chat", serde_json::json!({"message": engine_text, "user": "robots", "history": [], "model": model})).await,
            };
            match api_res {
                Ok(v) => {
                    let d = v.get("data").cloned().unwrap_or(v);
                    let txt = format_reply(mode_str, &d);
                    let srcs = d.get("sources").or_else(|| d.get("results")).and_then(|x| x.as_array()).cloned();
                    let p = d.get("path").or_else(|| d.get("mode")).and_then(|x| x.as_str()).map(|s| s.to_string());
                    let ai = d.get("ai_generated").and_then(|x| x.as_bool()).unwrap_or(true);
                    (txt, p, srcs, None, ai, d)
                }
                Err(e) => {
                    return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({"ok": false, "error": e}))).into_response();
                }
            }
        }
    };

    let u_msg = ChatMessage {
        role: "user".into(),
        content: user_content,
        model: Some(model.clone()),
        mode: Some(action.clone()),
        path: None,
        ai_generated: None,
        device_embed: None,
        sources: None,
        app_embeds: None,
        todo_action: None,
        ts: Some(now.clone()),
    };
    let a_msg = ChatMessage {
        role: "assistant".into(),
        content: reply_text,
        model: Some(model),
        mode: Some(action.clone()),
        path: rag_path,
        ai_generated: Some(ai_generated),
        device_embed: None,
        sources,
        app_embeds: None,
        todo_action,
        ts: Some(now),
    };
    let updated = state
        .sessions
        .append_exchange(&user, &session_id, u_msg, a_msg.clone())
        .await;

    Json(serde_json::json!({
        "ok": true,
        "account": "robots",
        "action": action,
        "session_id": updated.as_ref().map(|s| s.id.as_str()).unwrap_or(&session_id),
        "reply": a_msg,
        "data": raw_data,
    }))
    .into_response()
}

/// 전용 수신 포트(`CODA_ROBOTS_PORT`, 기본 8090)를 백그라운드로 연다.
/// 메인 라우터를 만든 뒤 한 번 호출한다. 포트가 0 이거나 메인 포트와 같으면 아무것도 하지 않는다.
pub fn spawn_robots_inbox_server(state: Arc<AppState>) {
    let robots_port = state.cfg.robots_port;
    if robots_port == 0 || robots_port == state.cfg.port {
        return;
    }
    let robots_state = state;
    let robots_addr = format!("0.0.0.0:{robots_port}");
    let robots_app = Router::new()
        .route(
            "/",
            get(move || async move {
                Json(serde_json::json!({
                    "ok": true,
                    "service": "coda-robots-inbox",
                    "port": robots_port,
                    "endpoints": [
                        "GET  /health",
                        "GET  /api/robots/inbox",
                        "POST /api/robots/inbox",
                        "POST /inbox"
                    ]
                }))
            }),
        )
        .route(
            "/health",
            get(move || async move {
                Json(serde_json::json!({"ok": true, "service": "coda-robots-inbox", "port": robots_port}))
            }),
        )
        .route(
            "/api/robots/inbox",
            get(api_robots_inbox_get).post(api_robots_inbox_post),
        )
        .route(
            "/robots/inbox",
            get(api_robots_inbox_get).post(api_robots_inbox_post),
        )
        .route(
            "/inbox",
            get(api_robots_inbox_get).post(api_robots_inbox_post),
        )
        .with_state(robots_state);

    tokio::spawn(async move {
        match tokio::net::TcpListener::bind(&robots_addr).await {
            Ok(r_listener) => {
                tracing::info!(%robots_addr, "coda-web robots 전용 수신 포트 시작");
                if let Err(e) = axum::serve(r_listener, robots_app).await {
                    tracing::error!(error = %e, "robots 전용 서버 오류");
                }
            }
            Err(e) => {
                tracing::error!(%robots_addr, error = %e, "robots 전용 포트 바인드 실패");
            }
        }
    });
}
