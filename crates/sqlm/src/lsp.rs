use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rowan::{TextRange, TextSize};
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tower_lsp_server::jsonrpc::{Error, Result};
use tower_lsp_server::lsp_types::*;
use tower_lsp_server::{Client, LanguageServer, LspService, Server};

use crate::analysis::{Analysis, CompletionKind, find_schema_sql};
use crate::diagnostic::Diagnostic as SqlmDiag;

#[derive(Debug, Deserialize)]
pub struct CompiledSqlParams {
    pub uri: Uri,
}

#[derive(Debug, Serialize)]
pub struct CompiledSqlResponse {
    pub sql: String,
    pub errors: Vec<String>,
}

pub struct Backend {
    client: Client,
    documents: Arc<RwLock<HashMap<PathBuf, String>>>,
    workspace_root: Arc<RwLock<Option<PathBuf>>>,
}

impl Backend {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            documents: Arc::new(RwLock::new(HashMap::new())),
            workspace_root: Arc::new(RwLock::new(None)),
        }
    }

    async fn resolve_workspace_root(&self, file_path: &Path) -> PathBuf {
        if let Some(root) = self.workspace_root.read().await.clone() {
            return root;
        }
        if let Some(schema) = find_schema_sql(file_path) {
            if let Some(parent) = schema.parent() {
                return parent.to_path_buf();
            }
        }
        file_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }

    async fn publish_diagnostics(&self, uri: Uri, path: PathBuf) {
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        if is_sqlm_toml(&path) {
            let root = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let diags = match crate::config::parse_config(&source, root) {
                Ok(_) => Vec::new(),
                Err(msg) => vec![Diagnostic {
                    range: toml_error_range(&source, &msg),
                    severity: Some(DiagnosticSeverity::ERROR),
                    source: Some("sqlm".to_string()),
                    message: msg,
                    ..Diagnostic::default()
                }],
            };
            self.client.publish_diagnostics(uri, diags, None).await;
            return;
        }

        let analysis = Analysis::for_file(&path, None, &overrides);
        let diags: Vec<Diagnostic> = analysis
            .diagnostics_for(&path)
            .into_iter()
            .map(|d| to_lsp_diagnostic(&source, &d))
            .collect();

        self.client.publish_diagnostics(uri, diags, None).await;
    }

    pub async fn compiled_sql(&self, params: CompiledSqlParams) -> Result<CompiledSqlResponse> {
        let Some(path) = uri_to_path(&params.uri) else {
            return Err(Error::invalid_params("URI is not a local file path"));
        };
        let overrides = self.documents.read().await.clone();
        let analysis = Analysis::for_file(&path, None, &overrides);
        match analysis.compiled_sql(&path) {
            Ok(sql) => Ok(CompiledSqlResponse {
                sql,
                errors: Vec::new(),
            }),
            Err(diags) => Ok(CompiledSqlResponse {
                sql: String::new(),
                errors: diags.into_iter().map(|d| d.message).collect(),
            }),
        }
    }
}

impl LanguageServer for Backend {
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        let root = params
            .workspace_folders
            .as_ref()
            .and_then(|folders| folders.first())
            .and_then(|f| uri_to_path(&f.uri));
        if let Some(root_path) = root {
            *self.workspace_root.write().await = Some(root_path);
        }

        Ok(InitializeResult {
            capabilities: ServerCapabilities {
                text_document_sync: Some(TextDocumentSyncCapability::Kind(
                    TextDocumentSyncKind::FULL,
                )),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                definition_provider: Some(OneOf::Left(true)),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(vec![
                        ".".to_string(),
                        "$".to_string(),
                        "'".to_string(),
                        "/".to_string(),
                    ]),
                    ..CompletionOptions::default()
                }),
                signature_help_provider: Some(SignatureHelpOptions {
                    trigger_characters: Some(vec!["(".to_string(), ",".to_string()]),
                    ..SignatureHelpOptions::default()
                }),
                references_provider: Some(OneOf::Left(true)),
                rename_provider: Some(OneOf::Left(true)),
                ..ServerCapabilities::default()
            },
            server_info: Some(ServerInfo {
                name: "sqlm".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        self.client
            .log_message(MessageType::INFO, "sqlm language server initialized")
            .await;
    }

    async fn shutdown(&self) -> Result<()> {
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(path) = uri_to_path(&uri) {
            self.documents
                .write()
                .await
                .insert(path.clone(), params.text_document.text);
            self.publish_diagnostics(uri, path).await;
        }
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(path) = uri_to_path(&uri) {
            if let Some(change) = params.content_changes.into_iter().last() {
                self.documents
                    .write()
                    .await
                    .insert(path.clone(), change.text);
                self.publish_diagnostics(uri, path).await;
            }
        }
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        let uri = params.text_document.uri;
        if let Some(path) = uri_to_path(&uri) {
            self.documents.write().await.remove(&path);
            self.client.publish_diagnostics(uri, Vec::new(), None).await;
        }
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let Some(path) = uri_to_path(uri) else {
            return Ok(None);
        };
        if is_sqlm_toml(&path) {
            return Ok(None);
        }
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        let offset = position_to_offset(&source, pos);
        let analysis = Analysis::for_file(&path, None, &overrides);
        let Some(info) = analysis.hover(&path, offset) else {
            return Ok(None);
        };

        let contents = match info.doc {
            Some(doc) => HoverContents::Array(vec![
                MarkedString::String(doc),
                MarkedString::LanguageString(LanguageString {
                    language: "sqlm".to_string(),
                    value: info.contents,
                }),
            ]),
            None => HoverContents::Markup(MarkupContent {
                kind: MarkupKind::Markdown,
                value: format!("```sqlm\n{}\n```", info.contents),
            }),
        };

        Ok(Some(Hover {
            contents,
            range: Some(text_range_to_lsp(&source, info.range)),
        }))
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let Some(path) = uri_to_path(uri) else {
            return Ok(None);
        };
        if is_sqlm_toml(&path) {
            return Ok(None);
        }
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        let offset = position_to_offset(&source, pos);
        let analysis = Analysis::for_file(&path, None, &overrides);
        let Some(target) = analysis.goto_definition(&path, offset) else {
            return Ok(None);
        };

        let target_src = overrides
            .get(&target.path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&target.path).ok())
            .unwrap_or_default();
        let Some(target_uri) = path_to_uri(&target.path) else {
            return Ok(None);
        };

        Ok(Some(GotoDefinitionResponse::Scalar(Location {
            uri: target_uri,
            range: text_range_to_lsp(&target_src, target.range),
        })))
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let Some(path) = uri_to_path(uri) else {
            return Ok(None);
        };
        if is_sqlm_toml(&path) {
            return Ok(None);
        }
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        let offset = position_to_offset(&source, pos);
        let param_replace_range = param_prefix_range(&source, offset);
        let analysis = Analysis::for_file(&path, None, &overrides);
        let items: Vec<CompletionItem> = analysis
            .complete(&path, offset)
            .into_iter()
            .map(|e| {
                let text_edit = if e.kind == CompletionKind::Param {
                    param_replace_range.map(|range| {
                        CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: e.label.clone(),
                        })
                    })
                } else {
                    None
                };
                let additional_text_edits = if e.additional_edits.is_empty() {
                    None
                } else {
                    Some(
                        e.additional_edits
                            .into_iter()
                            .map(|te| TextEdit {
                                range: text_range_to_lsp(&source, te.range),
                                new_text: te.new_text,
                            })
                            .collect(),
                    )
                };
                let insert_text_format = e
                    .is_snippet
                    .then_some(InsertTextFormat::SNIPPET);
                let item_kind = if e.is_snippet {
                    CompletionItemKind::SNIPPET
                } else {
                    match e.kind {
                        CompletionKind::File => CompletionItemKind::FILE,
                        CompletionKind::Folder => CompletionItemKind::FOLDER,
                        CompletionKind::Module => CompletionItemKind::MODULE,
                        CompletionKind::Column => CompletionItemKind::FIELD,
                        CompletionKind::Function => CompletionItemKind::FUNCTION,
                        CompletionKind::Table => CompletionItemKind::STRUCT,
                        CompletionKind::Param => CompletionItemKind::VARIABLE,
                        CompletionKind::Keyword => CompletionItemKind::KEYWORD,
                    }
                };
                CompletionItem {
                    label: e.label,
                    detail: Some(e.detail),
                    kind: Some(item_kind),
                    insert_text: e.insert_text,
                    insert_text_format,
                    text_edit,
                    additional_text_edits,
                    ..CompletionItem::default()
                }
            })
            .collect();

        Ok(Some(CompletionResponse::Array(items)))
    }

    async fn signature_help(
        &self,
        params: SignatureHelpParams,
    ) -> Result<Option<SignatureHelp>> {
        let uri = &params.text_document_position_params.text_document.uri;
        let pos = params.text_document_position_params.position;
        let Some(path) = uri_to_path(uri) else {
            return Ok(None);
        };
        if is_sqlm_toml(&path) {
            return Ok(None);
        }
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        let offset = position_to_offset(&source, pos);
        let analysis = Analysis::for_file(&path, None, &overrides);
        let Some(info) = analysis.signature_help(&path, offset) else {
            return Ok(None);
        };

        let parameters: Vec<ParameterInformation> = info
            .parameters
            .into_iter()
            .map(|p| ParameterInformation {
                label: ParameterLabel::Simple(p),
                documentation: None,
            })
            .collect();

        Ok(Some(SignatureHelp {
            signatures: vec![SignatureInformation {
                label: info.label,
                documentation: None,
                parameters: Some(parameters),
                active_parameter: Some(info.active_parameter),
            }],
            active_signature: Some(0),
            active_parameter: Some(info.active_parameter),
        }))
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let Some(path) = uri_to_path(uri) else {
            return Ok(None);
        };
        if is_sqlm_toml(&path) {
            return Ok(None);
        }
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        let offset = position_to_offset(&source, pos);
        let root = self.resolve_workspace_root(&path).await;
        let analysis = Analysis::for_workspace(&root, &path, None, &overrides);
        let refs = analysis.find_references(&path, offset, params.context.include_declaration);

        let mut locations = Vec::new();
        for r in refs {
            let Some(target_uri) = path_to_uri(&r.path) else {
                continue;
            };
            let target_src = overrides
                .get(&r.path)
                .cloned()
                .or_else(|| std::fs::read_to_string(&r.path).ok())
                .unwrap_or_default();
            locations.push(Location {
                uri: target_uri,
                range: text_range_to_lsp(&target_src, r.range),
            });
        }

        Ok(Some(locations))
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        let uri = &params.text_document_position.text_document.uri;
        let pos = params.text_document_position.position;
        let Some(path) = uri_to_path(uri) else {
            return Ok(None);
        };
        if is_sqlm_toml(&path) {
            return Ok(None);
        }
        let overrides = self.documents.read().await.clone();
        let source = overrides
            .get(&path)
            .cloned()
            .or_else(|| std::fs::read_to_string(&path).ok())
            .unwrap_or_default();

        let offset = position_to_offset(&source, pos);
        let root = self.resolve_workspace_root(&path).await;
        let analysis = Analysis::for_workspace(&root, &path, None, &overrides);
        let edits_by_path = analysis
            .rename(&path, offset, &params.new_name)
            .map_err(|msg| Error::invalid_params(msg))?;

        let mut changes: HashMap<Uri, Vec<TextEdit>> = HashMap::new();
        for (edit_path, file_edits) in edits_by_path {
            let Some(edit_uri) = path_to_uri(&edit_path) else {
                continue;
            };
            let edit_src = overrides
                .get(&edit_path)
                .cloned()
                .or_else(|| std::fs::read_to_string(&edit_path).ok())
                .unwrap_or_default();
            let lsp_edits = file_edits
                .into_iter()
                .map(|e| TextEdit {
                    range: text_range_to_lsp(&edit_src, e.range),
                    new_text: e.new_text,
                })
                .collect();
            changes.insert(edit_uri, lsp_edits);
        }

        Ok(Some(WorkspaceEdit {
            changes: Some(changes),
            ..WorkspaceEdit::default()
        }))
    }
}

pub async fn run_lsp_stdio() {
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();

    let (service, socket) = LspService::build(Backend::new)
        .custom_method("sqlm/compiledSql", Backend::compiled_sql)
        .finish();
    Server::new(stdin, stdout, socket).serve(service).await;
}

fn param_prefix_range(source: &str, offset: TextSize) -> Option<Range> {
    let off = usize::from(offset).min(source.len());
    let prefix = &source[..off];
    let before_ident = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    if before_ident.ends_with('$') {
        let dollar_start = before_ident.len() - 1;
        let range = TextRange::new(TextSize::from(dollar_start as u32), TextSize::from(off as u32));
        Some(text_range_to_lsp(source, range))
    } else {
        None
    }
}

fn uri_to_path(uri: &Uri) -> Option<PathBuf> {
    let raw = uri.as_str();
    let stripped = raw.strip_prefix("file://")?;
    let decoded = percent_decode(stripped);
    let path = PathBuf::from(decoded);
    Some(path.canonicalize().unwrap_or(path))
}

fn path_to_uri(path: &Path) -> Option<Uri> {
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let encoded = abs.to_string_lossy().replace(' ', "%20");
    format!("file://{encoded}").parse::<Uri>().ok()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn position_to_offset(source: &str, pos: Position) -> TextSize {
    let mut line = 0u32;
    let mut col = 0u32;
    for (idx, ch) in source.char_indices() {
        if line == pos.line && col == pos.character {
            return TextSize::from(idx as u32);
        }
        if ch == '\n' {
            if line == pos.line {
                return TextSize::from(idx as u32);
            }
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf16() as u32;
        }
    }
    TextSize::from(source.len() as u32)
}

fn offset_to_position(source: &str, offset: TextSize) -> Position {
    let target = usize::from(offset).min(source.len());
    let mut line = 0u32;
    let mut col = 0u32;
    for (idx, ch) in source.char_indices() {
        if idx >= target {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 0;
        } else {
            col += ch.len_utf16() as u32;
        }
    }
    Position::new(line, col)
}

fn text_range_to_lsp(source: &str, range: TextRange) -> Range {
    Range::new(
        offset_to_position(source, range.start()),
        offset_to_position(source, range.end()),
    )
}

fn is_sqlm_toml(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some("sqlm.toml")
}

/// Extract a 0-based LSP range from a `toml` error message like `... at line 12 column 5`.
fn toml_error_range(source: &str, msg: &str) -> Range {
    if let Some(idx) = msg.find("at line ") {
        let rest = &msg[idx + "at line ".len()..];
        let mut parts = rest.split_whitespace();
        let line_num: Option<u32> = parts.next().and_then(|s| s.parse().ok());
        let col_num: Option<u32> = parts
            .next()
            .filter(|&w| w == "column")
            .and_then(|_| parts.next())
            .and_then(|s| s.trim_end_matches(|c: char| !c.is_ascii_digit()).parse().ok());
        if let Some(line1) = line_num {
            let line = line1.saturating_sub(1);
            let col = col_num.unwrap_or(1).saturating_sub(1);
            let line_len = source
                .lines()
                .nth(line as usize)
                .map(|l| l.encode_utf16().count() as u32)
                .unwrap_or(col + 1);
            let end_col = line_len.max(col + 1);
            return Range::new(Position::new(line, col), Position::new(line, end_col));
        }
    }
    Range::new(Position::new(0, 0), Position::new(0, 1))
}

fn to_lsp_diagnostic(source: &str, diag: &SqlmDiag) -> Diagnostic {
    let severity = match diag.severity {
        crate::diagnostic::Severity::Error => DiagnosticSeverity::ERROR,
        crate::diagnostic::Severity::Warning => DiagnosticSeverity::WARNING,
    };
    Diagnostic {
        range: text_range_to_lsp(source, diag.range),
        severity: Some(severity),
        source: Some("sqlm".to_string()),
        message: diag.message.clone(),
        ..Diagnostic::default()
    }
}
