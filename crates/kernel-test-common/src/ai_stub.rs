//! A loopback AI provider that records the credentials of every request, so
//! "nothing is sent" is a count that stays at zero.

use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;
use axum::routing::{get, post};
use serde_json::json;
use trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests;

/// A provider that records the credentials of every request it gets.
pub struct Stub {
    /// The address to give a provider.
    pub base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    /// Serve on a loopback port the address check lets through.
    ///
    /// # Panics
    ///
    /// Panics if no port can be bound.
    pub async fn start() -> Self {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = {
            let seen = Arc::clone(&seen);
            move |headers: &HeaderMap| {
                let credentials = headers
                    .get("authorization")
                    .or_else(|| headers.get("x-api-key"))
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default();
                seen.lock().unwrap().push(credentials);
            }
        };
        let (models, chat, embeddings) = (record.clone(), record.clone(), record);
        let router = axum::Router::new()
            .route(
                "/models",
                get(move |headers: HeaderMap| async move {
                    models(&headers);
                    axum::Json(json!({"data": []}))
                }),
            )
            .route(
                "/chat/completions",
                post(move |headers: HeaderMap, body: String| async move {
                    chat(&headers);
                    if body.contains("\"stream\":true") {
                        return "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
                                data: [DONE]\n\n"
                            .to_string();
                    }
                    json!({
                        "model": "stub-model",
                        "choices": [{"message": {"role": "assistant", "content": "hi"},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                    })
                    .to_string()
                }),
            )
            .route(
                "/embeddings",
                post(move |headers: HeaderMap| async move {
                    embeddings(&headers);
                    axum::Json(json!({"data": [{"embedding": [0.5]}], "model": "stub-model"}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        allow_loopback_provider_for_tests(&base);
        Self { base, seen }
    }

    /// The credentials received since the last call.
    ///
    /// # Panics
    ///
    /// Panics if a handler panicked while recording.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}
