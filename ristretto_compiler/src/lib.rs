//! Pure-Rust Java 1.0–25 compiler and incremental analysis library targeting standard JVM bytecode
//! via `ristretto_classfile`.
//!
//! `ristretto_compiler` compiles Java source files or in-memory [`SourceUnit`]s with zero JVM
//! startup overhead, supports both [`ErrorFormat::Classic`] (`javac`-style) and
//! [`ErrorFormat::Annotated`] (labeled spans, diagnostic codes, and suggestions) diagnostics, and
//! provides an incremental [`Workspace`] / [`Analysis`] API for IDE and LSP queries.
//!
//! # Examples
//!
//! Parse standard `javac` flags into [`CompilerOptions`]:
//!
//! ```rust
//! use ristretto_compiler::{ColorMode, CompilerOptions, ErrorFormat, SourceVersion};
//!
//! let options = CompilerOptions::parse_javac_args(&[
//!     "--release",
//!     "21",
//!     "--error-format",
//!     "annotated",
//!     "--color",
//!     "never",
//!     "Main.java",
//! ])?;
//! assert_eq!(options.release, Some(SourceVersion::Java21));
//! assert_eq!(options.error_format, ErrorFormat::Annotated);
//! assert_eq!(options.color_mode, ColorMode::Never);
//! # Ok::<(), ristretto_compiler::Error>(())
//! ```
//!
//! Lex, parse, and render annotated syntax diagnostics without needing a JDK on disk:
//!
//! ```rust
//! use ristretto_compiler::{
//!     ColorMode, DiagnosticBag, ErrorFormat, FileId, SourceFile, SourceVersion, lexer, parser,
//!     render_diagnostics,
//! };
//!
//! let source = "public class Broken { int x = ; }";
//! let file_id = FileId(0);
//! let mut diagnostics = DiagnosticBag::new();
//! let tokens = lexer::lex(file_id, source, SourceVersion::Java25, &mut diagnostics);
//! let _unit = parser::parse(file_id, source, &tokens, SourceVersion::Java25, &mut diagnostics);
//! assert!(diagnostics.has_errors());
//!
//! let rendered = render_diagnostics(
//!     diagnostics.items(),
//!     &[SourceFile::new(file_id, "Broken.java", source)],
//!     ErrorFormat::Annotated,
//!     ColorMode::Never,
//! );
//! assert!(rendered.contains("error[J0002]"));
//! ```
//!
//! Compile Java source in memory against an installed JDK:
//!
//! ```rust,no_run
//! use ristretto_compiler::{
//!     ColorMode, Compiler, CompilerOptions, ErrorFormat, SourceUnit,
//! };
//!
//! let options = CompilerOptions {
//!     error_format: ErrorFormat::Annotated,
//!     color_mode: ColorMode::Auto,
//!     ..CompilerOptions::default()
//! };
//! let compiler = Compiler::new(options)?;
//! let unit = SourceUnit::from_class_name("Hello", "public class Hello {}");
//! let output = compiler.compile_sources(&[unit])?;
//! assert!(output.classes.contains_key("Hello"));
//! # Ok::<(), ristretto_compiler::Error>(())
//! ```
//!
//! Run incremental [`Workspace`] analysis for IDE / LSP features:
//!
//! ```rust,no_run
//! use ristretto_compiler::{CompilerOptions, MemoryFileSystem, Workspace};
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! let vfs = Arc::new(MemoryFileSystem::new());
//! let mut workspace = Workspace::new(CompilerOptions::default(), vfs)?;
//! workspace.set_file("Main.java", "public class Main { int answer() { return 42; } }");
//! let analysis = workspace.analysis();
//! if let Some(file_id) = analysis.file_id(Path::new("Main.java")) {
//!     assert!(analysis.diagnostics(file_id).is_empty());
//! }
//! # Ok::<(), ristretto_compiler::Error>(())
//! ```
//!
//! # Standalone Limitations
//!
//! - **Annotation processors & plugins:** `-processor`, `-processorpath`, `-proc:only`,
//!   `-proc:full`, and `-Xplugin` require attaching an [`AnnotationProcessorHost`] via
//!   [`Compiler::with_annotation_host`] (or using `ristretto_javac` with its `openjdk` fallback
//!   feature).
//! - **Preview & `OpenJDK`-only flags:** `--enable-preview`, `DocLint` checks (other than
//!   `-Xdoclint:none`), `-m`/`--module`, and `-Xpkginfo` are not executed standalone.
//! - **Source encodings:** [`encoding::SourceEncoding`] supports `UTF-8`, `US-ASCII`,
//!   `ISO-8859-1`, `UTF-16`, `UTF-16BE`, `UTF-16LE`, and `windows-1252` (`Cp1252`).

#![forbid(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::indexing_slicing,
        reason = "tests use direct indexing on small slices"
    )
)]

pub mod ast;
pub mod classpath;
pub mod codegen;
pub mod diagnostic;
pub mod driver;
pub mod encoding;
pub mod error;
pub mod intern;
pub mod lexer;
pub mod options;
pub mod parser;
pub mod sema;
pub mod sourcepath;
pub mod span;
pub mod types;
pub mod version;
pub mod vfs;
pub mod workspace;

pub use classpath::ClassPathIndex;
pub use codegen::EmittedClass;
pub use diagnostic::{
    Applicability, ColorMode, Diagnostic, DiagnosticBag, DiagnosticCode, DiagnosticDetail,
    ErrorFormat, Label, OverloadCandidateInfo, Severity, Suggestion, SuggestionEdit, UnusedKind,
    render_diagnostics,
};
pub use driver::{AnnotationProcessorHost, CompileOutput, Compiler, SourceUnit};
pub use error::{Error, Result};
pub use intern::{Interner, Symbol};
pub use options::{AddExport, CompilerOptions, DebugInfo, LintOptions, ProcMode};
pub use span::{FileId, LineCol, LineIndex, SourceFile, SourceText, Span, TextRange, TextSize};
pub use version::{ParseVersionError, SourceVersion, TargetVersion};
pub use vfs::{MemoryFileSystem, NativeFileSystem, OverlayFileSystem, VirtualFileSystem};
pub use workspace::{
    Analysis, CodeAction, CompletionItem, CompletionKind, DocumentSymbol, HoverInfo, SemanticToken,
    SemanticTokenKind, SymbolKind, TextEdit, Workspace,
};

/// Guard deeply-recursive AST passes against exhausting the default thread stack on native targets.
#[inline]
pub(crate) fn grow_stack<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(not(target_family = "wasm"))]
    {
        stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
    }
    #[cfg(target_family = "wasm")]
    {
        f()
    }
}

#[cfg(test)]
mod parser_smoke_tests {
    use super::*;
    use crate::ast::CompilationUnitKind;

    #[test]
    fn test_parse_java25_examples() {
        let samples = [
            // Java 25 compact source file with record + void main()
            r#"record Coffee(String name, int shots) {}

void main() {
    Object order = new Coffee("Ristretto", 2);
    String description = switch (order) {
        case Coffee(var name, var shots) when shots > 0 ->
            name + " with " + shots + " shots";
        case null, default -> "Something new";
    };
    IO.println(description);
}
"#,
            // Sealed classes + generics + lambdas + method refs + text blocks
            r#"package demo;
import module java.base;
import java.util.*;

public sealed interface Shape permits Circle, Rect {
    double area();
}
final class Circle implements Shape {
    private final double r;
    Circle(double r) {
        if (r < 0) throw new IllegalArgumentException();
        super();
        this.r = r;
    }
    public double area() {
        var list = List.of(1, 2, 3);
        list.stream().map(Object::toString).forEach(System.out::println);
        String block = """
                hello
                world
                """;
        return Math.PI * r * r + block.length();
    }
}
non-sealed class Rect implements Shape {
    public double area() { return 0.0; }
}
"#,
            // Module-info
            "open module demo.app {
    requires transitive java.xml;
    requires static java.sql;
    exports demo.api to demo.client, demo.test;
    opens demo.internal;
    uses java.util.spi.ToolProvider;
    provides java.util.spi.ToolProvider with demo.MyTool;
}
",
        ];

        for (idx, src) in samples.iter().enumerate() {
            let fid = FileId(u32::try_from(idx).unwrap_or(u32::MAX));
            let mut diags = DiagnosticBag::new();
            let stream = lexer::lex(fid, src, SourceVersion::Java25, &mut diags);
            let cu = parser::parse(fid, src, &stream, SourceVersion::Java25, &mut diags);
            assert!(
                !diags.has_errors(),
                "sample {idx} failed:\n{}",
                render_diagnostics(
                    diags.items(),
                    &[SourceFile::new(fid, "Test.java", *src)],
                    ErrorFormat::Annotated,
                    ColorMode::Never
                )
            );
            if idx == 0 {
                assert!(matches!(cu.kind, CompilationUnitKind::CompactSourceFile(_)));
            } else if idx == 2 {
                assert!(matches!(cu.kind, CompilationUnitKind::Modular(_)));
            }
        }
    }

    #[test]
    #[cfg(not(target_family = "wasm"))]
    fn test_parse_jdk25_src_zip_modules() {
        let Some(jdk_home) =
            ristretto_test_util::jdk::find_openjdk_25_home(&["javac"], &["lib/src.zip"])
        else {
            return;
        };
        let src_zip = jdk_home.join("lib").join("src.zip");
        let file = std::fs::File::open(&src_zip).expect("open src.zip");
        let mut archive = zip::ZipArchive::new(file).expect("zip");
        let mut sources = Vec::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).expect("entry");
            let name = entry.name().expect("entry name").into_owned();
            if (name.starts_with("java.xml/") || name.starts_with("jdk.compiler/"))
                && std::path::Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("java"))
            {
                let mut text = String::new();
                std::io::Read::read_to_string(&mut entry, &mut text).expect("read");
                sources.push((name, text));
            }
        }
        let t0 = std::time::Instant::now();
        let mut total_errors = 0usize;
        let mut first_errors = Vec::new();
        for (idx, (name, text)) in sources.iter().enumerate() {
            let fid = FileId(u32::try_from(idx).unwrap_or(u32::MAX));
            let mut diags = DiagnosticBag::new();
            let stream = lexer::lex(fid, text, SourceVersion::Java25, &mut diags);
            let _cu = parser::parse(fid, text, &stream, SourceVersion::Java25, &mut diags);
            if diags.has_errors() {
                total_errors += diags.error_count();
                if first_errors.len() < 15 {
                    let sf = SourceFile::new(fid, name.as_str(), text.clone());
                    first_errors.push(render_diagnostics(
                        &diags.items()[..diags.items().len().min(3)],
                        &[sf],
                        ErrorFormat::Classic,
                        ColorMode::Never,
                    ));
                }
            }
        }
        let dt = t0.elapsed();
        eprintln!(
            "Parsed {} files in {:.3}s ({total_errors} errors)",
            sources.len(),
            dt.as_secs_f64()
        );
        assert_eq!(
            total_errors,
            0,
            "Parse errors:\n{}",
            first_errors.join("\n---\n")
        );
    }
}
