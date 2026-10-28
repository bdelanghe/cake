//! fakehub: an HTTP server around [`Fake`]. DEV/TEST only. It binds the listener it is given (the
//! binary binds 127.0.0.1), holds state in memory and talks to no one.
//!
//! The REST shapes are [`Fake::handle`]'s (checked against GitHub's OpenAPI description); the
//! GraphQL answer below is marked UNVERIFIED.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{Method, StatusCode, Uri, header},
    response::IntoResponse,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

use crate::Fake;

type Shared = Arc<Mutex<Fake>>;

/// Serve `fake` on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, fake: Shared) {
    let app = Router::new().fallback(route).with_state(fake);
    // an error here means the listener died; the caller's task just ends
    let _ = axum::serve(listener, app).await;
}

fn reply(status: u16, body: Value) -> impl IntoResponse {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [(header::CONTENT_TYPE, "application/json")],
        // a 204 (unstack dissolving a stack) has no body
        if body.is_null() {
            String::new()
        } else {
            body.to_string()
        },
    )
}

async fn route(
    State(fake): State<Shared>,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> impl IntoResponse {
    let json_body: Value = if body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return reply(
                    400,
                    json!({ "message": format!("fakehub: body is not JSON: {e}") }),
                );
            }
        }
    };
    if method == Method::POST && uri.path() == "/graphql" {
        // UNVERIFIED: GitHub answers GraphQL errors with 200 and an `errors` array. Operations are
        // keyed by operationName; none is implemented yet, and each says so by name.
        let op = json_body
            .get("operationName")
            .and_then(Value::as_str)
            .unwrap_or("(none)");
        return reply(
            200,
            json!({ "errors": [{ "message": format!("fakehub: GraphQL operation {op} is not implemented") }] }),
        );
    }
    let mut f = fake.lock().expect("fakehub state");
    let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
    match f.handle(method.as_str(), path, json_body) {
        Ok((status, body)) => reply(status, body),
        Err(e) => reply(400, json!({ "message": format!("fakehub: {e}") })),
    }
}
