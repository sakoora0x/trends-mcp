# Security policy

## Reporting a vulnerability

Please open a private security advisory on GitHub (Security → Advisories → Report a vulnerability) rather than a public issue. Include steps to reproduce, affected version and impact. You can expect an initial response within a few days.

## Design notes

- `trends-mcp` makes outbound HTTPS requests only to the public data sources configured in `src/config.rs` (overridable with `TRENDS_*_BASE` for mirrors/tests) and to proxies you configure.
- No credentials are required. Optional tokens (`TRENDS_GITHUB_TOKEN`) are sent only to their own API host and are never written to logs or the database.
- The local SQLite database (cache, archive, snapshots, watchlist) lives in `TRENDS_DATA_DIR` with owner-only permissions on Unix. It is never uploaded.
- Logs go to stderr only; stdout is reserved for the stdio MCP protocol.
- HTTP mode (`serve --http`) binds `127.0.0.1` by default and validates local Host/Origin. It has no built-in authentication: do not expose it to untrusted networks without an authenticating reverse proxy.
- Upstream content is treated as untrusted text: HTML is stripped from snippets/social posts, XML is parsed without external entities, and output payloads are bounded (series downsampling, list caps, truncated post/abstract text).
