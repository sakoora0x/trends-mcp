//! Server transports: stdio (default) and optional Streamable HTTP.

use anyhow::Context;

use crate::server::TrendsServer;
use crate::service::Service;

/// Serve MCP over stdin/stdout. Logs go to stderr only, so the protocol stream stays clean.
pub async fn run_stdio(service: Service) -> anyhow::Result<()> {
    use rmcp::ServiceExt;
    let server = TrendsServer::new(service);
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .context("failed to start stdio MCP service")?;
    running
        .waiting()
        .await
        .context("stdio MCP service stopped unexpectedly")?;
    Ok(())
}

#[cfg(feature = "http")]
pub async fn run_http(service: Service, host: &str, port: u16) -> anyhow::Result<()> {
    use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
    use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

    let config = StreamableHttpServerConfig::default()
        .with_json_response(true)
        .with_sse_keep_alive(None);
    let factory_service = service.clone();
    let mcp_service: StreamableHttpService<TrendsServer, LocalSessionManager> = StreamableHttpService::new(
        move || Ok(TrendsServer::new(factory_service.clone())),
        Default::default(),
        config,
    );
    let app = axum::Router::new()
        .route_service("/mcp", mcp_service)
        .route("/health", axum::routing::get(|| async { axum::Json(serde_json::json!({"ok": true, "server": "trends-mcp", "version": crate::config::APP_VERSION})) }));
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .with_context(|| format!("failed to bind {addr}"))?;
    tracing::info!("trends-mcp Streamable HTTP listening on http://{addr}/mcp");
    eprintln!("trends-mcp: Streamable HTTP listening on http://{addr}/mcp (health: /health)");
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("HTTP server error")?;
    Ok(())
}

#[cfg(not(feature = "http"))]
pub async fn run_http(_service: Service, _host: &str, _port: u16) -> anyhow::Result<()> {
    anyhow::bail!(
        "this binary was built without the 'http' feature; rebuild with --features http or use stdio"
    )
}

#[cfg(feature = "http")]
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
