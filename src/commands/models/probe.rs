//! HTTP probing of OpenAI-compatible `/v1/models` endpoints.

use std::time::{Duration, Instant};

use tokio::task::JoinSet;

use super::types::{EndpointConfig, ModelEntry, ProbeResult, ProbeStatus};

/// Probe a single endpoint. Never fails — classification goes in the result.
pub async fn probe_endpoint(client: &reqwest::Client, ep: &EndpointConfig) -> ProbeResult {
    let url = format!("{}/v1/models", ep.url.trim_end_matches('/'));
    let started = Instant::now();

    let mut builder = client.get(&url);
    let mut hint = None;
    if let Some(var) = ep.api_key_env.as_deref() {
        match std::env::var(var) {
            Ok(token) if !token.is_empty() => {
                // Strata parity: send Bearer + x-api-key together so one token
                // works against both strata and Bearer-only backends.
                builder = builder.bearer_auth(&token).header("x-api-key", token);
            }
            _ => {
                hint = Some(format!(
                    "env var {} is not set; endpoint may require auth",
                    var
                ));
            }
        }
    }

    let mut result = match builder.send().await {
        Err(e) => ProbeResult {
            name: ep.name.clone(),
            url: ep.url.clone(),
            status: ProbeStatus::Unreachable,
            models: Vec::new(),
            error: Some(e.to_string()),
            hint,
            latency_ms: 0,
        },
        Ok(resp) => {
            let code = resp.status().as_u16();
            if code == 401 || code == 403 {
                ProbeResult {
                    name: ep.name.clone(),
                    url: ep.url.clone(),
                    status: ProbeStatus::AuthFailed,
                    models: Vec::new(),
                    error: Some(format!("HTTP {}", code)),
                    hint,
                    latency_ms: 0,
                }
            } else if !resp.status().is_success() {
                ProbeResult {
                    name: ep.name.clone(),
                    url: ep.url.clone(),
                    status: ProbeStatus::Http { code },
                    models: Vec::new(),
                    error: Some(format!("HTTP {}", code)),
                    hint,
                    latency_ms: 0,
                }
            } else {
                match resp.text().await {
                    Ok(body) => match parse_models_body(&body) {
                        Some(models) => ProbeResult {
                            name: ep.name.clone(),
                            url: ep.url.clone(),
                            status: ProbeStatus::Up {
                                model_count: models.len(),
                            },
                            models,
                            error: None,
                            hint,
                            latency_ms: 0,
                        },
                        None => ProbeResult {
                            name: ep.name.clone(),
                            url: ep.url.clone(),
                            status: ProbeStatus::BadBody,
                            models: Vec::new(),
                            error: Some("response was not JSON with a data[] array".into()),
                            hint,
                            latency_ms: 0,
                        },
                    },
                    Err(e) => ProbeResult {
                        name: ep.name.clone(),
                        url: ep.url.clone(),
                        status: ProbeStatus::BadBody,
                        models: Vec::new(),
                        error: Some(format!("failed to read body: {}", e)),
                        hint,
                        latency_ms: 0,
                    },
                }
            }
        }
    };
    result.latency_ms = started.elapsed().as_millis() as u64;
    result
}

/// Parse the OpenAI `/v1/models` body. Returns None if shape is wrong.
pub fn parse_models_body(body: &str) -> Option<Vec<ModelEntry>> {
    let json: serde_json::Value = serde_json::from_str(body).ok()?;
    let data = json.get("data")?.as_array()?;
    let models: Vec<ModelEntry> = data
        .iter()
        .filter_map(|entry| serde_json::from_value::<ModelEntry>(entry.clone()).ok())
        .collect();
    Some(models)
}

/// Probe all endpoints concurrently, preserving input order.
pub async fn probe_all(endpoints: &[EndpointConfig], client: &reqwest::Client) -> Vec<ProbeResult> {
    let mut set = JoinSet::new();
    for (i, ep) in endpoints.iter().enumerate() {
        let client = client.clone();
        let ep = ep.clone();
        set.spawn(async move { (i, probe_endpoint(&client, &ep).await) });
    }
    let mut results: Vec<Option<ProbeResult>> = vec![None; endpoints.len()];
    while let Some(joined) = set.join_next().await {
        if let Ok((i, result)) = joined {
            results[i] = Some(result);
        }
    }
    results.into_iter().flatten().collect()
}

pub fn build_client(timeout_secs: u64) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(1)))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spawn a one-shot mock HTTP server returning a canned response.
    fn spawn_mock(status_line: &'static str, body: &'static str) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                // Drain the request headers first: closing with unread data in
                // the receive buffer makes the kernel RST the connection and
                // hyper cancels the request ("operation was canceled").
                let mut buf = Vec::new();
                let mut tmp = [0u8; 512];
                loop {
                    match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    status_line,
                    body.len(),
                    body
                );
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });
        port
    }

    fn ep(url: String) -> EndpointConfig {
        EndpointConfig {
            name: "mock".into(),
            url,
            api_key_env: None,
        }
    }

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn probe_classifies_up_with_models() {
        let port = spawn_mock("200 OK", r#"{"data":[{"id":"test-model","loaded":false}]}"#);
        let result =
            probe_endpoint(&test_client(), &ep(format!("http://127.0.0.1:{}", port))).await;
        assert!(
            matches!(result.status, ProbeStatus::Up { model_count: 1 }),
            "unexpected result: {:?}",
            result
        );
        assert_eq!(result.models[0].id, "test-model");
    }

    #[tokio::test]
    async fn probe_classifies_auth_failed() {
        let port = spawn_mock("401 Unauthorized", r#"{"error":"invalid key"}"#);
        let result =
            probe_endpoint(&test_client(), &ep(format!("http://127.0.0.1:{}", port))).await;
        assert!(matches!(result.status, ProbeStatus::AuthFailed));
    }

    #[tokio::test]
    async fn probe_classifies_unreachable() {
        // Port 1 on localhost: connection refused immediately.
        let result = probe_endpoint(&test_client(), &ep("http://127.0.0.1:1".into())).await;
        assert!(matches!(result.status, ProbeStatus::Unreachable));
    }

    #[tokio::test]
    async fn probe_all_preserves_order() {
        let p1 = spawn_mock("200 OK", r#"{"data":[{"id":"m1"}]}"#);
        let p2 = spawn_mock("401 Unauthorized", "{}");
        let endpoints = vec![
            ep(format!("http://127.0.0.1:{}", p1)),
            ep(format!("http://127.0.0.1:{}", p2)),
        ];
        let results = probe_all(&endpoints, &test_client()).await;
        assert_eq!(results.len(), 2);
        assert!(matches!(results[0].status, ProbeStatus::Up { .. }));
        assert!(matches!(results[1].status, ProbeStatus::AuthFailed));
    }

    #[test]
    fn parse_models_body_handles_studio_extensions() {
        let body = r#"{"data":[{"id":"qwen4-35b","owned_by":"unsloth","loaded":true,"quant":"UD-Q4_K_XL","context_length":500000},{"id":"no-id-fields"}]}"#;
        let models = parse_models_body(body).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].loaded, Some(true));
        assert_eq!(models[0].context_length, Some(500000));
        assert_eq!(models[1].quant, None);
    }

    #[test]
    fn parse_models_body_rejects_garbage() {
        assert!(parse_models_body("not json").is_none());
        assert!(parse_models_body(r#"{"no_data":true}"#).is_none());
    }
}
