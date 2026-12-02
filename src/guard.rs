//! Every request must name us by a loopback host.
//!
//! Topcoat's OriginPolicy stops cross-site writes, but it trusts `Sec-Fetch-Site:
//! same-origin`, which a DNS-rebinding page gets: it loads from `evil.example:PORT`
//! after pointing that name at 127.0.0.1. Its requests carry `Host: evil.example:PORT`,
//! so checking the Host closes that hole for pages, shards, procedures and the websocket.

use topcoat::{
    context::Cx,
    router::{Body, Layer, LayerFuture, Next, Path, error::forbidden, request::headers},
};

pub struct HostGuard;

pub fn host_allowed(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        // "[::1]:3400" or "127.0.0.1:3400"
        Some((n, port)) if port.chars().all(|c| c.is_ascii_digit()) => n,
        _ => host,
    };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

impl Layer for HostGuard {
    fn path(&self) -> Option<&Path> {
        None
    }

    fn handle<'a>(&'a self, cx: &'a Cx, body: Body, next: Next<'a>) -> LayerFuture<'a> {
        Box::pin(async move {
            let host = headers(cx).get("host").and_then(|h| h.to_str().ok()).unwrap_or("");
            if !host_allowed(host) {
                return Err(forbidden().into());
            }
            next.run(cx, body).await
        })
    }
}

#[cfg(test)]
mod tests {
    use super::host_allowed;

    #[test]
    fn only_loopback_names() {
        for ok in ["127.0.0.1:3400", "localhost:3400", "[::1]:3400", "127.0.0.1", "localhost"] {
            assert!(host_allowed(ok), "{ok}");
        }
        for bad in ["evil.example:3400", "127.0.0.1.evil.example:3400", "localhost.evil:3400", "", "0.0.0.0:3400", "192.168.1.5:3400", "[::1]x:3400"] {
            assert!(!host_allowed(bad), "{bad}");
        }
    }
}
