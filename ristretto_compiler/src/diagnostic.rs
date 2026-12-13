//! Compiler diagnostics with configurable classic and annotated renderers.

use crate::span::{FileId, LineCol, SourceFile, Span, TextRange};
use anstyle::{AnsiColor, Color, Style};
use std::fmt::{self, Display, Formatter, Write};

/// Severity of a compiler diagnostic.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Severity {
    /// Fatal compilation error preventing classfile emission.
    Error,
    /// Non-fatal compiler warning (promoted to error under `-Werror`).
    Warning,
    /// Informational note.
    Note,
}

/// Output format for rendered compiler diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ErrorFormat {
    /// Classic format (`File.java:line: error: msg`, source line, caret `^`, summary).
    #[default]
    Classic,
    /// Annotated format (`error[Jxxxx]: msg`, line gutters, multi-span underlines, notes/help).
    Annotated,
}

impl std::str::FromStr for ErrorFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "classic" => Ok(Self::Classic),
            "annotated" => Ok(Self::Annotated),
            other => Err(format!(
                "invalid error format '{other}'; expected 'classic' or 'annotated'"
            )),
        }
    }
}

/// ANSI color emission policy for annotated diagnostics.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ColorMode {
    /// Emit ANSI colors when writing to an interactive terminal (respecting `NO_COLOR` and `CLICOLOR_FORCE`).
    #[default]
    Auto,
    /// Always emit ANSI color escape sequences.
    Always,
    /// Never emit ANSI color escape sequences.
    Never,
}

impl std::str::FromStr for ColorMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "always" => Ok(Self::Always),
            "never" => Ok(Self::Never),
            other => Err(format!(
                "invalid color mode '{other}'; expected 'auto', 'always', or 'never'"
            )),
        }
    }
}

impl ColorMode {
    /// Resolve whether ANSI styling should be emitted.
    #[must_use]
    pub fn use_color(self) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => {
                if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
                    return false;
                }
                if std::env::var_os("CLICOLOR_FORCE").is_some_and(|v| !v.is_empty() && v != "0") {
                    return true;
                }
                std::io::IsTerminal::is_terminal(&std::io::stderr())
            }
        }
    }
}

/// Stable diagnostic identifier (e.g. `J0001` for syntax, `J0100` for resolution, `J0200` for typing).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DiagnosticCode(pub &'static str);

impl DiagnosticCode {
    /// Lexical error (invalid literal, unclosed string/comment, invalid escape).
    pub const LEX: Self = Self("J0001");
    /// Syntax / parse error.
    pub const SYNTAX: Self = Self("J0002");
    /// Unsupported language feature for the configured `-source` / `--release`.
    pub const VERSION: Self = Self("J0003");
    /// Unresolved symbol (type, variable, method, package, or module).
    pub const UNRESOLVED: Self = Self("J0100");
    /// Duplicate declaration in the same scope.
    pub const DUPLICATE: Self = Self("J0101");
    /// Inaccessible type or member (visibility / JPMS export violation).
    pub const ACCESS: Self = Self("J0102");
    /// Cyclic inheritance or annotation containment.
    pub const CYCLE: Self = Self("J0103");
    /// Type mismatch or incompatible conversion.
    pub const TYPE_MISMATCH: Self = Self("J0200");
    /// Invalid method invocation, arity, or ambiguous overload.
    pub const OVERLOAD: Self = Self("J0201");
    /// Invalid override, missing abstract implementation, or incompatible return/throws.
    pub const OVERRIDE: Self = Self("J0202");
    /// Invalid modifier combination or illegal declaration structure.
    pub const MODIFIER: Self = Self("J0203");
    /// Sealed hierarchy, record, enum, or pattern exhaustiveness/dominance error.
    pub const HIERARCHY: Self = Self("J0204");
    /// Definite assignment, definite unassignment, or effectively-final violation.
    pub const FLOW: Self = Self("J0300");
    /// Unreachable statement or missing return statement.
    pub const REACHABILITY: Self = Self("J0301");
    /// Unreported checked exception.
    pub const EXCEPTION: Self = Self("J0302");
    /// Compiler warning (unchecked, deprecation, rawtypes, fallthrough, etc.).
    pub const WARNING: Self = Self("J0400");
    /// General compiler error.
    pub const GENERAL: Self = Self("J0999");

    /// All known diagnostic codes in ascending order.
    pub const ALL: &'static [Self] = &[
        Self::LEX,
        Self::SYNTAX,
        Self::VERSION,
        Self::UNRESOLVED,
        Self::DUPLICATE,
        Self::ACCESS,
        Self::CYCLE,
        Self::TYPE_MISMATCH,
        Self::OVERLOAD,
        Self::OVERRIDE,
        Self::MODIFIER,
        Self::HIERARCHY,
        Self::FLOW,
        Self::REACHABILITY,
        Self::EXCEPTION,
        Self::WARNING,
        Self::GENERAL,
    ];

    /// Look up a [`DiagnosticCode`] by its string code (case-insensitive, e.g. `"J0200"`).
    #[must_use]
    pub fn from_str_code(code: &str) -> Option<Self> {
        let trimmed = code.trim();
        Self::ALL
            .iter()
            .copied()
            .find(|c| c.0.eq_ignore_ascii_case(trimmed))
    }

    /// Return a detailed explanation and fix guide for this diagnostic code (`--explain`).
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Each diagnostic code carries its own multiline explanation and example"
    )]
    pub const fn explain(self) -> &'static str {
        match self.0.as_bytes() {
            b"J0001" => {
                "J0001: Lexical error\n\n\
The lexer encountered an invalid token, malformed numeric or character literal,\n\
illegal escape sequence, or unclosed string, text block, or comment.\n\n\
Example:\n    String s = \"unterminated;\n\n\
Fix: Close string/comment delimiters and verify numeric suffixes and escape sequences."
            }
            b"J0002" => {
                "J0002: Syntax error\n\n\
The source code does not conform to the Java grammar at the highlighted location.\n\
Common causes include a missing semicolon, unmatched brace or parenthesis, or an\n\
expression used where a statement is required.\n\n\
Fix: Check the highlighted token and any unclosed opening delimiter."
            }
            b"J0003" => {
                "J0003: Unsupported language feature for target release\n\n\
The source uses a Java feature introduced in a newer release than the active\n\
`-source` or `--release` setting (for example, `var` before Java 10, `record`\n\
before Java 16, or pattern `switch` before Java 21).\n\n\
Fix: Compile with a newer `--release` / `-source` flag or rewrite using older syntax."
            }
            b"J0100" => {
                "J0100: Unresolved symbol\n\n\
A referenced class, interface, method, field, local variable, package, or module\n\
could not be found in the current scope, imports, or classpath.\n\n\
Fix: Add the missing `import` statement, declare the identifier, check spelling,\n\
or ensure the defining dependency is on `-cp` / `--module-path`."
            }
            b"J0101" => {
                "J0101: Duplicate declaration\n\n\
Two declarations in the same scope share the same name or erased method signature.\n\n\
Fix: Rename one of the declarations, change its parameter types, or remove the duplicate."
            }
            b"J0102" => {
                "J0102: Inaccessible symbol or illegal static access\n\n\
Code attempted to access a `private`, package-private, or `protected` member from\n\
outside its permitted visibility, reference an instance member from a `static`\n\
context, or use a type from a JPMS module that is not read or exported.\n\n\
Fix: Widen visibility, add `requires`/`exports` in `module-info.java`, or use an instance."
            }
            b"J0103" => {
                "J0103: Cyclic inheritance or dependency\n\n\
A class, interface, annotation element, or JPMS module depends on itself directly\n\
or transitively.\n\n\
Fix: Break the inheritance, annotation, or `requires` cycle."
            }
            b"J0200" => {
                "J0200: Incompatible types\n\n\
An expression's type cannot be converted to the required target type, or a generic\n\
type argument violates its declared arity or bounds.\n\n\
Example:\n    int n = \"42\";\n\n\
Fix: Convert the value explicitly (e.g., `Integer.parseInt(\"42\")`) or adjust the\n\
declared variable/return/generic type."
            }
            b"J0201" => {
                "J0201: Invalid or ambiguous method/constructor invocation\n\n\
No accessible overload matches the supplied argument count and types, or two or\n\
more applicable overloads are equally specific.\n\n\
Fix: Adjust argument types/count, add an explicit cast, or use a typed lambda."
            }
            b"J0202" => {
                "J0202: Invalid method override or hiding\n\n\
A method violates JLS override rules (weaker access, incompatible return type,\n\
broader checked `throws`, overriding a `final` method, or `@Override` with no\n\
matching supertype method), or a concrete class omits an abstract method.\n\n\
Fix: Match the supertype signature or implement all inherited abstract methods."
            }
            b"J0203" => {
                "J0203: Illegal modifier or declaration structure\n\n\
A declaration combines incompatible modifiers (such as `abstract final` or\n\
`sealed final`), places a modifier where it is disallowed, or violates record /\n\
annotation / `@SafeVarargs` declaration rules.\n\n\
Fix: Remove or replace the conflicting modifier."
            }
            b"J0204" => {
                "J0204: Hierarchy, sealed, enum, or switch pattern error\n\n\
A `sealed`/`non-sealed`/`permits` declaration, enum/record hierarchy, or pattern\n\
`switch` exhaustiveness/dominance constraint was violated.\n\n\
Fix: Update `permits`/subtype modifiers or add missing `case` / `default` branches."
            }
            b"J0300" => {
                "J0300: Definite assignment or effectively-final flow error\n\n\
A local variable or blank `final` field was read before being definitely assigned,\n\
assigned more than once, or captured by a lambda/inner class while mutated.\n\n\
Fix: Initialize the variable on all paths before use and avoid mutating captured locals."
            }
            b"J0301" => {
                "J0301: Reachability or missing return error\n\n\
A statement can never execute (for example, code after `return`/`throw`), a\n\
non-`void` method can complete without returning a value, or an initializer cannot\n\
complete normally.\n\n\
Fix: Remove dead code or ensure every path returns a value or throws."
            }
            b"J0302" => {
                "J0302: Unreported or unreachable checked exception\n\n\
A checked exception is thrown without being caught or declared in `throws`, or a\n\
`catch` clause catches an exception that was already caught or is never thrown.\n\n\
Fix: Wrap the call in `try`/`catch`, add `throws`, or reorder/remove the `catch` clause."
            }
            b"J0400" => {
                "J0400: Compiler lint warning\n\n\
A `-Xlint` or deprecation check flagged potentially unsafe or obsolete code\n\
(for example, `unchecked`, `rawtypes`, `deprecation`, `serial`, `fallthrough`, `cast`).\n\n\
Fix: Address the underlying warning or suppress locally with `@SuppressWarnings(...)`."
            }
            _ => {
                "J0999: General compiler error\n\n\
An option, classpath, or driver-level compilation error occurred."
            }
        }
    }
}

impl Display for DiagnosticCode {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// Secondary span annotation attached to a [`Diagnostic`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Label {
    /// Source location highlighted by this label.
    pub span: Span,
    /// Explanatory message rendered under the span.
    pub message: String,
    /// Whether this label is the primary error span (`^^^`) vs secondary context (`---`).
    pub primary: bool,
}

impl Label {
    /// Create a primary label.
    #[must_use]
    pub fn primary(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
            primary: true,
        }
    }

    /// Create a secondary context label.
    #[must_use]
    pub fn secondary(span: Span, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
            primary: false,
        }
    }
}

/// Confidence level for a machine-applicable [`Suggestion`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Applicability {
    /// Safe to apply automatically without changing user intent.
    MachineApplicable,
    /// Likely right, but may require human verification (e.g., typo rename).
    MaybeIncorrect,
    /// Replacement contains placeholders (e.g., `/* TODO */`) the user must fill in.
    HasPlaceholders,
    /// Applicability not classified.
    Unspecified,
}

/// A structured source-code replacement suggestion attached to a [`Diagnostic`].
///
/// Rendered inline as a code-diff preview in `ErrorFormat::Annotated` and exposed as LSP code actions
/// by [`crate::Analysis::code_actions_at`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Suggestion {
    /// Span of source text to replace (may be empty for pure insertion).
    pub span: Span,
    /// Replacement text to substitute for `span`.
    pub replacement: String,
    /// Short human-readable description of the fix (used as quick-fix title and `help:` header).
    pub message: String,
    /// Confidence / safety classification for automated application.
    pub applicability: Applicability,
}

impl Suggestion {
    /// Create a structured replacement suggestion.
    #[must_use]
    pub fn new(
        span: Span,
        replacement: impl Into<String>,
        message: impl Into<String>,
        applicability: Applicability,
    ) -> Self {
        Self {
            span,
            replacement: replacement.into(),
            message: message.into(),
            applicability,
        }
    }
}

/// A structured compiler diagnostic usable by both CLI renderers and LSP clients.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    /// Diagnostic severity.
    pub severity: Severity,
    /// Stable diagnostic code.
    pub code: DiagnosticCode,
    /// Primary location of the diagnostic (may be [`Span::SYNTHETIC`] for global errors).
    pub span: Span,
    /// Primary concise diagnostic message (aligned with classic phrasing).
    pub message: String,
    /// Optional classic detail lines (e.g., `symbol:   class Foo`, `location: class Main`).
    pub details: Vec<String>,
    /// Additional primary/secondary labeled spans (rendered in `annotated` mode and LSP related info).
    pub labels: Vec<Label>,
    /// Optional explanatory notes (`= note: ...`).
    pub notes: Vec<String>,
    /// Optional actionable fix hint (`= help: ...`).
    pub help: Option<String>,
    /// Structured source-code fix suggestions (rendered inline in `annotated` mode and exposed to LSP).
    pub suggestions: Vec<Suggestion>,
    /// Optional lint category name (e.g., `"unchecked"`, `"deprecation"`, `"rawtypes"`).
    pub lint: Option<&'static str>,
}

impl Diagnostic {
    /// Create a new error diagnostic at `span`.
    #[must_use]
    pub fn error(code: DiagnosticCode, span: Span, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code,
            span,
            message: message.into(),
            details: Vec::new(),
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
            suggestions: Vec::new(),
            lint: None,
        }
    }

    /// Create a new warning diagnostic at `span`.
    #[must_use]
    pub fn warning(lint: Option<&'static str>, span: Span, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            code: DiagnosticCode::WARNING,
            span,
            message: message.into(),
            details: Vec::new(),
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
            suggestions: Vec::new(),
            lint,
        }
    }

    /// Attach a `classic`-style indented detail line (e.g. `symbol:   variable x`).
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.details.push(detail.into());
        self
    }

    /// Attach a labeled span.
    #[must_use]
    pub fn with_label(mut self, label: Label) -> Self {
        self.labels.push(label);
        self
    }

    /// Attach a `= note:` message.
    #[must_use]
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }

    /// Attach a `= help:` suggestion.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    /// Attach a structured source-code replacement [`Suggestion`].
    #[must_use]
    pub fn with_suggestion(mut self, suggestion: Suggestion) -> Self {
        self.suggestions.push(suggestion);
        self
    }
}

/// Ordered collection of diagnostics accumulated during compilation.
#[derive(Clone, Debug, Default)]
pub struct DiagnosticBag {
    diagnostics: Vec<Diagnostic>,
}

impl DiagnosticBag {
    /// Create an empty diagnostic bag.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a diagnostic.
    pub fn push(&mut self, diagnostic: Diagnostic) {
        self.diagnostics.push(diagnostic);
    }

    /// Append a batch of diagnostics.
    pub fn extend(&mut self, other: impl IntoIterator<Item = Diagnostic>) {
        self.diagnostics.extend(other);
    }

    /// Return all diagnostics in insertion order.
    #[must_use]
    pub fn items(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Consume the bag and return all diagnostics.
    #[must_use]
    pub fn into_vec(self) -> Vec<Diagnostic> {
        self.diagnostics
    }

    /// Return the number of error diagnostics.
    #[must_use]
    pub fn error_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Error)
            .count()
    }

    /// Return the number of warning diagnostics.
    #[must_use]
    pub fn warning_count(&self) -> usize {
        self.diagnostics
            .iter()
            .filter(|d| d.severity == Severity::Warning)
            .count()
    }

    /// Return `true` if any error diagnostic has been recorded.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == Severity::Error)
    }

    /// Sort diagnostics deterministically by `(file, offset, severity, message)` and deduplicate exact duplicates.
    pub fn sort_and_dedup(&mut self) {
        self.diagnostics.sort_by(|a, b| {
            (a.span.file, a.span.range.start, a.severity, &a.message).cmp(&(
                b.span.file,
                b.span.range.start,
                b.severity,
                &b.message,
            ))
        });
        self.diagnostics.dedup();
    }

    /// Promote all warnings to errors (used for `-Werror`).
    pub fn promote_warnings_to_errors(&mut self) {
        for diag in &mut self.diagnostics {
            if diag.severity == Severity::Warning {
                diag.severity = Severity::Error;
            }
        }
    }

    /// Remove all warnings (used for `-nowarn`).
    pub fn suppress_warnings(&mut self) {
        self.diagnostics.retain(|d| d.severity != Severity::Warning);
    }

    /// Truncate accumulated diagnostics back to `len` (used to roll back speculative checks).
    pub fn truncate(&mut self, len: usize) {
        self.diagnostics.truncate(len);
    }
}

/// Render a list of diagnostics in either `classic` or `annotated` format.
#[must_use]
pub fn render_diagnostics(
    diagnostics: &[Diagnostic],
    files: &[SourceFile],
    format: ErrorFormat,
    color: ColorMode,
) -> String {
    match format {
        ErrorFormat::Classic => render_classic(diagnostics, files),
        ErrorFormat::Annotated => render_annotated(diagnostics, files, color.use_color()),
    }
}

/// Render a truncated list of diagnostics along with any omitted-count note and true total summary.
#[must_use]
pub fn render_diagnostics_with_totals(
    visible: &[Diagnostic],
    files: &[SourceFile],
    format: ErrorFormat,
    color: ColorMode,
    total_errors: usize,
    total_warnings: usize,
) -> String {
    match format {
        ErrorFormat::Classic => {
            render_classic_with_totals(visible, files, Some((total_errors, total_warnings)))
        }
        ErrorFormat::Annotated => render_annotated_with_totals(
            visible,
            files,
            color.use_color(),
            Some((total_errors, total_warnings)),
        ),
    }
}

fn find_file(files: &[SourceFile], id: FileId) -> Option<&SourceFile> {
    if id.is_synthetic() {
        return None;
    }
    files
        .get(id.index())
        .filter(|f| f.id == id)
        .or_else(|| files.iter().find(|f| f.id == id))
}

/// Render diagnostics in classic format.
#[must_use]
pub fn render_classic(diagnostics: &[Diagnostic], files: &[SourceFile]) -> String {
    render_classic_with_totals(diagnostics, files, None)
}

fn render_classic_with_totals(
    diagnostics: &[Diagnostic],
    files: &[SourceFile],
    totals: Option<(usize, usize)>,
) -> String {
    let mut out = String::new();
    let mut errors = 0usize;
    let mut warnings = 0usize;

    for diag in diagnostics {
        let kind = match diag.severity {
            Severity::Error => {
                errors += 1;
                "error"
            }
            Severity::Warning => {
                warnings += 1;
                "warning"
            }
            Severity::Note => "note",
        };
        let lint_prefix = diag
            .lint
            .map_or_else(String::new, |name| format!("[{name}] "));

        if let Some(file) = find_file(files, diag.span.file) {
            let pos = file.line_col(diag.span.range.start);
            let _ = writeln!(
                out,
                "{}:{}: {kind}: {lint_prefix}{}",
                file.path.display(),
                pos.line,
                diag.message
            );
            let line_str = file.line_text(pos.line);
            let _ = writeln!(out, "{line_str}");
            let mut caret_line = String::new();
            for ch in line_str.chars().take(pos.column.saturating_sub(1) as usize) {
                if ch == '\t' {
                    caret_line.push('\t');
                } else {
                    for _ in 0..char_display_width(ch) {
                        caret_line.push(' ');
                    }
                }
            }
            caret_line.push('^');
            let _ = writeln!(out, "{caret_line}");
        } else {
            let _ = writeln!(out, "{kind}: {lint_prefix}{}", diag.message);
        }

        for detail in &diag.details {
            let _ = writeln!(out, "  {detail}");
        }
    }

    let (reported_errors, reported_warnings) = totals.unwrap_or((errors, warnings));
    if reported_errors > errors {
        let omitted = reported_errors - errors;
        let _ = writeln!(
            out,
            "note: {omitted} additional {} omitted (increase with -Xmaxerrs)",
            if omitted == 1 { "error" } else { "errors" }
        );
    }
    if reported_warnings > warnings {
        let omitted = reported_warnings - warnings;
        let _ = writeln!(
            out,
            "note: {omitted} additional {} omitted (increase with -Xmaxwarns)",
            if omitted == 1 { "warning" } else { "warnings" }
        );
    }

    if reported_errors > 0 {
        let _ = writeln!(
            out,
            "{reported_errors} {}",
            if reported_errors == 1 {
                "error"
            } else {
                "errors"
            }
        );
    }
    if reported_warnings > 0 {
        let _ = writeln!(
            out,
            "{reported_warnings} {}",
            if reported_warnings == 1 {
                "warning"
            } else {
                "warnings"
            }
        );
    }
    out
}

/// Render diagnostics in annotated multi-span format using [`anstyle`].
#[must_use]
pub fn render_annotated(
    diagnostics: &[Diagnostic],
    files: &[SourceFile],
    use_color: bool,
) -> String {
    render_annotated_with_totals(diagnostics, files, use_color, None)
}

#[expect(
    clippy::too_many_lines,
    reason = "annotated-style multi-span diagnostic renderer keeps gutter, multi-line spans, and suggestion diffs together"
)]
fn render_annotated_with_totals(
    diagnostics: &[Diagnostic],
    files: &[SourceFile],
    use_color: bool,
    totals: Option<(usize, usize)>,
) -> String {
    let mut out = String::new();
    let mut errors = 0usize;
    let mut warnings = 0usize;

    let style_if = |style: Style| if use_color { style } else { Style::new() };
    let bold = style_if(Style::new().bold());
    let err_style = style_if(
        Style::new()
            .bold()
            .fg_color(Some(Color::Ansi(AnsiColor::Red))),
    );
    let warn_style = style_if(
        Style::new()
            .bold()
            .fg_color(Some(Color::Ansi(AnsiColor::Yellow))),
    );
    let note_style = style_if(
        Style::new()
            .bold()
            .fg_color(Some(Color::Ansi(AnsiColor::Cyan))),
    );
    let blue = style_if(
        Style::new()
            .bold()
            .fg_color(Some(Color::Ansi(AnsiColor::Blue))),
    );
    let help_style = style_if(
        Style::new()
            .bold()
            .fg_color(Some(Color::Ansi(AnsiColor::Green))),
    );

    for diag in diagnostics {
        let (sev_label, sev_style) = match diag.severity {
            Severity::Error => {
                errors += 1;
                ("error", err_style)
            }
            Severity::Warning => {
                warnings += 1;
                ("warning", warn_style)
            }
            Severity::Note => ("note", note_style),
        };

        let _ = writeln!(
            out,
            "{sev_style}{sev_label}[{}]{sev_style:#}{bold}: {}{bold:#}",
            diag.code, diag.message
        );

        let mut all_labels: Vec<Label> = Vec::new();
        if !diag.span.file.is_synthetic() {
            let primary_msg = diag
                .labels
                .iter()
                .find(|l| l.primary)
                .map_or_else(String::new, |l| l.message.clone());
            all_labels.push(Label::primary(diag.span, primary_msg));
        }
        for label in &diag.labels {
            if !label.primary || label.span != diag.span {
                all_labels.push(label.clone());
            }
        }

        // Compute gutter width across all referenced start and end line numbers (labels + suggestions).
        let mut max_line: u32 = 1;
        for label in &all_labels {
            if let Some(file) = find_file(files, label.span.file) {
                max_line = max_line.max(file.line_col(label.span.range.start).line);
                if !label.span.range.is_empty() {
                    let end_off = label.span.range.end.saturating_sub(1);
                    max_line = max_line.max(file.line_col(end_off).line);
                }
            }
        }
        for sugg in &diag.suggestions {
            if let Some(file) = find_file(files, sugg.span.file) {
                max_line = max_line.max(file.line_col(sugg.span.range.start).line);
            }
        }
        let gutter_width = max_line.to_string().len().max(1);
        let pad = " ".repeat(gutter_width);

        for (idx, label) in all_labels.iter().enumerate() {
            let Some(file) = find_file(files, label.span.file) else {
                continue;
            };
            let start_lc = file.line_col(label.span.range.start);
            let end_lc = if label.span.range.is_empty() {
                start_lc
            } else {
                file.line_col(label.span.range.end.saturating_sub(1))
            };
            let arrow = if idx == 0 { "-->" } else { ":::" };
            let _ = writeln!(
                out,
                "{pad}{blue}{arrow}{blue:#} {}:{}:{}",
                file.path.display(),
                start_lc.line,
                start_lc.column
            );
            let _ = writeln!(out, "{pad} {blue}|{blue:#}");

            let marker = if label.primary { '^' } else { '-' };
            let marker_style = if label.primary { sev_style } else { blue };
            if end_lc.line > start_lc.line {
                render_multiline_label(
                    &mut out,
                    file,
                    start_lc,
                    end_lc,
                    &label.message,
                    gutter_width,
                    &pad,
                    blue,
                    marker_style,
                    marker,
                );
            } else {
                let raw_line = file.line_text(start_lc.line);
                let expanded = expand_tabs(raw_line);
                let _ = writeln!(
                    out,
                    "{blue}{:>width$} |{blue:#} {expanded}",
                    start_lc.line,
                    width = gutter_width
                );
                let start_col =
                    expanded_display_col(raw_line, start_lc.column.saturating_sub(1) as usize);
                let underline_len =
                    compute_underline_width(file, raw_line, start_lc, label.span.range);
                let prefix = " ".repeat(start_col);
                let underline: String = std::iter::repeat_n(marker, underline_len).collect();
                if label.message.is_empty() {
                    let _ = writeln!(
                        out,
                        "{pad} {blue}|{blue:#} {prefix}{marker_style}{underline}{marker_style:#}"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "{pad} {blue}|{blue:#} {prefix}{marker_style}{underline} {}{marker_style:#}",
                        label.message
                    );
                }
            }
        }

        if !all_labels.is_empty() {
            let _ = writeln!(out, "{pad} {blue}|{blue:#}");
        }

        for detail in &diag.details {
            let _ = writeln!(
                out,
                "{pad} {blue}={blue:#} {note_style}note{note_style:#}: {detail}"
            );
        }
        for note in &diag.notes {
            let _ = writeln!(
                out,
                "{pad} {blue}={blue:#} {note_style}note{note_style:#}: {note}"
            );
        }
        if let Some(help) = &diag.help {
            let _ = writeln!(
                out,
                "{pad} {blue}={blue:#} {help_style}help{help_style:#}: {help}"
            );
        }
        let suppress_first_sugg_header = diag.help.is_some() && diag.suggestions.len() == 1;
        for (idx, sugg) in diag.suggestions.iter().enumerate() {
            render_annotated_suggestion(
                &mut out,
                files,
                sugg,
                gutter_width,
                &pad,
                blue,
                help_style,
                !(suppress_first_sugg_header && idx == 0),
            );
        }
        out.push('\n');
    }

    let (reported_errors, reported_warnings) = totals.unwrap_or((errors, warnings));
    if reported_errors > errors {
        let omitted = reported_errors - errors;
        let _ = writeln!(
            out,
            "{note_style}note{note_style:#}: {omitted} additional {} omitted (increase with -Xmaxerrs)",
            if omitted == 1 { "error" } else { "errors" }
        );
    }
    if reported_warnings > warnings {
        let omitted = reported_warnings - warnings;
        let _ = writeln!(
            out,
            "{note_style}note{note_style:#}: {omitted} additional {} omitted (increase with -Xmaxwarns)",
            if omitted == 1 { "warning" } else { "warnings" }
        );
    }

    if reported_errors > 0 {
        let _ = writeln!(
            out,
            "{err_style}error{err_style:#}{bold}: aborting due to {reported_errors} previous {}{bold:#}",
            if reported_errors == 1 {
                "error"
            } else {
                "errors"
            }
        );
    } else if reported_warnings > 0 {
        let _ = writeln!(
            out,
            "{warn_style}warning{warn_style:#}{bold}: {reported_warnings} {} emitted{bold:#}",
            if reported_warnings == 1 {
                "warning"
            } else {
                "warnings"
            }
        );
    }

    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "Multi-line annotated span renderer needs gutter geometry and ANSI styles"
)]
fn render_multiline_label(
    out: &mut String,
    file: &SourceFile,
    start_lc: LineCol,
    end_lc: LineCol,
    message: &str,
    gutter_width: usize,
    pad: &str,
    blue: Style,
    marker_style: Style,
    marker: char,
) {
    let first_line = expand_tabs(file.line_text(start_lc.line));
    let _ = writeln!(
        out,
        "{blue}{:>width$} |{blue:#} {marker_style}/{marker_style:#} {first_line}",
        start_lc.line,
        width = gutter_width
    );
    let span_lines = end_lc.line.saturating_sub(start_lc.line);
    if span_lines <= 3 {
        for line_no in (start_lc.line + 1)..end_lc.line {
            let text = expand_tabs(file.line_text(line_no));
            let _ = writeln!(
                out,
                "{blue}{line_no:>gutter_width$} |{blue:#} {marker_style}|{marker_style:#} {text}"
            );
        }
    } else {
        let _ = writeln!(out, "{blue}...{blue:#}");
    }
    let raw_end = file.line_text(end_lc.line);
    let end_line = expand_tabs(raw_end);
    let _ = writeln!(
        out,
        "{blue}{:>width$} |{blue:#} {marker_style}|{marker_style:#} {end_line}",
        end_lc.line,
        width = gutter_width
    );
    let end_col = expanded_display_col(raw_end, end_lc.column as usize).max(1);
    let bar = "_".repeat(end_col);
    if message.is_empty() {
        let _ = writeln!(
            out,
            "{pad} {blue}|{blue:#} {marker_style}|{bar}{marker}{marker_style:#}"
        );
    } else {
        let _ = writeln!(
            out,
            "{pad} {blue}|{blue:#} {marker_style}|{bar}{marker} {message}{marker_style:#}"
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Annotated inline code-diff suggestion renderer needs gutter geometry, styles, and header control"
)]
fn render_annotated_suggestion(
    out: &mut String,
    files: &[SourceFile],
    sugg: &Suggestion,
    gutter_width: usize,
    pad: &str,
    blue: Style,
    help_style: Style,
    print_header: bool,
) {
    let Some(file) = find_file(files, sugg.span.file) else {
        if print_header {
            let _ = writeln!(
                out,
                "{pad} {blue}={blue:#} {help_style}help{help_style:#}: {}",
                sugg.message
            );
        }
        return;
    };
    if print_header {
        let _ = writeln!(
            out,
            "{pad} {blue}={blue:#} {help_style}help{help_style:#}: {}",
            sugg.message
        );
    }
    let start_lc = file.line_col(sugg.span.range.start);
    let end_lc = file.line_col(sugg.span.range.end);
    if sugg.replacement.contains('\n') || end_lc.line > start_lc.line {
        for line in sugg.replacement.trim_matches('\n').lines() {
            let _ = writeln!(
                out,
                "{pad} {blue}|{blue:#} {help_style}+ {line}{help_style:#}"
            );
        }
        return;
    }
    let raw_line = file.line_text(start_lc.line);
    let start_char = start_lc.column.saturating_sub(1) as usize;
    let end_char = end_lc.column.saturating_sub(1) as usize;
    let byte_start = raw_line
        .char_indices()
        .nth(start_char)
        .map_or(raw_line.len(), |(idx, _)| idx);
    let byte_end = raw_line
        .char_indices()
        .nth(end_char)
        .map_or(raw_line.len(), |(idx, _)| idx)
        .max(byte_start);
    let mut patched = raw_line.to_owned();
    patched.replace_range(byte_start..byte_end, &sugg.replacement);
    let expanded_patched = expand_tabs(&patched);
    let _ = writeln!(
        out,
        "{blue}{:>width$} |{blue:#} {expanded_patched}",
        start_lc.line,
        width = gutter_width
    );
    let col_offset = expanded_display_col(raw_line, start_char);
    let repl_width = display_width_str(&expand_tabs(&sugg.replacement)).max(1);
    let marker = if sugg.span.range.is_empty() { '+' } else { '~' };
    let underline: String = std::iter::repeat_n(marker, repl_width).collect();
    let prefix = " ".repeat(col_offset);
    let _ = writeln!(
        out,
        "{pad} {blue}|{blue:#} {prefix}{help_style}{underline}{help_style:#}"
    );
}

/// Terminal display cell width for a Unicode scalar value (zero-dependency East Asian / combining table).
#[must_use]
pub const fn char_display_width(ch: char) -> usize {
    let cp = ch as u32;
    if cp < 0x20 || (0x7F..0xA0).start <= cp && cp < (0x7F..0xA0).end {
        return 0;
    }
    // Combining diacritical marks, zero-width joiners/spaces, variation selectors.
    if matches!(
        cp,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xFEFF
            | 0xE0100..=0xE01EF
    ) {
        return 0;
    }
    // East Asian Wide / Fullwidth CJK, Hangul, Kana, and common emoji blocks.
    if matches!(
        cp,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0x303E
            | 0x3040..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1FAFF
            | 0x20000..=0x3FFFD
    ) {
        return 2;
    }
    1
}

fn display_width_str(s: &str) -> usize {
    s.chars().map(char_display_width).sum()
}

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + 8);
    let mut col = 0usize;
    for ch in line.chars() {
        if ch == '\t' {
            let spaces = 4 - (col % 4);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push(ch);
            col += char_display_width(ch);
        }
    }
    out
}

fn expanded_display_col(raw_line: &str, char_index: usize) -> usize {
    let mut col = 0usize;
    for ch in raw_line.chars().take(char_index) {
        if ch == '\t' {
            col += 4 - (col % 4);
        } else {
            col += char_display_width(ch);
        }
    }
    col
}

fn compute_underline_width(
    file: &SourceFile,
    raw_line: &str,
    start_lc: LineCol,
    range: TextRange,
) -> usize {
    if range.is_empty() {
        return 1;
    }
    let start_char = start_lc.column.saturating_sub(1) as usize;
    let end_lc = file.line_col(range.end);
    let end_char = if end_lc.line == start_lc.line && end_lc.column > start_lc.column {
        end_lc.column.saturating_sub(1) as usize
    } else {
        raw_line.chars().count()
    };
    let start_col = expanded_display_col(raw_line, start_char);
    let end_col = expanded_display_col(raw_line, end_char);
    end_col.saturating_sub(start_col).max(1)
}

/// Find the closest candidate identifier to `target` using Damerau-Levenshtein edit distance.
///
/// Prefers exact case-insensitive matches (e.g. `string` -> `String`), then lowest edit distance
/// within a tight threshold based on identifier length (`1` for len <= 3, `2` for len <= 7, `3`
/// for longer names). Only invoked on error paths.
pub(crate) fn suggest_similar_name<'a>(
    target: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    if target.is_empty() || target.starts_with('<') {
        return None;
    }
    let target_chars: Vec<char> = target.chars().collect();
    let tlen = target_chars.len();
    let max_dist = match tlen {
        0..=1 => return None,
        2..=3 => 1,
        4..=7 => 2,
        _ => 3,
    };

    let mut best: Option<(&'a str, usize)> = None;
    for cand in candidates {
        if cand.is_empty() || cand == target || cand.starts_with('<') || cand.contains('$') {
            continue;
        }
        if cand.eq_ignore_ascii_case(target) {
            return Some(cand);
        }
        let clen = cand.chars().count();
        if tlen.abs_diff(clen) > max_dist {
            continue;
        }
        let dist = damerau_levenshtein(&target_chars, cand, max_dist);
        if dist <= max_dist {
            let replace = match best {
                None => true,
                Some((prev, prev_d)) => dist < prev_d || (dist == prev_d && cand < prev),
            };
            if replace {
                best = Some((cand, dist));
            }
        }
    }
    best.map(|(name, _)| name)
}

#[cfg(test)]
thread_local! {
    static DISTANCE_CELLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[test]
fn syntax_review_bounded_spelling_work() {
    let prefix = "a".repeat(1000);
    let name = format!("{prefix}bc");
    let candidate = format!("{prefix}cb");
    DISTANCE_CELLS.set(0);
    assert_eq!(
        suggest_similar_name(&name, [candidate.as_str()]),
        Some(candidate.as_str())
    );
    let cells = DISTANCE_CELLS.get();
    assert!(cells <= 7 * name.len(), "{cells} distance cells");
}

// A path within the edit budget never strays farther than limit from
// the diagonal. Reset the two edges when recycling a row so stale cells
// cannot lower the insertion or deletion cost on the next row.
fn damerau_levenshtein(a: &[char], b_str: &str, limit: usize) -> usize {
    let b: Vec<char> = b_str.chars().collect();
    let m = a.len();
    let n = b.len();
    let mut prev2 = vec![0usize; n + 1];
    let mut prev = (0..=n).collect::<Vec<usize>>();
    let mut cur = vec![0usize; n + 1];

    for i in 1..=m {
        let lo = i.saturating_sub(limit).max(1);
        let hi = (i + limit).min(n);
        if let Some(slot) = cur.get_mut(lo - 1) {
            *slot = if lo == 1 { i } else { limit + 1 };
        }
        if let Some(slot) = cur.get_mut(hi + 1) {
            *slot = limit + 1;
        }
        for j in lo..=hi {
            #[cfg(test)]
            DISTANCE_CELLS.set(DISTANCE_CELLS.get() + 1);
            let ai = a.get(i - 1).copied();
            let bj = b.get(j - 1).copied();
            let cost = usize::from(ai != bj);
            let del = prev.get(j).copied().unwrap_or(usize::MAX).saturating_add(1);
            let ins = cur
                .get(j - 1)
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            let sub = prev
                .get(j - 1)
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(cost);
            let mut val = del.min(ins).min(sub);
            if i > 1 && j > 1 && ai == b.get(j - 2).copied() && a.get(i - 2).copied() == bj {
                let trans = prev2
                    .get(j - 2)
                    .copied()
                    .unwrap_or(usize::MAX)
                    .saturating_add(1);
                val = val.min(trans);
            }
            if let Some(slot) = cur.get_mut(j) {
                *slot = val;
            }
        }
        std::mem::swap(&mut prev2, &mut prev);
        std::mem::swap(&mut prev, &mut cur);
    }
    prev.get(n).copied().unwrap_or(usize::MAX)
}

/// Suggest a standard JDK import for commonly used non-`java.lang` types when unresolved.
#[must_use]
pub(crate) fn suggest_common_jdk_import(simple_name: &str) -> Option<&'static str> {
    match simple_name {
        "ArrayDeque" => Some("java.util.ArrayDeque"),
        "ArrayList" => Some("java.util.ArrayList"),
        "Arrays" => Some("java.util.Arrays"),
        "BitSet" => Some("java.util.BitSet"),
        "Collection" => Some("java.util.Collection"),
        "Collections" => Some("java.util.Collections"),
        "Comparator" => Some("java.util.Comparator"),
        "Date" => Some("java.util.Date"),
        "Deque" => Some("java.util.Deque"),
        "EnumMap" => Some("java.util.EnumMap"),
        "EnumSet" => Some("java.util.EnumSet"),
        "HashMap" => Some("java.util.HashMap"),
        "HashSet" => Some("java.util.HashSet"),
        "Iterator" => Some("java.util.Iterator"),
        "LinkedHashMap" => Some("java.util.LinkedHashMap"),
        "LinkedHashSet" => Some("java.util.LinkedHashSet"),
        "LinkedList" => Some("java.util.LinkedList"),
        "List" => Some("java.util.List"),
        "Locale" => Some("java.util.Locale"),
        "Map" => Some("java.util.Map"),
        "NavigableMap" => Some("java.util.NavigableMap"),
        "NavigableSet" => Some("java.util.NavigableSet"),
        "NoSuchElementException" => Some("java.util.NoSuchElementException"),
        "Objects" => Some("java.util.Objects"),
        "Optional" => Some("java.util.Optional"),
        "PriorityQueue" => Some("java.util.PriorityQueue"),
        "Properties" => Some("java.util.Properties"),
        "Queue" => Some("java.util.Queue"),
        "Random" => Some("java.util.Random"),
        "Scanner" => Some("java.util.Scanner"),
        "Set" => Some("java.util.Set"),
        "SortedMap" => Some("java.util.SortedMap"),
        "SortedSet" => Some("java.util.SortedSet"),
        "TreeMap" => Some("java.util.TreeMap"),
        "TreeSet" => Some("java.util.TreeSet"),
        "UUID" => Some("java.util.UUID"),
        "BiConsumer" => Some("java.util.function.BiConsumer"),
        "BiFunction" => Some("java.util.function.BiFunction"),
        "BinaryOperator" => Some("java.util.function.BinaryOperator"),
        "BiPredicate" => Some("java.util.function.BiPredicate"),
        "Consumer" => Some("java.util.function.Consumer"),
        "Function" => Some("java.util.function.Function"),
        "Predicate" => Some("java.util.function.Predicate"),
        "Supplier" => Some("java.util.function.Supplier"),
        "UnaryOperator" => Some("java.util.function.UnaryOperator"),
        "Collectors" => Some("java.util.stream.Collectors"),
        "IntStream" => Some("java.util.stream.IntStream"),
        "LongStream" => Some("java.util.stream.LongStream"),
        "Stream" => Some("java.util.stream.Stream"),
        "Callable" => Some("java.util.concurrent.Callable"),
        "CompletableFuture" => Some("java.util.concurrent.CompletableFuture"),
        "ConcurrentHashMap" => Some("java.util.concurrent.ConcurrentHashMap"),
        "ExecutorService" => Some("java.util.concurrent.ExecutorService"),
        "Executors" => Some("java.util.concurrent.Executors"),
        "Future" => Some("java.util.concurrent.Future"),
        "TimeUnit" => Some("java.util.concurrent.TimeUnit"),
        "AtomicBoolean" => Some("java.util.concurrent.atomic.AtomicBoolean"),
        "AtomicInteger" => Some("java.util.concurrent.atomic.AtomicInteger"),
        "AtomicLong" => Some("java.util.concurrent.atomic.AtomicLong"),
        "AtomicReference" => Some("java.util.concurrent.atomic.AtomicReference"),
        "Matcher" => Some("java.util.regex.Matcher"),
        "Pattern" => Some("java.util.regex.Pattern"),
        "BufferedReader" => Some("java.io.BufferedReader"),
        "BufferedWriter" => Some("java.io.BufferedWriter"),
        "ByteArrayInputStream" => Some("java.io.ByteArrayInputStream"),
        "ByteArrayOutputStream" => Some("java.io.ByteArrayOutputStream"),
        "Closeable" => Some("java.io.Closeable"),
        "File" => Some("java.io.File"),
        "FileInputStream" => Some("java.io.FileInputStream"),
        "FileNotFoundException" => Some("java.io.FileNotFoundException"),
        "FileOutputStream" => Some("java.io.FileOutputStream"),
        "InputStream" => Some("java.io.InputStream"),
        "IOException" => Some("java.io.IOException"),
        "OutputStream" => Some("java.io.OutputStream"),
        "PrintStream" => Some("java.io.PrintStream"),
        "PrintWriter" => Some("java.io.PrintWriter"),
        "Reader" => Some("java.io.Reader"),
        "Serializable" => Some("java.io.Serializable"),
        "UncheckedIOException" => Some("java.io.UncheckedIOException"),
        "Writer" => Some("java.io.Writer"),
        "ByteBuffer" => Some("java.nio.ByteBuffer"),
        "Charset" => Some("java.nio.charset.Charset"),
        "StandardCharsets" => Some("java.nio.charset.StandardCharsets"),
        "Files" => Some("java.nio.file.Files"),
        "Path" => Some("java.nio.file.Path"),
        "Paths" => Some("java.nio.file.Paths"),
        "Duration" => Some("java.time.Duration"),
        "Instant" => Some("java.time.Instant"),
        "LocalDate" => Some("java.time.LocalDate"),
        "LocalDateTime" => Some("java.time.LocalDateTime"),
        "LocalTime" => Some("java.time.LocalTime"),
        "ZonedDateTime" => Some("java.time.ZonedDateTime"),
        "BigDecimal" => Some("java.math.BigDecimal"),
        "BigInteger" => Some("java.math.BigInteger"),
        "URI" => Some("java.net.URI"),
        "URL" => Some("java.net.URL"),
        _ => None,
    }
}

/// Suggest the boxed wrapper class corresponding to a Java primitive type name.
#[must_use]
pub(crate) fn boxed_wrapper_suggestion(prim: &str) -> Option<&'static str> {
    match prim {
        "boolean" => Some("Boolean"),
        "byte" => Some("Byte"),
        "short" => Some("Short"),
        "char" => Some("Character"),
        "int" => Some("Integer"),
        "long" => Some("Long"),
        "float" => Some("Float"),
        "double" => Some("Double"),
        _ => None,
    }
}

/// Suggest a standard parsing expression when converting `java.lang.String` to a primitive/wrapper.
#[must_use]
pub(crate) fn parse_string_hint(target: &str) -> Option<&'static str> {
    match target {
        "int" | "java.lang.Integer" => Some("parse the string with `Integer.parseInt(...)`"),
        "long" | "java.lang.Long" => Some("parse the string with `Long.parseLong(...)`"),
        "double" | "java.lang.Double" => Some("parse the string with `Double.parseDouble(...)`"),
        "float" | "java.lang.Float" => Some("parse the string with `Float.parseFloat(...)`"),
        "short" | "java.lang.Short" => Some("parse the string with `Short.parseShort(...)`"),
        "byte" | "java.lang.Byte" => Some("parse the string with `Byte.parseByte(...)`"),
        "boolean" | "java.lang.Boolean" => {
            Some("parse the string with `Boolean.parseBoolean(...)`")
        }
        "char" | "java.lang.Character" => {
            Some("extract a character with `.charAt(0)` or use single quotes `'...'`")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_classic_and_annotated() {
        let file = SourceFile::new(
            FileId(0),
            "Main.java",
            "public class Main {\n    int x = \"oops\";\n}\n",
        );
        let span = Span::offsets(FileId(0), 32, 38);
        let diag = Diagnostic::error(
            DiagnosticCode::TYPE_MISMATCH,
            span,
            "incompatible types: String cannot be converted to int",
        )
        .with_label(Label::primary(span, "expected `int`, found `String`"))
        .with_help("parse the string with `Integer.parseInt(...)`");

        let classic_out = render_diagnostics(
            std::slice::from_ref(&diag),
            std::slice::from_ref(&file),
            ErrorFormat::Classic,
            ColorMode::Never,
        );
        assert!(classic_out.contains("Main.java:2: error: incompatible types"));
        assert!(classic_out.contains("int x = \"oops\";"));
        assert!(classic_out.contains("1 error"));

        let annotated_out =
            render_diagnostics(&[diag], &[file], ErrorFormat::Annotated, ColorMode::Never);
        assert!(annotated_out.contains("error[J0200]: incompatible types"));
        assert!(annotated_out.contains("--> Main.java:2:13"));
        assert!(annotated_out.contains("^^^^^^ expected `int`, found `String`"));
        assert!(annotated_out.contains("= help: parse the string"));
        assert!(annotated_out.contains("aborting due to 1 previous error"));
    }

    const COMMON_TYPES: &[&str] = &[
        "ArrayDeque",
        "ArrayList",
        "Arrays",
        "BitSet",
        "Collection",
        "Collections",
        "Comparator",
        "Date",
        "Deque",
        "EnumMap",
        "EnumSet",
        "HashMap",
        "HashSet",
        "Iterator",
        "LinkedHashMap",
        "LinkedHashSet",
        "LinkedList",
        "List",
        "Locale",
        "Map",
        "NavigableMap",
        "NavigableSet",
        "NoSuchElementException",
        "Objects",
        "Optional",
        "PriorityQueue",
        "Properties",
        "Queue",
        "Random",
        "Scanner",
        "Set",
        "SortedMap",
        "SortedSet",
        "TreeMap",
        "TreeSet",
        "UUID",
        "BiConsumer",
        "BiFunction",
        "BinaryOperator",
        "BiPredicate",
        "Consumer",
        "Function",
        "Predicate",
        "Supplier",
        "UnaryOperator",
        "Collectors",
        "IntStream",
        "LongStream",
        "Stream",
        "Callable",
        "CompletableFuture",
        "ConcurrentHashMap",
        "ExecutorService",
        "Executors",
        "Future",
        "TimeUnit",
        "AtomicBoolean",
        "AtomicInteger",
        "AtomicLong",
        "AtomicReference",
        "Matcher",
        "Pattern",
        "BufferedReader",
        "BufferedWriter",
        "ByteArrayInputStream",
        "ByteArrayOutputStream",
        "Closeable",
        "File",
        "FileInputStream",
        "FileNotFoundException",
        "FileOutputStream",
        "InputStream",
        "IOException",
        "OutputStream",
        "PrintStream",
        "PrintWriter",
        "Reader",
        "Serializable",
        "UncheckedIOException",
        "Writer",
        "ByteBuffer",
        "Charset",
        "StandardCharsets",
        "Files",
        "Path",
        "Paths",
        "Duration",
        "Instant",
        "LocalDate",
        "LocalDateTime",
        "LocalTime",
        "ZonedDateTime",
        "BigDecimal",
        "BigInteger",
        "URI",
        "URL",
    ];

    #[test]
    fn test_suggestions_and_hints() {
        for name in COMMON_TYPES {
            assert!(
                suggest_common_jdk_import(name).is_some(),
                "expected suggestion for {name}"
            );
        }
        assert!(suggest_common_jdk_import("NoSuchType").is_none());

        for prim in [
            "boolean", "byte", "short", "char", "int", "long", "float", "double",
        ] {
            assert!(boxed_wrapper_suggestion(prim).is_some());
            assert!(parse_string_hint(prim).is_some());
        }
        assert!(boxed_wrapper_suggestion("void").is_none());
        assert!(parse_string_hint("Object").is_none());
    }

    #[test]
    fn test_annotated_totals_missing_files_and_display_widths() {
        let _ = ColorMode::Auto.use_color();
        assert_eq!(char_display_width('\x07'), 0);
        assert_eq!(char_display_width('\u{0085}'), 0);
        assert_eq!(char_display_width('\u{0301}'), 0);
        assert_eq!(char_display_width('漢'), 2);
        assert_eq!(char_display_width('a'), 1);

        assert_eq!(
            suggest_similar_name("string", ["Foo", "String", "Bar"]),
            Some("String")
        );

        let file = SourceFile::new(FileId(0), "Warn.java", "class Warn { int x; }\n");
        let valid_span = Span::offsets(FileId(0), 13, 16);
        let missing_span = Span::offsets(FileId(99), 0, 1);

        let warn_diag = Diagnostic::warning(Some("unchecked"), valid_span, "unchecked cast")
            .with_label(Label::secondary(missing_span, "missing file label"))
            .with_suggestion(Suggestion::new(
                valid_span,
                "long",
                "change type to long",
                Applicability::MaybeIncorrect,
            ))
            .with_suggestion(Suggestion::new(
                missing_span,
                "fix",
                "missing file suggestion",
                Applicability::HasPlaceholders,
            ));

        let single_omitted = render_diagnostics_with_totals(
            &[],
            std::slice::from_ref(&file),
            ErrorFormat::Annotated,
            ColorMode::Never,
            0,
            1,
        );
        assert!(single_omitted.contains("1 additional warning omitted"));
        assert!(single_omitted.contains("warning: 1 warning emitted"));

        let multi_omitted = render_diagnostics_with_totals(
            std::slice::from_ref(&warn_diag),
            std::slice::from_ref(&file),
            ErrorFormat::Annotated,
            ColorMode::Never,
            0,
            3,
        );
        assert!(multi_omitted.contains("2 additional warnings omitted"));
        assert!(multi_omitted.contains("help: change type to long"));
        assert!(multi_omitted.contains("help: missing file suggestion"));
        assert!(multi_omitted.contains("warning: 3 warnings emitted"));
    }
}
