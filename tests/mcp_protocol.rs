//! End-to-end MCP protocol smoke test: spawns the real binary over stdio, performs
//! the handshake, lists tools/prompts/resources, reads a resource, renders a prompt
//! and calls local-only tools. No network access is required.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Server {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Server {
    fn start() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut child = Command::new(env!("CARGO_BIN_EXE_trends-mcp"))
            .env("TRENDS_DATA_DIR", dir.path())
            .env("TRENDS_LOG_LEVEL", "error")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn trends-mcp");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut s = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let init = s.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "trends-mcp-test", "version": "0.1"}
            }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "trends-mcp");
        assert!(init["result"]["capabilities"]["tools"].is_object());
        assert!(init["result"]["capabilities"]["prompts"].is_object());
        assert!(init["result"]["capabilities"]["resources"].is_object());
        s.notify("notifications/initialized", json!({}));
        s
    }

    fn notify(&mut self, method: &str, params: Value) {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        writeln!(self.stdin, "{msg}").expect("write notification");
        self.stdin.flush().expect("flush");
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{msg}").expect("write request");
        self.stdin.flush().expect("flush");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read response");
        let response: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid JSON from server: {e}: {line}"));
        assert_eq!(response["id"], id, "response id mismatch: {response}");
        response
    }

    fn tool(&mut self, name: &str, arguments: Value) -> Value {
        let response = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        assert!(
            response.get("error").is_none(),
            "RPC error calling {name}: {response}"
        );
        response["result"].clone()
    }

    fn tool_json(&mut self, name: &str, arguments: Value) -> Value {
        let result = self.tool(name, arguments);
        assert_ne!(result["isError"], true, "tool {name} returned an error: {result}");
        let text = result["content"][0]["text"].as_str().expect("text content");
        serde_json::from_str(text).unwrap_or_else(|e| panic!("tool {name} returned non-JSON: {e}: {text}"))
    }

    fn shutdown(mut self) {
        drop(self.stdin);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_handshake_lists_tools_prompts_and_resources() {
    let mut s = Server::start();
    let tools = s.request("tools/list", json!({}));
    let names: Vec<String> = tools["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|t| t["name"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(names.len(), 32, "expected 32 tools, got {names:?}");
    for expected in [
        "interest_over_time",
        "discover_topics",
        "validate_topic",
        "research_brief",
        "cross_source_pulse",
        "hacker_news",
        "social_pulse",
        "developer_pulse",
        "research_pulse",
        "what_changed",
        "trend_history",
        "recurring_topics",
        "watchlist_add",
        "watchlist_digest",
        "trends_status",
        "cache_clear",
    ] {
        assert!(names.iter().any(|n| n == expected), "missing tool {expected}");
    }
    // Every tool has a description and an object input schema.
    for t in tools["result"]["tools"].as_array().unwrap() {
        assert!(
            t["description"].as_str().map(|d| !d.is_empty()).unwrap_or(false),
            "tool without description: {t}"
        );
        assert_eq!(
            t["inputSchema"]["type"], "object",
            "tool schema is not an object: {t}"
        );
        let ro = t["annotations"]["readOnlyHint"].as_bool();
        assert!(
            ro.is_some(),
            "tool missing readOnlyHint annotation: {}",
            t["name"]
        );
    }

    let prompts = s.request("prompts/list", json!({}));
    let pnames: Vec<&str> = prompts["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(
        pnames,
        vec![
            "blog_ideas_from_trends",
            "content_brief",
            "answer_brief",
            "weekly_review",
            "trend_jacking_brief",
            "research_to_post"
        ]
    );

    let resources = s.request("resources/list", json!({}));
    let uris: Vec<&str> = resources["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["uri"].as_str())
        .collect();
    assert_eq!(
        uris,
        vec![
            "trends://guide/start",
            "trends://guide/metrics",
            "trends://guide/sources",
            "trends://guide/skill",
            "trends://status"
        ]
    );
    s.shutdown();
}

#[test]
fn prompts_resources_and_local_tools_work_without_network() {
    let mut s = Server::start();

    // Resource read: static guide and dynamic local status.
    let guide = s.request("resources/read", json!({"uri": "trends://guide/start"}));
    let text = guide["result"]["contents"][0]["text"]
        .as_str()
        .expect("guide text");
    assert!(text.contains("trends-mcp"), "guide should mention the server");
    assert_eq!(guide["result"]["contents"][0]["mimeType"], "text/markdown");

    let status_resource = s.request("resources/read", json!({"uri": "trends://status"}));
    let status_text = status_resource["result"]["contents"][0]["text"].as_str().unwrap();
    let status_json: Value = serde_json::from_str(status_text).expect("status resource is JSON");
    assert_eq!(status_json["_meta"]["requests_made"], 0);
    assert_eq!(status_json["_meta"]["tool"], "status_resource");

    // Prompt render uses arguments.
    let prompt = s.request("prompts/get", json!({"name": "answer_brief", "arguments": {"question": "how to descale an espresso machine", "geo": "US"}}));
    let ptext = prompt["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("prompt text");
    assert!(ptext.contains("how to descale an espresso machine"));
    assert!(ptext.contains("market: US"));
    assert!(ptext.contains("validate_topic"));

    // Missing required argument is a protocol error, not a crash.
    let bad_prompt = s.request("prompts/get", json!({"name": "answer_brief", "arguments": {}}));
    assert!(
        bad_prompt.get("error").is_some(),
        "missing prompt argument should error"
    );

    // Local-only tool: status reports zero requests and the full source registry.
    let status = s.tool_json("trends_status", json!({}));
    assert_eq!(status["_meta"]["requests_made"], 0);
    assert_eq!(status["_meta"]["cache_hits"], 0);
    assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(status["sources"].as_array().unwrap().len(), 11);
    assert_eq!(status["watchlist_items"], 0);
    assert!(
        status["known_source_shifts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["date"] == "2026-07-12")
    );

    // Watchlist lifecycle is local and persists across calls in the same process.
    let added = s.tool_json(
        "watchlist_add",
        json!({"topic": "espresso", "geo": "US", "notes": "test topic"}),
    );
    assert_eq!(added["created"], true);
    assert_eq!(added["watchlist_count"], 1);
    let listed = s.tool_json("watchlist_list", json!({}));
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["items"][0]["topic"], "espresso");

    // Archive-only digest makes zero network requests when refresh=false and there are no snapshots.
    let digest = s.tool_json("watchlist_digest", json!({"refresh": false, "since_days": 7}));
    assert_eq!(digest["checked"], 1);
    assert_eq!(digest["results"][0]["status"], "no_history");
    assert_eq!(digest["_meta"]["requests_made"], 0);

    // Archive-only history and recurring topics are empty but valid.
    let history = s.tool_json("trend_history", json!({"keyword": "espresso"}));
    assert_eq!(history["observations"], 0);
    assert!(history["reason"].as_str().unwrap_or("").contains("No archived"));
    let recurring = s.tool_json("recurring_topics", json!({"geo": "US"}));
    assert_eq!(recurring["topics_total"], 0);

    // Remove and confirm.
    let removed = s.tool_json("watchlist_remove", json!({"topic_or_id": "ESPRESSO"}));
    assert_eq!(removed["removed"], true);
    assert_eq!(removed["watchlist_count"], 0);

    // Cache clear is local and keeps the archive.
    let cleared = s.tool_json("cache_clear", json!({"expired_only": true}));
    assert!(cleared["removed"].is_number());

    // Validation errors are returned as MCP tool errors with actionable text.
    let bad = s.tool(
        "interest_over_time",
        json!({"keywords": ["espresso"], "timeframe": "not-a-window"}),
    );
    assert_eq!(
        bad["isError"], true,
        "invalid timeframe should be a tool error: {bad}"
    );
    let msg = bad["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        msg.contains("invalid argument"),
        "expected validation text, got: {msg}"
    );
    assert!(
        msg.contains("timeframe"),
        "expected field name in error, got: {msg}"
    );

    let bad_geo = s.tool(
        "discover_topics",
        json!({"seed_keywords": ["espresso"], "geo": "USA"}),
    );
    assert_eq!(bad_geo["isError"], true, "invalid geo should be a tool error");
    assert!(
        bad_geo["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("geo")
    );

    let bad_mid = s.tool("validate_topic", json!({"topic": "/m/0ctfk"}));
    assert_eq!(
        bad_mid["isError"], true,
        "entity mid should be rejected in validate_topic"
    );

    s.shutdown();
}
