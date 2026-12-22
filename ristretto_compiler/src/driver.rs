//! End-to-end Java compilation driver and pluggable annotation processor host trait.

use crate::ast::CompilationUnit;
use crate::classpath::ClassPathIndex;
use crate::codegen::{self, EmittedClass};
use crate::diagnostic::{Diagnostic, DiagnosticBag, render_diagnostics_with_totals};
use crate::error::{Error, Result};
use crate::lexer;
use crate::options::CompilerOptions;
use crate::parser;
use crate::sema;
use crate::span::{FileId, SourceFile};
use crate::vfs::{NativeFileSystem, VirtualFileSystem};
use std::collections::BTreeMap;
use std::fmt::{Debug, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

// Classes from different packages can share an adjacent destination without -d.
type OutputOrigins = BTreeMap<String, (PathBuf, FileId)>;

/// A single in-memory Java source unit supplied to [`Compiler::compile_sources`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceUnit {
    /// Virtual or display path (e.g. `"Main.java"` or `"com/example/Main.java"`).
    pub path: PathBuf,
    /// Shared UTF-8 Java source code (zero-copy handoff into [`SourceFile`]).
    pub source: Arc<str>,
}

impl SourceUnit {
    /// Create a [`SourceUnit`] from a class name (`"com.example.Main"`) and source text.
    #[must_use]
    pub fn from_class_name(class_name: &str, source: impl Into<Arc<str>>) -> Self {
        let path = format!("{}.java", class_name.replace('.', "/"));
        Self {
            path: PathBuf::from(path),
            source: source.into(),
        }
    }

    /// Create a [`SourceUnit`] from a path and source text.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>, source: impl Into<Arc<str>>) -> Self {
        Self {
            path: path.into(),
            source: source.into(),
        }
    }
}

/// Pluggable host for executing Java annotation processors (JSR 269) without coupling
/// `ristretto_compiler` to any JVM runtime crate.
pub trait AnnotationProcessorHost: Debug + Send + Sync {
    /// Execute configured annotation processors over the parsed compilation units, returning any
    /// newly generated Java source units for subsequent compilation rounds.
    ///
    /// # Errors
    ///
    /// Returns an error if annotation processing fails.
    fn process_round(
        &self,
        units: &[CompilationUnit],
        options: &CompilerOptions,
    ) -> Result<Vec<SourceUnit>>;
}

/// Complete output of a compilation run.
#[derive(Clone, Debug)]
pub struct CompileOutput {
    /// Generated classes keyed by binary name. Multi-module file builds and names
    /// shared by multiple in-memory modules use `module/internal/name` keys.
    pub classes: BTreeMap<String, Vec<u8>>,
    /// All emitted diagnostics (errors, warnings, notes).
    pub diagnostics: Vec<Diagnostic>,
    /// Rendered diagnostic string in the configured [`crate::ErrorFormat`].
    pub rendered_diagnostics: String,
}

impl CompileOutput {
    /// Return `true` if compilation produced zero error diagnostics.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|d| d.severity == crate::diagnostic::Severity::Error)
    }

    /// Return the emitted classes as a [`Vec<EmittedClass>`].
    #[must_use]
    pub fn into_emitted(self) -> Vec<EmittedClass> {
        self.classes
            .into_iter()
            .map(|(binary_name, bytes)| {
                let binary_name = if let Some((_, name)) = binary_name.split_once('/') {
                    name.replace('/', ".")
                } else {
                    binary_name
                };
                let internal_name = binary_name.replace('.', "/");
                EmittedClass {
                    binary_name,
                    internal_name,
                    file_id: FileId::SYNTHETIC,
                    bytes,
                }
            })
            .collect()
    }
}

/// Reusable, thread-safe Java compiler instance caching the JDK / classpath symbol index across
/// compilations.
#[derive(Debug)]
pub struct Compiler {
    options: CompilerOptions,
    option_diagnostics: Vec<Diagnostic>,
    classpath: Arc<ClassPathIndex>,
    vfs: Arc<dyn VirtualFileSystem>,
    annotation_host: Option<Arc<dyn AnnotationProcessorHost>>,
    wrote_modules: std::sync::atomic::AtomicBool,
}

impl Compiler {
    /// Construct a new [`Compiler`] from [`CompilerOptions`], initializing its lazy classpath index.
    ///
    /// # Errors
    ///
    /// Returns an error if the configured JDK or classpath archive cannot be opened.
    pub fn new(mut options: CompilerOptions) -> Result<Self> {
        // Multi-release JAR selection also depends on the target version.
        options.apply_release();
        let classpath = Arc::new(ClassPathIndex::from_options(&options)?);
        Ok(Self::from_parts(options, classpath))
    }

    /// Construct a [`Compiler`] reusing a pre-built [`Arc<ClassPathIndex>`] (ideal for caching
    /// the JDK index across browser playground requests or repeated builds).
    #[must_use]
    pub fn with_classpath(mut options: CompilerOptions, classpath: Arc<ClassPathIndex>) -> Self {
        options.apply_release();
        Self::from_parts(options, classpath)
    }

    fn from_parts(options: CompilerOptions, classpath: Arc<ClassPathIndex>) -> Self {
        Self {
            options,
            option_diagnostics: Vec::new(),
            classpath,
            vfs: Arc::new(NativeFileSystem),
            annotation_host: None,
            wrote_modules: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Include diagnostics from [`CompilerOptions::apply_javac_args`] in each compilation.
    #[must_use]
    pub fn with_option_diagnostics(mut self, diagnostics: Vec<Diagnostic>) -> Self {
        self.option_diagnostics = diagnostics;
        self
    }

    /// Attach a custom [`VirtualFileSystem`].
    #[must_use]
    pub fn with_vfs(mut self, vfs: Arc<dyn VirtualFileSystem>) -> Self {
        self.vfs = vfs;
        self
    }

    /// Attach an optional [`AnnotationProcessorHost`].
    #[must_use]
    pub fn with_annotation_host(mut self, host: Arc<dyn AnnotationProcessorHost>) -> Self {
        self.annotation_host = Some(host);
        self
    }

    /// Return the active [`CompilerOptions`].
    #[must_use]
    pub const fn options(&self) -> &CompilerOptions {
        &self.options
    }

    /// Return the shared [`Arc<ClassPathIndex>`].
    #[must_use]
    pub const fn classpath(&self) -> &Arc<ClassPathIndex> {
        &self.classpath
    }

    /// Compile all `source_files` listed in [`CompilerOptions`], writing `.class` files to `-d`
    /// (or beside each source file if `-d` is omitted) and returning [`CompileOutput`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::CompilationFailed`] if diagnostics contain errors, or I/O/verification errors.
    pub fn compile_files(&self) -> Result<CompileOutput> {
        self.compile_paths(&self.options.source_files)
    }

    /// One-shot CLI fast-exit compilation: compiles all `source_files` in [`CompilerOptions`],
    /// writes every `.class` file to disk, returns any rendered warning diagnostics, and skips
    /// teardown of top-level AST, semantic, and class-buffer structures so the OS reclaims process
    /// memory instantaneously on exit.
    ///
    /// Intended strictly for short-lived CLI processes that exit immediately after this call.
    /// Long-lived library callers and servers must use [`Self::compile_files`] instead.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CompilationFailed`] if diagnostics contain errors, or I/O/verification errors.
    pub fn compile_files_fast_exit(&self) -> Result<String> {
        if self.options.verbose {
            return self.compile_files().map(|out| out.rendered_diagnostics);
        }
        let result = self.in_pool_for(self.options.source_files.len(), &[], Self::fast_exit_inner);
        self.classpath.invalidate_outputs();
        result
    }

    #[expect(
        clippy::mem_forget,
        reason = "one-shot CLI fast exit intentionally lets the OS reclaim arena memory on process exit"
    )]
    fn fast_exit_inner(&self) -> Result<String> {
        let paths = &self.options.source_files;
        if paths.is_empty() {
            return Err(Error::InvalidOption("no source files".to_string()));
        }
        if self.options.requires_jvm_plugins_or_processors() && self.annotation_host.is_none() {
            return Err(Error::AnnotationProcessingRequired(
                "annotation processors or compiler plugins require an AnnotationProcessorHost or OpenJDK fallback"
                    .to_string(),
            ));
        }

        let encoding = crate::encoding::SourceEncoding::parse(&self.options.encoding)?;
        let (mut files, mut parsed_units, mut diagnostics) =
            self.read_lex_and_parse_paths(paths, encoding)?;
        let mut implicit_ids = crate::sourcepath::load_sourcepath_dependencies(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &self.options,
            &self.classpath,
            self.vfs.as_ref(),
            encoding,
        )?;

        self.validate_module_inputs(&files, &parsed_units, &implicit_ids, &mut diagnostics);
        self.process_rounds(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &mut implicit_ids,
            encoding,
        )?;
        if self.options.proc_mode == crate::ProcMode::Only {
            let rendered = self.finalize_diagnostics(&files, &mut diagnostics, None)?;
            return Ok(rendered);
        }

        let res = self.finish_compile_fast_exit(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            paths,
            &mut implicit_ids,
        );
        std::mem::forget(parsed_units);
        std::mem::forget(files);
        std::mem::forget(diagnostics);
        res
    }

    /// Compile the supplied `.java` file paths using the configured VFS.
    ///
    /// # Errors
    ///
    /// Returns an error if reading inputs, compiling, or writing `.class` files fails.
    pub fn compile_paths(&self, paths: &[PathBuf]) -> Result<CompileOutput> {
        let result = self.in_pool_for(paths.len(), &[], |c| c.compile_paths_inner(paths));
        self.classpath.invalidate_outputs();
        result
    }

    fn compile_paths_inner(&self, paths: &[PathBuf]) -> Result<CompileOutput> {
        if paths.is_empty() {
            return Err(Error::InvalidOption("no source files".to_string()));
        }
        if self.options.requires_jvm_plugins_or_processors() && self.annotation_host.is_none() {
            return Err(Error::AnnotationProcessingRequired(
                "annotation processors or compiler plugins require an AnnotationProcessorHost or OpenJDK fallback"
                    .to_string(),
            ));
        }

        let encoding = crate::encoding::SourceEncoding::parse(&self.options.encoding)?;
        let (mut files, mut parsed_units, mut diagnostics) =
            self.read_lex_and_parse_paths(paths, encoding)?;
        let mut implicit_ids = crate::sourcepath::load_sourcepath_dependencies(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &self.options,
            &self.classpath,
            self.vfs.as_ref(),
            encoding,
        )?;

        self.validate_module_inputs(&files, &parsed_units, &implicit_ids, &mut diagnostics);
        self.process_rounds(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &mut implicit_ids,
            encoding,
        )?;
        if self.options.proc_mode == crate::ProcMode::Only {
            let rendered = self.finalize_diagnostics(&files, &mut diagnostics, None)?;
            return Ok(CompileOutput {
                classes: BTreeMap::new(),
                diagnostics: diagnostics.items().to_vec(),
                rendered_diagnostics: rendered,
            });
        }
        let (mut output, origins) = self.finish_compile(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &mut implicit_ids,
            self.options.header_output_dir.as_deref(),
        )?;
        parallel_drop_vec(parsed_units);
        parallel_drop_vec(files);

        if let Some(out_dir) = &self.options.output_dir {
            write_classes_to_dir(out_dir, &output.classes)?;
        } else {
            write_classes_beside_sources(&output.classes, &origins, paths)?;
        }

        if self.options.verbose {
            for name in output.classes.keys() {
                let _ = writeln!(output.rendered_diagnostics, "[wrote {name}.class]");
            }
        }
        Ok(output)
    }

    fn finalize_diagnostics(
        &self,
        files: &[SourceFile],
        diagnostics: &mut DiagnosticBag,
        symbols: Option<&sema::SymbolTable>,
    ) -> Result<String> {
        diagnostics.extend(self.option_diagnostics.iter().cloned());
        self.options.check_path_lint(self.vfs.as_ref(), diagnostics);
        if self.options.nowarn {
            diagnostics.suppress_warnings();
        }
        if self.options.warnings_as_errors {
            diagnostics.promote_warnings_to_errors();
        }
        diagnostics.sort_and_dedup();
        let mut errors = 0;
        let mut warnings = 0;
        let visible: Vec<_> = diagnostics
            .items()
            .iter()
            .filter(|d| match d.severity {
                crate::diagnostic::Severity::Error => {
                    errors += 1;
                    self.options.max_errors == 0 || errors <= self.options.max_errors
                }
                crate::diagnostic::Severity::Warning => {
                    warnings += 1;
                    self.options.max_warnings == 0 || warnings <= self.options.max_warnings
                }
                crate::diagnostic::Severity::Note => true,
            })
            .cloned()
            .collect();
        let mut rendered = render_diagnostics_with_totals(
            &visible,
            files,
            self.options.error_format,
            self.options.color_mode,
            errors,
            warnings,
        );
        if self.options.verbose {
            let mut progress = String::new();
            for file in files {
                let _ = writeln!(progress, "[parsing {}]", file.path.display());
            }
            if let Some(symbols) = symbols {
                for name in symbols.loaded_binary_names() {
                    let _ = writeln!(progress, "[loading {name}.class]");
                }
            }
            rendered.insert_str(0, &progress);
        }
        if diagnostics.has_errors() {
            return Err(Error::CompilationFailed {
                error_count: diagnostics.error_count(),
                rendered,
            });
        }
        Ok(rendered)
    }

    /// Fuse VFS file reading, charset decoding, `LineIndex` construction, lexing (without trivia),
    /// and parsing into a single parallel pass so each file's buffer stays hot in L1/L2 cache.
    fn read_lex_and_parse_paths(
        &self,
        paths: &[PathBuf],
        encoding: crate::encoding::SourceEncoding,
    ) -> Result<(Vec<SourceFile>, Vec<CompilationUnit>, DiagnosticBag)> {
        if self.options.output_dir.is_none() && !self.options.module_source_path.is_empty() {
            return Err(Error::InvalidOption(
                "no class output directory specified".into(),
            ));
        }
        // Deduplicate after argument-file expansion, before assigning dense file IDs.
        let is_native = self.vfs.is_native_fs();
        let mut seen = ahash::AHashSet::with_capacity(paths.len());
        let paths: Vec<_> = paths
            .iter()
            .filter(|path| {
                let key = if is_native {
                    normalize_lexical_path(&crate::sourcepath::normalized_path(path))
                } else {
                    normalize_lexical_path(path)
                };
                seen.insert(key)
            })
            .collect();
        let process_one = |(idx, &path): (usize, &&PathBuf)| {
            read_source_unit(
                self.vfs.as_ref(),
                path.clone(),
                idx,
                encoding,
                self.options.source_version,
            )
        };

        #[cfg(not(target_family = "wasm"))]
        let per_file: Vec<(SourceFile, CompilationUnit, DiagnosticBag)> = {
            use rayon::prelude::*;
            if paths.len() >= 4 {
                run_parallel(|| {
                    paths
                        .par_iter()
                        .enumerate()
                        .map(process_one)
                        .collect::<Result<Vec<_>>>()
                })?
            } else {
                paths
                    .iter()
                    .enumerate()
                    .map(process_one)
                    .collect::<Result<Vec<_>>>()?
            }
        };

        #[cfg(target_family = "wasm")]
        let per_file: Vec<(SourceFile, CompilationUnit, DiagnosticBag)> = paths
            .iter()
            .enumerate()
            .map(process_one)
            .collect::<Result<Vec<_>>>()?;

        let mut files = Vec::with_capacity(per_file.len());
        let mut units = Vec::with_capacity(per_file.len());
        let mut diagnostics = DiagnosticBag::new();
        for (sf, cu, bag) in per_file {
            files.push(sf);
            units.push(cu);
            diagnostics.extend(bag.into_vec());
        }
        // File compilation needs a unique module-info.class destination. The
        // in-memory API also supports analyzing multiple module trees directly.
        if self.options.module_source_path.is_empty() {
            for unit in units
                .iter()
                .filter(|u| matches!(u.kind, crate::ast::CompilationUnitKind::Modular(_)))
                .skip(1)
            {
                diagnostics.push(Diagnostic::error(
                    crate::diagnostic::DiagnosticCode::DUPLICATE,
                    unit.span,
                    "too many module declarations found",
                ));
            }
        }
        Ok((files, units, diagnostics))
    }

    /// Compile one or more in-memory [`SourceUnit`]s without writing any files to disk.
    ///
    /// # Errors
    ///
    /// Returns [`Error::CompilationFailed`] if any syntax or semantic errors occur, or
    /// [`Error::AnnotationProcessingRequired`] if annotation processors were requested without a host.
    pub fn compile_sources(&self, inputs: &[SourceUnit]) -> Result<CompileOutput> {
        self.in_pool_for(inputs.len(), inputs, |c| {
            c.compile_sources_with_origins(inputs)
        })
        .map(|(output, _)| output)
    }

    fn output_modules<'a>(
        &self,
        files: &[SourceFile],
        symbols: &'a sema::SymbolTable,
    ) -> Result<Vec<&'a str>> {
        if self.options.module_source_path.is_empty() {
            return Ok(Vec::new());
        }
        files
            .iter()
            .map(|sf| {
                symbols
                    .file_modules
                    .get(&sf.id)
                    .map(String::as_str)
                    .ok_or_else(|| {
                        Error::InvalidOption(format!("source {} has no module", sf.path.display()))
                    })
            })
            .collect()
    }

    // A binary member may expose a type that never appeared in the source AST.
    // Only retry analysis when the source-path worklist actually added a file.
    fn analyze_with_dependencies(
        &self,
        files: &mut Vec<SourceFile>,
        units: &mut Vec<CompilationUnit>,
        diagnostics: &mut DiagnosticBag,
        implicit_ids: &mut ahash::AHashSet<FileId>,
    ) -> Result<sema::SemanticResult> {
        loop {
            let before = diagnostics.items().len();
            let semantic = sema::analyze_configured(
                units,
                files,
                self.classpath.clone(),
                &self.options,
                self.vfs.as_ref(),
                false,
                diagnostics,
            );
            let candidates = semantic.signature_candidates();
            if candidates.is_empty() {
                return Ok(semantic);
            }
            let mut extra = DiagnosticBag::new();
            let added = crate::sourcepath::load_dependencies(
                files,
                units,
                &mut extra,
                crate::sourcepath::SourcePath {
                    options: &self.options,
                    classpath: &self.classpath,
                    vfs: self.vfs.as_ref(),
                    encoding: crate::encoding::SourceEncoding::parse(&self.options.encoding)?,
                },
                &candidates,
            )?;
            if added.is_empty() {
                for (id, name) in candidates {
                    let scope = semantic.symbols.for_file(id);
                    if !scope.class_exists(name.as_str())
                        && semantic
                            .units
                            .get(id.index())
                            .is_some_and(|u| u.requires_binary_type(scope, name))
                    {
                        diagnostics.push(Diagnostic::error(
                            crate::DiagnosticCode::UNRESOLVED,
                            crate::Span::offsets(id, 0, 0),
                            format!("cannot access {}", name.replace('/', ".")),
                        ));
                    }
                }
                return Ok(semantic);
            }
            implicit_ids.extend(added);
            diagnostics.truncate(before);
            diagnostics.extend(extra.into_vec());
        }
    }

    #[expect(
        clippy::mem_forget,
        reason = "fast_exit mode skips teardown immediately prior to CLI process exit"
    )]
    fn finish_compile_fast_exit(
        &self,
        files: &mut Vec<SourceFile>,
        parsed_units: &mut Vec<CompilationUnit>,
        diagnostics: &mut DiagnosticBag,
        paths: &[PathBuf],
        implicit_ids: &mut ahash::AHashSet<FileId>,
    ) -> Result<String> {
        // Match javac batch mode: stop before semantic analysis when lexing or parsing failed,
        // avoiding syntax-induced type/flow cascades. Interactive Workspace/LSP analysis invokes
        // semantic passes directly with fine-grained AST/poison recovery.
        if diagnostics.has_lex_or_syntax_errors() {
            return self.finalize_diagnostics(files, diagnostics, None);
        }
        let semantic =
            self.analyze_with_dependencies(files, parsed_units, diagnostics, implicit_ids)?;
        let rendered = self.finalize_diagnostics(files, diagnostics, Some(&semantic.symbols))?;

        let skip_ids = (!self.options.implicit_class_generation && !implicit_ids.is_empty())
            .then_some(&*implicit_ids);
        if let Some(hdr_dir) = &self.options.header_output_dir {
            codegen::jni_header::emit_jni_headers_filtered(hdr_dir, &semantic.symbols, skip_ids)?;
        }

        let file_modules = self.output_modules(files, &semantic.symbols)?;

        // Pre-create leaf output directories in parallel before codegen, then overlap CPU-bound
        // class emission with disk writes directly inside Rayon workers (eliminating peak ~120 MB
        // class buffer retention and the idle I/O gap).
        let write_res = if let Some(out_dir) = &self.options.output_dir {
            precreate_output_dirs(out_dir, parsed_units, &file_modules, skip_ids)?;
            codegen::emit_all_streaming(
                parsed_units,
                files,
                &semantic.symbols,
                &semantic.units,
                &self.options,
                skip_ids,
                || PathBuf::with_capacity(256),
                |buf, batch| write_batch_to_dir(out_dir, &file_modules, buf, &batch),
            )
        } else {
            let fallback_dir = paths
                .first()
                .map_or_else(|| Path::new("."), |p| source_file_dir(p));
            // Synchronize competing writers by destination. A later source
            // always wins regardless of the order in which workers finish.
            let written = (files.len() > 1).then(dashmap::DashMap::new);
            codegen::emit_all_streaming(
                parsed_units,
                files,
                &semantic.symbols,
                &semantic.units,
                &self.options,
                skip_ids,
                || PathBuf::with_capacity(256),
                |buf, batch| {
                    write_batch_beside_sources(files, fallback_dir, buf, &batch, written.as_ref())
                },
            )
        };

        std::mem::forget(semantic);
        write_res?;
        Ok(rendered)
    }

    fn compile_sources_with_origins(
        &self,
        inputs: &[SourceUnit],
    ) -> Result<(CompileOutput, OutputOrigins)> {
        if self.options.requires_jvm_plugins_or_processors() && self.annotation_host.is_none() {
            return Err(Error::AnnotationProcessingRequired(
                "annotation processors or compiler plugins require an AnnotationProcessorHost or OpenJDK fallback"
                    .to_string(),
            ));
        }

        let version = self.options.source_version;

        // Round 0 (plus optional annotation processor rounds if a host is installed)
        let (mut files, mut parsed_units, mut diagnostics) = lex_and_parse_all(inputs, version);
        let encoding = crate::encoding::SourceEncoding::parse(&self.options.encoding)?;
        let mut implicit_ids = crate::sourcepath::load_sourcepath_dependencies(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &self.options,
            &self.classpath,
            self.vfs.as_ref(),
            encoding,
        )?;

        self.process_rounds(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &mut implicit_ids,
            encoding,
        )?;
        if self.options.proc_mode == crate::ProcMode::Only {
            let rendered = self.finalize_diagnostics(&files, &mut diagnostics, None)?;
            return Ok((
                CompileOutput {
                    classes: BTreeMap::new(),
                    diagnostics: diagnostics.items().to_vec(),
                    rendered_diagnostics: rendered,
                },
                BTreeMap::new(),
            ));
        }

        let res = self.finish_compile(
            &mut files,
            &mut parsed_units,
            &mut diagnostics,
            &mut implicit_ids,
            None,
        );
        parallel_drop_vec(parsed_units);
        parallel_drop_vec(files);
        res
    }

    fn validate_module_inputs(
        &self,
        files: &[SourceFile],
        units: &[CompilationUnit],
        implicit: &ahash::AHashSet<FileId>,
        diagnostics: &mut DiagnosticBag,
    ) {
        if self.options.source_path.is_empty() || !self.options.module_source_path.is_empty() {
            return;
        }
        let Some(module) = units.iter().find_map(|unit| match &unit.kind {
            crate::ast::CompilationUnitKind::Modular(decl) => Some(decl.name.to_dotted()),
            _ => None,
        }) else {
            return;
        };
        let roots: Vec<_> = self
            .options
            .source_path
            .iter()
            .chain(
                self.options
                    .patch_modules
                    .get(&module)
                    .into_iter()
                    .flatten(),
            )
            .map(|p| crate::sourcepath::normalized_path(p))
            .collect();
        for file in files.iter().filter(|f| !implicit.contains(&f.id)) {
            let path = crate::sourcepath::normalized_path(&file.path);
            if !roots.iter().any(|root| path.starts_with(root)) {
                diagnostics.push(Diagnostic::error(
                    crate::DiagnosticCode::HIERARCHY,
                    crate::Span::offsets(file.id, 0, 0),
                    "file should be on source path, or on patch path for module",
                ));
            }
        }
    }

    fn process_rounds(
        &self,
        files: &mut Vec<SourceFile>,
        units: &mut Vec<CompilationUnit>,
        diagnostics: &mut DiagnosticBag,
        implicit_ids: &mut ahash::AHashSet<FileId>,
        encoding: crate::encoding::SourceEncoding,
    ) -> Result<()> {
        self.classpath.validate_module_path()?;
        if !self.options.boot_class_path.is_empty()
            && !self.classpath.has_boot_object()
            && !files
                .iter()
                .any(|f| f.path.ends_with("java/lang/Object.java"))
        {
            if self
                .classpath
                .platform_version()
                .is_some_and(|jdk| jdk <= 17)
            {
                return Err(Error::CompilationFailed {
                    error_count: 1,
                    rendered: "Fatal Error: Unable to find package java.lang in classpath or bootclasspath\n".into(),
                });
            }
            diagnostics.push(Diagnostic::error(
                crate::DiagnosticCode::UNRESOLVED,
                crate::Span::SYNTHETIC,
                "Unable to find package java.lang in platform classes",
            ));
            return self
                .finalize_diagnostics(files, diagnostics, None)
                .map(drop);
        }
        if self.options.no_system
            && !self.classpath.has_class("java/lang/Object")
            && !files
                .iter()
                .any(|f| f.path.ends_with("java/lang/Object.java"))
        {
            return Err(Error::InvalidOption(
                "java.lang.Object is unavailable with --system none".into(),
            ));
        }
        let Some(host) = &self.annotation_host else {
            return Ok(());
        };
        if self.options.proc_mode == crate::ProcMode::None {
            return Ok(());
        }
        let mut start = 0;
        let initial_count = units.len();
        while !diagnostics.has_errors() {
            let generated =
                host.process_round(units.get(start..).unwrap_or_default(), &self.options)?;
            if generated.is_empty() {
                break;
            }
            let (more_files, more_units, diags) =
                parse_at(&generated, self.options.source_version, files.len());
            if let Some(duplicate) = more_files
                .iter()
                .find(|new| files.iter().any(|old| old.path == new.path))
            {
                return Err(Error::InvalidOption(format!(
                    "processor recreated {}",
                    duplicate.path.display()
                )));
            }
            start = units.len();
            files.extend(more_files);
            units.extend(more_units);
            diagnostics.extend(diags.into_vec());
        }
        // Process all generated units together so dependencies generated in later
        // rounds take precedence over an older copy on the source path.
        if units.len() > initial_count
            && !diagnostics.has_errors()
            && self.options.proc_mode != crate::ProcMode::Only
        {
            implicit_ids.extend(crate::sourcepath::load_sourcepath_dependencies(
                files,
                units,
                diagnostics,
                &self.options,
                &self.classpath,
                self.vfs.as_ref(),
                encoding,
            )?);
        }
        Ok(())
    }

    // An earlier invocation can create modules absent from the original
    // index. Reopen the user path only on reuse, keeping the shared JDK.
    fn module_view(&self, inputs: &[SourceUnit]) -> Result<Option<Self>> {
        if self.options.module_source_path.is_empty() {
            return Ok(None);
        }
        let refresh = self.options.output_dir.is_some()
            && self
                .wrote_modules
                .swap(true, std::sync::atomic::Ordering::Relaxed);
        if !refresh && self.options.limit_modules.is_empty() {
            return Ok(None);
        }
        let mut classpath = if refresh {
            self.classpath.with_user_classpath(&self.options)?
        } else {
            self.classpath.shared_view()
        };
        if !self.options.limit_modules.is_empty() {
            let matcher = ModuleRootMatcher::new(&self.options.module_source_path);
            let encoding = crate::encoding::SourceEncoding::parse(&self.options.encoding)?;
            let version = self.options.source_version;
            classpath.resolve_source_limits(&self.options, |name| {
                for root in matcher.roots_for(name) {
                    let path = root.join("module-info.java");
                    let unit = if let Some(input) = inputs.iter().find(|input| input.path == path) {
                        parse_at(std::slice::from_ref(input), version, 0).1.pop()
                    } else if self.vfs.is_file(&path) {
                        Some(read_source_unit(self.vfs.as_ref(), path, 0, encoding, version)?.1)
                    } else {
                        None
                    };
                    if let Some(CompilationUnit {
                        kind: crate::ast::CompilationUnitKind::Modular(decl),
                        ..
                    }) = unit
                    {
                        let dependencies = decl
                            .directives
                            .iter()
                            .filter_map(|directive| match directive {
                                crate::ast::ModuleDirective::Requires {
                                    module,
                                    is_static: false,
                                    ..
                                } => Some(module.to_dotted()),
                                _ => None,
                            })
                            .collect();
                        return Ok(Some(dependencies));
                    }
                }
                Ok(None)
            })?;
        }
        let mut view = Self::from_parts(self.options.clone(), Arc::new(classpath));
        view.vfs = self.vfs.clone();
        view.annotation_host.clone_from(&self.annotation_host);
        view.option_diagnostics.clone_from(&self.option_diagnostics);
        Ok(Some(view))
    }

    fn in_pool_for<R: Send>(
        &self,
        unit_count: usize,
        inputs: &[SourceUnit],
        compile: impl FnOnce(&Self) -> Result<R> + Send,
    ) -> Result<R> {
        let run = || compile(self.module_view(inputs)?.as_ref().unwrap_or(self));
        #[cfg(not(target_family = "wasm"))]
        {
            if self.options.threads != 0 {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(self.options.threads)
                    .stack_size(16 * 1024 * 1024)
                    .start_handler(|_| CUSTOM_POOL.set(true))
                    .build()
                    .map_err(|e| Error::InvalidOption(e.to_string()))?;
                return pool.install(run);
            }
            if unit_count < 4 {
                return run();
            }
            run_parallel(run)
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = unit_count;
            run()
        }
    }

    fn finish_compile(
        &self,
        files: &mut Vec<SourceFile>,
        parsed_units: &mut Vec<CompilationUnit>,
        diagnostics: &mut DiagnosticBag,
        implicit_ids: &mut ahash::AHashSet<FileId>,
        header_dir: Option<&Path>,
    ) -> Result<(CompileOutput, OutputOrigins)> {
        // Match javac batch mode: stop before semantic analysis when lexing or parsing failed,
        // avoiding syntax-induced type/flow cascades. Interactive Workspace/LSP analysis invokes
        // semantic passes directly with fine-grained AST/poison recovery.
        if diagnostics.has_lex_or_syntax_errors() {
            let rendered = self.finalize_diagnostics(files, diagnostics, None)?;
            return Ok((
                CompileOutput {
                    classes: BTreeMap::new(),
                    diagnostics: diagnostics.items().to_vec(),
                    rendered_diagnostics: rendered,
                },
                BTreeMap::new(),
            ));
        }
        let semantic =
            self.analyze_with_dependencies(files, parsed_units, diagnostics, implicit_ids)?;
        let rendered = self.finalize_diagnostics(files, diagnostics, Some(&semantic.symbols))?;

        if let Some(hdr_dir) = header_dir {
            let skip_ids = (!self.options.implicit_class_generation).then_some(&*implicit_ids);
            codegen::jni_header::emit_jni_headers_filtered(hdr_dir, &semantic.symbols, skip_ids)?;
        }

        let emitted = codegen::emit_all(
            parsed_units,
            files,
            &semantic.symbols,
            &semantic.units,
            &self.options,
        )?;

        // In multi-module mode (`--module-source-path`), derive each source file's module directory
        // so emitted `.class` files land under `<out_dir>/<module>/<pkg>/<Class>.class` and
        // `<out_dir>/<module>/module-info.class` without collisions across modules.
        let file_modules = self.output_modules(files, &semantic.symbols)?;

        let track_origins = self.options.output_dir.is_none();
        // emit_all sorts by binary name. Preserve unambiguous in-memory API keys
        // while keeping every descriptor and every repeated name across modules.
        let mut collisions = ahash::AHashSet::new();
        if file_modules.is_empty() && semantic.symbols.source_modules.len() > 1 {
            for pair in emitted.windows(2) {
                if let [a, b] = pair
                    && a.binary_name == b.binary_name
                {
                    collisions.insert(a.binary_name.clone());
                }
            }
        }
        let mut classes = BTreeMap::new();
        let mut origins = BTreeMap::new();
        for cls in emitted {
            if !self.options.implicit_class_generation && implicit_ids.contains(&cls.file_id) {
                continue;
            }
            let owner = file_modules.get(cls.file_id.index()).copied().or_else(|| {
                if collisions.contains(&cls.binary_name) {
                    semantic
                        .symbols
                        .file_modules
                        .get(&cls.file_id)
                        .map(String::as_str)
                } else {
                    None
                }
            });
            let key = if let Some(module_name) = owner {
                format!("{module_name}/{}", cls.internal_name)
            } else {
                cls.binary_name
            };
            if track_origins {
                let sf_opt = files
                    .get(cls.file_id.index())
                    .filter(|f| f.id == cls.file_id)
                    .or_else(|| files.iter().find(|f| f.id == cls.file_id));
                if let Some(sf) = sf_opt {
                    origins.insert(key.clone(), (adjacent_output_dir(sf).to_owned(), sf.id));
                }
            }
            classes.insert(key, cls.bytes);
        }

        parallel_drop_vec(semantic.units);
        parallel_drop_vec(semantic.symbols.class_arena);

        Ok((
            CompileOutput {
                classes,
                diagnostics: diagnostics.items().to_vec(),
                rendered_diagnostics: rendered,
            },
            origins,
        ))
    }
}

fn precreate_output_dirs(
    out_dir: &Path,
    parsed_units: &[CompilationUnit],
    file_modules: &[&str],
    skip_ids: Option<&ahash::AHashSet<FileId>>,
) -> Result<()> {
    std::fs::create_dir_all(out_dir).map_err(|e| Error::io(Some(out_dir.to_path_buf()), e))?;
    let mut rel_dirs: ahash::AHashSet<String> = ahash::AHashSet::new();
    for unit in parsed_units {
        if let Some(skip) = skip_ids
            && skip.contains(&unit.file_id)
        {
            continue;
        }
        let module_name = file_modules.get(unit.file_id.index()).copied();
        let pkg = unit
            .package
            .as_ref()
            .map(|p| p.name.to_internal())
            .filter(|s| !s.is_empty());
        let rel = match (module_name, pkg) {
            (Some(m), Some(p)) => format!("{m}/{p}"),
            (Some(m), None) => m.to_string(),
            (None, Some(p)) => p,
            (None, None) => continue,
        };
        rel_dirs.insert(rel);
    }
    if rel_dirs.is_empty() {
        return Ok(());
    }
    // Prune non-leaf ancestors: creating `a/b/c` creates `a` and `a/b` in one call.
    let mut sorted: Vec<String> = rel_dirs.into_iter().collect();
    sorted.sort();
    let mut leaves: Vec<PathBuf> = Vec::with_capacity(sorted.len());
    for (i, cur) in sorted.iter().enumerate() {
        let is_ancestor = sorted.get(i + 1).is_some_and(|next| {
            next.len() > cur.len()
                && next.starts_with(cur.as_str())
                && next.as_bytes().get(cur.len()) == Some(&b'/')
        });
        if !is_ancestor {
            leaves.push(out_dir.join(cur));
        }
    }
    #[cfg(not(target_family = "wasm"))]
    if leaves.len() >= 16 {
        use rayon::prelude::*;
        return run_parallel(|| {
            leaves.par_iter().try_for_each(|dir| {
                std::fs::create_dir_all(dir).map_err(|e| Error::io(Some(dir.clone()), e))
            })
        });
    }
    for dir in leaves {
        std::fs::create_dir_all(&dir).map_err(|e| Error::io(Some(dir), e))?;
    }
    Ok(())
}

fn write_file_with_dir_fallback(dst: &Path, bytes: &[u8]) -> Result<()> {
    match std::fs::write(dst, bytes) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dst.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)
                    .map_err(|e| Error::io(Some(parent.to_path_buf()), e))?;
            }
            std::fs::write(dst, bytes).map_err(|e| Error::io(Some(dst.to_path_buf()), e))
        }
        Err(err) => Err(Error::io(Some(dst.to_path_buf()), err)),
    }
}

fn write_batch_to_dir(
    out_dir: &Path,
    file_modules: &[&str],
    buf: &mut PathBuf,
    batch: &[EmittedClass],
) -> Result<()> {
    for cls in batch {
        buf.clear();
        buf.push(out_dir);
        if let Some(module_name) = file_modules.get(cls.file_id.index()) {
            buf.push(module_name);
        }
        buf.push(&cls.internal_name);
        buf.as_mut_os_string().push(".class");
        write_file_with_dir_fallback(buf, &cls.bytes)?;
    }
    Ok(())
}

fn source_file_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn adjacent_output_dir(file: &SourceFile) -> &Path {
    if file.from_archive {
        Path::new(".")
    } else {
        source_file_dir(&file.path)
    }
}

fn write_batch_beside_sources(
    files: &[SourceFile],
    fallback_dir: &Path,
    buf: &mut PathBuf,
    batch: &[EmittedClass],
    written: Option<&dashmap::DashMap<PathBuf, FileId>>,
) -> Result<()> {
    for cls in batch {
        let sf_opt = files
            .get(cls.file_id.index())
            .filter(|f| f.id == cls.file_id)
            .or_else(|| files.iter().find(|f| f.id == cls.file_id));
        let dir = sf_opt.map_or(fallback_dir, adjacent_output_dir);
        let simple_file = cls
            .internal_name
            .rsplit('/')
            .next()
            .unwrap_or(&cls.internal_name);
        buf.clear();
        buf.push(dir);
        buf.push(simple_file);
        buf.as_mut_os_string().push(".class");
        if let Some(written) = written {
            let key = std::path::absolute(&*buf).unwrap_or_else(|_| buf.clone());
            let mut last = written.entry(key).or_insert(cls.file_id);
            if *last <= cls.file_id {
                write_file_with_dir_fallback(buf, &cls.bytes)?;
                *last = cls.file_id;
            }
        } else {
            write_file_with_dir_fallback(buf, &cls.bytes)?;
        }
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
thread_local! {static CUSTOM_POOL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };}

/// Use dedicated 16 MiB worker stacks for both sequential and parallel analysis.
/// Debug builds can exhaust the default Windows stack on deep expressions.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn run_parallel<R: Send>(f: impl FnOnce() -> R + Send) -> R {
    use std::sync::OnceLock;
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    if CUSTOM_POOL.get() {
        return f();
    }
    let pool = POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .stack_size(16 * 1024 * 1024)
            .start_handler(|_| CUSTOM_POOL.set(true))
            .build()
            .ok()
    });
    match pool {
        Some(p) => p.install(f),
        None => f(),
    }
}

pub(crate) fn lex_and_parse_all(
    inputs: &[SourceUnit],
    version: crate::version::SourceVersion,
) -> (Vec<SourceFile>, Vec<CompilationUnit>, DiagnosticBag) {
    parse_at(inputs, version, 0)
}

fn parse_at(
    inputs: &[SourceUnit],
    version: crate::SourceVersion,
    base: usize,
) -> (Vec<SourceFile>, Vec<CompilationUnit>, DiagnosticBag) {
    let parse_one =
        |(idx, input): (usize, &SourceUnit)| -> (SourceFile, CompilationUnit, DiagnosticBag) {
            let fid = FileId(u32::try_from(base + idx).unwrap_or(u32::MAX));
            let sf = SourceFile::new(fid, input.path.clone(), Arc::clone(&input.source));
            let mut bag = DiagnosticBag::new();
            let stream = lexer::lex_with_options(fid, &sf.text, version, false, &mut bag);
            let cu = parser::parse(fid, &sf.text, &stream, version, &mut bag);
            (sf, cu, bag)
        };

    #[cfg(not(target_family = "wasm"))]
    let per_file: Vec<(SourceFile, CompilationUnit, DiagnosticBag)> = {
        use rayon::prelude::*;
        if inputs.len() >= 4 {
            run_parallel(|| inputs.par_iter().enumerate().map(parse_one).collect())
        } else {
            inputs.iter().enumerate().map(parse_one).collect()
        }
    };

    #[cfg(target_family = "wasm")]
    let per_file: Vec<(SourceFile, CompilationUnit, DiagnosticBag)> =
        inputs.iter().enumerate().map(parse_one).collect();

    let mut files = Vec::with_capacity(per_file.len());
    let mut units = Vec::with_capacity(per_file.len());
    let mut diagnostics = DiagnosticBag::new();
    for (sf, cu, bag) in per_file {
        files.push(sf);
        units.push(cu);
        diagnostics.extend(bag.into_vec());
    }
    (files, units, diagnostics)
}

pub(crate) fn read_source_unit(
    vfs: &dyn VirtualFileSystem,
    path: PathBuf,
    idx: usize,
    encoding: crate::encoding::SourceEncoding,
    version: crate::SourceVersion,
) -> Result<(SourceFile, CompilationUnit, DiagnosticBag)> {
    let bytes = vfs
        .read_bytes(&path)
        .map_err(|e| Error::io(Some(path.clone()), e))?;
    Ok(parse_source_bytes(&bytes, path, idx, encoding, version))
}

pub(crate) fn parse_source_bytes(
    bytes: &[u8],
    path: PathBuf,
    idx: usize,
    encoding: crate::encoding::SourceEncoding,
    version: crate::SourceVersion,
) -> (SourceFile, CompilationUnit, DiagnosticBag) {
    let fid = FileId(u32::try_from(idx).unwrap_or(u32::MAX));
    let mut bag = DiagnosticBag::new();
    let text = match encoding.decode(bytes) {
        Ok(s) => s,
        Err((offset, msg)) => {
            // The decoder reports an input byte offset. Spans and columns use
            // the decoded UTF-8 text, which can have a different byte length.
            let mut prefix = encoding
                .decode(bytes.get(..offset).unwrap_or_default())
                .unwrap_or_default();
            let off = u32::try_from(prefix.len()).unwrap_or(u32::MAX);
            prefix.push(char::REPLACEMENT_CHARACTER);
            bag.push(
                Diagnostic::error(
                    crate::diagnostic::DiagnosticCode::LEX,
                    crate::span::Span::offsets(fid, off, off),
                    msg,
                )
                .with_help(
                    "verify the source file encoding or pass `-encoding <charset>` \
                     (e.g., `-encoding UTF-8` or `-encoding ISO-8859-1`)",
                ),
            );
            prefix
        }
    };
    let sf = SourceFile::new(fid, path, text);
    let cu = if bag.has_errors() {
        CompilationUnit {
            file_id: fid,
            package: None,
            imports: Vec::new(),
            kind: crate::ast::CompilationUnitKind::Ordinary(Vec::new()),
            arena: crate::ast::AstArena::default(),
            expr_count: 0,
            span: crate::span::Span::offsets(fid, 0, 0),
        }
    } else {
        let stream = lexer::lex_with_options(fid, &sf.text, version, false, &mut bag);
        parser::parse(fid, &sf.text, &stream, version, &mut bag)
    };
    (sf, cu, bag)
}

struct ModuleRoot {
    name: Option<String>,
    prefix: PathBuf,
    suffix: PathBuf,
}

/// Precomputed matcher for `--module-source-path` roots that avoids repeated `canonicalize`
/// syscalls by trying fast lexical `strip_prefix` first and canonicalizing each root at most once.
pub(crate) struct ModuleRootMatcher {
    raw_roots: Vec<ModuleRoot>,
    canon_roots: std::cell::OnceCell<Vec<ModuleRoot>>,
}

impl ModuleRootMatcher {
    pub(crate) fn new(module_roots: &[PathBuf]) -> Self {
        let mut raw_roots: Vec<_> = module_roots
            .iter()
            .map(|root| {
                if let Some((name, path)) = root.to_str().and_then(crate::options::module_mapping) {
                    return ModuleRoot {
                        name: Some(name.to_owned()),
                        prefix: path.into(),
                        suffix: PathBuf::new(),
                    };
                }
                let mut components = root.components();
                let prefix = components
                    .by_ref()
                    .take_while(|c| c.as_os_str() != "*")
                    .collect();
                ModuleRoot {
                    name: None,
                    prefix,
                    suffix: components.collect(),
                }
            })
            .collect();
        raw_roots.sort_by_key(|root| root.name.is_none());
        Self {
            raw_roots,
            canon_roots: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn roots_for<'a>(&'a self, name: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
        self.raw_roots
            .iter()
            .filter_map(move |root| match &root.name {
                Some(module) => (module == name).then(|| root.prefix.clone()),
                None => Some(root.prefix.join(name).join(&root.suffix)),
            })
    }

    fn match_root(roots: &[ModuleRoot], path: &Path) -> Option<String> {
        for root in roots {
            if let Ok(rel) = path.strip_prefix(&root.prefix) {
                if let Some(module) = &root.name {
                    if rel.components().next().is_some() {
                        return Some(module.clone());
                    }
                } else {
                    let mut components = rel.components();
                    if let Some(std::path::Component::Normal(first)) = components.next()
                        && let Ok(rest) = components.as_path().strip_prefix(&root.suffix)
                        && rest.components().next().is_some()
                    {
                        return first.to_str().map(str::to_string);
                    }
                }
            }
        }
        None
    }

    pub(crate) fn module_of(&self, path: &Path) -> Option<String> {
        if self.raw_roots.is_empty() {
            return None;
        }
        Self::match_root(&self.raw_roots, path).or_else(|| {
            let roots = self.canon_roots.get_or_init(|| {
                self.raw_roots
                    .iter()
                    .map(|root| ModuleRoot {
                        name: root.name.clone(),
                        prefix: crate::sourcepath::normalized_path(&root.prefix),
                        suffix: root.suffix.clone(),
                    })
                    .collect()
            });
            Self::match_root(roots, &crate::sourcepath::normalized_path(path))
        })
    }
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut parts: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match parts.last() {
                Some(Component::Normal(_)) => {
                    let _ = parts.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => parts.push(comp),
            },
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        PathBuf::from(".")
    } else {
        parts.into_iter().collect()
    }
}

fn parallel_drop_vec<T: Send>(vec: Vec<T>) {
    #[cfg(not(target_family = "wasm"))]
    if vec.len() >= 64 {
        use rayon::prelude::*;
        run_parallel(|| {
            vec.into_par_iter().for_each(drop);
        });
        return;
    }
    drop(vec);
}

fn write_classes_to_dir(out_dir: &Path, classes: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    std::fs::create_dir_all(out_dir).map_err(|e| Error::io(Some(out_dir.to_path_buf()), e))?;
    let mut rel_dirs: ahash::AHashSet<String> = ahash::AHashSet::new();
    let mut targets: Vec<(PathBuf, &[u8])> = Vec::with_capacity(classes.len());
    for (binary_name, bytes) in classes {
        // Multi-module keys have the form `<module>/<internal/name>` (module names contain `.`,
        // e.g. `java.base/java/lang/Object`), whereas single-module keys use dot-separated binary names.
        let rel = if binary_name.contains('/') {
            format!("{binary_name}.class")
        } else {
            format!("{}.class", binary_name.replace('.', "/"))
        };
        if let Some((parent, _)) = rel.rsplit_once('/')
            && !parent.is_empty()
        {
            rel_dirs.insert(parent.to_string());
        }
        targets.push((out_dir.join(rel), bytes.as_slice()));
    }
    if !rel_dirs.is_empty() {
        let mut sorted: Vec<String> = rel_dirs.into_iter().collect();
        sorted.sort();
        let mut leaves: Vec<PathBuf> = Vec::with_capacity(sorted.len());
        for (i, cur) in sorted.iter().enumerate() {
            let is_ancestor = sorted.get(i + 1).is_some_and(|next| {
                next.len() > cur.len()
                    && next.starts_with(cur.as_str())
                    && next.as_bytes().get(cur.len()) == Some(&b'/')
            });
            if !is_ancestor {
                leaves.push(out_dir.join(cur));
            }
        }
        #[cfg(not(target_family = "wasm"))]
        if leaves.len() >= 16 {
            use rayon::prelude::*;
            run_parallel(|| {
                leaves.par_iter().try_for_each(|dir| {
                    std::fs::create_dir_all(dir).map_err(|e| Error::io(Some(dir.clone()), e))
                })
            })?;
        } else {
            for dir in leaves {
                std::fs::create_dir_all(&dir).map_err(|e| Error::io(Some(dir), e))?;
            }
        }
        #[cfg(target_family = "wasm")]
        for dir in leaves {
            std::fs::create_dir_all(&dir).map_err(|e| Error::io(Some(dir), e))?;
        }
    }
    #[cfg(not(target_family = "wasm"))]
    if targets.len() >= 16 {
        use rayon::prelude::*;
        return run_parallel(|| {
            targets.par_iter().try_for_each(|(dst, bytes)| {
                std::fs::write(dst, bytes).map_err(|e| Error::io(Some(dst.clone()), e))
            })
        });
    }
    for (dst, bytes) in targets {
        std::fs::write(&dst, bytes).map_err(|e| Error::io(Some(dst), e))?;
    }
    Ok(())
}

/// Write generated `.class` files beside their originating `.java` source files (matching `OpenJDK`
/// `javac` behavior when `-d` is omitted: `<source_dir>/<SimpleOrNestedClassName>.class`).
fn write_classes_beside_sources(
    classes: &BTreeMap<String, Vec<u8>>,
    origins: &OutputOrigins,
    fallback_paths: &[PathBuf],
) -> Result<()> {
    let fallback_dir = fallback_paths
        .first()
        .map_or_else(|| Path::new("."), |p| source_file_dir(p));
    let mut ordered: Vec<_> = classes
        .iter()
        .map(|(name, bytes)| {
            let (dir, id) = origins
                .get(name)
                .map_or((fallback_dir, FileId::SYNTHETIC), |(dir, id)| {
                    (dir.as_path(), *id)
                });
            (id, dir, name, bytes)
        })
        .collect();
    ordered.sort_by_key(|&(id, ..)| id);
    for (_, dir, binary_name, bytes) in ordered {
        let simple_file = binary_name.rsplit('.').next().unwrap_or(binary_name);
        write_file_with_dir_fallback(&dir.join(format!("{simple_file}.class")), bytes)?;
    }
    Ok(())
}
