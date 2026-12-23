use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/fixtures")
}

fn send_msg(stdin: &mut impl Write, body: &Value) {
    let payload = serde_json::to_string(body).unwrap();
    write!(stdin, "Content-Length: {}\r\n\r\n{}", payload.len(), payload).unwrap();
    stdin.flush().unwrap();
}

fn read_msg(reader: &mut BufReader<impl Read>) -> Value {
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_length = rest.trim().parse().unwrap();
        }
    }
    let mut buf = vec![0u8; content_length];
    reader.read_exact(&mut buf).unwrap();
    serde_json::from_slice(&buf).unwrap()
}

fn wait_for_response(reader: &mut BufReader<impl Read>, id: u64) -> Value {
    loop {
        let msg = read_msg(reader);
        if msg.get("id").and_then(Value::as_u64) == Some(id) {
            return msg;
        }
    }
}

fn wait_for_diagnostics(reader: &mut BufReader<impl Read>) -> Value {
    loop {
        let msg = read_msg(reader);
        if msg.get("method").and_then(Value::as_str) == Some("textDocument/publishDiagnostics") {
            return msg;
        }
    }
}

#[test]
fn test_lsp_stdio_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_sqlm");
    let mut child = Command::new(bin)
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn sqlm lsp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1. initialize
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "capabilities": {} }
        }),
    );
    let init_resp = wait_for_response(&mut stdout, 1);
    assert_eq!(init_resp["result"]["serverInfo"]["name"], "sqlm");
    assert_eq!(init_resp["result"]["capabilities"]["hoverProvider"], true);
    assert_eq!(init_resp["result"]["capabilities"]["definitionProvider"], true);

    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    );

    // 2. didOpen on spend_share_report.sqlm
    let report = fixtures_dir()
        .join("reports/spend_share_report.sqlm")
        .canonicalize()
        .unwrap();
    let report_uri = format!("file://{}", report.display());
    let report_src = std::fs::read_to_string(&report).unwrap();

    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didOpen",
            "params": {
                "textDocument": {
                    "uri": report_uri,
                    "languageId": "sqlm",
                    "version": 1,
                    "text": report_src
                }
            }
        }),
    );
    let open_diags = wait_for_diagnostics(&mut stdout);
    assert_eq!(open_diags["params"]["diagnostics"].as_array().unwrap().len(), 0);

    // 3. hover on `spend_share` call (line 5, col 8: `  join spend_share(...)`)
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/hover",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 5, "character": 8 }
            }
        }),
    );
    let hover_resp = wait_for_response(&mut stdout, 2);
    let hover_text = if let Some(s) = hover_resp["result"]["contents"]["value"].as_str() {
        s.to_string()
    } else {
        hover_resp["result"]["contents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                item.as_str()
                    .or_else(|| item["value"].as_str())
                    .unwrap_or("")
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(hover_text.contains("spend_share($start date, $stop date)"), "{hover_text}");
    assert!(hover_text.contains("materializes: s"), "{hover_text}");
    assert!(hover_text.contains("Each user's share of total paid spend"), "{hover_text}");

    // 4. goto_definition on `spend_share` call -> lib/reports.sqlm
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/definition",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 5, "character": 8 }
            }
        }),
    );
    let def_resp = wait_for_response(&mut stdout, 3);
    let target_uri = def_resp["result"]["uri"].as_str().unwrap();
    assert!(target_uri.ends_with("lib/reports.sqlm"), "{target_uri}");

    // 5. custom request: sqlm/compiledSql
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "sqlm/compiledSql",
            "params": { "uri": report_uri }
        }),
    );
    let compiled_resp = wait_for_response(&mut stdout, 4);
    let sql = compiled_resp["result"]["sql"].as_str().unwrap();
    assert!(sql.contains("WITH s AS MATERIALIZED ("), "{sql}");

    // 6. didChange with misspelled column -> publishes diagnostic
    let broken_src = report_src.replace("u.email", "u.emial");
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": report_uri, "version": 2 },
                "contentChanges": [{ "text": broken_src }]
            }
        }),
    );
    let broken_diags = wait_for_diagnostics(&mut stdout);
    let diag_list = broken_diags["params"]["diagnostics"].as_array().unwrap();
    assert!(
        diag_list
            .iter()
            .any(|d| d["message"].as_str().unwrap_or("").contains("emial")),
        "{diag_list:?}"
    );

    // 7. shutdown & exit
    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 5, "method": "shutdown", "params": null }),
    );
    let _ = wait_for_response(&mut stdout, 5);
    send_msg(&mut stdin, &json!({ "jsonrpc": "2.0", "method": "exit", "params": null }));

    let status = child.wait().unwrap();
    assert!(status.success());
}
