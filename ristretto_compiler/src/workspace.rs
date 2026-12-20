//! LSP-ready incremental `Workspace` and immutable `Analysis` query APIs.
//!
//! Exposes `diagnostics`, `definition_at`, `type_at`, `hover_at`, `completions_at`, `references`,
//! `document_symbols`, and `semantic_tokens` backed by a pluggable [`VirtualFileSystem`].

use crate::ast::{
    Annotation, AnnotationValue, AstArena, CompilationUnit, CompilationUnitKind, Expr, ExprId,
    ExprKind, ImportKind, MemberDecl, ModifierFlags, Modifiers, ModuleDirective, Param, Stmt,
    TypeDecl, TypeParam, TypeRef, WildcardBound,
};
use crate::classpath::ClassPathIndex;
use crate::diagnostic::{Applicability, Diagnostic, DiagnosticBag, DiagnosticCode};
use crate::error::Result;
use crate::intern::Symbol;
use crate::lexer::{self, TokenKind, TokenStream, TriviaKind};
use crate::options::CompilerOptions;
use crate::parser;
use crate::sema::{self, ClassKind, Resolution, SymbolTable, UnitSema};
use crate::span::{FileId, SourceFile, Span, TextRange, TextSize};
use crate::types::Type;
use crate::vfs::{MemoryFileSystem, VirtualFileSystem};
use ahash::{AHashMap, AHashSet};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// A single source-code replacement edit returned inside a [`CodeAction`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextEdit {
    /// Span of text to replace (empty range for pure insertion).
    pub span: Span,
    /// Replacement text to insert at `span`.
    pub new_text: String,
}

/// An LSP quick-fix code action derived from a diagnostic's structured [`crate::Suggestion`]
/// or computed lazily from [`crate::DiagnosticDetail`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodeAction {
    /// Human-readable quick-fix title shown in an IDE.
    pub title: String,
    /// Diagnostic code addressed by this action.
    pub diagnostic_code: DiagnosticCode,
    /// Primary span of the diagnostic addressed by this action.
    pub diagnostic_span: Span,
    /// Applicability / safety confidence level.
    pub applicability: Applicability,
    /// Source edits to apply atomically when the user accepts the action (same-file or cross-file).
    pub edits: Vec<TextEdit>,
}

/// Hover documentation and signature payload returned by [`Analysis::hover_at`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HoverInfo {
    /// Highlighted source span under the cursor.
    pub range: TextRange,
    /// Human-readable signature or type display string.
    pub label: String,
    /// Optional detail or Javadoc summary.
    pub detail: Option<String>,
}

/// Kind of completion candidate returned by [`Analysis::completions_at`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CompletionKind {
    /// Local variable or parameter.
    Variable,
    /// Field or enum constant.
    Field,
    /// Method.
    Method,
    /// Class, interface, enum, or record.
    Class,
    /// Keyword.
    Keyword,
}

/// A single code-completion item for LSP / editor integration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompletionItem {
    /// Primary completion text.
    pub label: String,
    /// Kind classification.
    pub kind: CompletionKind,
    /// Optional type/signature detail string.
    pub detail: Option<String>,
}

/// Kind of outline symbol returned by [`Analysis::document_symbols`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SymbolKind {
    /// Class or record.
    Class,
    /// Interface or annotation interface.
    Interface,
    /// Enum.
    Enum,
    /// Field or enum constant.
    Field,
    /// Method.
    Method,
    /// Constructor.
    Constructor,
}

/// Hierarchical outline symbol in a Java source file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocumentSymbol {
    /// Symbol name.
    pub name: String,
    /// Symbol kind.
    pub kind: SymbolKind,
    /// Full declaration range.
    pub range: TextRange,
    /// Selection range (identifier span).
    pub selection_range: TextRange,
    /// Nested child symbols (members / nested types).
    pub children: Vec<Self>,
}

/// Semantic token classification for syntax highlighting in LSP / web editors.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SemanticTokenKind {
    /// Java keyword.
    Keyword,
    /// Class, interface, enum, or record identifier.
    Type,
    /// Method or constructor name.
    Method,
    /// Field or enum constant.
    Property,
    /// Local variable or parameter.
    Variable,
    /// String or character literal.
    String,
    /// Numeric literal.
    Number,
    /// Line, block, or Javadoc comment.
    Comment,
    /// Operator.
    Operator,
}

/// A single semantic token span for LSP `textDocument/semanticTokens`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SemanticToken {
    /// Byte range within the source file.
    pub range: TextRange,
    /// Semantic token classification.
    pub kind: SemanticTokenKind,
}

/// Mutable incremental workspace holding open/edited Java files and a cached classpath index.
#[derive(Debug)]
pub struct Workspace {
    options: CompilerOptions,
    classpath: Arc<ClassPathIndex>,
    vfs: Arc<dyn VirtualFileSystem>,
    /// Monotonic counter assigning stable [`FileId`]s so inserts/removals never invalidate cached parses.
    next_file_id: u32,
    /// Monotonic per-edit revision counter for detecting which files changed between snapshots.
    next_revision: u64,
    /// Open/tracked files keyed by normalized path, preserving `Arc`-shared parsed tokens & AST.
    files: BTreeMap<PathBuf, CachedFile>,
    /// Two-level incremental semantic cache reused across snapshots (`analysis(&self)`).
    cache: Mutex<Option<WorkspaceCache>>,
}

#[derive(Clone, Debug)]
struct FileDeps {
    declared_package: Arc<str>,
    declared_types: Arc<[Symbol]>,
    wildcard_packages: Arc<[Box<str>]>,
    referenced_names: Arc<[Box<str>]>,
    has_module_import: bool,
    is_special: bool,
}

fn normalize_workspace_path(path: &Path) -> PathBuf {
    PathBuf::from(crate::vfs::normalize_key(path))
}

#[derive(Clone, Debug)]
struct CachedFile {
    file_id: FileId,
    revision: u64,
    header_hash: u64,
    had_parse_errors: bool,
    source: Arc<SourceFile>,
    tokens: Arc<TokenStream>,
    unit: Arc<CompilationUnit>,
    parse_diagnostics: Arc<[Diagnostic]>,
    deps: FileDeps,
}

#[derive(Clone, Debug)]
struct CachedFileSnapshot {
    file_id: FileId,
    revision: u64,
    header_hash: u64,
    had_parse_errors: bool,
    deps: FileDeps,
    binary_type_names: Vec<Symbol>,
    sema: Arc<UnitSema>,
    diagnostics: Arc<[Diagnostic]>,
}

/// Pre-indexed per-file lookup tables derived once from a Phases 1-3 [`SymbolTable`] and shared
/// across all body-only snapshots.
#[derive(Debug, Default)]
struct WorkspaceFileIndex {
    /// `FileId` -> indices into `symbols.for_file(file).class_arena` belonging to `file`.
    classes_by_file: AHashMap<FileId, Vec<usize>>,
    /// `FileId` -> sorted `(use_range, decl_span)` pairs recorded in headers/imports during Phases 1-2.
    header_type_uses_by_file: AHashMap<FileId, Vec<(TextRange, Span)>>,
}

#[derive(Debug)]
struct WorkspaceCache {
    path_to_id: Arc<BTreeMap<PathBuf, FileId>>,
    id_to_index: Arc<AHashMap<FileId, usize>>,
    symbols: Arc<SymbolTable>,
    file_index: Arc<WorkspaceFileIndex>,
    phase13_diagnostics: Arc<[Diagnostic]>,
    entries: Vec<CachedFileSnapshot>,
    /// Per-file `ExprSpanIndex` cache preserved across snapshots for untouched file revisions.
    expr_indices: Vec<Arc<OnceLock<ExprSpanIndex>>>,
}

/// Pre-sorted per-file expression span table enabling `O(log N)` innermost-expression lookup.
#[derive(Debug)]
struct ExprSpanIndex {
    /// Entries sorted by `(range.start, Reverse(range.end))`: `(range, prefix_max_end, expr_id)`.
    entries: Vec<(TextRange, TextSize, ExprId)>,
}

impl ExprSpanIndex {
    fn build(unit: &CompilationUnit) -> Self {
        let mut raw: Vec<(TextRange, u32, ExprId)> = Vec::with_capacity(unit.expr_count as usize);
        let mut order = 0u32;
        walk_unit_exprs(unit, &mut |e| {
            raw.push((e.span.range, order, e.id));
            order = order.saturating_add(1);
        });
        raw.sort_unstable_by(|a, b| {
            a.0.start
                .cmp(&b.0.start)
                .then_with(|| b.0.end.cmp(&a.0.end))
                .then_with(|| a.1.cmp(&b.1))
        });
        let mut entries = Vec::with_capacity(raw.len());
        let mut max_end = 0u32;
        for (range, _, id) in raw {
            if range.end > max_end {
                max_end = range.end;
            }
            entries.push((range, max_end, id));
        }
        Self { entries }
    }

    fn innermost_at(&self, offset: TextSize) -> Option<ExprId> {
        let pos = self.entries.partition_point(|(r, _, _)| r.start <= offset);
        if pos == 0 {
            return None;
        }
        let mut best: Option<(TextSize, ExprId)> = None;
        for &(range, prefix_max_end, id) in self.entries.get(..pos).unwrap_or(&[]).iter().rev() {
            if prefix_max_end <= offset {
                break;
            }
            if range.contains(offset) {
                let len = range.len();
                // Reverse scan sees inner/later expressions first; strictly smaller wins to match
                // forward-order `<=` tie-breaking.
                if best.is_none_or(|(best_len, _)| len < best_len) {
                    best = Some((len, id));
                }
            }
        }
        best.map(|(_, id)| id)
    }
}

impl Workspace {
    /// Create a new [`Workspace`] backed by `options` and a [`VirtualFileSystem`].
    ///
    /// # Errors
    ///
    /// Returns an error if the classpath/JDK index cannot be opened.
    pub fn new(mut options: CompilerOptions, vfs: Arc<dyn VirtualFileSystem>) -> Result<Self> {
        options.apply_release();
        let classpath = Arc::new(ClassPathIndex::from_options(&options)?);
        Ok(Self {
            options,
            classpath,
            vfs,
            next_file_id: 0,
            next_revision: 0,
            files: BTreeMap::new(),
            cache: Mutex::new(None),
        })
    }

    /// Create an in-memory [`Workspace`] reusing a pre-built [`ClassPathIndex`].
    #[must_use]
    pub fn with_classpath(mut options: CompilerOptions, classpath: Arc<ClassPathIndex>) -> Self {
        options.apply_release();
        Self {
            options,
            classpath,
            vfs: Arc::new(MemoryFileSystem::new()),
            next_file_id: 0,
            next_revision: 0,
            files: BTreeMap::new(),
            cache: Mutex::new(None),
        }
    }

    /// Borrow the active [`CompilerOptions`].
    #[must_use]
    pub const fn options(&self) -> &CompilerOptions {
        &self.options
    }

    /// Borrow the cached [`ClassPathIndex`].
    #[must_use]
    pub const fn classpath(&self) -> &Arc<ClassPathIndex> {
        &self.classpath
    }

    /// Return all tracked normalized file paths in deterministic order.
    #[must_use]
    pub fn file_paths(&self) -> Vec<PathBuf> {
        self.files.keys().cloned().collect()
    }

    /// Return the current source text for a tracked path, if present.
    #[must_use]
    pub fn file_text(&self, path: &Path) -> Option<Arc<str>> {
        self.files
            .get(&normalize_workspace_path(path))
            .map(|cached| Arc::from(cached.source.text.as_str()))
    }

    /// Insert or incrementally update a single file's contents (re-lexing and re-parsing only this file).
    pub fn set_file(&mut self, path: impl Into<PathBuf>, text: impl Into<String>) {
        let path = normalize_workspace_path(&path.into());
        let text_arc: Arc<str> = Arc::from(text.into());
        let fid = if let Some(existing) = self.files.get(&path) {
            existing.file_id
        } else {
            let id = FileId(self.next_file_id);
            self.next_file_id = self.next_file_id.saturating_add(1);
            id
        };
        self.next_revision = self.next_revision.saturating_add(1);
        let revision = self.next_revision;
        let mut bag = DiagnosticBag::new();
        let tokens = lexer::lex(fid, &text_arc, self.options.source_version, &mut bag);
        let unit = parser::parse(
            fid,
            &text_arc,
            &tokens,
            self.options.source_version,
            &mut bag,
        );
        let had_parse_errors = bag.has_errors();
        let header_hash = compute_header_hash(&unit, &text_arc);
        let deps = extract_file_deps(&unit, &tokens, &text_arc);
        let source = Arc::new(SourceFile::new(fid, path.clone(), text_arc));
        self.files.insert(
            path,
            CachedFile {
                file_id: fid,
                revision,
                header_hash,
                had_parse_errors,
                source,
                tokens: Arc::new(tokens),
                unit: Arc::new(unit),
                parse_diagnostics: Arc::from(bag.into_vec()),
                deps,
            },
        );
    }

    /// Load a file from the configured [`VirtualFileSystem`] into the workspace.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if reading from the VFS fails.
    pub fn load_file(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let p = path.as_ref();
        let encoding = crate::encoding::SourceEncoding::parse(&self.options.encoding)?;
        let bytes = self
            .vfs
            .read_bytes(p)
            .map_err(|e| crate::Error::io(Some(p.to_path_buf()), e))?;
        let text = encoding.decode(&bytes).map_err(|(offset, message)| {
            crate::Error::io(
                Some(p.to_path_buf()),
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("{message} at byte {offset}"),
                ),
            )
        })?;
        self.set_file(p.to_path_buf(), text);
        Ok(())
    }

    /// Remove a file from the workspace.
    pub fn remove_file(&mut self, path: &Path) -> bool {
        self.files.remove(&normalize_workspace_path(path)).is_some()
    }

    /// Produce an immutable [`Analysis`] snapshot over the current workspace state.
    ///
    /// Uses a two-level incremental cache:
    /// - **Body-only edits** reuse the Phases 1–3 [`SymbolTable`] and all untouched files'
    ///   [`UnitSema`]s, re-checking only the edited file(s) in Phases 4–5.
    /// - **Signature / file-set edits** rebuild Phases 1–3 and selectively re-check only changed
    ///   files and their transitive reverse dependents while reusing unrelated files' [`UnitSema`]s.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Orchestrates Level-1 body-only fast path and Level-2 reverse-dependency selective re-checking"
    )]
    pub fn analysis(&self) -> Analysis {
        let file_count = self.files.len();
        let mut source_files: Vec<Arc<SourceFile>> = Vec::with_capacity(file_count);
        let mut units: Vec<Arc<CompilationUnit>> = Vec::with_capacity(file_count);
        let mut tokens: Vec<Arc<TokenStream>> = Vec::with_capacity(file_count);
        let mut current_files: Vec<&CachedFile> = Vec::with_capacity(file_count);

        for cached in self.files.values() {
            source_files.push(Arc::clone(&cached.source));
            units.push(Arc::clone(&cached.unit));
            tokens.push(Arc::clone(&cached.tokens));
            current_files.push(cached);
        }

        let mut cache_guard = self.cache.lock();

        // Level 1 fast path: identical file list and identical header hashes across all files.
        let can_reuse_headers = cache_guard.as_ref().is_some_and(|prev| {
            prev.entries.len() == current_files.len()
                && prev
                    .entries
                    .iter()
                    .zip(current_files.iter())
                    .all(|(old, cur)| {
                        old.file_id == cur.file_id && old.header_hash == cur.header_hash
                    })
        });

        let mut anon_changed_files: AHashSet<FileId> = AHashSet::new();
        if can_reuse_headers && let Some(prev) = cache_guard.as_mut() {
            let mut dirty_indices: Vec<usize> = Vec::new();
            for (idx, (old, cur)) in prev.entries.iter().zip(current_files.iter()).enumerate() {
                if old.revision != cur.revision {
                    dirty_indices.push(idx);
                }
            }

            if !dirty_indices.is_empty() {
                let checked: Vec<(usize, UnitSema, Vec<Diagnostic>)> =
                    self.check_indices(&dirty_indices, &units, &source_files, &prev.symbols);
                // Check every edited unit BEFORE mutating `prev.entries` so a fallback to Level 2
                // never leaves half-updated snapshots or misses dependent invalidation.
                for (idx, new_sema, _) in &checked {
                    if let Some(old_entry) = prev.entries.get(*idx)
                        && new_sema.anon_super_overrides != old_entry.sema.anon_super_overrides
                    {
                        anon_changed_files.insert(old_entry.file_id);
                    }
                }
                if anon_changed_files.is_empty() {
                    for (idx, new_sema, new_diags) in checked {
                        if let (Some(entry), Some(cur)) =
                            (prev.entries.get_mut(idx), current_files.get(idx))
                        {
                            entry.revision = cur.revision;
                            entry.had_parse_errors = cur.had_parse_errors;
                            entry.deps = cur.deps.clone();
                            entry.binary_type_names = binary_type_names(&new_sema, &prev.symbols);
                            entry.sema = Arc::new(new_sema);
                            entry.diagnostics = Arc::from(new_diags);
                        }
                        if let Some(slot) = prev.expr_indices.get_mut(idx) {
                            *slot = Arc::new(OnceLock::new());
                        }
                    }
                }
            }

            if anon_changed_files.is_empty() {
                let diagnostics = self.combine_diagnostics(
                    &current_files,
                    &prev.phase13_diagnostics,
                    &prev.entries,
                );
                let unit_semas = prev.entries.iter().map(|e| Arc::clone(&e.sema)).collect();
                return Analysis {
                    source_version: self.options.source_version,
                    files: source_files,
                    units,
                    tokens,
                    path_to_id: Arc::clone(&prev.path_to_id),
                    id_to_index: Arc::clone(&prev.id_to_index),
                    symbols: Arc::clone(&prev.symbols),
                    file_index: Arc::clone(&prev.file_index),
                    unit_semas,
                    expr_indices: prev.expr_indices.clone(),
                    diagnostics,
                };
            }
        }

        // Level 2: headers or file set changed — run Phases 1-3, then selectively re-check dirty files.
        let mut path_to_id = BTreeMap::new();
        let mut id_to_index = AHashMap::with_capacity(file_count);
        for (idx, (path, cached)) in self.files.iter().enumerate() {
            path_to_id.insert(path.clone(), cached.file_id);
            id_to_index.insert(cached.file_id, idx);
        }
        let path_to_id = Arc::new(path_to_id);
        let id_to_index = Arc::new(id_to_index);

        let owned_sources: Vec<SourceFile> = source_files.iter().map(|sf| (**sf).clone()).collect();
        let mut phase13_bag = DiagnosticBag::new();
        let mut symbols = sema::analyze_headers_configured(
            &units,
            &owned_sources,
            Arc::clone(&self.classpath),
            &self.options,
            self.vfs.as_ref(),
            true,
            &mut phase13_bag,
        );
        let phase13_diagnostics: Arc<[Diagnostic]> = Arc::from(phase13_bag.into_vec());

        // Determine which files can safely reuse their previous `UnitSema` via transitive reverse-dep
        // analysis from all added, removed, or header-changed files.
        let prev_by_id: AHashMap<FileId, (&CachedFileSnapshot, &Arc<OnceLock<ExprSpanIndex>>)> =
            cache_guard.as_ref().map_or_default(|prev| {
                prev.entries
                    .iter()
                    .zip(prev.expr_indices.iter())
                    .map(|(e, ix)| (e.file_id, (e, ix)))
                    .collect()
            });

        let dirty_set: Option<AHashSet<FileId>> = cache_guard.as_ref().and_then(|prev| {
            compute_dirty_file_set(&prev.entries, &current_files, &anon_changed_files)
        });

        let mut dirty_indices: Vec<usize> = Vec::new();
        let mut reused_entries: Vec<Option<CachedFileSnapshot>> = vec![None; file_count];
        let mut expr_indices: Vec<Arc<OnceLock<ExprSpanIndex>>> = Vec::with_capacity(file_count);

        for (idx, cur) in current_files.iter().enumerate() {
            let prev_entry = prev_by_id.get(&cur.file_id).copied();
            let same_rev = prev_entry.is_some_and(|(old, _)| old.revision == cur.revision);
            if same_rev && let Some((_, old_ix)) = prev_entry {
                expr_indices.push(Arc::clone(old_ix));
            } else {
                expr_indices.push(Arc::new(OnceLock::new()));
            }

            let is_dirty = match &dirty_set {
                None => true,
                Some(set) => set.contains(&cur.file_id),
            };
            if !is_dirty
                && let Some((old, _)) = prev_entry
                && old.revision == cur.revision
            {
                sema::apply_anon_super_overrides(&mut symbols, &old.sema);
                if let Some(slot) = reused_entries.get_mut(idx) {
                    *slot = Some(old.clone());
                }
            } else {
                dirty_indices.push(idx);
            }
        }

        let checked = self.check_indices(&dirty_indices, &units, &source_files, &symbols);
        for (idx, new_sema, new_diags) in checked {
            sema::apply_anon_super_overrides(&mut symbols, &new_sema);
            if let (Some(slot), Some(cur)) = (reused_entries.get_mut(idx), current_files.get(idx)) {
                *slot = Some(CachedFileSnapshot {
                    file_id: cur.file_id,
                    revision: cur.revision,
                    header_hash: cur.header_hash,
                    had_parse_errors: cur.had_parse_errors,
                    deps: cur.deps.clone(),
                    binary_type_names: binary_type_names(&new_sema, &symbols),
                    sema: Arc::new(new_sema),
                    diagnostics: Arc::from(new_diags),
                });
            }
        }

        let entries: Vec<CachedFileSnapshot> = reused_entries
            .into_iter()
            .zip(current_files.iter())
            .map(|(opt, &cur)| {
                opt.unwrap_or_else(|| CachedFileSnapshot {
                    file_id: cur.file_id,
                    revision: cur.revision,
                    header_hash: cur.header_hash,
                    had_parse_errors: cur.had_parse_errors,
                    deps: cur.deps.clone(),
                    binary_type_names: Vec::new(),
                    sema: Arc::new(UnitSema::new(cur.file_id, cur.unit.expr_count)),
                    diagnostics: Arc::from([]),
                })
            })
            .collect();

        let file_index = Arc::new(build_workspace_file_index(&symbols));
        let symbols = Arc::new(symbols);
        let diagnostics = self.combine_diagnostics(&current_files, &phase13_diagnostics, &entries);
        let unit_semas = entries.iter().map(|e| Arc::clone(&e.sema)).collect();

        *cache_guard = Some(WorkspaceCache {
            path_to_id: Arc::clone(&path_to_id),
            id_to_index: Arc::clone(&id_to_index),
            symbols: Arc::clone(&symbols),
            file_index: Arc::clone(&file_index),
            phase13_diagnostics,
            entries,
            expr_indices: expr_indices.clone(),
        });

        Analysis {
            source_version: self.options.source_version,
            files: source_files,
            units,
            tokens,
            path_to_id,
            id_to_index,
            symbols,
            file_index,
            unit_semas,
            expr_indices,
            diagnostics,
        }
    }

    fn check_indices(
        &self,
        dirty_indices: &[usize],
        units: &[Arc<CompilationUnit>],
        files: &[Arc<SourceFile>],
        symbols: &SymbolTable,
    ) -> Vec<(usize, UnitSema, Vec<Diagnostic>)> {
        let run_one = |&idx: &usize| {
            let (Some(unit), Some(file)) = (units.get(idx), files.get(idx)) else {
                return (idx, UnitSema::new(FileId(0), 0), Vec::new());
            };
            let (mut sema, bag) = sema::check_single_unit(unit, file, symbols, &self.options);
            if !sema.type_uses.is_empty() {
                sema.type_uses.sort_unstable_by_key(|(u, _)| u.range.start);
            }
            (idx, sema, bag.into_vec())
        };
        #[cfg(not(target_family = "wasm"))]
        if dirty_indices.len() >= 4 {
            use rayon::prelude::*;
            return crate::driver::run_parallel(|| dirty_indices.par_iter().map(run_one).collect());
        }
        dirty_indices.iter().map(run_one).collect()
    }

    fn combine_diagnostics(
        &self,
        current_files: &[&CachedFile],
        phase13_diagnostics: &[Diagnostic],
        entries: &[CachedFileSnapshot],
    ) -> Vec<Diagnostic> {
        let mut diagnostics = DiagnosticBag::new();
        for cur in current_files {
            for d in cur.parse_diagnostics.iter() {
                diagnostics.push(d.clone());
            }
        }
        for d in phase13_diagnostics {
            diagnostics.push(d.clone());
        }
        for entry in entries {
            for d in entry.diagnostics.iter() {
                diagnostics.push(d.clone());
            }
        }
        if self.options.nowarn {
            diagnostics.suppress_warnings();
        }
        if self.options.warnings_as_errors {
            diagnostics.promote_warnings_to_errors();
        }
        diagnostics.sort_and_dedup();
        diagnostics.into_vec()
    }
}

/// Immutable semantic snapshot supporting LSP queries (`diagnostics`, `definition_at`, `type_at`,
/// `hover_at`, `completions_at`, `references`, `document_symbols`, `semantic_tokens`).
#[derive(Debug)]
pub struct Analysis {
    source_version: crate::SourceVersion,
    files: Vec<Arc<SourceFile>>,
    units: Vec<Arc<CompilationUnit>>,
    tokens: Vec<Arc<TokenStream>>,
    path_to_id: Arc<BTreeMap<PathBuf, FileId>>,
    id_to_index: Arc<AHashMap<FileId, usize>>,
    symbols: Arc<SymbolTable>,
    file_index: Arc<WorkspaceFileIndex>,
    unit_semas: Vec<Arc<UnitSema>>,
    expr_indices: Vec<Arc<OnceLock<ExprSpanIndex>>>,
    diagnostics: Vec<Diagnostic>,
}

impl Analysis {
    fn index_of(&self, id: FileId) -> Option<usize> {
        self.id_to_index.get(&id).copied()
    }

    fn innermost_expr_at(&self, idx: usize, offset: TextSize) -> Option<&Expr> {
        let unit = self.units.get(idx)?;
        let span_index = self
            .expr_indices
            .get(idx)?
            .get_or_init(|| ExprSpanIndex::build(unit));
        let eid = span_index.innermost_at(offset)?;
        Some(unit.arena.expr(eid))
    }

    /// Look up the [`FileId`] of a tracked file path.
    #[must_use]
    pub fn file_id(&self, path: &Path) -> Option<FileId> {
        self.path_to_id
            .get(&normalize_workspace_path(path))
            .copied()
    }

    /// Borrow a [`SourceFile`] by [`FileId`].
    #[must_use]
    pub fn file(&self, id: FileId) -> Option<&SourceFile> {
        self.files.get(self.index_of(id)?).map(Arc::as_ref)
    }

    /// Return all tracked [`SourceFile`]s in deterministic order.
    #[must_use]
    pub fn files(&self) -> &[Arc<SourceFile>] {
        &self.files
    }

    /// Borrow the parsed [`CompilationUnit`] for `id`.
    #[must_use]
    pub fn unit(&self, id: FileId) -> Option<&CompilationUnit> {
        self.units.get(self.index_of(id)?).map(Arc::as_ref)
    }

    /// Borrow the lexed [`TokenStream`] for `id`.
    #[must_use]
    pub fn tokens(&self, id: FileId) -> Option<&TokenStream> {
        self.tokens.get(self.index_of(id)?).map(Arc::as_ref)
    }

    /// Borrow the per-unit semantic analysis table ([`UnitSema`]) for `id`.
    #[must_use]
    pub fn unit_sema(&self, id: FileId) -> Option<&UnitSema> {
        self.unit_semas.get(self.index_of(id)?).map(Arc::as_ref)
    }

    /// Borrow the shared workspace [`SymbolTable`].
    #[must_use]
    pub fn symbols(&self) -> &SymbolTable {
        &self.symbols
    }

    /// Return the innermost AST expression covering `offset` in `file`.
    #[must_use]
    pub fn innermost_expr_at_offset(&self, file: FileId, offset: TextSize) -> Option<&Expr> {
        let idx = self.index_of(file)?;
        self.innermost_expr_at(idx, offset)
    }

    /// Resolve a header/import type-use declaration span at `offset` in `file`.
    #[must_use]
    pub fn header_type_use_at(&self, file: FileId, offset: TextSize) -> Option<Span> {
        let uses = self.file_index.header_type_uses_by_file.get(&file)?;
        lookup_sorted_type_use(uses, offset)
    }

    /// Resolve a body type-use declaration span at `offset` in `file`.
    #[must_use]
    pub fn body_type_use_at(&self, file: FileId, offset: TextSize) -> Option<Span> {
        let sema = self.unit_sema(file)?;
        lookup_sorted_span_use(&sema.type_uses, offset)
    }

    /// Return the internal JVM name of the innermost enclosing class at `offset` in `file`.
    #[must_use]
    pub fn enclosing_class_at(&self, file: FileId, offset: TextSize) -> Option<String> {
        let unit = self.unit(file)?;
        find_enclosing_class_in_unit(unit, offset)
    }

    /// Return accessible member completions for `receiver` from `caller` in `file`.
    #[must_use]
    pub fn member_completions_for(
        &self,
        file: FileId,
        receiver: &crate::types::ClassType,
        caller: &str,
        static_only: bool,
        super_access: bool,
    ) -> Vec<CompletionItem> {
        member_completions(
            self.symbols.for_file(file),
            receiver,
            caller,
            static_only,
            super_access,
        )
    }

    /// Return all diagnostics across the entire workspace.
    #[must_use]
    pub fn all_diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Return diagnostics belonging to a specific file.
    #[must_use]
    pub fn diagnostics(&self, file: FileId) -> Vec<&Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.span.file == file)
            .collect()
    }

    /// Return global diagnostics not tied to a specific source file (`Span::SYNTHETIC`).
    #[must_use]
    pub fn global_diagnostics(&self) -> Vec<&Diagnostic> {
        self.diagnostics
            .iter()
            .filter(|d| d.span.file.is_synthetic())
            .collect()
    }

    /// Return LSP quick-fix [`CodeAction`]s for diagnostics overlapping `offset` in `file`.
    #[must_use]
    pub fn code_actions_at(&self, file: FileId, offset: TextSize) -> Vec<CodeAction> {
        self.code_actions_in_range(file, TextRange::new(offset, offset))
    }

    /// Return LSP quick-fix [`CodeAction`]s (both compiler-attached multi-edit [`crate::Suggestion`]s
    /// and lazy generative IntelliJ/Eclipse-style quick fixes) for diagnostics overlapping `range` in `file`.
    #[must_use]
    pub fn code_actions_in_range(&self, file: FileId, range: TextRange) -> Vec<CodeAction> {
        let mut actions = Vec::new();
        let mut seen: AHashSet<(String, Span)> = AHashSet::new();
        for diag in &self.diagnostics {
            if diag.span.file != file {
                continue;
            }
            if !(diag.span.range.start <= range.end && range.start <= diag.span.range.end) {
                continue;
            }
            for sugg in &diag.suggestions {
                let edits: Vec<TextEdit> = sugg
                    .all_edits()
                    .filter(|e| !e.span.file.is_synthetic())
                    .map(|e| TextEdit {
                        span: e.span,
                        new_text: e.replacement,
                    })
                    .collect();
                if edits.is_empty() {
                    continue;
                }
                if seen.insert((sugg.message.clone(), diag.span)) {
                    actions.push(CodeAction {
                        title: sugg.message.clone(),
                        diagnostic_code: diag.code,
                        diagnostic_span: diag.span,
                        applicability: sugg.applicability,
                        edits,
                    });
                }
            }
            for action in self.generative_code_actions_for_diag(file, diag) {
                if seen.insert((action.title.clone(), diag.span)) {
                    actions.push(action);
                }
            }
        }
        actions
    }

    /// Lazily construct heavier IntelliJ/Eclipse-style generative quick fixes (create local variable,
    /// field, parameter, method, or class; change method return type; copy into effectively-final
    /// local) on demand from structured [`crate::DiagnosticDetail`], incurring zero batch compile cost.
    #[expect(
        clippy::too_many_lines,
        reason = "Handles all generative quick-fix patterns cleanly in one place"
    )]
    fn generative_code_actions_for_diag(&self, file: FileId, diag: &Diagnostic) -> Vec<CodeAction> {
        use crate::diagnostic::DiagnosticDetail;

        let Some(detail) = &diag.detail else {
            return Vec::new();
        };
        let Some(unit) = self.unit(file) else {
            return Vec::new();
        };
        let sf_text = self.file(file).map_or("", |f| f.text.as_str());
        let mut out = Vec::new();

        match detail {
            DiagnosticDetail::UnresolvedVariable {
                name,
                expected_type,
                owner: None,
            } if !name.is_empty()
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_lowercase() || c == '_') =>
            {
                let ty = sanitize_generated_type(expected_type.as_deref().unwrap_or("Object"));
                let default_val = default_value_for_type(&ty);
                if let Some(ctx) =
                    find_enclosing_member_context(unit, sf_text, diag.span.range.start)
                {
                    if let Some(stmt_span) = ctx.stmt_span
                        && (!ctx.in_explicit_ctor_call
                            || self.source_version.supports_flexible_constructors())
                    {
                        out.push(CodeAction {
                            title: format!("Create local variable `{name}`"),
                            diagnostic_code: diag.code,
                            diagnostic_span: diag.span,
                            applicability: Applicability::HasPlaceholders,
                            edits: vec![TextEdit {
                                span: Span::new(
                                    file,
                                    TextRange::new(stmt_span.start, stmt_span.start),
                                ),
                                new_text: format!("{ty} {name} = {default_val};\n        "),
                            }],
                        });
                    }
                    let can_add_field = match ctx.container_kind {
                        ContainerKind::Interface | ContainerKind::Annotation => false,
                        ContainerKind::Record => ctx.is_static,
                        ContainerKind::Class
                        | ContainerKind::Enum
                        | ContainerKind::CompactSourceFile => true,
                    };
                    if can_add_field && let Some(class_insert) = ctx.class_body_end {
                        let static_kw = if ctx.is_static { "static " } else { "" };
                        let new_text = if ctx.container_kind == ContainerKind::CompactSourceFile {
                            format!("\nprivate {static_kw}{ty} {name};\n")
                        } else {
                            format!("    private {static_kw}{ty} {name};\n")
                        };
                        out.push(CodeAction {
                            title: format!("Create field `{name}`"),
                            diagnostic_code: diag.code,
                            diagnostic_span: diag.span,
                            applicability: Applicability::HasPlaceholders,
                            edits: vec![TextEdit {
                                span: Span::new(file, TextRange::new(class_insert, class_insert)),
                                new_text,
                            }],
                        });
                    }
                    if let Some(param_insert) = ctx.param_insert {
                        let (offset, new_text) = match param_insert {
                            ParamInsert::Empty(off) => (off, format!("{ty} {name}")),
                            ParamInsert::Append(off) => (off, format!(", {ty} {name}")),
                            ParamInsert::BeforeVarargs(off) => (off, format!("{ty} {name}, ")),
                        };
                        out.push(CodeAction {
                            title: format!("Add parameter `{ty} {name}`"),
                            diagnostic_code: diag.code,
                            diagnostic_span: diag.span,
                            applicability: Applicability::HasPlaceholders,
                            edits: vec![TextEdit {
                                span: Span::new(file, TextRange::new(offset, offset)),
                                new_text,
                            }],
                        });
                    }
                }
            }
            DiagnosticDetail::UnresolvedMethod {
                name,
                arg_types,
                receiver_type: None,
                expected_return,
            } if !name.is_empty() => {
                if let Some(ctx) =
                    find_enclosing_member_context(unit, sf_text, diag.span.range.start)
                    && let Some(class_insert) = ctx.class_body_end
                {
                    let (vis_kw, static_kw) = if ctx.container_kind == ContainerKind::Interface
                        && !self.source_version.supports_modules()
                    {
                        if ctx.is_static {
                            ("static ", "")
                        } else {
                            ("default ", "")
                        }
                    } else {
                        ("private ", if ctx.is_static { "static " } else { "" })
                    };
                    let ret = expected_return
                        .as_deref()
                        .map_or_else(|| "void".to_string(), sanitize_generated_type);
                    let params: String = arg_types
                        .iter()
                        .enumerate()
                        .map(|(i, t)| format!("{} arg{i}", sanitize_generated_type(t)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let indent = if ctx.container_kind == ContainerKind::CompactSourceFile {
                        ""
                    } else {
                        "    "
                    };
                    let body = if ret == "void" {
                        format!("\n{indent}}}")
                    } else {
                        format!(
                            "\n{indent}    throw new UnsupportedOperationException();\n{indent}}}"
                        )
                    };
                    out.push(CodeAction {
                        title: format!("Create method `{name}({params})`"),
                        diagnostic_code: diag.code,
                        diagnostic_span: diag.span,
                        applicability: Applicability::HasPlaceholders,
                        edits: vec![TextEdit {
                            span: Span::new(file, TextRange::new(class_insert, class_insert)),
                            new_text: format!(
                                "\n{indent}{vis_kw}{static_kw}{ret} {name}({params}) {{{body}\n"
                            ),
                        }],
                    });
                }
            }
            DiagnosticDetail::UnresolvedType {
                name,
                qualifier: None,
            } if !matches!(unit.kind, CompilationUnitKind::CompactSourceFile(_))
                && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
            {
                let insert_pos = unit.span.range.end;
                let is_annotation =
                    sf_text.as_bytes().get(diag.span.range.start as usize) == Some(&b'@');
                let (title, decl_kw) = if is_annotation {
                    (format!("Create annotation `{name}`"), "@interface")
                } else {
                    (format!("Create class `{name}`"), "class")
                };
                out.push(CodeAction {
                    title,
                    diagnostic_code: diag.code,
                    diagnostic_span: diag.span,
                    applicability: Applicability::HasPlaceholders,
                    edits: vec![TextEdit {
                        span: Span::new(file, TextRange::new(insert_pos, insert_pos)),
                        new_text: format!("\n{decl_kw} {name} {{\n}}\n"),
                    }],
                });
            }
            DiagnosticDetail::IncompatibleTypes {
                found, expr_span, ..
            } if found != "void"
                && !found.starts_with('<')
                && !found.contains("<error>")
                && !found.contains("capture#")
                && !found.contains(" & ") =>
            {
                if let Some(ctx) =
                    find_enclosing_member_context(unit, sf_text, expr_span.range.start)
                    && ctx.in_return_stmt
                    && let Some(ret_span) = ctx.return_type_span
                    && !ret_span.file.is_synthetic()
                {
                    let short_found = shorten_java_lang(found);
                    out.push(CodeAction {
                        title: format!("Change method return type to `{short_found}`"),
                        diagnostic_code: diag.code,
                        diagnostic_span: diag.span,
                        applicability: Applicability::MaybeIncorrect,
                        edits: vec![TextEdit {
                            span: ret_span,
                            new_text: short_found,
                        }],
                    });
                }
            }
            DiagnosticDetail::NotEffectivelyFinal { var_name, .. } => {
                if let Some(ctx) =
                    find_enclosing_member_context(unit, sf_text, diag.span.range.start)
                    && let Some(stmt_span) = ctx.stmt_span
                {
                    let copy_name = format!("final{var_name}");
                    let decl_ty = if self.source_version.supports_var() {
                        "var".to_string()
                    } else {
                        self.type_at(file, diag.span.range.start).map_or_else(
                            || "Object".to_string(),
                            |t| sanitize_generated_type(&t.to_string()),
                        )
                    };
                    let mut use_spans: Vec<Span> = self
                        .diagnostics
                        .iter()
                        .filter(|d| {
                            d.span.file == file
                                && d.span.range.start >= stmt_span.start
                                && d.span.range.end <= stmt_span.end
                                && matches!(
                                    &d.detail,
                                    Some(DiagnosticDetail::NotEffectivelyFinal { var_name: v, .. })
                                        if v == var_name
                                )
                        })
                        .map(|d| d.span)
                        .collect();
                    if !use_spans.contains(&diag.span) {
                        use_spans.push(diag.span);
                    }
                    use_spans.sort_by_key(|s| (s.range.start, s.range.end));
                    use_spans.dedup();
                    let mut edits = Vec::with_capacity(1 + use_spans.len());
                    edits.push(TextEdit {
                        span: Span::new(file, TextRange::new(stmt_span.start, stmt_span.start)),
                        new_text: format!("{decl_ty} {copy_name} = {var_name};\n        "),
                    });
                    for sp in use_spans {
                        edits.push(TextEdit {
                            span: sp,
                            new_text: copy_name.clone(),
                        });
                    }
                    out.push(CodeAction {
                        title: format!(
                            "Copy `{var_name}` into effectively-final variable `{copy_name}`"
                        ),
                        diagnostic_code: diag.code,
                        diagnostic_span: diag.span,
                        applicability: Applicability::MaybeIncorrect,
                        edits,
                    });
                }
            }
            _ => {}
        }

        out
    }

    /// Return the resolved [`Type`] of the smallest expression at `offset` in `file`.
    #[must_use]
    pub fn type_at(&self, file: FileId, offset: TextSize) -> Option<Type> {
        let idx = self.index_of(file)?;
        let sema = self.unit_semas.get(idx)?;
        let expr = self.innermost_expr_at(idx, offset)?;
        let ty = sema.get_type(expr.id);
        (!ty.is_error()).then(|| ty.clone())
    }

    /// Resolve go-to-definition target [`Span`] at `offset` in `file`.
    #[must_use]
    pub fn definition_at(&self, file: FileId, offset: TextSize) -> Option<Span> {
        let idx = self.index_of(file)?;
        let sema = self.unit_semas.get(idx)?;
        let symbols = self.symbols.for_file(file);
        if let Some(span) = sema
            .local_decl_types
            .keys()
            .copied()
            .find(|span| span.file == file && span.range.contains(offset))
        {
            return Some(span);
        }
        if let Some(class_indices) = self.file_index.classes_by_file.get(&file) {
            for &cls_idx in class_indices {
                let Some(cls) = symbols.class_arena.get(cls_idx) else {
                    continue;
                };
                // Anonymous classes have no identifier, and JEP 512 compact source files have an
                // implicit class whose `name_span` spans the entire compilation unit.
                if !cls.simple_name.is_empty()
                    && !cls.is_compact_source
                    && cls.name_span.range.contains(offset)
                {
                    return Some(cls.name_span);
                }
                for f in &cls.fields {
                    if f.span.file == file && f.span.range.contains(offset) {
                        return Some(f.span);
                    }
                }
                for m in &cls.methods {
                    if m.span != cls.name_span
                        && m.span.file == file
                        && m.span.range.contains(offset)
                    {
                        return Some(m.span);
                    }
                }
            }
        }
        if let Some(uses) = self.file_index.header_type_uses_by_file.get(&file)
            && let Some(decl) = lookup_sorted_type_use(uses, offset)
        {
            return Some(decl);
        }
        if let Some(decl) = lookup_sorted_span_use(&sema.type_uses, offset) {
            return Some(decl);
        }
        let expr = self.innermost_expr_at(idx, offset)?;
        match sema.get_resolution(expr.id)? {
            Resolution::Local { decl_span, .. } | Resolution::Field { decl_span, .. } => {
                (!decl_span.file.is_synthetic()).then_some(*decl_span)
            }
            Resolution::Method(m) => (!m.decl_span.file.is_synthetic()).then_some(m.decl_span),
            Resolution::Type(internal) => {
                let cls = symbols.get_class_sym(*internal)?;
                (!cls.name_span.file.is_synthetic()).then_some(cls.name_span)
            }
            Resolution::Package(_) | Resolution::ArrayLength => None,
        }
    }

    /// Return hover information (type, signature, symbol kind) at `offset` in `file`.
    #[must_use]
    pub fn hover_at(&self, file: FileId, offset: TextSize) -> Option<HoverInfo> {
        let idx = self.index_of(file)?;
        let sema = self.unit_semas.get(idx)?;
        let expr = self.innermost_expr_at(idx, offset)?;
        let ty = sema.get_type(expr.id);
        let label = match sema.get_resolution(expr.id) {
            Some(Resolution::Method(m)) => {
                let ps = m
                    .param_types
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(
                    "{} {}.{}({ps})",
                    m.return_type,
                    m.owner.replace('/', "."),
                    m.name
                )
            }
            Some(Resolution::Field {
                owner, name, ty, ..
            }) => {
                format!("{ty} {}.{}", owner.replace('/', "."), name)
            }
            Some(Resolution::Local { name, ty, .. }) => format!("{ty} {name}"),
            Some(Resolution::Type(internal)) => {
                let kind = self.symbols.for_file(file).get_class_sym(*internal).map_or(
                    "class",
                    |c| match c.kind {
                        ClassKind::Class => "class",
                        ClassKind::Interface => "interface",
                        ClassKind::Enum => "enum",
                        ClassKind::Annotation => "@interface",
                        ClassKind::Record => "record",
                    },
                );
                format!("{kind} {}", internal.replace('/', "."))
            }
            _ => {
                if ty.is_error() {
                    return None;
                }
                ty.to_string()
            }
        };
        Some(HoverInfo {
            range: expr.span.range,
            label,
            detail: None,
        })
    }

    /// Return completion candidates at `offset` in `file` (member completions after `.`, or in-scope types & keywords).
    #[must_use]
    pub fn completions_at(&self, file: FileId, offset: TextSize) -> Vec<CompletionItem> {
        let mut items = Vec::new();
        let Some(idx) = self.index_of(file) else {
            return items;
        };
        let (Some(sf), Some(unit), Some(sema)) = (
            self.files.get(idx),
            self.units.get(idx),
            self.unit_semas.get(idx),
        ) else {
            return items;
        };
        let symbols = self.symbols.for_file(file);

        // Check if cursor is immediately after a `.` or a partial identifier following `.`.
        let prefix_text = sf
            .text
            .get(..(offset as usize).min(sf.text.len()))
            .unwrap_or("");
        let without_ident =
            prefix_text.trim_end_matches(|c: char| c.is_alphanumeric() || c == '_' || c == '$');
        let trimmed = without_ident.trim_end();
        if let Some(before_dot) = trimmed.strip_suffix('.') {
            let probe_offset =
                u32::try_from(before_dot.trim_end().len().saturating_sub(1)).unwrap_or(0);
            if let Some(recv_expr) = self.innermost_expr_at(idx, probe_offset) {
                let recv_ty = sema.get_type(recv_expr.id);
                let is_static_only =
                    matches!(sema.get_resolution(recv_expr.id), Some(Resolution::Type(_)));
                if let Type::Class(ct) = recv_ty {
                    let caller =
                        find_enclosing_class_in_unit(unit, probe_offset).unwrap_or_default();
                    return member_completions(
                        symbols,
                        ct,
                        &caller,
                        is_static_only,
                        matches!(recv_expr.kind, ExprKind::Super(_)),
                    );
                }
                if matches!(recv_ty, Type::Array(_)) {
                    return vec![CompletionItem {
                        label: "length".to_string(),
                        kind: CompletionKind::Field,
                        detail: Some("int".to_string()),
                    }];
                }
            }
        }

        // Default: workspace source classes + common keywords
        for cls in self.symbols.source_classes_iter() {
            items.push(CompletionItem {
                label: cls.simple_name.as_str().to_string(),
                kind: CompletionKind::Class,
                detail: Some(cls.internal_name.replace('/', ".")),
            });
        }
        for kw in [
            "public",
            "private",
            "protected",
            "class",
            "interface",
            "record",
            "enum",
            "static",
            "final",
            "void",
            "return",
            "if",
            "else",
            "for",
            "while",
            "switch",
            "case",
            "new",
            "var",
            "try",
            "catch",
            "finally",
            "throw",
            "import",
            "package",
        ] {
            items.push(CompletionItem {
                label: kw.to_string(),
                kind: CompletionKind::Keyword,
                detail: None,
            });
        }
        items
    }

    /// Find all reference spans across the workspace pointing to the symbol at `(file, offset)`.
    #[must_use]
    pub fn references(&self, file: FileId, offset: TextSize) -> Vec<Span> {
        let Some(target_span) = self.definition_at(file, offset) else {
            return Vec::new();
        };
        let mut refs = vec![target_span];
        // Local variables / parameters can only be referenced inside their declaring file.
        if let Some(target_idx) = self.index_of(target_span.file)
            && let Some(target_sema) = self.unit_semas.get(target_idx)
            && target_sema.local_decl_types.contains_key(&target_span)
        {
            if let Some(unit) = self.units.get(target_idx) {
                collect_matching_refs(
                    unit,
                    target_sema,
                    self.symbols.for_file(unit.file_id),
                    target_span,
                    &mut refs,
                );
            }
            refs.sort();
            refs.dedup();
            return refs;
        }
        if let Some(uses) = self.symbols.type_uses.as_ref() {
            refs.extend(
                uses.iter()
                    .filter_map(|entry| (*entry.value() == target_span).then_some(*entry.key())),
            );
        }
        for (unit, sema) in self.units.iter().zip(self.unit_semas.iter()) {
            for &(use_span, decl_span) in &sema.type_uses {
                if decl_span == target_span {
                    refs.push(use_span);
                }
            }
            collect_matching_refs(
                unit,
                sema,
                self.symbols.for_file(unit.file_id),
                target_span,
                &mut refs,
            );
        }
        refs.sort();
        refs.dedup();
        refs
    }

    /// Return hierarchical outline symbols for `file`.
    #[must_use]
    pub fn document_symbols(&self, file: FileId) -> Vec<DocumentSymbol> {
        let Some(idx) = self.index_of(file) else {
            return Vec::new();
        };
        let Some(unit) = self.units.get(idx) else {
            return Vec::new();
        };
        match &unit.kind {
            CompilationUnitKind::Ordinary(types) => {
                types.iter().filter_map(type_to_doc_symbol).collect()
            }
            CompilationUnitKind::CompactSourceFile(members) => {
                members.iter().filter_map(member_to_doc_symbol).collect()
            }
            CompilationUnitKind::Modular(_) => Vec::new(),
        }
    }

    /// Return sorted semantic tokens for `file` (keywords, comments, literals, resolved types/methods/fields/locals).
    #[must_use]
    pub fn semantic_tokens(&self, file: FileId) -> Vec<SemanticToken> {
        let Some(idx) = self.index_of(file) else {
            return Vec::new();
        };
        let Some(stream) = self.tokens.get(idx) else {
            return Vec::new();
        };
        let Some(unit) = self.units.get(idx) else {
            return Vec::new();
        };
        let Some(sema) = self.unit_semas.get(idx) else {
            return Vec::new();
        };

        let mut decl_kinds = AHashMap::new();
        collect_unit_semantic_kinds(unit, &mut decl_kinds);
        // Index the identifier itself, not the whole expression (e.g. a.b.c()).
        walk_unit_exprs(unit, &mut |expr| {
            let name = match &expr.kind {
                ExprKind::Ident(name) | ExprKind::FieldAccess { name, .. } => name,
                ExprKind::MethodCall(id) => &unit.arena.method_call(*id).name,
                ExprKind::MethodRef(mr) if sema.method_ref_targets.contains_key(&expr.id) => {
                    decl_kinds.insert(mr.name.span.range, SemanticTokenKind::Method);
                    return;
                }
                ExprKind::NewClass(nc) => {
                    if let TypeRef::Named { segments, .. } = &nc.ty
                        && let Some(seg) = segments.last()
                    {
                        decl_kinds
                            .entry(seg.name.span.range)
                            .or_insert(SemanticTokenKind::Type);
                    }
                    return;
                }
                _ => return,
            };
            let kind = match sema.get_resolution(expr.id) {
                Some(Resolution::Type(_)) => SemanticTokenKind::Type,
                Some(Resolution::Method(_)) => SemanticTokenKind::Method,
                Some(Resolution::Field { .. } | Resolution::ArrayLength) => {
                    SemanticTokenKind::Property
                }
                Some(Resolution::Local { .. }) => SemanticTokenKind::Variable,
                _ => return,
            };
            decl_kinds.entry(name.span.range).or_insert(kind);
        });

        let mut out = Vec::with_capacity(stream.tokens.len() + stream.trivia.len());
        for triv in &stream.trivia {
            if matches!(
                triv.kind,
                TriviaKind::LineComment | TriviaKind::BlockComment | TriviaKind::DocComment
            ) {
                out.push(SemanticToken {
                    range: triv.range,
                    kind: SemanticTokenKind::Comment,
                });
            }
        }
        for tok in &stream.tokens {
            let kind = match tok.kind {
                k if k.is_keyword() => Some(SemanticTokenKind::Keyword),
                TokenKind::StringLiteral | TokenKind::TextBlock | TokenKind::CharLiteral => {
                    Some(SemanticTokenKind::String)
                }
                TokenKind::IntLiteral | TokenKind::FloatLiteral => Some(SemanticTokenKind::Number),
                TokenKind::Ident => decl_kinds.get(&tok.range).copied(),
                _ => None,
            };
            if let Some(k) = kind {
                out.push(SemanticToken {
                    range: tok.range,
                    kind: k,
                });
            }
        }
        out.sort_by_key(|t| t.range.start);
        out
    }
}

fn member_completions(
    symbols: &SymbolTable,
    receiver: &crate::types::ClassType,
    caller: &str,
    static_only: bool,
    super_access: bool,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let mut pending = vec![receiver.internal_name];
    let mut visited = AHashSet::new();
    let mut fields = AHashSet::new();
    let mut methods = AHashSet::new();
    // Discover names once and let the ordinary resolver handle hiding, overrides
    // and type substitutions from the original receiver.
    while let Some(owner) = pending.pop() {
        if !visited.insert(owner) {
            continue;
        }
        let Some(cls) = symbols.get_class_sym(owner) else {
            continue;
        };
        pending.extend(cls.interfaces.iter().map(Type::internal_symbol));
        pending.extend(cls.super_class.iter().map(Type::internal_symbol));
        for field in &cls.fields {
            if fields.insert(field.name)
                && let Some((f, ty)) =
                    symbols.lookup_field_accessible_ex(receiver, &field.name, caller, super_access)
                && (!static_only || f.is_static())
            {
                items.push(CompletionItem {
                    label: f.name.to_string(),
                    kind: CompletionKind::Field,
                    detail: Some(ty.to_string()),
                });
            }
        }
        for method in &cls.methods {
            if method.is_constructor()
                || method.is_bridge_or_synthetic()
                || !methods.insert(method.name)
            {
                continue;
            }
            for candidate in symbols.collect_methods(receiver, &method.name) {
                let m = &candidate.symbol;
                if (static_only && !m.is_static())
                    || (m.is_private() && m.owner != receiver.internal_name)
                    || !symbols.is_member_accessible_for_owner(
                        caller,
                        &m.owner,
                        m.access_flags,
                        super_access,
                        m.is_static(),
                        receiver.internal_name,
                    )
                {
                    continue;
                }
                let ps = candidate
                    .subst_params
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                items.push(CompletionItem {
                    label: m.name.to_string(),
                    kind: CompletionKind::Method,
                    detail: Some(format!("({ps}) -> {}", candidate.subst_return)),
                });
            }
        }
    }
    items
}

fn collect_unit_semantic_kinds(
    unit: &CompilationUnit,
    out: &mut AHashMap<TextRange, SemanticTokenKind>,
) {
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            for t in types {
                collect_type_decl_semantic_kinds(t, out);
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            for m in members {
                collect_member_semantic_kinds(m, out);
            }
        }
        CompilationUnitKind::Modular(_) => {}
    }
}

fn collect_type_ref_semantic_kinds(tr: &TypeRef, out: &mut AHashMap<TextRange, SemanticTokenKind>) {
    match tr {
        TypeRef::Named { segments, .. } => {
            if let Some(last) = segments.last() {
                out.insert(last.name.span.range, SemanticTokenKind::Type);
            }
            for seg in segments {
                if let Some(args) = &seg.type_args {
                    for arg in args {
                        collect_type_ref_semantic_kinds(arg, out);
                    }
                }
            }
        }
        TypeRef::Array { element, .. } => {
            collect_type_ref_semantic_kinds(element, out);
        }
        TypeRef::Intersection(bounds, _) | TypeRef::Union(bounds, _) => {
            for b in bounds {
                collect_type_ref_semantic_kinds(b, out);
            }
        }
        TypeRef::Wildcard { bound, .. } => {
            if let Some(WildcardBound::Extends(b) | WildcardBound::Super(b)) = bound {
                collect_type_ref_semantic_kinds(b, out);
            }
        }
        TypeRef::Primitive { .. } | TypeRef::Void(_) | TypeRef::Var(_) | TypeRef::Error(_) => {}
    }
}

fn collect_type_decl_semantic_kinds(
    decl: &TypeDecl,
    out: &mut AHashMap<TextRange, SemanticTokenKind>,
) {
    match decl {
        TypeDecl::Class(d) => {
            out.insert(d.name.span.range, SemanticTokenKind::Type);
            if let Some(ext) = &d.extends {
                collect_type_ref_semantic_kinds(ext, out);
            }
            for imp in &d.implements {
                collect_type_ref_semantic_kinds(imp, out);
            }
            for m in &d.members {
                collect_member_semantic_kinds(m, out);
            }
        }
        TypeDecl::Interface(d) => {
            out.insert(d.name.span.range, SemanticTokenKind::Type);
            for ext in &d.extends {
                collect_type_ref_semantic_kinds(ext, out);
            }
            for m in &d.members {
                collect_member_semantic_kinds(m, out);
            }
        }
        TypeDecl::Enum(d) => {
            out.insert(d.name.span.range, SemanticTokenKind::Type);
            for c in &d.constants {
                out.insert(c.name.span.range, SemanticTokenKind::Property);
            }
            for m in &d.members {
                collect_member_semantic_kinds(m, out);
            }
        }
        TypeDecl::Annotation(d) => {
            out.insert(d.name.span.range, SemanticTokenKind::Type);
            for m in &d.members {
                collect_member_semantic_kinds(m, out);
            }
        }
        TypeDecl::Record(d) => {
            out.insert(d.name.span.range, SemanticTokenKind::Type);
            for comp in &d.components {
                collect_type_ref_semantic_kinds(&comp.ty, out);
                out.insert(comp.name.span.range, SemanticTokenKind::Property);
            }
            for m in &d.members {
                collect_member_semantic_kinds(m, out);
            }
        }
        TypeDecl::Error(_) => {}
    }
}

fn collect_member_semantic_kinds(
    member: &MemberDecl,
    out: &mut AHashMap<TextRange, SemanticTokenKind>,
) {
    match member {
        MemberDecl::Field(f) => {
            collect_type_ref_semantic_kinds(&f.ty, out);
            for d in &f.declarators {
                out.insert(d.name.span.range, SemanticTokenKind::Property);
            }
        }
        MemberDecl::Method(m) => {
            collect_type_ref_semantic_kinds(&m.return_type, out);
            out.insert(m.name.span.range, SemanticTokenKind::Method);
            for p in &m.params {
                collect_type_ref_semantic_kinds(&p.ty, out);
                out.insert(p.name.span.range, SemanticTokenKind::Variable);
            }
        }
        MemberDecl::Constructor(c) => {
            out.insert(c.name.span.range, SemanticTokenKind::Method);
            for p in &c.params {
                collect_type_ref_semantic_kinds(&p.ty, out);
                out.insert(p.name.span.range, SemanticTokenKind::Variable);
            }
        }
        MemberDecl::CompactConstructor(c) => {
            out.insert(c.name.span.range, SemanticTokenKind::Method);
        }
        MemberDecl::Type(nested) => collect_type_decl_semantic_kinds(nested, out),
        MemberDecl::Initializer { .. } | MemberDecl::Empty(_) | MemberDecl::Error(_) => {}
    }
}

fn type_to_doc_symbol(decl: &TypeDecl) -> Option<DocumentSymbol> {
    let (name, kind, members, span) = match decl {
        TypeDecl::Class(d) => (&d.name, SymbolKind::Class, d.members.as_slice(), d.span),
        TypeDecl::Interface(d) => (&d.name, SymbolKind::Interface, d.members.as_slice(), d.span),
        TypeDecl::Enum(d) => (&d.name, SymbolKind::Enum, d.members.as_slice(), d.span),
        TypeDecl::Annotation(d) => (&d.name, SymbolKind::Interface, d.members.as_slice(), d.span),
        TypeDecl::Record(d) => (&d.name, SymbolKind::Class, d.members.as_slice(), d.span),
        TypeDecl::Error(_) => return None,
    };
    let children = members.iter().filter_map(member_to_doc_symbol).collect();
    Some(DocumentSymbol {
        name: name.name.as_str().to_string(),
        kind,
        range: span.range,
        selection_range: name.span.range,
        children,
    })
}

fn member_to_doc_symbol(member: &MemberDecl) -> Option<DocumentSymbol> {
    match member {
        MemberDecl::Field(f) => f.declarators.first().map(|d| DocumentSymbol {
            name: d.name.name.as_str().to_string(),
            kind: SymbolKind::Field,
            range: f.span.range,
            selection_range: d.name.span.range,
            children: Vec::new(),
        }),
        MemberDecl::Method(m) => Some(DocumentSymbol {
            name: m.name.name.as_str().to_string(),
            kind: SymbolKind::Method,
            range: m.span.range,
            selection_range: m.name.span.range,
            children: Vec::new(),
        }),
        MemberDecl::Constructor(c) => Some(DocumentSymbol {
            name: c.name.name.as_str().to_string(),
            kind: SymbolKind::Constructor,
            range: c.span.range,
            selection_range: c.name.span.range,
            children: Vec::new(),
        }),
        MemberDecl::CompactConstructor(cc) => Some(DocumentSymbol {
            name: cc.name.name.as_str().to_string(),
            kind: SymbolKind::Constructor,
            range: cc.span.range,
            selection_range: cc.name.span.range,
            children: Vec::new(),
        }),
        MemberDecl::Type(t) => type_to_doc_symbol(t),
        _ => None,
    }
}

/// Build per-file class and header/import type-use lookup tables once per Phases 1-3 `SymbolTable`.
fn build_workspace_file_index(symbols: &SymbolTable) -> WorkspaceFileIndex {
    let mut classes_by_file: AHashMap<FileId, Vec<usize>> = AHashMap::new();
    if symbols.module_scopes.is_empty() {
        for (idx, cls) in symbols.class_arena.iter().enumerate() {
            classes_by_file.entry(cls.file_id).or_default().push(idx);
        }
    } else {
        for scope in symbols.module_scopes.values() {
            for (idx, cls) in scope.class_arena.iter().enumerate() {
                classes_by_file.entry(cls.file_id).or_default().push(idx);
            }
        }
    }
    let mut header_type_uses_by_file: AHashMap<FileId, Vec<(TextRange, Span)>> = AHashMap::new();
    if let Some(uses) = symbols.type_uses.as_ref() {
        for entry in uses {
            let use_span = *entry.key();
            let decl_span = *entry.value();
            header_type_uses_by_file
                .entry(use_span.file)
                .or_default()
                .push((use_span.range, decl_span));
        }
        for list in header_type_uses_by_file.values_mut() {
            list.sort_unstable_by_key(|(r, _)| r.start);
        }
    }
    WorkspaceFileIndex {
        classes_by_file,
        header_type_uses_by_file,
    }
}

fn lookup_sorted_type_use(uses: &[(TextRange, Span)], offset: TextSize) -> Option<Span> {
    let pos = uses.partition_point(|(r, _)| r.start <= offset);
    for &(range, decl) in uses.get(..pos).unwrap_or(&[]).iter().rev() {
        if range.contains(offset) {
            return Some(decl);
        }
        if range.end <= offset {
            break;
        }
    }
    None
}

fn lookup_sorted_span_use(uses: &[(Span, Span)], offset: TextSize) -> Option<Span> {
    let pos = uses.partition_point(|(u, _)| u.range.start <= offset);
    for &(use_span, decl) in uses.get(..pos).unwrap_or(&[]).iter().rev() {
        if use_span.range.contains(offset) {
            return Some(decl);
        }
        if use_span.range.end <= offset {
            break;
        }
    }
    None
}

/// Find the internal JVM name of the innermost enclosing class declaration covering `offset`
/// directly from the fresh AST (accurate even when a body-only edit shifted a closing brace).
fn find_enclosing_class_in_unit(unit: &CompilationUnit, offset: TextSize) -> Option<String> {
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    let mut best: Option<(TextSize, String)> = None;
    let CompilationUnitKind::Ordinary(types) = &unit.kind else {
        return None;
    };
    for decl in types {
        find_enclosing_class_in_decl(decl, &pkg, None, offset, &mut best);
    }
    best.map(|(_, name)| name)
}

fn find_enclosing_class_in_decl(
    decl: &TypeDecl,
    pkg: &str,
    outer: Option<&str>,
    offset: TextSize,
    best: &mut Option<(TextSize, String)>,
) {
    let range = decl.span().range;
    if !range.contains(offset) {
        return;
    }
    let Some(name_id) = decl.name() else {
        return;
    };
    let internal = if let Some(o) = outer {
        format!("{o}${}", name_id.name)
    } else if pkg.is_empty() {
        name_id.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_id.name)
    };
    let len = range.len();
    if best.as_ref().is_none_or(|(b_len, _)| len <= *b_len) {
        *best = Some((len, internal.clone()));
    }
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return,
    };
    for m in members {
        if let MemberDecl::Type(nested) = m {
            find_enclosing_class_in_decl(nested, pkg, Some(&internal), offset, best);
        }
    }
}

/// Compute the transitive set of `FileId`s whose Phase 4-5 analysis may be affected by the diff
/// between `prev_entries` and `current_files`. Returns `None` when a conservative full re-check
/// is required (e.g. `module-info.java`, `package-info.java`, compact source, or syntax error in a
/// header-changed file).
#[expect(
    clippy::too_many_lines,
    reason = "Transitive reverse-dependency BFS across package, wildcard, and explicit type/static imports"
)]
fn compute_dirty_file_set(
    prev_entries: &[CachedFileSnapshot],
    current_files: &[&CachedFile],
    forced_header_dirty: &AHashSet<FileId>,
) -> Option<AHashSet<FileId>> {
    let prev_map: AHashMap<FileId, &CachedFileSnapshot> =
        prev_entries.iter().map(|e| (e.file_id, e)).collect();
    let cur_map: AHashMap<FileId, &CachedFile> =
        current_files.iter().map(|c| (c.file_id, *c)).collect();

    let mut dirty: AHashSet<FileId> = AHashSet::new();
    let mut dirty_types: AHashSet<&str> = AHashSet::new();
    let mut dirty_packages: AHashSet<&str> = AHashSet::new();
    let mut queue: Vec<FileId> = Vec::new();

    // Removed files invalidate anything referencing their old types/package.
    for old in prev_entries {
        if !cur_map.contains_key(&old.file_id) {
            if old.deps.is_special || old.had_parse_errors {
                return None;
            }
            dirty_packages.insert(old.deps.declared_package.as_ref());
            dirty_types.extend(old.deps.declared_types.iter().copied().map(Symbol::as_str));
        }
    }

    // Added or modified files.
    for cur in current_files {
        match prev_map.get(&cur.file_id) {
            None => {
                if cur.deps.is_special || cur.had_parse_errors {
                    return None;
                }
                dirty.insert(cur.file_id);
                queue.push(cur.file_id);
                dirty_packages.insert(cur.deps.declared_package.as_ref());
                dirty_types.extend(cur.deps.declared_types.iter().copied().map(Symbol::as_str));
            }
            Some(old) => {
                let header_changed = old.header_hash != cur.header_hash
                    || forced_header_dirty.contains(&cur.file_id);
                if header_changed {
                    if old.deps.is_special
                        || cur.deps.is_special
                        || old.had_parse_errors
                        || cur.had_parse_errors
                    {
                        return None;
                    }
                    dirty.insert(cur.file_id);
                    queue.push(cur.file_id);
                    if old.deps.declared_package != cur.deps.declared_package
                        || old.deps.declared_types != cur.deps.declared_types
                    {
                        dirty_packages.insert(old.deps.declared_package.as_ref());
                        dirty_packages.insert(cur.deps.declared_package.as_ref());
                    }
                    dirty_types.extend(old.deps.declared_types.iter().copied().map(Symbol::as_str));
                    dirty_types.extend(cur.deps.declared_types.iter().copied().map(Symbol::as_str));
                } else if old.revision != cur.revision {
                    dirty.insert(cur.file_id);
                }
            }
        }
    }

    if dirty_types.is_empty() && dirty_packages.is_empty() {
        return Some(dirty);
    }

    // Build reverse-dependency index over current files and propagate transitively.
    let mut name_to_files: AHashMap<&str, Vec<FileId>> = AHashMap::new();
    let mut pkg_to_files: AHashMap<&str, Vec<FileId>> = AHashMap::new();
    let mut module_importers: Vec<FileId> = Vec::new();
    for cur in current_files {
        pkg_to_files
            .entry(cur.deps.declared_package.as_ref())
            .or_default()
            .push(cur.file_id);
        for wp in cur.deps.wildcard_packages.iter() {
            pkg_to_files
                .entry(wp.as_ref())
                .or_default()
                .push(cur.file_id);
        }
        if cur.deps.has_module_import {
            module_importers.push(cur.file_id);
        }
        if !dirty_packages.is_empty() && matches!(cur.unit.kind, CompilationUnitKind::Modular(_)) {
            // exports, opens and split-package checks depend on package membership.
            dirty.insert(cur.file_id);
        }
        for name in cur.deps.referenced_names.iter() {
            name_to_files
                .entry(name.as_ref())
                .or_default()
                .push(cur.file_id);
        }
        if let Some(old) = prev_map.get(&cur.file_id) {
            for &sym in &old.binary_type_names {
                name_to_files
                    .entry(sym.as_str())
                    .or_default()
                    .push(cur.file_id);
            }
        }
    }

    // Body-only edits need analysis, but have not yet propagated any header changes.
    let mut queued: AHashSet<FileId> = queue.iter().copied().collect();
    let mut enqueue_dep = |fid: FileId, dirty: &mut AHashSet<FileId>, queue: &mut Vec<FileId>| {
        dirty.insert(fid);
        if queued.insert(fid) {
            queue.push(fid);
        }
    };

    for &fid in &module_importers {
        enqueue_dep(fid, &mut dirty, &mut queue);
    }
    for &pkg in &dirty_packages {
        if let Some(fids) = pkg_to_files.get(pkg) {
            for &fid in fids {
                enqueue_dep(fid, &mut dirty, &mut queue);
            }
        }
    }
    for &ty in &dirty_types {
        if let Some(fids) = name_to_files.get(ty) {
            for &fid in fids {
                enqueue_dep(fid, &mut dirty, &mut queue);
            }
        }
    }

    while let Some(fid) = queue.pop() {
        let Some(cur) = cur_map.get(&fid) else {
            continue;
        };
        for &ty in cur.deps.declared_types.iter() {
            if dirty_types.insert(ty.as_str())
                && let Some(fids) = name_to_files.get(ty.as_str())
            {
                for &dep_fid in fids {
                    enqueue_dep(dep_fid, &mut dirty, &mut queue);
                }
            }
        }
    }

    Some(dirty)
}

/// Extract declared package, declared type names, wildcard packages, and referenced identifiers
/// from a freshly parsed file for reverse-dependency invalidation.
///
/// Uses owned string slices rather than [`Symbol::intern`] so transient or half-typed LSP tokens
/// are reclaimed when the file is re-edited.
fn extract_file_deps(unit: &CompilationUnit, tokens: &TokenStream, text: &str) -> FileDeps {
    let declared_package: Arc<str> = unit
        .package
        .as_ref()
        .map_or_else(|| Arc::from(""), |p| Arc::from(p.name.to_internal()));
    let mut declared_types: Vec<Symbol> = Vec::new();
    let is_special = match &unit.kind {
        CompilationUnitKind::Modular(_) | CompilationUnitKind::CompactSourceFile(_) => true,
        CompilationUnitKind::Ordinary(types) => {
            for t in types {
                collect_declared_type_names(t, &mut declared_types);
            }
            // `package-info.java` has a package declaration and zero type declarations.
            types.is_empty() && unit.package.is_some()
        }
    };
    let mut wildcard_packages: Vec<Box<str>> = Vec::new();
    let mut has_module_import = false;
    for imp in &unit.imports {
        match imp.kind {
            ImportKind::TypeOnDemand => {
                wildcard_packages.push(imp.name.to_internal().into_boxed_str());
            }
            ImportKind::Module => has_module_import = true,
            _ => {}
        }
    }
    let mut ref_set: AHashSet<&str> = AHashSet::new();
    for (index, tok) in tokens.tokens.iter().enumerate() {
        if tok.kind == TokenKind::Ident {
            let ident = tokens.text_at(index, text);
            if !ident.is_empty() {
                ref_set.insert(ident);
            }
        }
    }
    let referenced_names: Vec<Box<str>> = ref_set.into_iter().map(Box::from).collect();
    FileDeps {
        declared_package,
        declared_types: Arc::from(declared_types),
        wildcard_packages: Arc::from(wildcard_packages),
        referenced_names: Arc::from(referenced_names),
        has_module_import,
        is_special,
    }
}

// A binary member can expose a source type that never appears in the client's tokens.
// Cache these edges with the checked body, including when a body-only edit replaces it.
fn binary_type_names(sema: &UnitSema, symbols: &SymbolTable) -> Vec<Symbol> {
    let mut names = AHashSet::new();
    sema.binary_signature_types(symbols.for_file(sema.file_id), &mut names);
    let mut result = Vec::with_capacity(names.len());
    for name in names {
        let simple = name.rsplit('/').next().unwrap_or(&name);
        result.push(Symbol::intern(simple));
        if let Some((outer, _)) = simple.split_once('$') {
            result.push(Symbol::intern(outer));
        }
    }
    result
}

fn collect_declared_type_names(decl: &TypeDecl, out: &mut Vec<Symbol>) {
    if let Some(id) = decl.name() {
        out.push(id.name);
    }
    let members = match decl {
        TypeDecl::Class(d) => d.members.as_slice(),
        TypeDecl::Interface(d) => d.members.as_slice(),
        TypeDecl::Enum(d) => d.members.as_slice(),
        TypeDecl::Annotation(d) => d.members.as_slice(),
        TypeDecl::Record(d) => d.members.as_slice(),
        TypeDecl::Error(_) => return,
    };
    for m in members {
        if let MemberDecl::Type(nested) = m {
            collect_declared_type_names(nested, out);
        }
    }
}

/// Compute a structural hash of everything in `unit` inspected by Phases 1-3 (package, imports,
/// type/member signatures & declaration identifier spans, annotations, `final` field initializers,
/// and any local/anonymous class declarations inside bodies), deliberately excluding ordinary
/// method/constructor/initializer body statements and closing braces.
#[expect(
    clippy::too_many_lines,
    reason = "Hashes package, imports, and all type/member header declarations for incremental invalidation"
)]
fn compute_header_hash(unit: &CompilationUnit, text: &str) -> u64 {
    let mut h = ahash::AHasher::default();
    unit.file_id.hash(&mut h);
    if let Some(pkg) = &unit.package {
        1u8.hash(&mut h);
        hash_qname(&pkg.name, &mut h);
        pkg.span.hash(&mut h);
        hash_annotations(&pkg.annotations, &unit.arena, text, &mut h);
    } else {
        0u8.hash(&mut h);
    }
    unit.imports.len().hash(&mut h);
    for imp in &unit.imports {
        imp.kind.hash(&mut h);
        hash_qname(&imp.name, &mut h);
        imp.span.hash(&mut h);
    }
    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => {
            0u8.hash(&mut h);
            types.len().hash(&mut h);
            for t in types {
                hash_type_decl_header(t, &unit.arena, text, &mut h);
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            1u8.hash(&mut h);
            members.len().hash(&mut h);
            for m in members {
                hash_member_header(m, false, &unit.arena, text, &mut h);
            }
        }
        CompilationUnitKind::Modular(mdecl) => {
            2u8.hash(&mut h);
            mdecl.is_open.hash(&mut h);
            hash_qname(&mdecl.name, &mut h);
            mdecl.span.hash(&mut h);
            hash_annotations(&mdecl.annotations, &unit.arena, text, &mut h);
            mdecl.directives.len().hash(&mut h);
            for d in &mdecl.directives {
                match d {
                    ModuleDirective::Requires {
                        is_transitive,
                        is_static,
                        module,
                        span,
                    } => {
                        0u8.hash(&mut h);
                        is_transitive.hash(&mut h);
                        is_static.hash(&mut h);
                        hash_qname(module, &mut h);
                        span.hash(&mut h);
                    }
                    ModuleDirective::Exports { package, to, span } => {
                        1u8.hash(&mut h);
                        hash_qname(package, &mut h);
                        to.len().hash(&mut h);
                        for t in to {
                            hash_qname(t, &mut h);
                        }
                        span.hash(&mut h);
                    }
                    ModuleDirective::Opens { package, to, span } => {
                        2u8.hash(&mut h);
                        hash_qname(package, &mut h);
                        to.len().hash(&mut h);
                        for t in to {
                            hash_qname(t, &mut h);
                        }
                        span.hash(&mut h);
                    }
                    ModuleDirective::Uses { service, span } => {
                        3u8.hash(&mut h);
                        hash_qname(service, &mut h);
                        span.hash(&mut h);
                    }
                    ModuleDirective::Provides {
                        service,
                        with,
                        span,
                    } => {
                        4u8.hash(&mut h);
                        hash_qname(service, &mut h);
                        with.len().hash(&mut h);
                        for w in with {
                            hash_qname(w, &mut h);
                        }
                        span.hash(&mut h);
                    }
                }
            }
        }
    }
    // Phase 2 (`enter_local_and_anon_classes`) discovers local classes and anonymous classes inside
    // method/initializer bodies. Hash any such declarations so adding/editing them invalidates Phases 1-3.
    let mut local_anon_count = 0u32;
    for stmt in &unit.arena.stmts {
        if let Stmt::LocalType(decl) = stmt {
            local_anon_count += 1;
            decl.span().hash(&mut h);
            hash_type_decl_header(decl, &unit.arena, text, &mut h);
        }
    }
    for expr in &unit.arena.exprs {
        if let ExprKind::NewClass(nc) = &expr.kind
            && let Some(members) = &nc.anonymous_body
        {
            local_anon_count += 1;
            // anon_class_names is keyed by expression ID, which can shift even
            // when edits earlier in the body preserve every declaration span.
            expr.id.hash(&mut h);
            expr.span.hash(&mut h);
            nc.qualifier.is_some().hash(&mut h);
            hash_type_ref(&nc.ty, &unit.arena, text, &mut h);
            members.len().hash(&mut h);
            for m in members {
                hash_member_header(m, false, &unit.arena, text, &mut h);
            }
        }
    }
    // Phase 2 folds local/anonymous class field initializers in the enclosing
    // constant scope. A same-width edit to a captured final can change that value.
    if local_anon_count != 0 {
        for stmt in &unit.arena.stmts {
            let var = match stmt {
                Stmt::LocalVar(id, _) => unit.arena.local_var(*id),
                Stmt::For(f) => match &f.init {
                    Some(crate::ast::ForInit::LocalVar(var)) => var,
                    _ => continue,
                },
                _ => continue,
            };
            if var.modifiers.flags.contains(ModifierFlags::FINAL) {
                var.span.hash(&mut h);
                text.get(var.span.range.start as usize..var.span.range.end as usize)
                    .hash(&mut h);
            }
        }
    }
    local_anon_count.hash(&mut h);
    h.finish()
}

fn hash_qname(qn: &crate::ast::QualifiedName, h: &mut ahash::AHasher) {
    qn.parts.len().hash(h);
    for p in &qn.parts {
        p.name.hash(h);
        p.span.hash(h);
    }
}

fn hash_expr_slice(expr_id: ExprId, arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    let span = arena.expr_span(expr_id);
    span.hash(h);
    if let Some(s) = text.get(span.range.start as usize..span.range.end as usize) {
        s.hash(h);
    }
}

fn hash_annotation_value(
    val: &AnnotationValue,
    arena: &AstArena,
    text: &str,
    h: &mut ahash::AHasher,
) {
    match val {
        AnnotationValue::Expr(eid) => {
            0u8.hash(h);
            hash_expr_slice(*eid, arena, text, h);
        }
        AnnotationValue::Annotation(ann) => {
            1u8.hash(h);
            hash_annotation(ann, arena, text, h);
        }
        AnnotationValue::Array(items, span) => {
            2u8.hash(h);
            span.hash(h);
            items.len().hash(h);
            for item in items {
                hash_annotation_value(item, arena, text, h);
            }
        }
    }
}

fn hash_annotation(ann: &Annotation, arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    hash_qname(&ann.name, h);
    ann.span.hash(h);
    ann.args.len().hash(h);
    for arg in &ann.args {
        arg.name.hash(h);
        hash_annotation_value(&arg.value, arena, text, h);
    }
}

fn hash_annotations(anns: &[Annotation], arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    anns.len().hash(h);
    for ann in anns {
        hash_annotation(ann, arena, text, h);
    }
}

fn hash_modifiers(mods: &Modifiers, arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    mods.flags.hash(h);
    hash_annotations(&mods.annotations, arena, text, h);
}

fn hash_type_ref(tr: &TypeRef, arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    match tr {
        TypeRef::Primitive {
            annotations,
            kind,
            span,
        } => {
            0u8.hash(h);
            kind.hash(h);
            span.hash(h);
            hash_annotations(annotations, arena, text, h);
        }
        TypeRef::Void(span) => {
            1u8.hash(h);
            span.hash(h);
        }
        TypeRef::Var(span) => {
            2u8.hash(h);
            span.hash(h);
        }
        TypeRef::Named { segments, span } => {
            3u8.hash(h);
            span.hash(h);
            segments.len().hash(h);
            for seg in segments {
                seg.name.hash(h);
                hash_annotations(&seg.annotations, arena, text, h);
                if let Some(args) = &seg.type_args {
                    1u8.hash(h);
                    args.len().hash(h);
                    for a in args {
                        hash_type_ref(a, arena, text, h);
                    }
                } else {
                    0u8.hash(h);
                }
            }
        }
        TypeRef::Array {
            element,
            annotations,
            span,
        } => {
            4u8.hash(h);
            span.hash(h);
            hash_type_ref(element, arena, text, h);
            hash_annotations(annotations, arena, text, h);
        }
        TypeRef::Wildcard {
            annotations,
            bound,
            span,
        } => {
            5u8.hash(h);
            span.hash(h);
            hash_annotations(annotations, arena, text, h);
            match bound {
                None => 0u8.hash(h),
                Some(WildcardBound::Extends(b)) => {
                    1u8.hash(h);
                    hash_type_ref(b, arena, text, h);
                }
                Some(WildcardBound::Super(b)) => {
                    2u8.hash(h);
                    hash_type_ref(b, arena, text, h);
                }
            }
        }
        TypeRef::Intersection(bounds, span) => {
            6u8.hash(h);
            span.hash(h);
            bounds.len().hash(h);
            for b in bounds {
                hash_type_ref(b, arena, text, h);
            }
        }
        TypeRef::Union(alts, span) => {
            7u8.hash(h);
            span.hash(h);
            alts.len().hash(h);
            for a in alts {
                hash_type_ref(a, arena, text, h);
            }
        }
        TypeRef::Error(span) => {
            8u8.hash(h);
            span.hash(h);
        }
    }
}

fn hash_type_params(tps: &[TypeParam], arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    tps.len().hash(h);
    for tp in tps {
        tp.name.hash(h);
        hash_annotations(&tp.annotations, arena, text, h);
        tp.bounds.len().hash(h);
        for b in &tp.bounds {
            hash_type_ref(b, arena, text, h);
        }
    }
}

fn hash_params(params: &[Param], arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    params.len().hash(h);
    for p in params {
        hash_modifiers(&p.modifiers, arena, text, h);
        hash_type_ref(&p.ty, arena, text, h);
        p.is_varargs.hash(h);
        hash_annotations(&p.varargs_annotations, arena, text, h);
        p.name.hash(h);
        p.extra_dims.hash(h);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Exhaustive TypeDecl header hashing for classes, interfaces, enums, records, and annotations"
)]
fn hash_type_decl_header(decl: &TypeDecl, arena: &AstArena, text: &str, h: &mut ahash::AHasher) {
    match decl {
        TypeDecl::Class(d) => {
            0u8.hash(h);
            hash_modifiers(&d.modifiers, arena, text, h);
            d.name.hash(h);
            hash_type_params(&d.type_params, arena, text, h);
            if let Some(ext) = &d.extends {
                1u8.hash(h);
                hash_type_ref(ext, arena, text, h);
            } else {
                0u8.hash(h);
            }
            d.implements.len().hash(h);
            for imp in &d.implements {
                hash_type_ref(imp, arena, text, h);
            }
            d.permits.len().hash(h);
            for perm in &d.permits {
                hash_type_ref(perm, arena, text, h);
            }
            d.members.len().hash(h);
            for m in &d.members {
                hash_member_header(m, false, arena, text, h);
            }
        }
        TypeDecl::Interface(d) => {
            1u8.hash(h);
            hash_modifiers(&d.modifiers, arena, text, h);
            d.name.hash(h);
            hash_type_params(&d.type_params, arena, text, h);
            d.extends.len().hash(h);
            for ext in &d.extends {
                hash_type_ref(ext, arena, text, h);
            }
            d.permits.len().hash(h);
            for perm in &d.permits {
                hash_type_ref(perm, arena, text, h);
            }
            d.members.len().hash(h);
            for m in &d.members {
                hash_member_header(m, true, arena, text, h);
            }
        }
        TypeDecl::Enum(d) => {
            2u8.hash(h);
            hash_modifiers(&d.modifiers, arena, text, h);
            d.name.hash(h);
            d.implements.len().hash(h);
            for imp in &d.implements {
                hash_type_ref(imp, arena, text, h);
            }
            d.constants.len().hash(h);
            for c in &d.constants {
                hash_annotations(&c.annotations, arena, text, h);
                c.name.hash(h);
                if let Some(body) = &c.body {
                    1u8.hash(h);
                    c.span.hash(h);
                    body.len().hash(h);
                    for m in body {
                        hash_member_header(m, false, arena, text, h);
                    }
                } else {
                    0u8.hash(h);
                }
            }
            d.members.len().hash(h);
            for m in &d.members {
                hash_member_header(m, false, arena, text, h);
            }
        }
        TypeDecl::Annotation(d) => {
            3u8.hash(h);
            hash_modifiers(&d.modifiers, arena, text, h);
            d.name.hash(h);
            d.members.len().hash(h);
            for m in &d.members {
                hash_member_header(m, true, arena, text, h);
            }
        }
        TypeDecl::Record(d) => {
            4u8.hash(h);
            hash_modifiers(&d.modifiers, arena, text, h);
            d.name.hash(h);
            hash_type_params(&d.type_params, arena, text, h);
            d.components.len().hash(h);
            for rc in &d.components {
                hash_annotations(&rc.annotations, arena, text, h);
                hash_type_ref(&rc.ty, arena, text, h);
                rc.is_varargs.hash(h);
                rc.name.hash(h);
            }
            d.implements.len().hash(h);
            for imp in &d.implements {
                hash_type_ref(imp, arena, text, h);
            }
            d.members.len().hash(h);
            for m in &d.members {
                hash_member_header(m, false, arena, text, h);
            }
        }
        TypeDecl::Error(span) => {
            5u8.hash(h);
            span.hash(h);
        }
    }
}

fn hash_member_header(
    member: &MemberDecl,
    interface_member: bool,
    arena: &AstArena,
    text: &str,
    h: &mut ahash::AHasher,
) {
    match member {
        MemberDecl::Field(f) => {
            0u8.hash(h);
            hash_modifiers(&f.modifiers, arena, text, h);
            hash_type_ref(&f.ty, arena, text, h);
            let is_final = interface_member || f.modifiers.flags.contains(ModifierFlags::FINAL);
            f.declarators.len().hash(h);
            for d in &f.declarators {
                d.name.hash(h);
                d.extra_dims.hash(h);
                d.init.is_some().hash(h);
                // Phase 2 evaluates compile-time constant `final` field initializers.
                if is_final && let Some(init) = d.init {
                    hash_expr_slice(init, arena, text, h);
                }
            }
        }
        MemberDecl::Method(m) => {
            1u8.hash(h);
            hash_modifiers(&m.modifiers, arena, text, h);
            hash_type_params(&m.type_params, arena, text, h);
            hash_type_ref(&m.return_type, arena, text, h);
            m.name.hash(h);
            hash_params(&m.params, arena, text, h);
            m.extra_return_dims.hash(h);
            m.throws.len().hash(h);
            for th in &m.throws {
                hash_type_ref(th, arena, text, h);
            }
            m.body.is_some().hash(h);
            if let Some(dv) = &m.default_value {
                1u8.hash(h);
                hash_annotation_value(dv, arena, text, h);
            } else {
                0u8.hash(h);
            }
        }
        MemberDecl::Constructor(c) => {
            2u8.hash(h);
            hash_modifiers(&c.modifiers, arena, text, h);
            hash_type_params(&c.type_params, arena, text, h);
            c.name.hash(h);
            hash_params(&c.params, arena, text, h);
            c.throws.len().hash(h);
            for th in &c.throws {
                hash_type_ref(th, arena, text, h);
            }
        }
        MemberDecl::CompactConstructor(cc) => {
            3u8.hash(h);
            hash_modifiers(&cc.modifiers, arena, text, h);
            cc.name.hash(h);
        }
        MemberDecl::Initializer { is_static, .. } => {
            4u8.hash(h);
            is_static.hash(h);
        }
        MemberDecl::Type(nested) => {
            5u8.hash(h);
            hash_type_decl_header(nested, arena, text, h);
        }
        MemberDecl::Empty(_) => 6u8.hash(h),
        MemberDecl::Error(span) => {
            7u8.hash(h);
            span.hash(h);
        }
    }
}

fn collect_matching_refs(
    unit: &CompilationUnit,
    sema: &UnitSema,
    symbols: &SymbolTable,
    target: Span,
    out: &mut Vec<Span>,
) {
    let mut visit = |e: &Expr| {
        if let Some(res) = sema.get_resolution(e.id) {
            let decl = match res {
                // An implicit constructor shares the class name span. Its type use is
                // already indexed at the identifier, not the entire creation expression.
                Resolution::Method(m)
                    if m.name == Symbol::INIT
                        && symbols
                            .get_source_class_sym(m.owner)
                            .is_some_and(|cls| cls.name_span == m.decl_span) =>
                {
                    None
                }
                Resolution::Local { decl_span, .. } | Resolution::Field { decl_span, .. } => {
                    Some(*decl_span)
                }
                Resolution::Method(m) => Some(m.decl_span),
                Resolution::Type(name) => {
                    symbols.get_source_class_sym(*name).map(|cls| cls.name_span)
                }
                _ => None,
            };
            if decl == Some(target) {
                out.push(e.span);
            }
        }
    };
    walk_unit_exprs(unit, &mut visit);
}

#[cfg(test)]
std::thread_local! {
    static UNIT_WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn semantic_tokens_walk_expressions_at_most_once() {
    let mut ws = Workspace::with_classpath(
        CompilerOptions::default(),
        Arc::new(ClassPathIndex::empty()),
    );
    ws.set_file(
        "Main.java",
        format!(
            "class Main {{ int f(int x) {{ {} return x; }} }}",
            "x=x+1;".repeat(128)
        ),
    );
    let analysis = ws.analysis();
    let id = analysis.file_id(Path::new("Main.java")).expect("fixture");
    UNIT_WALKS.set(0);
    let tokens = analysis.semantic_tokens(id);
    assert!(
        tokens
            .iter()
            .filter(|t| t.kind == SemanticTokenKind::Variable)
            .count()
            >= 257
    );
    assert!(UNIT_WALKS.get() <= 1, "{} full walks", UNIT_WALKS.get());
}

#[test]
fn incremental_workspace_cache_invalidation_edges() {
    let mut ws = Workspace::with_classpath(
        CompilerOptions::default(),
        Arc::new(ClassPathIndex::empty()),
    );
    // 1. Transitive dependency chain: Base -> Mid -> Top, plus unrelated Other.
    ws.set_file(
        "Base.java",
        "class Base { static final int K = 1; static int get() { return 1; } }",
    );
    ws.set_file(
        "Mid.java",
        "class Mid { static int forward() { return Base.get(); } }",
    );
    ws.set_file(
        "Top.java",
        "class Top { int use(int x) { switch (x) { case Base.K: return Mid.forward(); default: return 0; } } }",
    );
    ws.set_file("Other.java", "class Other { int id(int v) { return v; } }");

    let snap1 = ws.analysis();
    assert_eq!(snap1.all_diagnostics(), []);
    let other_id = snap1.file_id(Path::new("Other.java")).expect("Other id");
    let top_id = snap1.file_id(Path::new("Top.java")).expect("Top id");
    let base_id = snap1.file_id(Path::new("Base.java")).expect("Base id");
    let other_sema_ptr = Arc::as_ptr(&snap1.unit_semas[snap1.index_of(other_id).expect("idx")]);

    // 2. Body-only edit in Other.java reuses SymbolTable + untouched UnitSemas!
    let syms_ptr1 = Arc::as_ptr(&snap1.symbols);
    ws.set_file(
        "Other.java",
        "class Other { int id(int v) { return v + 1; } }",
    );
    let snap2 = ws.analysis();
    assert_eq!(snap2.all_diagnostics(), []);
    assert_eq!(
        Arc::as_ptr(&snap2.symbols),
        syms_ptr1,
        "body-only edit must reuse Phase 1-3 SymbolTable"
    );
    assert_eq!(
        Arc::as_ptr(&snap2.unit_semas[snap2.index_of(top_id).expect("idx")]),
        Arc::as_ptr(&snap1.unit_semas[snap1.index_of(top_id).expect("idx")]),
        "body-only edit must reuse untouched file UnitSema"
    );

    // 3. Signature edit in Base.java invalidates Base/Mid/Top while reusing unrelated Other.java!
    let other_sema_ptr2 = Arc::as_ptr(&snap2.unit_semas[snap2.index_of(other_id).expect("idx")]);
    assert_ne!(other_sema_ptr2, other_sema_ptr);
    ws.set_file(
        "Base.java",
        "class Base { static final int K = 1; static boolean get() { return true; } }",
    );
    let snap3 = ws.analysis();
    assert!(
        !snap3.all_diagnostics().is_empty(),
        "Mid.java must report type error after Base.get() changes return type"
    );
    assert_eq!(
        Arc::as_ptr(&snap3.unit_semas[snap3.index_of(other_id).expect("idx")]),
        other_sema_ptr2,
        "unrelated Other.java UnitSema must be reused across signature edit in Base.java"
    );

    // 4. Constant-field edit in Base.java (duplicate switch case value in Top.java) is detected!
    ws.set_file(
        "Base.java",
        "class Base { static final int K = 2; static int get() { return 1; } }",
    );
    ws.set_file(
        "Top.java",
        "class Top { int use(int x) { switch (x) { case Base.K: case 2: return Mid.forward(); default: return 0; } } }",
    );
    let snap4 = ws.analysis();
    assert!(
        !snap4.diagnostics(top_id).is_empty(),
        "changing static final constant K to 2 must trigger duplicate case label error in Top.java"
    );

    // 5. Shifted declaration span in Base.java updates cross-file definition_at & references!
    ws.set_file(
        "Base.java",
        "class Base { static final int K = 1;\n    void a() { int z = 12345; }\n    static int get() { return 1; } }",
    );
    let top_src = "class Top { int use() { return Base.get(); } }";
    ws.set_file("Top.java", top_src);
    let snap5 = ws.analysis();
    assert_eq!(snap5.all_diagnostics(), []);
    let call_off = u32::try_from(top_src.find("get()").expect("get")).expect("u32");
    let def = snap5.definition_at(top_id, call_off).expect("def");
    assert_eq!(def.file, base_id);
    let base_src = snap5.file(base_id).expect("base file").text.as_str();
    assert_eq!(
        def.range.start as usize,
        base_src.find("get()").expect("decl")
    );
}

fn walk_unit_exprs<'a>(unit: &'a CompilationUnit, f: &mut impl FnMut(&'a Expr)) {
    #[cfg(test)]
    UNIT_WALKS.set(UNIT_WALKS.get() + 1);
    // The arena also contains annotation arguments and defaults, including
    // nested annotations and type uses outside ordinary executable bodies.
    // Visit parents before their children for equal-span tie breaking.
    for expr in unit.arena.exprs.iter().rev() {
        f(expr);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContainerKind {
    Class,
    Interface,
    Enum,
    Record,
    Annotation,
    CompactSourceFile,
}

#[derive(Clone, Copy, Debug)]
enum ParamInsert {
    Empty(TextSize),
    Append(TextSize),
    BeforeVarargs(TextSize),
}

struct EnclosingMemberContext {
    container_kind: ContainerKind,
    class_body_end: Option<TextSize>,
    is_static: bool,
    stmt_span: Option<TextRange>,
    in_explicit_ctor_call: bool,
    param_insert: Option<ParamInsert>,
    return_type_span: Option<Span>,
    in_return_stmt: bool,
}

fn sanitize_generated_type(ty: &str) -> String {
    if ty.is_empty()
        || ty.starts_with('<')
        || ty.contains("<error>")
        || ty.contains("capture#")
        || ty.contains(" & ")
    {
        return "Object".to_string();
    }
    shorten_java_lang(ty)
}

fn shorten_java_lang(ty: &str) -> String {
    if let Some(rest) = ty.strip_prefix("java.lang.")
        && !rest.contains('.')
    {
        return rest.to_string();
    }
    ty.to_string()
}

fn default_value_for_type(ty: &str) -> &'static str {
    match ty {
        "boolean" => "false",
        "byte" | "short" | "int" => "0",
        "long" => "0L",
        "float" => "0.0f",
        "double" => "0.0",
        "char" => "'\\0'",
        _ => "null",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "Locates enclosing class, method/constructor/initializer body, statement start, and parameter insertion point"
)]
fn find_enclosing_member_context(
    unit: &CompilationUnit,
    source: &str,
    offset: TextSize,
) -> Option<EnclosingMemberContext> {
    fn search_members(
        arena: &AstArena,
        source: &str,
        members: &[MemberDecl],
        class_span: Span,
        container_kind: ContainerKind,
        offset: TextSize,
    ) -> Option<EnclosingMemberContext> {
        let class_body_end = if container_kind == ContainerKind::CompactSourceFile {
            Some(class_span.range.end)
        } else {
            (class_span.range.end > class_span.range.start)
                .then(|| class_span.range.end.saturating_sub(1))
        };
        for member in members {
            match member {
                MemberDecl::Type(nested) => {
                    if nested.span().range.contains(offset)
                        && let Some(found) = search_type(arena, source, nested, offset)
                    {
                        return Some(found);
                    }
                }
                MemberDecl::Method(m) => {
                    if let Some(body) = &m.body
                        && body.span.range.contains(offset)
                    {
                        let stmt_ctx = find_enclosing_stmt(arena, body, offset);
                        let param_insert = find_param_insert_offset(
                            source,
                            m.name.span.range.end,
                            body.span.range.start,
                            &m.params,
                        );
                        return Some(EnclosingMemberContext {
                            container_kind,
                            class_body_end,
                            is_static: m.modifiers.flags.contains(ModifierFlags::STATIC),
                            stmt_span: stmt_ctx.stmt_span,
                            in_explicit_ctor_call: stmt_ctx.in_explicit_ctor_call,
                            param_insert,
                            return_type_span: Some(m.return_type.span()),
                            in_return_stmt: stmt_ctx.in_return_stmt,
                        });
                    }
                }
                MemberDecl::Constructor(c) => {
                    if c.body.span.range.contains(offset) {
                        let stmt_ctx = find_enclosing_stmt(arena, &c.body, offset);
                        let param_insert = find_param_insert_offset(
                            source,
                            c.name.span.range.end,
                            c.body.span.range.start,
                            &c.params,
                        );
                        return Some(EnclosingMemberContext {
                            container_kind,
                            class_body_end,
                            is_static: false,
                            stmt_span: stmt_ctx.stmt_span,
                            in_explicit_ctor_call: stmt_ctx.in_explicit_ctor_call,
                            param_insert,
                            return_type_span: None,
                            in_return_stmt: stmt_ctx.in_return_stmt,
                        });
                    }
                }
                MemberDecl::Initializer {
                    is_static, block, ..
                } if block.span.range.contains(offset) => {
                    let stmt_ctx = find_enclosing_stmt(arena, block, offset);
                    return Some(EnclosingMemberContext {
                        container_kind,
                        class_body_end,
                        is_static: *is_static,
                        stmt_span: stmt_ctx.stmt_span,
                        in_explicit_ctor_call: stmt_ctx.in_explicit_ctor_call,
                        param_insert: None,
                        return_type_span: None,
                        in_return_stmt: stmt_ctx.in_return_stmt,
                    });
                }
                _ => {}
            }
        }
        None
    }

    fn search_type(
        arena: &AstArena,
        source: &str,
        decl: &TypeDecl,
        offset: TextSize,
    ) -> Option<EnclosingMemberContext> {
        let (kind, members) = match decl {
            TypeDecl::Class(c) => (ContainerKind::Class, c.members.as_slice()),
            TypeDecl::Interface(i) => (ContainerKind::Interface, i.members.as_slice()),
            TypeDecl::Enum(e) => (ContainerKind::Enum, e.members.as_slice()),
            TypeDecl::Record(r) => (ContainerKind::Record, r.members.as_slice()),
            TypeDecl::Annotation(a) => (ContainerKind::Annotation, a.members.as_slice()),
            TypeDecl::Error(_) => return None,
        };
        search_members(arena, source, members, decl.span(), kind, offset)
    }

    match &unit.kind {
        CompilationUnitKind::Ordinary(types) => types
            .iter()
            .find_map(|decl| search_type(&unit.arena, source, decl, offset)),
        CompilationUnitKind::CompactSourceFile(members) => search_members(
            &unit.arena,
            source,
            members,
            unit.span,
            ContainerKind::CompactSourceFile,
            offset,
        ),
        CompilationUnitKind::Modular(_) => None,
    }
}

fn find_param_insert_offset(
    source: &str,
    name_end: TextSize,
    body_start: TextSize,
    params: &[Param],
) -> Option<ParamInsert> {
    if let Some(last) = params.last() {
        if last.is_varargs {
            return Some(ParamInsert::BeforeVarargs(last.span.range.start));
        }
        return Some(ParamInsert::Append(last.span.range.end));
    }
    let slice = source.get(name_end as usize..body_start as usize)?;
    let rparen = slice.find(')')?;
    let offset = name_end.checked_add(TextSize::try_from(rparen).ok()?)?;
    Some(ParamInsert::Empty(offset))
}

#[derive(Clone, Copy, Default)]
struct StmtContext {
    stmt_span: Option<TextRange>,
    in_return_stmt: bool,
    in_explicit_ctor_call: bool,
}

fn expr_offset_in_nested_body(arena: &AstArena, expr_id: ExprId, offset: TextSize) -> bool {
    let expr = arena.expr(expr_id);
    if !expr.span.range.contains(offset) {
        return false;
    }
    match &expr.kind {
        ExprKind::Lambda(_) => true,
        ExprKind::NewClass(nc) if nc.anonymous_body.is_some() => true,
        ExprKind::Paren(inner)
        | ExprKind::Unary { expr: inner, .. }
        | ExprKind::Cast { expr: inner, .. } => expr_offset_in_nested_body(arena, *inner, offset),
        ExprKind::Binary { left, right, .. } => {
            expr_offset_in_nested_body(arena, *left, offset)
                || expr_offset_in_nested_body(arena, *right, offset)
        }
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            expr_offset_in_nested_body(arena, *cond, offset)
                || expr_offset_in_nested_body(arena, *then_expr, offset)
                || expr_offset_in_nested_body(arena, *else_expr, offset)
        }
        ExprKind::MethodCall(call_id) => {
            let call = arena.method_call(*call_id);
            call.receiver
                .is_some_and(|r| expr_offset_in_nested_body(arena, r, offset))
                || arena
                    .expr_list(call.args)
                    .iter()
                    .any(|&a| expr_offset_in_nested_body(arena, a, offset))
        }
        ExprKind::NewClass(nc) => {
            nc.qualifier
                .is_some_and(|q| expr_offset_in_nested_body(arena, q, offset))
                || arena
                    .expr_list(nc.args)
                    .iter()
                    .any(|&a| expr_offset_in_nested_body(arena, a, offset))
        }
        ExprKind::Assign { target, value, .. } => {
            expr_offset_in_nested_body(arena, *target, offset)
                || expr_offset_in_nested_body(arena, *value, offset)
        }
        ExprKind::FieldAccess { receiver, .. } => {
            expr_offset_in_nested_body(arena, *receiver, offset)
        }
        ExprKind::ArrayAccess { array, index } => {
            expr_offset_in_nested_body(arena, *array, offset)
                || expr_offset_in_nested_body(arena, *index, offset)
        }
        _ => false,
    }
}

fn descend_if_block(
    arena: &AstArena,
    stmt_id: crate::ast::StmtId,
    offset: TextSize,
) -> Option<StmtContext> {
    if let Stmt::Block(b) = arena.stmt(stmt_id)
        && b.span.range.contains(offset)
    {
        return Some(find_enclosing_stmt(arena, b, offset));
    }
    None
}

fn find_enclosing_stmt_in_stmt(
    arena: &AstArena,
    stmt_id: crate::ast::StmtId,
    offset: TextSize,
) -> Option<StmtContext> {
    let stmt = arena.stmt(stmt_id);
    let span = stmt.span();
    if !span.range.contains(offset) {
        return None;
    }
    let fallback = StmtContext {
        stmt_span: Some(span.range),
        in_return_stmt: false,
        in_explicit_ctor_call: false,
    };
    match stmt {
        Stmt::Block(inner) => Some(find_enclosing_stmt(arena, inner, offset)),
        Stmt::Return { value, .. } => {
            let nested = value.is_some_and(|v| expr_offset_in_nested_body(arena, v, offset));
            Some(StmtContext {
                in_return_stmt: !nested,
                ..fallback
            })
        }
        Stmt::ExplicitConstructorCall(_) => Some(StmtContext {
            in_explicit_ctor_call: true,
            ..fallback
        }),
        Stmt::If {
            then_branch,
            else_branch,
            ..
        } => descend_if_block(arena, *then_branch, offset)
            .or_else(|| {
                let eb = (*else_branch)?;
                match arena.stmt(eb) {
                    Stmt::Block(b) if b.span.range.contains(offset) => {
                        Some(find_enclosing_stmt(arena, b, offset))
                    }
                    Stmt::If { .. } if arena.stmt_span(eb).range.contains(offset) => {
                        find_enclosing_stmt_in_stmt(arena, eb, offset)
                    }
                    _ => None,
                }
            })
            .or(Some(fallback)),
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } => {
            descend_if_block(arena, *body, offset).or(Some(fallback))
        }
        Stmt::For(f) => descend_if_block(arena, f.body, offset).or(Some(fallback)),
        Stmt::EnhancedFor(ef) => descend_if_block(arena, ef.body, offset).or(Some(fallback)),
        Stmt::Try(t) => std::iter::once(&t.body)
            .chain(t.catches.iter().map(|c| &c.body))
            .chain(t.finally.as_ref())
            .find(|block| block.span.range.contains(offset))
            .map(|block| find_enclosing_stmt(arena, block, offset))
            .or(Some(fallback)),
        Stmt::Synchronized(sync) if sync.body.span.range.contains(offset) => {
            Some(find_enclosing_stmt(arena, &sync.body, offset))
        }
        Stmt::Switch(sw) => {
            for arm in &sw.arms {
                match &arm.body {
                    crate::ast::SwitchArmBody::Block(b) if b.span.range.contains(offset) => {
                        return Some(find_enclosing_stmt(arena, b, offset));
                    }
                    crate::ast::SwitchArmBody::Stmts(list) => {
                        for &sid in arena.stmt_list(*list) {
                            if let Some(found) = find_enclosing_stmt_in_stmt(arena, sid, offset) {
                                return Some(found);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some(fallback)
        }
        Stmt::Labeled { stmt: inner, .. } => {
            find_enclosing_stmt_in_stmt(arena, *inner, offset).or(Some(fallback))
        }
        _ => Some(fallback),
    }
}

fn find_enclosing_stmt(
    arena: &AstArena,
    block: &crate::ast::Block,
    offset: TextSize,
) -> StmtContext {
    for &stmt_id in arena.stmt_list(block.stmts) {
        if let Some(found) = find_enclosing_stmt_in_stmt(arena, stmt_id, offset) {
            return found;
        }
    }
    StmtContext::default()
}
