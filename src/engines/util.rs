// Helpers shared by the HTTP-based engines.

use std::cell::Cell;
use std::net::SocketAddr;
use std::time::Duration;

thread_local! {
    /// Set while this connection's thread runs through an SSH tunnel: every HTTP request made
    /// here then connects to the tunnel, while URLs (and so TLS names) keep the real host.
    static HTTP_ROUTE: Cell<Option<SocketAddr>> = const { Cell::new(None) };
}

pub fn set_http_route(local: Option<SocketAddr>) {
    HTTP_ROUTE.with(|r| r.set(local));
}

/// A blocking HTTP client with sane timeouts. TLS uses the operating system's trust store.
pub fn http() -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .user_agent(concat!("Tabula/", env!("CARGO_PKG_VERSION")))
        .tls_connector(std::sync::Arc::new(native_tls::TlsConnector::new().expect("TLS backend")));
    if let Some(local) = HTTP_ROUTE.with(|r| r.get()) {
        builder = builder.resolver(move |_: &str| Ok(vec![local]));
    }
    builder.build()
}

/// A readable message for a failed request, including the server's error body.
pub fn http_error(e: ureq::Error) -> String {
    match e {
        ureq::Error::Status(code, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let body = body.trim();
            // Most JSON APIs put the useful part in "error"/"message"/"reason".
            let detail = serde_json::from_str::<serde_json::Value>(body)
                .ok()
                .and_then(|v| find_message(&v))
                .unwrap_or_else(|| body.chars().take(600).collect());
            format!("HTTP {}: {}", code, detail)
        }
        ureq::Error::Transport(t) => t.to_string(),
    }
}

fn find_message(v: &serde_json::Value) -> Option<String> {
    use serde_json::Value;
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(o) => ["reason", "message", "error", "errors", "Message", "exception"]
            .iter()
            .find_map(|k| o.get(*k).and_then(find_message)),
        Value::Array(a) => a.iter().find_map(find_message),
        _ => None,
    }
}

/// `http` or `https` for an HTTP engine's SSL choice.
pub fn scheme(cfg: &crate::driver::ConnConfig) -> &'static str {
    if cfg.ssl == crate::driver::SslPref::Require {
        "https"
    } else {
        "http"
    }
}
