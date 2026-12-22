use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

use trends_mcp::config::{APP_NAME, APP_VERSION, REPO_URL, Settings};
use trends_mcp::engine::{CallCtx, Engine};
use trends_mcp::server::{TrendsServer, tool_catalog};
use trends_mcp::service::{Service, finish};

#[derive(Parser, Debug)]
#[command(
    name = "trends-mcp",
    version = APP_VERSION,
    about = "Keyless, local-first trend intelligence MCP server (Google Trends, News, Wikipedia, HN, social, developer and research sources)",
    long_about = None,
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run the MCP server (default: stdio; add --http for Streamable HTTP)
    Serve {
        /// Serve Streamable HTTP at /mcp (and /health) instead of stdio
        #[arg(long)]
        http: bool,
        /// Bind host for HTTP mode (default: TRENDS_HTTP_HOST or 127.0.0.1)
        #[arg(long)]
        host: Option<String>,
        /// Bind port for HTTP mode (default: TRENDS_HTTP_PORT or 8787)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Check configuration, storage and source registration without network access
    Doctor,
    /// Print the registered tools, prompts and resources as JSON
    Tools,
    /// Inspect or clear the local cache (does not touch the archive or watchlist)
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
}

#[derive(Subcommand, Debug)]
enum CacheAction {
    /// Show cache and archive statistics
    Stats,
    /// Remove expired cache entries (or all entries with --all)
    Clear {
        #[arg(long)]
        all: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{APP_NAME}: {err:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let mut settings = Settings::from_env()?;
    init_logging(&settings.log_level);
    match cli.command.unwrap_or(Command::Serve {
        http: false,
        host: None,
        port: None,
    }) {
        Command::Serve { http, host, port } => {
            if let Some(h) = host {
                settings.http_host = h;
            }
            if let Some(p) = port {
                settings.http_port = p;
            }
            let engine = Engine::new(settings.clone())?;
            let service = Service::new(engine);
            if http {
                trends_mcp::transport::run_http(service, &settings.http_host, settings.http_port).await
            } else {
                trends_mcp::transport::run_stdio(service).await
            }
        }
        Command::Doctor => {
            let engine = Engine::new(settings.clone())?;
            let service = Service::new(engine);
            let server = TrendsServer::new(service.clone());
            let ctx = CallCtx::new("doctor");
            let status = service.trends_status(&ctx).await?;
            let status = finish(&ctx, status);
            let out = serde_json::json!({
                "ok": true,
                "server": APP_NAME,
                "version": APP_VERSION,
                "repo": REPO_URL,
                "tools": tool_catalog(&server),
                "status": status,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
        Command::Tools => {
            // No database needed: build an in-memory server just to inspect the router.
            let mut s = settings.clone();
            s.disk_enabled = false;
            s.archive_enabled = false;
            let engine = Engine::new(s)?;
            let server = TrendsServer::new(Service::new(engine));
            let out = serde_json::json!({"version": APP_VERSION, "tools": tool_catalog(&server)});
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
        Command::Cache { action } => {
            let engine = Engine::new(settings)?;
            let out = match action {
                CacheAction::Stats => engine.db_stats(),
                CacheAction::Clear { all } => {
                    let removed = engine.db().cache_clear(!all)?;
                    serde_json::json!({"removed": removed, "all": all, "stats": engine.db_stats()})
                }
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
            Ok(())
        }
    }
}

fn init_logging(level: &str) {
    let filter = std::env::var("RUST_LOG")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| level.to_string());
    let env_filter = EnvFilter::try_new(&filter).unwrap_or_else(|_| EnvFilter::new("warn"));
    // Always stderr: stdout is the MCP stdio transport.
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}
