//! The Model Context Protocol over stdio: one JSON-RPC message per line on
//! stdin, one answer per line on stdout, logs on stderr.
//!
//! The server is "dual-era": it answers the `initialize` handshake of
//! clients that speak MCP 2025-11-25 and earlier, and the stateless
//! requests (`server/discover`, version in `_meta`) of MCP 2026-07-28.
//! Only tools are offered, so the rest of the protocol is a few lines.

use std::io::{self, BufRead, Write};

use serde_json::{json, Map, Value};

use super::tools::{self, Outcome};

/// Revisions that use the `initialize` handshake, newest first.
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Revisions that carry the version in each request's `_meta`.
const MODERN: [&str; 1] = ["2026-07-28"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
/// The tool list never changes while the server runs.
const TOOLS_TTL_MS: u64 = 24 * 60 * 60 * 1000;
/// A request line longer than this is refused (a note is at most 2 MB).
const MAX_LINE: u64 = 32 * 1024 * 1024;

/// Shown to the assistant once per conversation, so it stays short.
const INSTRUCTIONS: &str = "Magnetite holds the user's tasks, calendar and notes. For what's due or planned, call agenda first. Ids from a tool's output work in that tool.";

/// Serve until stdin closes. `call` runs a tool.
pub fn serve(input: impl BufRead, mut output: impl Write, call: &mut dyn FnMut(&str, &Value) -> Outcome) -> io::Result<()> {
    let mut input = input.take(MAX_LINE);
    let mut line = Vec::new();
    loop {
        line.clear();
        input.set_limit(MAX_LINE);
        if input.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        if !line.ends_with(b"\n") && input.limit() == 0 {
            // Too long: answer, then skip the rest of that line.
            write(&mut output, &error(Value::Null, -32600, "Request too large"))?;
            loop {
                line.clear();
                input.set_limit(MAX_LINE);
                if input.read_until(b'\n', &mut line)? == 0 || line.ends_with(b"\n") {
                    break;
                }
            }
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        if text.trim().is_empty() {
            continue;
        }
        if let Some(reply) = handle(text.trim(), call) {
            write(&mut output, &reply)?;
        }
    }
}

fn write(output: &mut impl Write, msg: &Value) -> io::Result<()> {
    // serde_json escapes newlines inside strings, so one message is one line.
    serde_json::to_writer(&mut *output, msg)?;
    output.write_all(b"\n")?;
    output.flush()
}

/// The answer to one message, or `None` for a notification.
pub fn handle(text: &str, call: &mut dyn FnMut(&str, &Value) -> Outcome) -> Option<Value> {
    let msg: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return Some(error(Value::Null, -32700, "Parse error")),
    };
    let Value::Object(msg) = msg else {
        return Some(error(Value::Null, -32600, "Expected one JSON-RPC request per line"));
    };
    // Notifications (initialized, cancelled, …) need no answer.
    let id = msg.get("id").cloned()?;
    let method = match msg.get("method") {
        Some(Value::String(m)) => m.as_str(),
        // A response to a request we never send.
        None if msg.contains_key("result") || msg.contains_key("error") => return None,
        _ => return Some(error(id, -32600, "Invalid request: method must be a string")),
    };
    let empty = Map::new();
    let params = msg.get("params").and_then(Value::as_object).unwrap_or(&empty);
    let requested = params.get("_meta").and_then(|m| m.get(VERSION_KEY)).and_then(Value::as_str);
    if let Some(v) = requested {
        if !MODERN.contains(&v) && !LEGACY.contains(&v) {
            let supported: Vec<&str> = MODERN.iter().chain(LEGACY.iter()).copied().collect();
            return Some(json!({
                "jsonrpc": "2.0", "id": id,
                "error": {"code": -32022, "message": "Unsupported protocol version", "data": {"supported": supported, "requested": v}}
            }));
        }
    }
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = LEGACY.iter().find(|v| **v == asked).copied().unwrap_or(LEGACY[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": server_info(),
                "instructions": INSTRUCTIONS
            })
        }
        "server/discover" => json!({
            "resultType": "complete",
            "supportedVersions": MODERN,
            "capabilities": {"tools": {}},
            "_meta": {SERVER_INFO_KEY: server_info()},
            "instructions": INSTRUCTIONS,
            "ttlMs": TOOLS_TTL_MS,
            "cacheScope": "public"
        }),
        "ping" => json!({}),
        "tools/list" => json!({"resultType": "complete", "tools": tools::list(), "ttlMs": TOOLS_TTL_MS, "cacheScope": "public"}),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(error(id, -32602, "tools/call needs a tool name"));
            };
            if !matches!(name, "agenda" | "tasks" | "notes" | "calendar") {
                return Some(error(id, -32602, &format!("Unknown tool: {name}")));
            }
            let args = params.get("arguments").cloned().unwrap_or(Value::Null);
            let (text, is_error) = match call(name, &args) {
                Ok(text) => (text, false),
                Err(text) => (text, true),
            };
            // Only the closing newline goes: trailing spaces can be note text.
            json!({"resultType": "complete", "content": [{"type": "text", "text": text.trim_end_matches('\n')}], "isError": is_error})
        }
        _ => return Some(error(id, -32601, &format!("Method not found: {method}"))),
    };
    let mut result = result;
    if requested.is_some_and(|v| MODERN.contains(&v)) {
        if let Some(obj) = result.as_object_mut() {
            obj.entry("resultType").or_insert_with(|| json!("complete"));
            let meta = obj.entry("_meta").or_insert_with(|| json!({}));
            if let Some(meta) = meta.as_object_mut() {
                meta.entry(SERVER_INFO_KEY).or_insert_with(server_info);
            }
        }
    }
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

fn server_info() -> Value {
    json!({"name": "magnetite", "title": "Magnetite", "version": env!("CARGO_PKG_VERSION")})
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(msg: Value) -> Option<Value> {
        handle(&msg.to_string(), &mut |tool, args| match tool {
            "tasks" if args["action"] == "fail" => Err("it failed".into()),
            _ => Ok(format!("ran {tool} {args}\n")),
        })
    }

    #[test]
    fn older_clients_shake_hands_and_list_tools() {
        let init = |v: &str| ask(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": v}})).unwrap();
        let r = init("2025-06-18");
        assert_eq!(r["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(r["result"]["capabilities"], json!({"tools": {"listChanged": false}}));
        assert_eq!(r["result"]["serverInfo"]["name"], "magnetite");
        assert_eq!(init("2099-01-01")["result"]["protocolVersion"], LEGACY[0], "an unknown version gets the newest we know");
        assert_eq!(ask(json!({"jsonrpc": "2.0", "method": "notifications/initialized"})), None);
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": "p", "method": "ping"})).unwrap()["result"], json!({}));
        let list = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"].as_array().map(Vec::len), Some(4));
        assert_eq!(list["id"], 2);
    }

    #[test]
    fn tool_calls_answer_with_text_and_errors_are_marked() {
        let call = |args: Value| ask(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "tasks", "arguments": args}})).unwrap();
        let ok = call(json!({"action": "list"}));
        assert_eq!(ok["result"]["content"], json!([{"type": "text", "text": "ran tasks {\"action\":\"list\"}"}]));
        assert_eq!(ok["result"]["isError"], false);
        let failed = call(json!({"action": "fail"}));
        assert_eq!((failed["result"]["isError"].clone(), failed["result"]["content"][0]["text"].clone()), (json!(true), json!("it failed")));
        let unknown = ask(json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "shell"}})).unwrap();
        assert_eq!(unknown["error"]["code"], -32602);
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": 5, "method": "resources/list"})).unwrap()["error"]["code"], -32601);
        assert_eq!(handle("{not json", &mut |_, _| Ok(String::new())).unwrap()["error"]["code"], -32700);
        assert_eq!(handle("[1, 2]", &mut |_, _| Ok(String::new())).unwrap()["error"]["code"], -32600);
        // A request with a broken method is answered, so the client doesn't wait.
        for bad in [json!({"jsonrpc": "2.0", "id": 17, "method": 1}), json!({"jsonrpc": "2.0", "id": 18})] {
            let r = ask(bad.clone()).unwrap_or_else(|| panic!("no answer to {bad}"));
            assert_eq!((r["id"].clone(), r["error"]["code"].clone()), (bad["id"].clone(), json!(-32600)));
        }
        // A response to us needs no answer.
        assert_eq!(ask(json!({"jsonrpc": "2.0", "id": 19, "result": {}})), None);
    }

    #[test]
    fn tool_text_keeps_its_trailing_spaces() {
        let r = handle(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"notes","arguments":{}}}"#, &mut |_, _| {
            Ok("Note.md (1 lines)\nhard break  \n\n".into())
        })
        .unwrap();
        assert_eq!(r["result"]["content"][0]["text"], "Note.md (1 lines)\nhard break  ");
    }

    #[test]
    fn newer_clients_discover_and_name_their_version_per_request() {
        let meta = |v: &str| json!({VERSION_KEY: v, "io.modelcontextprotocol/clientCapabilities": {}});
        let discover = ask(json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": meta("2026-07-28")}})).unwrap();
        assert_eq!(discover["result"]["supportedVersions"], json!(["2026-07-28"]));
        assert_eq!(discover["result"]["_meta"][SERVER_INFO_KEY]["name"], "magnetite");
        let list = ask(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {"_meta": meta("2026-07-28")}})).unwrap();
        assert_eq!((list["result"]["resultType"].clone(), list["result"]["cacheScope"].clone()), (json!("complete"), json!("public")));
        assert_eq!(list["result"]["_meta"][SERVER_INFO_KEY]["title"], "Magnetite");
        let old = ask(json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {"_meta": meta("1999-01-01")}})).unwrap();
        assert_eq!(old["error"]["code"], -32022);
        assert_eq!(old["error"]["data"]["requested"], "1999-01-01");
        assert_eq!(old["error"]["data"]["supported"][0], "2026-07-28");
    }

    #[test]
    fn each_answer_is_one_line_and_the_loop_ends_with_stdin() {
        let input = concat!(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n",
            "\n",
            "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/cancelled\"}\n",
            "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"notes\",\"arguments\":{}}}"
        );
        let mut out = Vec::new();
        serve(input.as_bytes(), &mut out, &mut |_, _| Ok("line one\nline two".into())).unwrap();
        let lines: Vec<Value> = String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["result"]["content"][0]["text"], "line one\nline two");
    }
}
