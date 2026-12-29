//! Transport-agnostic LSP 3.17 server state machine.
//!
//! [`LspServer`] receives raw JSON-RPC 2.0 messages via [`LspServer::handle_raw`] (or typed
//! [`IncomingMessage`]s via [`LspServer::handle_message`]) and returns outgoing responses and
//! notifications, allowing identical execution over native `stdio`/TCP and browser WASM workers.

use crate::document::DocumentStore;
use crate::error::Result;
use crate::features::{
    code_action, code_lens, completion, diagnostics, folding, hierarchy, hover, inlay_hints,
    navigation, rename, semantic, signature, symbols,
};
use crate::formatter;
use crate::jsonrpc::{
    IncomingMessage, OutgoingMessage, RequestId, RpcNotification, RpcResponse, error_codes,
};
use crate::position::{PositionEncoding, path_to_uri, uri_to_path};
use lsp_types::{
    CallHierarchyIncomingCallsParams, CallHierarchyOutgoingCallsParams, CallHierarchyPrepareParams,
    CallHierarchyServerCapability, CodeActionKind, CodeActionOptions, CodeActionParams,
    CodeActionProviderCapability, CodeLensOptions, CodeLensParams, CompletionOptions,
    DiagnosticOptions, DiagnosticServerCapabilities, DidChangeConfigurationParams,
    DidChangeTextDocumentParams, DidChangeWatchedFilesParams, DidCloseTextDocumentParams,
    DidOpenTextDocumentParams, DidSaveTextDocumentParams, DocumentDiagnosticParams,
    DocumentDiagnosticReport, DocumentDiagnosticReportResult, DocumentFormattingParams,
    DocumentHighlightParams, DocumentRangeFormattingParams, DocumentSymbolParams, FileChangeType,
    FoldingRangeParams, FoldingRangeProviderCapability, FullDocumentDiagnosticReport,
    GotoDefinitionParams, HoverParams, HoverProviderCapability, ImplementationProviderCapability,
    InitializeParams, InitializeResult, InlayHintParams, OneOf, PositionEncodingKind,
    PublishDiagnosticsParams, ReferenceParams, RelatedFullDocumentDiagnosticReport, RenameOptions,
    RenameParams, SemanticTokensFullOptions, SemanticTokensOptions, SemanticTokensParams,
    SemanticTokensServerCapabilities, ServerCapabilities, ServerInfo, SignatureHelpOptions,
    SignatureHelpParams, TextDocumentPositionParams, TextDocumentSyncCapability,
    TextDocumentSyncKind, TextDocumentSyncOptions, TextDocumentSyncSaveOptions,
    TypeDefinitionProviderCapability, TypeHierarchyPrepareParams, TypeHierarchySubtypesParams,
    TypeHierarchySupertypesParams, Uri, WorkDoneProgressOptions, WorkspaceSymbolParams,
    request::{GotoImplementationParams, GotoTypeDefinitionParams},
};
use ristretto_compiler::{
    ClassPathIndex, CompilerOptions, MemoryFileSystem, SourceVersion, TargetVersion,
    VirtualFileSystem, Workspace,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;

/// Configuration options accepted via CLI or LSP `initializationOptions` / `didChangeConfiguration`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LspConfig {
    /// Explicit JDK home directory override.
    #[serde(default)]
    pub java_home: Option<PathBuf>,
    /// Target Java release/source version (e.g. `8`, `11`, `17`, `21`, `25`).
    #[serde(default)]
    pub java_version: Option<u16>,
    /// Extra classpath entries (directories or JAR files).
    #[serde(default)]
    pub class_path: Vec<PathBuf>,
    /// Extra source roots.
    #[serde(default)]
    pub source_path: Vec<PathBuf>,
    /// Allow network dependency resolution for Maven `pom.xml` projects via `ristretto_resolver`.
    #[serde(default)]
    pub resolve_dependencies: bool,
    /// When `true`, closing a document removes it from the in-memory workspace instead of reloading from disk.
    #[serde(default)]
    pub in_memory_only: bool,
    /// Enable extended Eclipse ECJ / `IntelliJ` IDE inspections (`unused`, `null`,
    /// `constant-condition`, `resource-leak`). Defaults to enabled (`true`) in LSP mode.
    #[serde(default)]
    pub inspections: Option<bool>,
}

/// Discovered workspace metadata returned by a native project loader during `initialize`.
#[derive(Clone, Debug, Default)]
pub struct DiscoveredProject {
    /// Resolved Java version from build files (e.g. `pom.xml`), if any.
    pub java_version: Option<SourceVersion>,
    /// Discovered classpath JARs/directories.
    pub class_path: Vec<PathBuf>,
    /// Discovered source root directories.
    pub source_path: Vec<PathBuf>,
    /// Initial `.java` source files (`path`, `text`) to preload into the workspace.
    pub source_files: Vec<(PathBuf, String)>,
}

/// Callback invoked on native hosts during `initialize` to scan workspace folders and `pom.xml`.
pub type ProjectDiscoveryFn = Box<dyn Fn(&[PathBuf], &LspConfig) -> DiscoveredProject>;

/// Transport-agnostic Java LSP 3.17 server.
pub struct LspServer {
    config: LspConfig,
    workspace: Workspace,
    vfs: Arc<dyn VirtualFileSystem>,
    docs: DocumentStore,
    encoding: PositionEncoding,
    initialized: bool,
    shutdown_requested: bool,
    exited: bool,
    discovery: Option<ProjectDiscoveryFn>,
}

impl std::fmt::Debug for LspServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LspServer")
            .field("config", &self.config)
            .field("encoding", &self.encoding)
            .field("initialized", &self.initialized)
            .field("shutdown_requested", &self.shutdown_requested)
            .field("exited", &self.exited)
            .finish_non_exhaustive()
    }
}

impl LspServer {
    /// Create a new [`LspServer`] backed by `options` and `vfs`.
    ///
    /// # Errors
    ///
    /// Returns an error if the classpath/JDK index cannot be initialized.
    pub fn new(
        mut options: CompilerOptions,
        vfs: Arc<dyn VirtualFileSystem>,
        config: LspConfig,
    ) -> Result<Self> {
        if config.inspections != Some(false) && !options.lint.none {
            options.lint.enable_ide_inspections();
        }
        let workspace = Workspace::new(options, Arc::clone(&vfs))?;
        Ok(Self {
            config,
            workspace,
            vfs,
            docs: DocumentStore::new(),
            encoding: PositionEncoding::Utf16,
            initialized: false,
            shutdown_requested: false,
            exited: false,
            discovery: None,
        })
    }

    /// Create an in-memory [`LspServer`] reusing a pre-built [`ClassPathIndex`] (ideal for WASM).
    #[must_use]
    pub fn with_classpath(
        mut options: CompilerOptions,
        classpath: Arc<ClassPathIndex>,
        mut config: LspConfig,
    ) -> Self {
        if config.inspections != Some(false) && !options.lint.none {
            options.lint.enable_ide_inspections();
        }
        config.in_memory_only = true;
        let vfs: Arc<dyn VirtualFileSystem> = Arc::new(MemoryFileSystem::new());
        let workspace = Workspace::with_classpath(options, classpath);
        Self {
            config,
            workspace,
            vfs,
            docs: DocumentStore::new(),
            encoding: PositionEncoding::Utf16,
            initialized: false,
            shutdown_requested: false,
            exited: false,
            discovery: None,
        }
    }

    /// Attach a native workspace/Maven project discovery hook called during `initialize`.
    #[must_use]
    pub fn with_project_discovery(mut self, discovery: ProjectDiscoveryFn) -> Self {
        self.discovery = Some(discovery);
        self
    }

    /// Return `true` after an `exit` notification has been processed.
    #[must_use]
    pub const fn has_exited(&self) -> bool {
        self.exited
    }

    /// Return the recommended process exit code (`0` after clean `shutdown`, `1` otherwise).
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        if self.shutdown_requested { 0 } else { 1 }
    }

    /// Borrow the underlying [`Workspace`].
    #[must_use]
    pub const fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// Borrow the negotiated [`PositionEncoding`].
    #[must_use]
    pub const fn position_encoding(&self) -> PositionEncoding {
        self.encoding
    }

    /// Parse and handle a raw JSON-RPC 2.0 payload string, returning all outgoing JSON-RPC messages.
    pub fn handle_raw(&mut self, raw_json: &str) -> Vec<OutgoingMessage> {
        match serde_json::from_str::<IncomingMessage>(raw_json) {
            Ok(msg) => self.handle_message(msg),
            Err(err) => vec![OutgoingMessage::Response(RpcResponse::err(
                None,
                error_codes::PARSE_ERROR,
                format!("parse error: {err}"),
            ))],
        }
    }

    /// Dispatch a single decoded JSON-RPC 2.0 message, returning responses and notifications.
    pub fn handle_message(&mut self, msg: IncomingMessage) -> Vec<OutgoingMessage> {
        let Some(method) = msg.method else {
            // Client response to a server-initiated request (if any): ignore cleanly.
            return Vec::new();
        };
        let params = msg.params.unwrap_or(Value::Null);

        if let Some(id) = msg.id {
            self.handle_request(id, &method, params)
        } else {
            self.handle_notification(&method, params)
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Central LSP 3.17 request router covering all supported IDE capabilities"
    )]
    fn handle_request(
        &mut self,
        id: RequestId,
        method: &str,
        params: Value,
    ) -> Vec<OutgoingMessage> {
        if !self.initialized && method != "initialize" && method != "shutdown" {
            return vec![OutgoingMessage::Response(RpcResponse::err(
                Some(id),
                error_codes::SERVER_NOT_INITIALIZED,
                "server not initialized",
            ))];
        }
        if self.shutdown_requested && method != "shutdown" {
            return vec![OutgoingMessage::Response(RpcResponse::err(
                Some(id),
                error_codes::INVALID_REQUEST,
                "server is shutting down",
            ))];
        }

        let response = match method {
            "initialize" => self.on_initialize(id, &params),
            "shutdown" => {
                self.shutdown_requested = true;
                RpcResponse::ok(id, Value::Null)
            }
            "textDocument/diagnostic" => {
                self.dispatch_typed::<DocumentDiagnosticParams, _>(id, params, |s, p| {
                    let items = s.resolve_open_file(&p.text_document.uri).map_or_default(
                        |(analysis, fid)| {
                            diagnostics::file_diagnostics(&analysis, &s.docs, fid, s.encoding)
                        },
                    );
                    let report = DocumentDiagnosticReportResult::Report(
                        DocumentDiagnosticReport::Full(RelatedFullDocumentDiagnosticReport {
                            related_documents: None,
                            full_document_diagnostic_report: FullDocumentDiagnosticReport {
                                result_id: None,
                                items,
                            },
                        }),
                    );
                    Ok(serde_json::to_value(report)?)
                })
            }
            "textDocument/hover" => self.dispatch_typed::<HoverParams, _>(id, params, |s, p| {
                let res = s
                    .resolve_open_file(&p.text_document_position_params.text_document.uri)
                    .and_then(|(analysis, fid)| {
                        hover::hover(
                            &analysis,
                            fid,
                            p.text_document_position_params.position,
                            s.encoding,
                        )
                    });
                Ok(serde_json::to_value(res)?)
            }),
            "textDocument/completion" => {
                self.dispatch_typed::<lsp_types::CompletionParams, _>(id, params, |s, p| {
                    let version = s.workspace.options().source_version;
                    let res = s
                        .resolve_open_file(&p.text_document_position.text_document.uri)
                        .map(|(analysis, fid)| {
                            completion::completions(
                                &analysis,
                                fid,
                                p.text_document_position.position,
                                version,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/definition" => {
                self.dispatch_typed::<GotoDefinitionParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .and_then(|(analysis, fid)| {
                            navigation::definition(
                                &analysis,
                                &s.docs,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/typeDefinition" => {
                self.dispatch_typed::<GotoTypeDefinitionParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .and_then(|(analysis, fid)| {
                            navigation::type_definition(
                                &analysis,
                                &s.docs,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/implementation" => {
                self.dispatch_typed::<GotoImplementationParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .and_then(|(analysis, fid)| {
                            navigation::implementation(
                                &analysis,
                                &s.docs,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/references" => {
                self.dispatch_typed::<ReferenceParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position.text_document.uri)
                        .map_or_default(|(analysis, fid)| {
                            navigation::references(
                                &analysis,
                                &s.docs,
                                fid,
                                p.text_document_position.position,
                                p.context.include_declaration,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/documentHighlight" => {
                self.dispatch_typed::<DocumentHighlightParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .map_or_default(|(analysis, fid)| {
                            navigation::document_highlights(
                                &analysis,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/documentSymbol" => {
                self.dispatch_typed::<DocumentSymbolParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document.uri)
                        .map(|(analysis, fid)| {
                            symbols::document_symbols(&analysis, fid, s.encoding)
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "workspace/symbol" => {
                self.dispatch_typed::<WorkspaceSymbolParams, _>(id, params, |s, p| {
                    let analysis = s.workspace.analysis();
                    let res = symbols::workspace_symbols(&analysis, &s.docs, &p.query, s.encoding);
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/prepareRename" => {
                self.dispatch_typed::<TextDocumentPositionParams, _>(id, params, |s, p| {
                    let res =
                        s.resolve_open_file(&p.text_document.uri)
                            .and_then(|(analysis, fid)| {
                                rename::prepare_rename(&analysis, fid, p.position, s.encoding)
                            });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/rename" => self.dispatch_typed::<RenameParams, _>(id, params, |s, p| {
                let res = s
                    .resolve_open_file(&p.text_document_position.text_document.uri)
                    .and_then(|(analysis, fid)| {
                        rename::rename(
                            &analysis,
                            &s.docs,
                            fid,
                            p.text_document_position.position,
                            &p.new_name,
                            s.encoding,
                        )
                    });
                Ok(serde_json::to_value(res)?)
            }),
            "textDocument/codeAction" => {
                self.dispatch_typed::<CodeActionParams, _>(id, params, |s, p| {
                    let res = s.resolve_open_file(&p.text_document.uri).map_or_default(
                        |(analysis, fid)| {
                            code_action::code_actions(
                                &analysis,
                                &s.docs,
                                fid,
                                &p.text_document.uri,
                                p.range,
                                p.context.only.as_deref(),
                                s.encoding,
                            )
                        },
                    );
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/signatureHelp" => {
                self.dispatch_typed::<SignatureHelpParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .and_then(|(analysis, fid)| {
                            signature::signature_help(
                                &analysis,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/semanticTokens/full" => {
                self.dispatch_typed::<SemanticTokensParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document.uri)
                        .map(|(analysis, fid)| {
                            semantic::semantic_tokens_full(&analysis, fid, s.encoding)
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/inlayHint" => {
                self.dispatch_typed::<InlayHintParams, _>(id, params, |s, p| {
                    let res = s.resolve_open_file(&p.text_document.uri).map_or_default(
                        |(analysis, fid)| {
                            inlay_hints::inlay_hints(&analysis, fid, p.range, s.encoding)
                        },
                    );
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/codeLens" => {
                self.dispatch_typed::<CodeLensParams, _>(id, params, |s, p| {
                    let version = s.workspace.options().source_version;
                    let res = s.resolve_open_file(&p.text_document.uri).map_or_default(
                        |(analysis, fid)| {
                            code_lens::code_lenses(
                                &analysis,
                                fid,
                                &p.text_document.uri,
                                version,
                                s.encoding,
                            )
                        },
                    );
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/prepareCallHierarchy" => self
                .dispatch_typed::<CallHierarchyPrepareParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .and_then(|(analysis, fid)| {
                            hierarchy::prepare_call_hierarchy(
                                &analysis,
                                &s.docs,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                }),
            "callHierarchy/incomingCalls" => self
                .dispatch_typed::<CallHierarchyIncomingCallsParams, _>(id, params, |s, p| {
                    let analysis = s.workspace.analysis();
                    let res = hierarchy::incoming_calls(&analysis, &s.docs, &p.item, s.encoding);
                    Ok(serde_json::to_value(res)?)
                }),
            "callHierarchy/outgoingCalls" => self
                .dispatch_typed::<CallHierarchyOutgoingCallsParams, _>(id, params, |s, p| {
                    let analysis = s.workspace.analysis();
                    let res = hierarchy::outgoing_calls(&analysis, &s.docs, &p.item, s.encoding);
                    Ok(serde_json::to_value(res)?)
                }),
            "textDocument/prepareTypeHierarchy" => self
                .dispatch_typed::<TypeHierarchyPrepareParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document_position_params.text_document.uri)
                        .and_then(|(analysis, fid)| {
                            hierarchy::prepare_type_hierarchy(
                                &analysis,
                                &s.docs,
                                fid,
                                p.text_document_position_params.position,
                                s.encoding,
                            )
                        });
                    Ok(serde_json::to_value(res)?)
                }),
            "typeHierarchy/supertypes" => {
                self.dispatch_typed::<TypeHierarchySupertypesParams, _>(id, params, |s, p| {
                    let analysis = s.workspace.analysis();
                    let res = hierarchy::supertypes(&analysis, &s.docs, &p.item, s.encoding);
                    Ok(serde_json::to_value(res)?)
                })
            }
            "typeHierarchy/subtypes" => {
                self.dispatch_typed::<TypeHierarchySubtypesParams, _>(id, params, |s, p| {
                    let analysis = s.workspace.analysis();
                    let res = hierarchy::subtypes(&analysis, &s.docs, &p.item, s.encoding);
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/foldingRange" => {
                self.dispatch_typed::<FoldingRangeParams, _>(id, params, |s, p| {
                    let res = s
                        .resolve_open_file(&p.text_document.uri)
                        .map_or_default(|(analysis, fid)| folding::folding_ranges(&analysis, fid));
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/formatting" => {
                self.dispatch_typed::<DocumentFormattingParams, _>(id, params, |s, p| {
                    let version = s.workspace.options().source_version;
                    let res = s
                        .document_text(&p.text_document.uri)
                        .map_or_default(|text| {
                            formatter::format_document(&text, version, &p.options, s.encoding)
                        });
                    Ok(serde_json::to_value(res)?)
                })
            }
            "textDocument/rangeFormatting" => self
                .dispatch_typed::<DocumentRangeFormattingParams, _>(id, params, |s, p| {
                    let version = s.workspace.options().source_version;
                    let res = s
                        .document_text(&p.text_document.uri)
                        .map_or_default(|text| {
                            formatter::format_range(&text, p.range, version, &p.options, s.encoding)
                        });
                    Ok(serde_json::to_value(res)?)
                }),
            _ => RpcResponse::err(
                Some(id),
                error_codes::METHOD_NOT_FOUND,
                format!("unsupported method: {method}"),
            ),
        };

        vec![OutgoingMessage::Response(response)]
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Central LSP 3.17 notification router for document sync, file watching, and configuration"
    )]
    fn handle_notification(&mut self, method: &str, params: Value) -> Vec<OutgoingMessage> {
        match method {
            "initialized" => {
                self.initialized = true;
                self.publish_all_open_diagnostics()
            }
            "exit" => {
                self.exited = true;
                Vec::new()
            }
            "textDocument/didOpen" => {
                if let Ok(p) = serde_json::from_value::<DidOpenTextDocumentParams>(params) {
                    let path = self.docs.open(
                        p.text_document.uri,
                        p.text_document.version,
                        p.text_document.text.clone(),
                    );
                    self.workspace.set_file(path, p.text_document.text);
                    return self.publish_all_open_diagnostics();
                }
                Vec::new()
            }
            "textDocument/didChange" => {
                if let Ok(p) = serde_json::from_value::<DidChangeTextDocumentParams>(params)
                    && let Some((path, text)) = self.docs.apply_changes(
                        &p.text_document.uri,
                        p.text_document.version,
                        &p.content_changes,
                        self.encoding,
                    )
                {
                    self.workspace.set_file(path, text);
                    return self.publish_all_open_diagnostics();
                }
                Vec::new()
            }
            "textDocument/didSave" => {
                if let Ok(p) = serde_json::from_value::<DidSaveTextDocumentParams>(params)
                    && let Some(text) = p.text
                {
                    let path = self.docs.path_for_uri(&p.text_document.uri);
                    self.workspace.set_file(path, text);
                }
                self.publish_all_open_diagnostics()
            }
            "textDocument/didClose" => {
                if let Ok(p) = serde_json::from_value::<DidCloseTextDocumentParams>(params) {
                    let uri = p.text_document.uri;
                    if let Some(path) = self.docs.close(&uri)
                        && (self.config.in_memory_only || self.workspace.load_file(&path).is_err())
                    {
                        self.workspace.remove_file(&path);
                    }
                    let mut out = vec![OutgoingMessage::Notification(RpcNotification::new(
                        "textDocument/publishDiagnostics",
                        json!(PublishDiagnosticsParams {
                            uri,
                            diagnostics: Vec::new(),
                            version: None,
                        }),
                    ))];
                    out.extend(self.publish_all_open_diagnostics());
                    return out;
                }
                Vec::new()
            }
            "workspace/didChangeWatchedFiles" => {
                if let Ok(p) = serde_json::from_value::<DidChangeWatchedFilesParams>(params) {
                    let mut touched = false;
                    for change in p.changes {
                        if self.docs.is_open(&change.uri) {
                            continue;
                        }
                        let path = self.docs.path_for_uri(&change.uri);
                        if !path
                            .extension()
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
                        {
                            continue;
                        }
                        touched = true;
                        match change.typ {
                            FileChangeType::DELETED => {
                                self.workspace.remove_file(&path);
                            }
                            FileChangeType::CREATED | FileChangeType::CHANGED => {
                                self.docs.register_path(&path, change.uri);
                                let _ = self.workspace.load_file(&path);
                            }
                            _ => {}
                        }
                    }
                    if touched {
                        return self.publish_all_open_diagnostics();
                    }
                }
                Vec::new()
            }
            "workspace/didChangeConfiguration" => {
                if let Ok(p) = serde_json::from_value::<DidChangeConfigurationParams>(params)
                    && let Ok(new_cfg) = serde_json::from_value::<LspConfig>(p.settings)
                {
                    self.apply_config_update(new_cfg);
                    return self.publish_all_open_diagnostics();
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Negotiates position encoding, merges init options, runs project discovery, and builds capabilities"
    )]
    fn on_initialize(&mut self, id: RequestId, params: &Value) -> RpcResponse {
        let (encoding, init_opts, roots) = if let Ok(init) =
            serde_json::from_value::<InitializeParams>(params.clone())
        {
            let client_encodings = init
                .capabilities
                .general
                .as_ref()
                .and_then(|g| g.position_encodings.as_deref());
            let encoding = PositionEncoding::negotiate(client_encodings);
            let mut roots: Vec<PathBuf> = Vec::new();
            if let Some(folders) = init.workspace_folders {
                for folder in folders {
                    roots.push(uri_to_path(&folder.uri));
                }
            }
            #[expect(deprecated, reason = "Honor legacy root_uri for older LSP clients")]
            if roots.is_empty()
                && let Some(root_uri) = init.root_uri
            {
                roots.push(uri_to_path(&root_uri));
            }
            (encoding, init.initialization_options, roots)
        } else {
            // Be lenient with real-world LSP clients that omit optional capability subfields.
            let encodings = params
                .get("capabilities")
                .and_then(|c| c.get("general"))
                .and_then(|g| g.get("positionEncodings"))
                .and_then(|v| serde_json::from_value::<Vec<PositionEncodingKind>>(v.clone()).ok());
            let encoding = PositionEncoding::negotiate(encodings.as_deref());
            let init_opts = params.get("initializationOptions").cloned();
            let mut roots = Vec::new();
            if let Some(folders) = params.get("workspaceFolders").and_then(Value::as_array) {
                for folder in folders {
                    if let Some(uri_str) = folder.get("uri").and_then(Value::as_str)
                        && let Ok(uri) = uri_str.parse::<Uri>()
                    {
                        roots.push(uri_to_path(&uri));
                    }
                }
            }
            if roots.is_empty()
                && let Some(uri_str) = params.get("rootUri").and_then(Value::as_str)
                && let Ok(uri) = uri_str.parse::<Uri>()
            {
                roots.push(uri_to_path(&uri));
            }
            (encoding, init_opts, roots)
        };

        self.encoding = encoding;
        let mut needs_rebuild = false;
        if let Some(init_opts) = init_opts
            && let Ok(cfg) = serde_json::from_value::<LspConfig>(init_opts)
        {
            needs_rebuild |= self.merge_config_fields(cfg);
        }

        let discovered_files = if !roots.is_empty()
            && let Some(discover) = self.discovery.as_ref()
        {
            let discovered = discover(&roots, &self.config);
            if self.config.java_version.is_none()
                && let Some(v) = discovered.java_version
            {
                self.config.java_version = Some(v.feature());
                needs_rebuild = true;
            }
            for cp in discovered.class_path {
                if !self.config.class_path.contains(&cp) {
                    self.config.class_path.push(cp);
                    needs_rebuild = true;
                }
            }
            for sp in discovered.source_path {
                if !self.config.source_path.contains(&sp) {
                    self.config.source_path.push(sp);
                    needs_rebuild = true;
                }
            }
            discovered.source_files
        } else {
            Vec::new()
        };

        if needs_rebuild {
            let _ = self.rebuild_workspace_preserving_files();
        }
        for (path, text) in discovered_files {
            if let Some(uri) = path_to_uri(&path) {
                self.docs.register_path(&path, uri);
            }
            self.workspace.set_file(path, text);
        }

        self.initialized = true;

        let result = InitializeResult {
            capabilities: server_capabilities(self.encoding),
            server_info: Some(ServerInfo {
                name: "ristretto-lsp".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            }),
        };
        match serde_json::to_value(result) {
            Ok(mut v) => {
                // Advertise LSP 3.17 `typeHierarchyProvider` (not yet a struct field on `lsp_types::ServerCapabilities`).
                if let Some(caps) = v.get_mut("capabilities").and_then(Value::as_object_mut) {
                    caps.insert("typeHierarchyProvider".to_string(), Value::Bool(true));
                }
                RpcResponse::ok(id, v)
            }
            Err(err) => RpcResponse::err(Some(id), error_codes::INTERNAL_ERROR, err.to_string()),
        }
    }

    fn merge_config_fields(&mut self, incoming: LspConfig) -> bool {
        let mut changed =
            incoming.java_home.is_some() && incoming.java_home != self.config.java_home;
        if changed {
            self.config.java_home = incoming.java_home;
        }
        if incoming.java_version.is_some() && incoming.java_version != self.config.java_version {
            self.config.java_version = incoming.java_version;
            changed = true;
        }
        if !incoming.class_path.is_empty() && incoming.class_path != self.config.class_path {
            self.config.class_path = incoming.class_path;
            changed = true;
        }
        if !incoming.source_path.is_empty() && incoming.source_path != self.config.source_path {
            self.config.source_path = incoming.source_path;
            changed = true;
        }
        if incoming.resolve_dependencies {
            self.config.resolve_dependencies = true;
        }
        if incoming.in_memory_only {
            self.config.in_memory_only = true;
        }
        if incoming.inspections.is_some() && incoming.inspections != self.config.inspections {
            self.config.inspections = incoming.inspections;
            changed = true;
        }
        changed
    }

    fn apply_config_update(&mut self, incoming: LspConfig) {
        if self.merge_config_fields(incoming) {
            let _ = self.rebuild_workspace_preserving_files();
        }
    }

    fn rebuild_workspace_preserving_files(&mut self) -> Result<()> {
        let mut options = self.workspace.options().clone();
        if let Some(home) = &self.config.java_home {
            options.java_home = Some(home.clone());
        }
        if let Some(ver) = self.config.java_version
            && let Some(sv) = source_version_from_major(ver)
        {
            options.source_version = sv;
            options.target_version = TargetVersion(sv);
        }
        if !self.config.class_path.is_empty() {
            options.class_path.clone_from(&self.config.class_path);
        }
        if !self.config.source_path.is_empty() {
            options.source_path.clone_from(&self.config.source_path);
        }
        match self.config.inspections {
            Some(false) => {
                options
                    .lint
                    .enabled
                    .retain(|c| !ristretto_compiler::LintOptions::is_ide_category(c));
                if !options.lint.disabled.iter().any(|c| c == "ide") {
                    options.lint.disabled.push("ide".to_string());
                }
            }
            Some(true) | None if !options.lint.none => {
                options.lint.enable_ide_inspections();
            }
            _ => {}
        }

        let existing: Vec<(PathBuf, Arc<str>)> = self
            .workspace
            .file_paths()
            .into_iter()
            .filter_map(|p| self.workspace.file_text(&p).map(|t| (p, t)))
            .collect();

        // Reuse the cached JDK classpath whenever `java_home` and `--release` are unchanged.
        let new_ws = if options.java_home == self.workspace.options().java_home
            && options.release == self.workspace.options().release
        {
            let cp = self.workspace.classpath().with_user_classpath(&options)?;
            Workspace::with_classpath(options, Arc::new(cp))
        } else {
            Workspace::new(options, Arc::clone(&self.vfs))?
        };
        self.workspace = new_ws;
        for (path, text) in existing {
            self.workspace.set_file(path, text.as_ref());
        }
        Ok(())
    }

    fn dispatch_typed<P, F>(&self, id: RequestId, params: Value, handler: F) -> RpcResponse
    where
        P: serde::de::DeserializeOwned,
        F: FnOnce(&Self, P) -> Result<Value>,
    {
        let parsed: P = match serde_json::from_value(params) {
            Ok(p) => p,
            Err(err) => {
                return RpcResponse::err(
                    Some(id),
                    error_codes::INVALID_PARAMS,
                    format!("invalid params: {err}"),
                );
            }
        };
        match handler(self, parsed) {
            Ok(val) => RpcResponse::ok(id, val),
            Err(err) => RpcResponse::err(Some(id), error_codes::INTERNAL_ERROR, err.to_string()),
        }
    }

    fn resolve_open_file(
        &self,
        uri: &Uri,
    ) -> Option<(ristretto_compiler::Analysis, ristretto_compiler::FileId)> {
        let path = self.docs.path_for_uri(uri);
        let analysis = self.workspace.analysis();
        let fid = analysis.file_id(&path)?;
        Some((analysis, fid))
    }

    fn document_text(&self, uri: &Uri) -> Option<String> {
        if let Some(doc) = self.docs.get(uri) {
            return Some(doc.text.clone());
        }
        let path = self.docs.path_for_uri(uri);
        self.workspace.file_text(&path).map(|s| s.to_string())
    }

    fn publish_all_open_diagnostics(&self) -> Vec<OutgoingMessage> {
        let analysis = self.workspace.analysis();
        let mut notifications = Vec::new();
        for doc in self.docs.open_documents() {
            let diags = analysis.file_id(&doc.path).map_or_default(|fid| {
                diagnostics::file_diagnostics(&analysis, &self.docs, fid, self.encoding)
            });
            notifications.push(OutgoingMessage::Notification(RpcNotification::new(
                "textDocument/publishDiagnostics",
                json!(PublishDiagnosticsParams {
                    uri: doc.uri.clone(),
                    diagnostics: diags,
                    version: Some(doc.version),
                }),
            )));
        }
        notifications
    }
}

/// Build the full LSP 3.17 [`ServerCapabilities`] advertised by `ristretto-lsp`.
#[must_use]
pub fn server_capabilities(encoding: PositionEncoding) -> ServerCapabilities {
    ServerCapabilities {
        position_encoding: Some(PositionEncodingKind::new(encoding.as_lsp_str())),
        text_document_sync: Some(TextDocumentSyncCapability::Options(
            TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(TextDocumentSyncKind::INCREMENTAL),
                will_save: None,
                will_save_wait_until: None,
                save: Some(TextDocumentSyncSaveOptions::Supported(true)),
            },
        )),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        completion_provider: Some(CompletionOptions {
            resolve_provider: Some(false),
            trigger_characters: Some(vec![".".to_string(), "@".to_string()]),
            all_commit_characters: None,
            work_done_progress_options: WorkDoneProgressOptions::default(),
            completion_item: None,
        }),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".to_string(), ",".to_string()]),
            retrigger_characters: Some(vec![",".to_string()]),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        }),
        definition_provider: Some(OneOf::Left(true)),
        type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
        implementation_provider: Some(ImplementationProviderCapability::Simple(true)),
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Options(CodeActionOptions {
            code_action_kinds: Some(vec![
                CodeActionKind::QUICKFIX,
                CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
            ]),
            work_done_progress_options: WorkDoneProgressOptions::default(),
            resolve_provider: Some(false),
        })),
        code_lens_provider: Some(CodeLensOptions {
            resolve_provider: Some(false),
        }),
        document_formatting_provider: Some(OneOf::Left(true)),
        document_range_formatting_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions {
            prepare_provider: Some(true),
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        folding_range_provider: Some(FoldingRangeProviderCapability::Simple(true)),
        semantic_tokens_provider: Some(SemanticTokensServerCapabilities::SemanticTokensOptions(
            SemanticTokensOptions {
                work_done_progress_options: WorkDoneProgressOptions::default(),
                legend: semantic::legend(),
                range: Some(false),
                full: Some(SemanticTokensFullOptions::Bool(true)),
            },
        )),
        inlay_hint_provider: Some(OneOf::Left(true)),
        diagnostic_provider: Some(DiagnosticServerCapabilities::Options(DiagnosticOptions {
            identifier: Some("ristretto".to_string()),
            inter_file_dependencies: true,
            workspace_diagnostics: false,
            work_done_progress_options: WorkDoneProgressOptions::default(),
        })),
        call_hierarchy_provider: Some(CallHierarchyServerCapability::Simple(true)),
        ..ServerCapabilities::default()
    }
}

/// Map a Java major version integer (e.g. `8`, `11`, `17`, `21`, `25`) to [`SourceVersion`].
#[must_use]
pub const fn source_version_from_major(major: u16) -> Option<SourceVersion> {
    SourceVersion::from_major(major)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_compiler::SourceVersion;

    #[test]
    fn covers_server_new_initialize_discovery_config_and_dispatch_error() {
        let mut opts = CompilerOptions::default();
        opts.lint.none = false;
        let vfs: Arc<dyn VirtualFileSystem> = Arc::new(MemoryFileSystem::new());
        let cfg = LspConfig {
            inspections: Some(false),
            ..LspConfig::default()
        };
        let _ = LspServer::new(opts.clone(), Arc::clone(&vfs), cfg);

        let mut server = LspServer::with_classpath(
            opts,
            Arc::new(ClassPathIndex::empty()),
            LspConfig::default(),
        )
        .with_project_discovery(Box::new(|roots: &[PathBuf], _cfg: &LspConfig| {
            DiscoveredProject {
                java_version: Some(SourceVersion::Java21),
                class_path: Vec::new(),
                source_path: roots.to_vec(),
                source_files: vec![(
                    PathBuf::from("/workspace/Discovered.java"),
                    "class Discovered {}".to_string(),
                )],
            }
        }));

        let init_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "capabilities": {},
                "workspaceFolders": [{"uri": "file:///workspace", "name": "ws"}],
                "initializationOptions": {
                    "resolveDependencies": true,
                    "inMemoryOnly": true,
                    "inspections": false
                }
            }
        });
        let responses = server.handle_raw(&init_req.to_string());
        assert_eq!(responses.len(), 1);
        assert!(server.config.resolve_dependencies);
        assert!(server.config.in_memory_only);
        assert_eq!(server.config.inspections, Some(false));

        // Update java_home via merge_config_fields
        let changed = server.merge_config_fields(LspConfig {
            java_home: Some(PathBuf::from("/nonexistent/jdk")),
            ..LspConfig::default()
        });
        assert!(changed);
        // Trigger rebuild with changed java_home (hits Workspace::new branch)
        let _ = server.rebuild_workspace_preserving_files();

        // dispatch_typed error return branch (line 942)
        let err_resp = server.dispatch_typed::<Value, _>(
            RequestId::Number(99),
            serde_json::json!({}),
            |_srv, _params| {
                Err(crate::Error::Protocol(
                    "simulated internal error".to_string(),
                ))
            },
        );
        assert!(err_resp.error.is_some());
    }
}
