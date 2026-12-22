# Install trends-mcp in your MCP client

`trends-mcp` is a stdio MCP server (and optionally Streamable HTTP). No API keys or accounts are required. You need the binary on `PATH` or an absolute path.

## 1. Get the binary

**Cargo (Rust 1.88+)**

```bash
cargo install --git https://github.com/sakoora0x/trends-mcp --locked
```

**From a clone**

```bash
git clone https://github.com/sakoora0x/trends-mcp && cd trends-mcp
cargo build --release --locked
# binary: ./target/release/trends-mcp
```

**Docker**

```bash
docker build -t trends-mcp .
```

**Verify**

```bash
trends-mcp --version
trends-mcp doctor | head -40
```

`doctor` prints JSON with the resolved data directory, tools and settings without touching the network.

## 2. Client configuration

### Claude Desktop

Edit `claude_desktop_config.json` (macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`; Windows: `%APPDATA%\Claude\claude_desktop_config.json`):

```json
{
  "mcpServers": {
    "trends": {
      "command": "trends-mcp",
      "env": {
        "TRENDS_DATA_DIR": "/absolute/path/to/trends-data"
      }
    }
  }
}
```

Restart Claude Desktop. `env` is optional; omit `TRENDS_DATA_DIR` to use the OS default data directory.

### Claude Code

```bash
claude mcp add trends -- trends-mcp
# with env:
claude mcp add trends -e TRENDS_HL=en-US -- trends-mcp
```

### Cursor

`~/.cursor/mcp.json` (or `.cursor/mcp.json` in the project):

```json
{
  "mcpServers": {
    "trends": { "command": "trends-mcp" }
  }
}
```

### VS Code (Copilot Chat / MCP)

`.vscode/mcp.json`:

```json
{
  "servers": {
    "trends": {
      "type": "stdio",
      "command": "trends-mcp",
      "env": { "TRENDS_LOG_LEVEL": "warn" }
    }
  }
}
```

### Codex CLI

`~/.codex/config.toml`:

```toml
[mcp_servers.trends]
command = "trends-mcp"
# args = ["serve"]
# env = { TRENDS_HL = "en-US" }
```

### Windsurf

`~/.codeium/windsurf/mcp_config.json`:

```json
{
  "mcpServers": {
    "trends": { "command": "trends-mcp" }
  }
}
```

### Docker-backed clients

Use Docker with `-i` (interactive stdin) and a volume for the local database:

```json
{
  "mcpServers": {
    "trends": {
      "command": "docker",
      "args": ["run", "--rm", "-i", "-v", "trends-mcp-data:/data", "trends-mcp"]
    }
  }
}
```

### Streamable HTTP

```bash
trends-mcp serve --http --host 127.0.0.1 --port 8787
```

- MCP endpoint: `http://127.0.0.1:8787/mcp`
- Health: `http://127.0.0.1:8787/health`

Point any Streamable HTTP MCP client at the `/mcp` URL. The server binds loopback by default and validates local Host/Origin headers; put authentication in front if you expose it beyond localhost.

## 3. Optional environment

| Variable | Why |
|---|---|
| `TRENDS_DATA_DIR` | Where `trends.db` (cache, archive, snapshots, watchlist) lives |
| `TRENDS_CACHE=0` | No persistence (in-memory only) |
| `TRENDS_ARCHIVE=0` | No automatic observations/snapshots; watchlist still works |
| `TRENDS_HL=en-US` | Pin Trends/Autocomplete language instead of following `geo` |
| `TRENDS_GITHUB_TOKEN` | Raise GitHub search limit from 10 to 30 requests/min |
| `TRENDS_HN=0` | Disable Hacker News lookups |
| `TRENDS_REDDIT=1` | Opt in to Reddit public search (often 403 without auth) |
| `TRENDS_GOOGLE_MIN_INTERVAL=4.5` | Be gentler with Google Trends |
| `TRENDS_PROXIES=http://…,http://…` | Rotate Google traffic across proxies |

Full list in the [README configuration table](README.md#configuration).

## 4. First calls to try

```text
Use trends_status to confirm sources are idle and the cache is empty.
Run research_brief on "home espresso" for US readers with format="markdown".
Validate "best espresso machine for home" with validate_topic in the US.
```

If Google Trends returns a 429, the response tells you how long the lane is cooling down. Other sources continue to work; wait and retry, or start with one seed and fewer calls.
