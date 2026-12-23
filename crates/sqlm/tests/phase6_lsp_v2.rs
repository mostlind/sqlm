use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use rowan::TextSize;
use serde_json::{Value, json};

use sqlm::{Analysis, CompletionKind};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/fixtures")
}

#[test]
fn test_completion_qualified_columns_params_and_tables() {
    let report = fixtures_dir()
        .join("reports/top_pro_customers.sqlm")
        .canonicalize()
        .unwrap();
    let orig = std::fs::read_to_string(&report).unwrap();

    // 1. From-first qualified completion after `u.`
    let edited = orig.replace("select u.email", "select u.");
    let offset = edited.find("select u.").unwrap() + "select u.".len();
    let mut overrides = HashMap::new();
    overrides.insert(report.clone(), edited);

    let analysis = Analysis::for_file(&report, None, &overrides);
    let items = analysis.complete(&report, TextSize::from(offset as u32));
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"id"), "{items:?}");
    assert!(labels.contains(&"email"), "{items:?}");
    assert!(labels.contains(&"plan"), "{items:?}");
    assert!(items.iter().all(|i| i.kind == CompletionKind::Column));

    // 2. Standard SQL order (`SELECT u. FROM users u`) still resolves `u.` from trailing FROM
    let std_sql = "query q() as (\n  select u.\n  from users u\n);\n".to_string();
    let std_offset = std_sql.find("select u.").unwrap() + "select u.".len();
    let mut std_overrides = HashMap::new();
    std_overrides.insert(report.clone(), std_sql);
    let std_analysis = Analysis::for_file(&report, None, &std_overrides);
    let std_items = std_analysis.complete(&report, TextSize::from(std_offset as u32));
    let std_labels: Vec<&str> = std_items.iter().map(|i| i.label.as_str()).collect();
    assert!(std_labels.contains(&"email"), "{std_items:?}");
    assert!(std_labels.contains(&"deleted_at"), "{std_items:?}");

    // 3. `$` parameter completion inside a parameterized fn
    let orders_file = fixtures_dir()
        .join("lib/orders.sqlm")
        .canonicalize()
        .unwrap();
    let orders_src = std::fs::read_to_string(&orders_file).unwrap();
    let param_offset = orders_src.find("$start date").unwrap() + 1; // right after `$`
    let orders_analysis = Analysis::for_file(&orders_file, None, &HashMap::new());
    let param_items = orders_analysis.complete(&orders_file, TextSize::from(param_offset as u32));
    let param_labels: Vec<&str> = param_items.iter().map(|i| i.label.as_str()).collect();
    assert!(param_labels.contains(&"$start"), "{param_items:?}");
    assert!(param_labels.contains(&"$stop"), "{param_items:?}");

    // 4. Table / fn completion after `from ` inside query
    let from_sql = "from '../lib/users.sqlm' import active_users;\nquery q() as (\n  from \n);\n".to_string();
    let from_offset = from_sql.rfind("from ").unwrap() + "from ".len();
    let mut from_overrides = HashMap::new();
    from_overrides.insert(report.clone(), from_sql);
    let from_analysis = Analysis::for_file(&report, None, &from_overrides);
    let from_items = from_analysis.complete(&report, TextSize::from(from_offset as u32));
    assert!(
        from_items
            .iter()
            .any(|i| i.label == "users" && i.kind == CompletionKind::Table),
        "{from_items:?}"
    );
    assert!(
        from_items
            .iter()
            .any(|i| i.label == "active_users" && i.kind == CompletionKind::Function),
        "{from_items:?}"
    );

    // 5. Top-level keyword completions (`from`, `export`, `export fn`, `fn`, `query`, `mut`)
    let top_sql = "qu".to_string();
    let mut top_overrides = HashMap::new();
    top_overrides.insert(report.clone(), top_sql.clone());
    let top_analysis = Analysis::for_file(&report, None, &top_overrides);
    let top_items = top_analysis.complete(&report, TextSize::from(top_sql.len() as u32));
    for kw in ["from", "export", "export fn", "fn", "query", "mut"] {
        assert!(
            top_items
                .iter()
                .any(|i| i.label == kw && i.kind == CompletionKind::Keyword),
            "missing top-level keyword '{kw}' in {top_items:?}"
        );
    }
    let query_item = top_items.iter().find(|i| i.label == "query").unwrap();
    assert!(query_item.is_snippet);
    assert_eq!(
        query_item.insert_text.as_deref(),
        Some("query $1($2) as (\n\t$0\n);")
    );
    let fn_item = top_items.iter().find(|i| i.label == "fn").unwrap();
    assert!(fn_item.is_snippet);
    assert_eq!(
        fn_item.insert_text.as_deref(),
        Some("fn $1($2) as (\n\t$0\n);")
    );

    // 6. After `export ` at top level -> suggests `fn` and `expr` snippets
    let exp_sql = "export ".to_string();
    let mut exp_overrides = HashMap::new();
    exp_overrides.insert(report.clone(), exp_sql.clone());
    let exp_analysis = Analysis::for_file(&report, None, &exp_overrides);
    let exp_items = exp_analysis.complete(&report, TextSize::from(exp_sql.len() as u32));
    let exp_labels: Vec<&str> = exp_items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(exp_labels, vec!["fn", "expr"]);
    assert!(exp_items.iter().all(|i| i.kind == CompletionKind::Keyword && i.is_snippet));

    // 7. After `from '../lib/orders.sqlm' ` -> suggests `import` and `export`
    let from_path_sql = "from '../lib/orders.sqlm' ".to_string();
    let mut fp_overrides = HashMap::new();
    fp_overrides.insert(report.clone(), from_path_sql.clone());
    let fp_analysis = Analysis::for_file(&report, None, &fp_overrides);
    let fp_items = fp_analysis.complete(&report, TextSize::from(from_path_sql.len() as u32));
    let fp_labels: Vec<&str> = fp_items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(fp_labels, vec!["import", "export"]);

    // 8. After `from '../lib/orders.sqlm' import ` -> suggests exported fns from orders.sqlm
    let imp_items_sql = "from '../lib/orders.sqlm' import ".to_string();
    let mut ii_overrides = HashMap::new();
    ii_overrides.insert(report.clone(), imp_items_sql.clone());
    let ii_analysis = Analysis::for_file(&report, None, &ii_overrides);
    let ii_items = ii_analysis.complete(&report, TextSize::from(imp_items_sql.len() as u32));
    let ii_labels: Vec<&str> = ii_items.iter().map(|i| i.label.as_str()).collect();
    assert!(ii_labels.contains(&"paid_orders"), "{ii_items:?}");
    assert!(ii_labels.contains(&"spend_by_user"), "{ii_items:?}");

    // 9. File path completion right after `from '` -> suggests relative .sqlm paths across project
    let path_open_sql = "from ''".to_string();
    let path_open_off = "from '".len();
    let mut po_overrides = HashMap::new();
    po_overrides.insert(report.clone(), path_open_sql);
    let po_analysis = Analysis::for_file(&report, None, &po_overrides);
    let po_items = po_analysis.complete(&report, TextSize::from(path_open_off as u32));
    let po_labels: Vec<&str> = po_items.iter().map(|i| i.label.as_str()).collect();
    assert!(po_labels.contains(&"../lib/orders.sqlm"), "{po_items:?}");
    assert!(po_labels.contains(&"../lib/users.sqlm"), "{po_items:?}");
    assert!(!po_labels.contains(&"./top_pro_customers.sqlm"), "{po_items:?}");

    // 10. Directory listing completion after `from '../lib/`
    let dir_sql = "from '../lib/'".to_string();
    let dir_off = "from '../lib/".len();
    let mut dir_overrides = HashMap::new();
    dir_overrides.insert(report.clone(), dir_sql);
    let dir_analysis = Analysis::for_file(&report, None, &dir_overrides);
    let dir_items = dir_analysis.complete(&report, TextSize::from(dir_off as u32));
    let dir_labels: Vec<&str> = dir_items.iter().map(|i| i.label.as_str()).collect();
    assert!(dir_labels.contains(&"orders.sqlm"), "{dir_items:?}");
    assert!(dir_labels.contains(&"users.sqlm"), "{dir_items:?}");
    assert!(dir_labels.contains(&"reports.sqlm"), "{dir_items:?}");
}

#[test]
fn test_signature_help_active_parameter() {
    let report = fixtures_dir()
        .join("reports/top_pro_customers.sqlm")
        .canonicalize()
        .unwrap();
    let src = std::fs::read_to_string(&report).unwrap();
    let analysis = Analysis::for_file(&report, None, &HashMap::new());

    // First argument: right after `spend_by_user(`
    let first_off = src.find("spend_by_user(").unwrap() + "spend_by_user(".len();
    let help0 = analysis
        .signature_help(&report, TextSize::from(first_off as u32))
        .unwrap();
    assert_eq!(help0.active_parameter, 0);
    assert_eq!(help0.parameters, vec!["$start date", "$stop date"]);
    assert!(help0.label.contains("spend_by_user($start date, $stop date)"));

    // Second argument: right after the comma in `spend_by_user('2026-11-01', `
    let second_off = src.find("'2026-11-01', ").unwrap() + "'2026-11-01', ".len();
    let help1 = analysis
        .signature_help(&report, TextSize::from(second_off as u32))
        .unwrap();
    assert_eq!(help1.active_parameter, 1);

    // Mid-typing unclosed call: `spend_by_user('2026-11-01', `
    let partial = "from '../lib/orders.sqlm' import spend_by_user;\nquery q() as (from spend_by_user('2026-11-01', ";
    let mut overrides = HashMap::new();
    overrides.insert(report.clone(), partial.to_string());
    let partial_analysis = Analysis::for_file(&report, None, &overrides);
    let help_partial = partial_analysis
        .signature_help(&report, TextSize::from(partial.len() as u32))
        .unwrap();
    assert_eq!(help_partial.active_parameter, 1);
}

#[test]
fn test_find_references_and_rename_across_workspace() {
    let root = fixtures_dir();
    let orders_file = root.join("lib/orders.sqlm").canonicalize().unwrap();
    let orders_src = std::fs::read_to_string(&orders_file).unwrap();

    let analysis = Analysis::for_workspace(&root, &orders_file, None, &HashMap::new());
    let def_offset = orders_src.find("spend_by_user").unwrap() as u32;

    // Find references across all fixture files
    let refs = analysis.find_references(&orders_file, TextSize::from(def_offset), true);
    let files_hit: Vec<String> = refs
        .iter()
        .map(|r| r.path.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert!(files_hit.contains(&"orders.sqlm".to_string()), "{files_hit:?}");
    assert!(files_hit.contains(&"reports.sqlm".to_string()), "{files_hit:?}");
    assert!(files_hit.contains(&"top_pro_customers.sqlm".to_string()), "{files_hit:?}");
    assert!(files_hit.contains(&"month_over_month.sqlm".to_string()), "{files_hit:?}");
    assert!(files_hit.contains(&"spend_share_auto.sqlm".to_string()), "{files_hit:?}");
    assert!(files_hit.contains(&"upgrade_top_spenders.sqlm".to_string()), "{files_hit:?}");

    // Rename `spend_by_user` -> `user_spend` across workspace
    let edits = analysis
        .rename(&orders_file, TextSize::from(def_offset), "user_spend")
        .unwrap();
    assert!(edits.len() >= 6, "expected edits across >=6 files, got {}", edits.len());
    for file_edits in edits.values() {
        assert!(file_edits.iter().all(|e| e.new_text == "user_spend"));
    }

    // Rename parameter `$start` -> `$from_date` inside `paid_orders`
    let param_offset = orders_src.find("$start date").unwrap() as u32;
    let param_edits = analysis
        .rename(&orders_file, TextSize::from(param_offset), "from_date")
        .unwrap();
    assert_eq!(param_edits.len(), 1);
    let edits_in_orders = &param_edits[&orders_file];
    // Declaration + usage in `paid_orders` (not `spend_by_user`'s `$start`)
    assert_eq!(edits_in_orders.len(), 2, "{edits_in_orders:?}");
    assert!(edits_in_orders.iter().all(|e| e.new_text == "$from_date"));
}

// =============================================================================
// End-to-end stdio JSON-RPC test for Phase 6 LSP handlers
// =============================================================================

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

#[test]
fn test_lsp_v2_stdio_end_to_end() {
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

    let root = fixtures_dir().canonicalize().unwrap();
    let root_uri = format!("file://{}", root.display());

    // 1. initialize with workspaceFolders
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "capabilities": {},
                "workspaceFolders": [{ "uri": root_uri, "name": "fixtures" }]
            }
        }),
    );
    let init_resp = wait_for_response(&mut stdout, 1);
    assert!(init_resp["result"]["capabilities"]["completionProvider"].is_object());
    assert!(init_resp["result"]["capabilities"]["signatureHelpProvider"].is_object());
    assert_eq!(init_resp["result"]["capabilities"]["referencesProvider"], true);
    assert_eq!(init_resp["result"]["capabilities"]["renameProvider"], true);

    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
    );

    // 2. Open top_pro_customers.sqlm
    let report = root.join("reports/top_pro_customers.sqlm");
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

    // 3. signatureHelp on 2nd arg of spend_by_user('2026-11-01', '2026-12-01') (line 5)
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "textDocument/signatureHelp",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 5, "character": 36 }
            }
        }),
    );
    let sig_resp = wait_for_response(&mut stdout, 2);
    assert_eq!(sig_resp["result"]["activeParameter"], 1, "{sig_resp}");

    // 4. references on spend_by_user call (line 5, col 10)
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "textDocument/references",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 5, "character": 10 },
                "context": { "includeDeclaration": true }
            }
        }),
    );
    let refs_resp = wait_for_response(&mut stdout, 3);
    let locs = refs_resp["result"].as_array().unwrap();
    assert!(locs.len() >= 6, "expected >=6 references, got {locs:?}");

    // 5. rename spend_by_user -> user_spend
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "textDocument/rename",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 5, "character": 10 },
                "newName": "user_spend"
            }
        }),
    );
    let rename_resp = wait_for_response(&mut stdout, 4);
    let changes = rename_resp["result"]["changes"].as_object().unwrap();
    assert!(changes.len() >= 6, "{changes:?}");

    // 6. didChange to `select u.` -> completion returns `email`, `id`, `plan`
    let edited = report_src.replace("select u.email", "select u.");
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": report_uri, "version": 2 },
                "contentChanges": [{ "text": edited }]
            }
        }),
    );
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 9, "character": 11 }
            }
        }),
    );
    let comp_resp = wait_for_response(&mut stdout, 5);
    let labels: Vec<&str> = comp_resp["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["label"].as_str())
        .collect();
    assert!(labels.contains(&"email"), "{labels:?}");
    assert!(labels.contains(&"id"), "{labels:?}");
    assert!(labels.contains(&"plan"), "{labels:?}");

    // 6b. didChange with `$` param trigger -> textEdit replaces the `$` (no double `$$`)
    let param_doc = "query q($user_id text) as (\n  from users where id = $\n);\n";
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/didChange",
            "params": {
                "textDocument": { "uri": report_uri, "version": 3 },
                "contentChanges": [{ "text": param_doc }]
            }
        }),
    );
    send_msg(
        &mut stdin,
        &json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "textDocument/completion",
            "params": {
                "textDocument": { "uri": report_uri },
                "position": { "line": 1, "character": 25 }
            }
        }),
    );
    let pcomp_resp = wait_for_response(&mut stdout, 7);
    let pitems = pcomp_resp["result"].as_array().unwrap();
    let user_id_item = pitems
        .iter()
        .find(|i| i["label"] == "$user_id")
        .expect("$user_id completion");
    assert_eq!(user_id_item["textEdit"]["newText"], "$user_id");
    assert_eq!(user_id_item["textEdit"]["range"]["start"]["line"], 1);
    assert_eq!(user_id_item["textEdit"]["range"]["start"]["character"], 24);
    assert_eq!(user_id_item["textEdit"]["range"]["end"]["character"], 25);

    // 7. shutdown & exit
    send_msg(
        &mut stdin,
        &json!({ "jsonrpc": "2.0", "id": 6, "method": "shutdown", "params": null }),
    );
    let _ = wait_for_response(&mut stdout, 6);
    send_msg(&mut stdin, &json!({ "jsonrpc": "2.0", "method": "exit", "params": null }));

    assert!(child.wait().unwrap().success());
}
