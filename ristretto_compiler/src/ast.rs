//! Error-recovering, span-accurate Abstract Syntax Tree (AST) for Java 1.0–25.

use crate::intern::Symbol;
use crate::span::{FileId, Span};

/// Dense per-file identifier for a decoded string literal in [`AstArena::strings`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StringLitId(pub u32);

impl StringLitId {
    /// Return the index as `usize`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense per-file identifier for a [`MethodCallExpr`] stored in [`AstArena::method_calls`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MethodCallId(pub u32);

impl MethodCallId {
    /// Return the index as `usize`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense per-file identifier for a [`LocalVarDecl`] stored in [`AstArena::local_vars`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LocalVarId(pub u32);

impl LocalVarId {
    /// Return the index as `usize`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Compact slice handle (`8 B`, `Copy`) referencing a contiguous range of [`ExprId`]s in [`AstArena::expr_ids`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ExprList {
    /// Start index in [`AstArena::expr_ids`].
    pub start: u32,
    /// Number of elements.
    pub len: u32,
}

impl ExprList {
    /// Empty expression list.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    /// Return `true` if this list contains no expressions.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Return the number of expressions in this list.
    #[inline]
    #[must_use]
    pub const fn len(self) -> usize {
        self.len as usize
    }
}

/// Compact slice handle (`8 B`, `Copy`) referencing a contiguous range of [`StmtId`]s in [`AstArena::stmt_ids`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct StmtList {
    /// Start index in [`AstArena::stmt_ids`].
    pub start: u32,
    /// Number of elements.
    pub len: u32,
}

impl StmtList {
    /// Empty statement list.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    /// Return `true` if this list contains no statements.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Return the number of statements in this list.
    #[inline]
    #[must_use]
    pub const fn len(self) -> usize {
        self.len as usize
    }
}

/// Checkpoint of all [`AstArena`] buffer lengths for speculative parser backtracking.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArenaCheckpoint {
    /// Saved length of [`AstArena::exprs`].
    pub exprs_len: usize,
    /// Saved length of [`AstArena::stmts`].
    pub stmts_len: usize,
    /// Saved length of [`AstArena::strings`].
    pub strings_len: usize,
    /// Saved length of [`AstArena::expr_ids`].
    pub expr_ids_len: usize,
    /// Saved length of [`AstArena::stmt_ids`].
    pub stmt_ids_len: usize,
    /// Saved length of [`AstArena::method_calls`].
    pub method_calls_len: usize,
    /// Saved length of [`AstArena::local_vars`].
    pub local_vars_len: usize,
}

/// Dense per-file identifier for an expression node, indexing [`AstArena::exprs`] and semantic side-tables in `O(1)`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ExprId(pub u32);

impl ExprId {
    /// Return the index as `usize`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Dense per-file identifier for a statement node, indexing [`AstArena::stmts`] in `O(1)`.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StmtId(pub u32);

impl StmtId {
    /// Return the index as `usize`.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Flat contiguous arena storing all expression and statement nodes of a [`CompilationUnit`].
///
/// Eliminates millions of per-node `Box<Expr>` / `Box<Stmt>` heap allocations and reduces AST
/// teardown to freeing two contiguous buffers per compilation unit.
#[derive(Clone, Debug, Default)]
pub struct AstArena {
    /// Dense expression storage indexed by [`ExprId`].
    pub exprs: Vec<Expr>,
    /// Dense statement storage indexed by [`StmtId`].
    pub stmts: Vec<Stmt>,
    /// Decoded UTF-16 string / text-block literals indexed by [`StringLitId`].
    pub strings: Vec<Box<[u16]>>,
    /// Flat contiguous expression-ID lists indexed by [`ExprList`].
    pub expr_ids: Vec<ExprId>,
    /// Flat contiguous statement-ID lists indexed by [`StmtList`].
    pub stmt_ids: Vec<StmtId>,
    /// Secondary flat arena for [`MethodCallExpr`] payloads indexed by [`MethodCallId`].
    pub method_calls: Vec<MethodCallExpr>,
    /// Secondary flat arena for [`LocalVarDecl`] payloads indexed by [`LocalVarId`].
    pub local_vars: Vec<LocalVarDecl>,
}

static FALLBACK_ERROR_EXPR: Expr = Expr {
    id: ExprId(u32::MAX),
    kind: ExprKind::Error,
    span: Span::SYNTHETIC,
};

static FALLBACK_ERROR_STMT: Stmt = Stmt::Error(Span::SYNTHETIC);

static FALLBACK_METHOD_CALL: MethodCallExpr = MethodCallExpr {
    receiver: None,
    type_args: Vec::new(),
    name: Ident {
        name: Symbol::EMPTY,
        span: Span::SYNTHETIC,
    },
    args: ExprList::EMPTY,
};

static FALLBACK_LOCAL_VAR: LocalVarDecl = LocalVarDecl {
    modifiers: Modifiers {
        flags: ModifierFlags::EMPTY,
        annotations: Vec::new(),
        span: Span::SYNTHETIC,
    },
    ty: TypeRef::Error(Span::SYNTHETIC),
    declarators: Vec::new(),
    span: Span::SYNTHETIC,
};

impl AstArena {
    /// Create a new arena pre-sized for `expr_cap` expressions and `stmt_cap` statements.
    #[must_use]
    pub fn with_capacity(expr_cap: usize, stmt_cap: usize) -> Self {
        Self {
            exprs: Vec::with_capacity(expr_cap),
            stmts: Vec::with_capacity(stmt_cap),
            strings: Vec::new(),
            expr_ids: Vec::with_capacity(expr_cap / 2),
            stmt_ids: Vec::with_capacity(stmt_cap),
            method_calls: Vec::with_capacity(expr_cap / 6),
            local_vars: Vec::with_capacity(stmt_cap / 4),
        }
    }

    /// Allocate a contiguous slice of [`ExprId`]s in the arena and return its [`ExprList`] handle.
    #[inline]
    pub fn alloc_expr_list(&mut self, items: &[ExprId]) -> ExprList {
        if items.is_empty() {
            return ExprList::EMPTY;
        }
        let start = u32::try_from(self.expr_ids.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.expr_ids.extend_from_slice(items);
        ExprList { start, len }
    }

    /// Fetch the [`ExprId`] slice for `list` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn expr_list(&self, list: ExprList) -> &[ExprId] {
        if list.len == 0 {
            return &[];
        }
        let start = list.start as usize;
        let end = start.saturating_add(list.len as usize);
        self.expr_ids.get(start..end).unwrap_or(&[])
    }

    /// Allocate a contiguous slice of [`StmtId`]s in the arena and return its [`StmtList`] handle.
    #[inline]
    pub fn alloc_stmt_list(&mut self, items: &[StmtId]) -> StmtList {
        if items.is_empty() {
            return StmtList::EMPTY;
        }
        let start = u32::try_from(self.stmt_ids.len()).unwrap_or(u32::MAX);
        let len = u32::try_from(items.len()).unwrap_or(u32::MAX);
        self.stmt_ids.extend_from_slice(items);
        StmtList { start, len }
    }

    /// Fetch the [`StmtId`] slice for `list` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn stmt_list(&self, list: StmtList) -> &[StmtId] {
        if list.len == 0 {
            return &[];
        }
        let start = list.start as usize;
        let end = start.saturating_add(list.len as usize);
        self.stmt_ids.get(start..end).unwrap_or(&[])
    }

    /// Allocate a [`MethodCallExpr`] in the flat secondary arena and return its [`MethodCallId`].
    #[inline]
    pub fn alloc_method_call(&mut self, call: MethodCallExpr) -> MethodCallId {
        let id = MethodCallId(u32::try_from(self.method_calls.len()).unwrap_or(u32::MAX));
        self.method_calls.push(call);
        id
    }

    /// Fetch the [`MethodCallExpr`] at `id` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn method_call(&self, id: MethodCallId) -> &MethodCallExpr {
        self.method_calls
            .get(id.index())
            .unwrap_or(&FALLBACK_METHOD_CALL)
    }

    /// Allocate a [`LocalVarDecl`] in the flat secondary arena and return its [`LocalVarId`].
    #[inline]
    pub fn alloc_local_var(&mut self, decl: LocalVarDecl) -> LocalVarId {
        let id = LocalVarId(u32::try_from(self.local_vars.len()).unwrap_or(u32::MAX));
        self.local_vars.push(decl);
        id
    }

    /// Fetch the [`LocalVarDecl`] at `id` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn local_var(&self, id: LocalVarId) -> &LocalVarDecl {
        self.local_vars
            .get(id.index())
            .unwrap_or(&FALLBACK_LOCAL_VAR)
    }

    /// Allocate a decoded UTF-16 string literal in the arena and return its dense [`StringLitId`].
    #[inline]
    pub fn alloc_string(&mut self, units: Vec<u16>) -> StringLitId {
        let id = StringLitId(u32::try_from(self.strings.len()).unwrap_or(u32::MAX));
        self.strings.push(units.into_boxed_slice());
        id
    }

    /// Fetch the UTF-16 code units of string literal `id` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn string(&self, id: StringLitId) -> &[u16] {
        self.strings.get(id.index()).map_or(&[], Box::as_ref)
    }

    /// Allocate a new [`Expr`] in the arena and return its dense [`ExprId`].
    #[inline]
    pub fn alloc_expr(&mut self, kind: ExprKind, span: Span) -> ExprId {
        let id = ExprId(u32::try_from(self.exprs.len()).unwrap_or(u32::MAX));
        self.exprs.push(Expr { id, kind, span });
        id
    }

    /// Allocate a new [`Stmt`] in the arena and return its dense [`StmtId`].
    #[inline]
    pub fn alloc_stmt(&mut self, stmt: Stmt) -> StmtId {
        let id = StmtId(u32::try_from(self.stmts.len()).unwrap_or(u32::MAX));
        self.stmts.push(stmt);
        id
    }

    /// Fetch the [`Expr`] at `id` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn expr(&self, id: ExprId) -> &Expr {
        self.exprs.get(id.index()).unwrap_or(&FALLBACK_ERROR_EXPR)
    }

    /// The name in a simple or qualified enum constant annotation value.
    pub(crate) fn annotation_enum_name(&self, mut id: ExprId) -> Option<Symbol> {
        loop {
            match &self.expr(id).kind {
                ExprKind::Paren(inner) => id = *inner,
                ExprKind::FieldAccess { name, .. } | ExprKind::Ident(name) => {
                    return Some(name.name);
                }
                _ => return None,
            }
        }
    }

    /// Fetch the [`Stmt`] at `id` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn stmt(&self, id: StmtId) -> &Stmt {
        self.stmts.get(id.index()).unwrap_or(&FALLBACK_ERROR_STMT)
    }

    /// Return the source [`Span`] of expression `id`.
    #[inline]
    #[must_use]
    pub fn expr_span(&self, id: ExprId) -> Span {
        self.expr(id).span
    }

    /// Return the source [`Span`] of statement `id`.
    #[inline]
    #[must_use]
    pub fn stmt_span(&self, id: StmtId) -> Span {
        self.stmt(id).span()
    }

    /// Total number of allocated expressions.
    #[inline]
    #[must_use]
    pub fn expr_count(&self) -> u32 {
        u32::try_from(self.exprs.len()).unwrap_or(u32::MAX)
    }

    /// Capture current arena lengths for speculative parser backtracking.
    #[inline]
    #[must_use]
    pub const fn checkpoint(&self) -> ArenaCheckpoint {
        ArenaCheckpoint {
            exprs_len: self.exprs.len(),
            stmts_len: self.stmts.len(),
            strings_len: self.strings.len(),
            expr_ids_len: self.expr_ids.len(),
            stmt_ids_len: self.stmt_ids.len(),
            method_calls_len: self.method_calls.len(),
            local_vars_len: self.local_vars.len(),
        }
    }

    /// Truncate arena lengths back to a speculative parser checkpoint.
    #[inline]
    pub fn restore(&mut self, cp: ArenaCheckpoint) {
        self.exprs.truncate(cp.exprs_len);
        self.stmts.truncate(cp.stmts_len);
        self.strings.truncate(cp.strings_len);
        self.expr_ids.truncate(cp.expr_ids_len);
        self.stmt_ids.truncate(cp.stmt_ids_len);
        self.method_calls.truncate(cp.method_calls_len);
        self.local_vars.truncate(cp.local_vars_len);
    }
}

/// An interned identifier with its exact source span (`16 B`, `Copy`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Ident {
    /// Interned identifier name.
    pub name: Symbol,
    /// Exact source span.
    pub span: Span,
}

impl Ident {
    /// Create a new identifier.
    #[must_use]
    pub fn new(name: impl Into<Symbol>, span: Span) -> Self {
        Self {
            name: name.into(),
            span,
        }
    }
}

/// Dot-separated qualified name (e.g., `java.util.List`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QualifiedName {
    /// Segments in source order.
    pub parts: Vec<Ident>,
    /// Span covering the full qualified name.
    pub span: Span,
}

impl QualifiedName {
    /// Format as a dot-separated string (`a.b.c`).
    #[must_use]
    pub fn to_dotted(&self) -> String {
        self.parts
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join(".")
    }

    /// Format as a JVM internal slash-separated string (`a/b/c`).
    #[must_use]
    pub fn to_internal(&self) -> String {
        self.parts
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>()
            .join("/")
    }
}

/// Parsed Java compilation unit (ordinary, modular `module-info.java`, or JEP 512 compact source file).
#[derive(Clone, Debug)]
pub struct CompilationUnit {
    /// Source file identifier.
    pub file_id: FileId,
    /// Optional `package` declaration.
    pub package: Option<PackageDecl>,
    /// Import declarations.
    pub imports: Vec<ImportDecl>,
    /// Top-level compilation unit body.
    pub kind: CompilationUnitKind,
    /// Flat contiguous arena storing all expressions and statements in this compilation unit.
    pub arena: AstArena,
    /// Total number of expression nodes allocated in this unit (`0..expr_count`).
    pub expr_count: u32,
    /// Span covering the entire unit.
    pub span: Span,
}

/// Kind of top-level compilation unit.
#[derive(Clone, Debug)]
pub enum CompilationUnitKind {
    /// Standard compilation unit containing zero or more top-level type declarations.
    Ordinary(Vec<TypeDecl>),
    /// Modular compilation unit (`module-info.java`).
    Modular(ModuleDecl),
    /// JEP 512 compact source file (Java 25+) containing top-level class members directly.
    CompactSourceFile(Vec<MemberDecl>),
}

/// `package` declaration (including annotations in `package-info.java`).
#[derive(Clone, Debug)]
pub struct PackageDecl {
    /// Package annotations.
    pub annotations: Vec<Annotation>,
    /// Qualified package name.
    pub name: QualifiedName,
    /// Full span including `package` and `;`.
    pub span: Span,
}

/// `import` declaration (type, wildcard, static, or JEP 511 `import module`).
#[derive(Clone, Debug)]
pub struct ImportDecl {
    /// Kind of import.
    pub kind: ImportKind,
    /// Target qualified name (type, package, static member, or module name).
    pub name: QualifiedName,
    /// Full span.
    pub span: Span,
}

/// Classification of an [`ImportDecl`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ImportKind {
    /// `import pkg.Type;`
    SingleType,
    /// `import pkg.*;`
    TypeOnDemand,
    /// `import static pkg.Type.member;`
    SingleStatic,
    /// `import static pkg.Type.*;`
    StaticOnDemand,
    /// `import module java.base;` (Java 25+, JEP 511).
    Module,
}

/// JPMS `module` declaration (`module-info.java`).
#[derive(Clone, Debug)]
pub struct ModuleDecl {
    /// Annotations on the module.
    pub annotations: Vec<Annotation>,
    /// Whether `open module` was specified.
    pub is_open: bool,
    /// Module name.
    pub name: QualifiedName,
    /// Module directives.
    pub directives: Vec<ModuleDirective>,
    /// Full span.
    pub span: Span,
}

/// A directive inside a [`ModuleDecl`].
#[derive(Clone, Debug)]
pub enum ModuleDirective {
    /// `requires [transitive] [static] mod;`
    Requires {
        /// `transitive` modifier.
        is_transitive: bool,
        /// `static` modifier.
        is_static: bool,
        /// Required module name.
        module: QualifiedName,
        /// Directive span.
        span: Span,
    },
    /// `exports pkg [to m1, m2];`
    Exports {
        /// Exported package.
        package: QualifiedName,
        /// Qualified target modules (empty if unqualified).
        to: Vec<QualifiedName>,
        /// Directive span.
        span: Span,
    },
    /// `opens pkg [to m1, m2];`
    Opens {
        /// Opened package.
        package: QualifiedName,
        /// Qualified target modules (empty if unqualified).
        to: Vec<QualifiedName>,
        /// Directive span.
        span: Span,
    },
    /// `uses service;`
    Uses {
        /// Service interface/class name.
        service: QualifiedName,
        /// Directive span.
        span: Span,
    },
    /// `provides service with impl1, impl2;`
    Provides {
        /// Service type name.
        service: QualifiedName,
        /// Provider implementation class names.
        with: Vec<QualifiedName>,
        /// Directive span.
        span: Span,
    },
}

/// Bitmask of Java declaration modifiers.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct ModifierFlags(pub u32);

impl ModifierFlags {
    /// No modifiers.
    pub const EMPTY: Self = Self(0);
    /// `public`
    pub const PUBLIC: Self = Self(1 << 0);
    /// `protected`
    pub const PROTECTED: Self = Self(1 << 1);
    /// `private`
    pub const PRIVATE: Self = Self(1 << 2);
    /// `static`
    pub const STATIC: Self = Self(1 << 3);
    /// `final`
    pub const FINAL: Self = Self(1 << 4);
    /// `abstract`
    pub const ABSTRACT: Self = Self(1 << 5);
    /// `synchronized`
    pub const SYNCHRONIZED: Self = Self(1 << 6);
    /// `native`
    pub const NATIVE: Self = Self(1 << 7);
    /// `strictfp`
    pub const STRICTFP: Self = Self(1 << 8);
    /// `transient`
    pub const TRANSIENT: Self = Self(1 << 9);
    /// `volatile`
    pub const VOLATILE: Self = Self(1 << 10);
    /// `default`
    pub const DEFAULT: Self = Self(1 << 11);
    /// `sealed` (Java 17+)
    pub const SEALED: Self = Self(1 << 12);
    /// `non-sealed` (Java 17+)
    pub const NON_SEALED: Self = Self(1 << 13);

    /// Return `true` if all bits in `flag` are set.
    #[must_use]
    pub const fn contains(self, flag: Self) -> bool {
        (self.0 & flag.0) == flag.0
    }

    /// Return `true` if no modifier flags are set.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Insert `flag`, returning `true` if it was already set.
    pub fn insert(&mut self, flag: Self) -> bool {
        let already = self.contains(flag);
        self.0 |= flag.0;
        already
    }
}

/// Declaration modifiers (flags + annotations).
#[derive(Clone, Debug, Default)]
pub struct Modifiers {
    /// Keyword modifier flags.
    pub flags: ModifierFlags,
    /// Annotations attached to this declaration.
    pub annotations: Vec<Annotation>,
    /// Span covering all modifiers and annotations.
    pub span: Span,
}

/// An annotation application (`@Foo`, `@Foo(val)`, `@Foo(a = 1, b = {2, 3})`).
#[derive(Clone, Debug)]
pub struct Annotation {
    /// Annotation type name.
    pub name: QualifiedName,
    /// Element-value pairs. Single-element `@Foo(x)` is represented with `name: None`.
    pub args: Vec<AnnotationArg>,
    /// Full span including `@`.
    pub span: Span,
}

/// A single argument inside an [`Annotation`].
#[derive(Clone, Debug)]
pub struct AnnotationArg {
    /// Element name (`None` for shorthand `@Ann(expr)` referring to `value`).
    pub name: Option<Ident>,
    /// Element value.
    pub value: AnnotationValue,
    /// Span covering the argument.
    pub span: Span,
}

/// Value of an annotation element.
#[derive(Clone, Debug)]
pub enum AnnotationValue {
    /// Constant or class literal expression.
    Expr(ExprId),
    /// Nested annotation.
    Annotation(Annotation),
    /// Array of element values (`{ a, b }`).
    Array(Vec<Self>, Span),
}

/// A top-level, nested, or local type declaration.
#[derive(Clone, Debug)]
pub enum TypeDecl {
    /// `class` declaration.
    Class(ClassDecl),
    /// `interface` declaration.
    Interface(InterfaceDecl),
    /// `enum` declaration.
    Enum(EnumDecl),
    /// `@interface` annotation type declaration.
    Annotation(AnnotationTypeDecl),
    /// `record` declaration (Java 16+).
    Record(RecordDecl),
    /// Error placeholder for syntax recovery.
    Error(Span),
}

impl TypeDecl {
    /// Return the declared simple name, if not an error placeholder.
    #[must_use]
    pub fn name(&self) -> Option<&Ident> {
        match self {
            Self::Class(d) => Some(&d.name),
            Self::Interface(d) => Some(&d.name),
            Self::Enum(d) => Some(&d.name),
            Self::Annotation(d) => Some(&d.name),
            Self::Record(d) => Some(&d.name),
            Self::Error(_) => None,
        }
    }

    /// Return the full span of this type declaration.
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Class(d) => d.span,
            Self::Interface(d) => d.span,
            Self::Enum(d) => d.span,
            Self::Annotation(d) => d.span,
            Self::Record(d) => d.span,
            Self::Error(s) => *s,
        }
    }

    /// Return the modifiers of this type declaration.
    #[must_use]
    pub fn modifiers(&self) -> Option<&Modifiers> {
        match self {
            Self::Class(d) => Some(&d.modifiers),
            Self::Interface(d) => Some(&d.modifiers),
            Self::Enum(d) => Some(&d.modifiers),
            Self::Annotation(d) => Some(&d.modifiers),
            Self::Record(d) => Some(&d.modifiers),
            Self::Error(_) => None,
        }
    }
}

/// Class declaration (`class Name<T> extends S implements I permits P { ... }`).
#[derive(Clone, Debug)]
pub struct ClassDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Class simple name.
    pub name: Ident,
    /// Generic type parameters.
    pub type_params: Vec<TypeParam>,
    /// Optional superclass type.
    pub extends: Option<TypeRef>,
    /// Implemented interfaces.
    pub implements: Vec<TypeRef>,
    /// Permitted subclasses (`permits ...`, Java 17+).
    pub permits: Vec<TypeRef>,
    /// Class body members.
    pub members: Vec<MemberDecl>,
    /// Full span.
    pub span: Span,
}

/// Interface declaration (`interface Name<T> extends I1, I2 permits P { ... }`).
#[derive(Clone, Debug)]
pub struct InterfaceDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Interface simple name.
    pub name: Ident,
    /// Generic type parameters.
    pub type_params: Vec<TypeParam>,
    /// Extended superinterfaces.
    pub extends: Vec<TypeRef>,
    /// Permitted subtypes (`permits ...`, Java 17+).
    pub permits: Vec<TypeRef>,
    /// Interface body members.
    pub members: Vec<MemberDecl>,
    /// Full span.
    pub span: Span,
}

/// Enum declaration (`enum Name implements I { A(1), B { ... }; ... }`).
#[derive(Clone, Debug)]
pub struct EnumDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Enum simple name.
    pub name: Ident,
    /// Implemented interfaces.
    pub implements: Vec<TypeRef>,
    /// Enum constants.
    pub constants: Vec<EnumConstant>,
    /// Additional enum body members after `;`.
    pub members: Vec<MemberDecl>,
    /// Full span.
    pub span: Span,
}

/// A single constant inside an [`EnumDecl`].
#[derive(Clone, Debug)]
pub struct EnumConstant {
    /// Annotations on the enum constant.
    pub annotations: Vec<Annotation>,
    /// Constant name.
    pub name: Ident,
    /// Optional constructor arguments.
    pub args: Vec<ExprId>,
    /// Optional constant-specific anonymous class body.
    pub body: Option<Vec<MemberDecl>>,
    /// Full span.
    pub span: Span,
}

/// Annotation interface declaration (`@interface Name { ... }`).
#[derive(Clone, Debug)]
pub struct AnnotationTypeDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Simple name.
    pub name: Ident,
    /// Body members (annotation methods, constants, nested types).
    pub members: Vec<MemberDecl>,
    /// Full span.
    pub span: Span,
}

/// Record declaration (`record Name<T>(int x, String y) implements I { ... }`, Java 16+).
#[derive(Clone, Debug)]
pub struct RecordDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Simple name.
    pub name: Ident,
    /// Generic type parameters.
    pub type_params: Vec<TypeParam>,
    /// Record header components.
    pub components: Vec<RecordComponent>,
    /// Implemented interfaces.
    pub implements: Vec<TypeRef>,
    /// Record body members.
    pub members: Vec<MemberDecl>,
    /// Full span.
    pub span: Span,
}

/// A single component in a [`RecordDecl`] header.
#[derive(Clone, Debug)]
pub struct RecordComponent {
    /// Component annotations in source order, including those on a varargs ellipsis.
    pub annotations: Vec<Annotation>,
    /// Component type.
    pub ty: TypeRef,
    /// Whether this last component uses varargs (`T...`).
    pub is_varargs: bool,
    /// Component name.
    pub name: Ident,
    /// Full span.
    pub span: Span,
}

impl RecordComponent {
    /// Keep the public component representation while distinguishing the array
    /// dimension on the ellipsis from annotations on the element type.
    pub(crate) fn annotation_sites(&self) -> (&[Annotation], &[Annotation]) {
        if !self.is_varargs {
            return (&self.annotations, &[]);
        }
        let end = self.ty.span().range.end;
        let first = self
            .annotations
            .partition_point(|a| a.span.range.start < end);
        self.annotations.split_at(first)
    }
}

/// Generic type parameter (`@Ann T extends A & B`).
#[derive(Clone, Debug)]
pub struct TypeParam {
    /// Type annotations.
    pub annotations: Vec<Annotation>,
    /// Type parameter name.
    pub name: Ident,
    /// Optional upper bounds (`extends A & B`).
    pub bounds: Vec<TypeRef>,
    /// Full span.
    pub span: Span,
}

/// A member inside a class, interface, enum, annotation, record, or compact source file.
#[derive(Clone, Debug)]
pub enum MemberDecl {
    /// Field declaration (one or more variable declarators).
    Field(FieldDecl),
    /// Method declaration (including interface & `@interface` methods).
    Method(MethodDecl),
    /// Constructor declaration.
    Constructor(ConstructorDecl),
    /// Compact record constructor (`public Point { ... }`).
    CompactConstructor(CompactConstructorDecl),
    /// Static or instance initializer block.
    Initializer {
        /// `true` for `static { ... }`, `false` for `{ ... }`.
        is_static: bool,
        /// Initializer block.
        block: Block,
        /// Full span.
        span: Span,
    },
    /// Nested type declaration.
    Type(TypeDecl),
    /// Empty semicolon member `;`.
    Empty(Span),
    /// Syntax error placeholder.
    Error(Span),
}

/// Field declaration (`private static final int A = 1, B[] = {2};`).
#[derive(Clone, Debug)]
pub struct FieldDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Shared base type.
    pub ty: TypeRef,
    /// Variable declarators.
    pub declarators: Vec<VarDeclarator>,
    /// Full span.
    pub span: Span,
}

/// Single variable declarator (`name[][] = init`).
#[derive(Clone, Debug)]
pub struct VarDeclarator {
    /// Variable name (may be `"_"` for unnamed local variables in Java 22+).
    pub name: Ident,
    /// Extra C-style array dimensions after the name (`int a[][]`).
    pub extra_dims: u8,
    /// Optional per-declarator annotated type (e.g. grouped locals with annotated declarator dims).
    pub annotated_ty: Option<Box<TypeRef>>,
    /// Optional initializer expression.
    pub init: Option<ExprId>,
    /// Full span.
    pub span: Span,
}

/// Formal method, constructor, or lambda parameter.
#[derive(Clone, Debug)]
pub struct Param {
    /// Modifiers (`final`) and annotations.
    pub modifiers: Modifiers,
    /// Parameter type.
    pub ty: TypeRef,
    /// Whether this parameter is varargs (`...`).
    pub is_varargs: bool,
    /// Annotations placed directly before `...`.
    pub varargs_annotations: Vec<Annotation>,
    /// Parameter name.
    pub name: Ident,
    /// Extra C-style array dimensions after the parameter name.
    pub extra_dims: u8,
    /// Full span.
    pub span: Span,
}

/// Explicit receiver parameter (`@Readonly MyClass this` or `Outer.this`, Java 8+).
#[derive(Clone, Debug)]
pub struct ReceiverParam {
    /// Receiver type.
    pub ty: TypeRef,
    /// Optional qualifying outer class name before `.this`.
    pub qualifier: Option<Ident>,
    /// Full span.
    pub span: Span,
}

/// Method declaration.
#[derive(Clone, Debug)]
pub struct MethodDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Generic type parameters.
    pub type_params: Vec<TypeParam>,
    /// Return type (or `TypeRef::Void`).
    pub return_type: TypeRef,
    /// Method name.
    pub name: Ident,
    /// Optional receiver parameter.
    pub receiver_param: Option<ReceiverParam>,
    /// Formal parameters.
    pub params: Vec<Param>,
    /// Extra legacy array dimensions after `()` (`int foo()[]`).
    pub extra_return_dims: u8,
    /// `throws` exception types.
    pub throws: Vec<TypeRef>,
    /// Optional default value for `@interface` annotation elements.
    pub default_value: Option<AnnotationValue>,
    /// Method body (`None` for abstract/native/interface methods without body).
    pub body: Option<Block>,
    /// Full span.
    pub span: Span,
}

/// Constructor declaration.
#[derive(Clone, Debug)]
pub struct ConstructorDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Generic type parameters.
    pub type_params: Vec<TypeParam>,
    /// Constructor name (must match enclosing class).
    pub name: Ident,
    /// Optional receiver parameter (for inner class constructors).
    pub receiver_param: Option<ReceiverParam>,
    /// Formal parameters.
    pub params: Vec<Param>,
    /// `throws` exception types.
    pub throws: Vec<TypeRef>,
    /// Constructor body block (may include `ExplicitConstructorCall` statements).
    pub body: Block,
    /// Full span.
    pub span: Span,
}

/// Compact record constructor declaration (`public Point { if (x < 0) throw ...; }`).
#[derive(Clone, Debug)]
pub struct CompactConstructorDecl {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Constructor name.
    pub name: Ident,
    /// Body block.
    pub body: Block,
    /// Full span.
    pub span: Span,
}

/// Primitive type keyword.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PrimitiveKind {
    /// `boolean`
    Boolean,
    /// `byte`
    Byte,
    /// `short`
    Short,
    /// `int`
    Int,
    /// `long`
    Long,
    /// `char`
    Char,
    /// `float`
    Float,
    /// `double`
    Double,
}

/// A single segment of a named reference type (`Outer<A>.@Ann Inner<B>`).
#[derive(Clone, Debug)]
pub struct TypeSegment {
    /// Type-use annotations on this segment.
    pub annotations: Vec<Annotation>,
    /// Segment identifier.
    pub name: Ident,
    /// Optional type arguments (`Some(vec![])` represents diamond `<>`).
    pub type_args: Option<Vec<TypeRef>>,
}

/// Bound on a wildcard type argument (`? extends T` or `? super T`).
#[derive(Clone, Debug)]
pub enum WildcardBound {
    /// `? extends T`
    Extends(Box<TypeRef>),
    /// `? super T`
    Super(Box<TypeRef>),
}

/// Syntactic type reference in source code.
#[derive(Clone, Debug)]
pub enum TypeRef {
    /// Primitive type (`int`, `boolean`, etc.).
    Primitive {
        /// Type-use annotations.
        annotations: Vec<Annotation>,
        /// Primitive kind.
        kind: PrimitiveKind,
        /// Span.
        span: Span,
    },
    /// `void` return type.
    Void(Span),
    /// Inferred `var` type (Java 10+).
    Var(Span),
    /// Named class/interface/type-variable type with optional qualification and type arguments.
    Named {
        /// Segments (`java`, `util`, `Map<K, V>`, `Entry<K, V>`).
        segments: Vec<TypeSegment>,
        /// Full span.
        span: Span,
    },
    /// Array type (`T[]`).
    Array {
        /// Element type.
        element: Box<Self>,
        /// Type-use annotations on `[]`.
        annotations: Vec<Annotation>,
        /// Full span.
        span: Span,
    },
    /// Wildcard type argument (`?`, `? extends T`, `? super T`).
    Wildcard {
        /// Type-use annotations.
        annotations: Vec<Annotation>,
        /// Optional upper or lower bound.
        bound: Option<WildcardBound>,
        /// Full span.
        span: Span,
    },
    /// Intersection type (`A & B & C`) in type parameter bounds or casts.
    Intersection(Vec<Self>, Span),
    /// Union type (`E1 | E2`) in multi-catch clauses.
    Union(Vec<Self>, Span),
    /// Error placeholder.
    Error(Span),
}

impl TypeRef {
    /// Return the source span of this type reference.
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Primitive { span, .. }
            | Self::Void(span)
            | Self::Var(span)
            | Self::Named { span, .. }
            | Self::Array { span, .. }
            | Self::Wildcard { span, .. }
            | Self::Intersection(_, span)
            | Self::Union(_, span)
            | Self::Error(span) => *span,
        }
    }

    /// Wrap this type in `dims` array dimensions.
    #[must_use]
    pub fn wrap_array_dims(mut self, dims: u8, span: Span) -> Self {
        for _ in 0..dims {
            self = Self::Array {
                element: Box::new(self),
                annotations: Vec::new(),
                span,
            };
        }
        self
    }
}

/// Block statement `{ stmt1; stmt2; }` (`20 B`, `Copy`, statements stored in [`AstArena::stmt_ids`]).
#[derive(Clone, Copy, Debug)]
pub struct Block {
    /// Statements in source order (slice handle into [`AstArena::stmt_ids`]).
    pub stmts: StmtList,
    /// Full span including braces.
    pub span: Span,
}

/// Classic `for (init; cond; update) body` payload.
#[derive(Clone, Debug)]
pub struct ForStmt {
    /// Optional initializer (local var decl or expression list).
    pub init: Option<ForInit>,
    /// Optional loop condition.
    pub cond: Option<ExprId>,
    /// Update expressions.
    pub update: ExprList,
    /// Loop body.
    pub body: StmtId,
    /// Full span.
    pub span: Span,
}

/// Enhanced `for (T x : iterable) body` payload.
#[derive(Clone, Debug)]
pub struct EnhancedForStmt {
    /// Modifiers and annotations on the loop variable.
    pub modifiers: Modifiers,
    /// Variable type (or `var`).
    pub ty: TypeRef,
    /// Loop variable name (may be `_` in Java 22+).
    pub name: Ident,
    /// Extra array dimensions after name.
    pub extra_dims: u8,
    /// Iterable or array expression.
    pub iterable: ExprId,
    /// Loop body.
    pub body: StmtId,
    /// Full span.
    pub span: Span,
}

/// `try [(resources)] { ... } [catch ...] [finally { ... }]` payload.
#[derive(Clone, Debug)]
pub struct TryStmt {
    /// Optional try-with-resources declarations/expressions.
    pub resources: Vec<TryResource>,
    /// Try body block.
    pub body: Block,
    /// Catch clauses.
    pub catches: Vec<CatchClause>,
    /// Optional finally block.
    pub finally: Option<Block>,
    /// Full span.
    pub span: Span,
}

/// `synchronized (expr) { ... }` payload.
#[derive(Clone, Debug)]
pub struct SynchronizedStmt {
    /// Monitor object expression.
    pub expr: ExprId,
    /// Synchronized body block.
    pub body: Block,
    /// Full span.
    pub span: Span,
}

/// Explicit constructor invocation (`this(...)`, `super(...)`, `qual.<T>super(...)`) payload.
#[derive(Clone, Debug)]
pub struct ExplicitConstructorCallStmt {
    /// Optional enclosing instance qualifier (`expr.super(...)`).
    pub qualifier: Option<ExprId>,
    /// Explicit constructor type arguments.
    pub type_args: Vec<TypeRef>,
    /// `true` for `super(...)`, `false` for `this(...)`.
    pub is_super: bool,
    /// Constructor arguments.
    pub args: ExprList,
    /// Full span.
    pub span: Span,
}

/// Local variable declaration statement (`final var x = 1, y = 2;`).
#[derive(Clone, Debug)]
pub struct LocalVarDecl {
    /// Modifiers (`final`) and annotations.
    pub modifiers: Modifiers,
    /// Declared type (or `TypeRef::Var`).
    pub ty: TypeRef,
    /// Variable declarators.
    pub declarators: Vec<VarDeclarator>,
    /// Full span.
    pub span: Span,
}

/// A compact Java statement (`40 B`).
#[derive(Clone, Debug)]
pub enum Stmt {
    /// `{ ... }`
    Block(Block),
    /// Local variable declaration (stored in [`AstArena::local_vars`]).
    LocalVar(LocalVarId, Span),
    /// Local class/interface/enum/record declaration.
    LocalType(Box<TypeDecl>),
    /// Expression statement (`foo();`, `x = 1;`, `i++;`).
    Expr(ExprId, Span),
    /// `if (cond) then_branch [else else_branch]`
    If {
        /// Condition expression.
        cond: ExprId,
        /// Then statement.
        then_branch: StmtId,
        /// Optional else statement.
        else_branch: Option<StmtId>,
        /// Full span.
        span: Span,
    },
    /// `switch (selector) { ... }`
    Switch(Box<SwitchBlock>),
    /// `while (cond) body`
    While {
        /// Condition expression.
        cond: ExprId,
        /// Loop body.
        body: StmtId,
        /// Full span.
        span: Span,
    },
    /// `do body while (cond);`
    DoWhile {
        /// Loop body.
        body: StmtId,
        /// Condition expression.
        cond: ExprId,
        /// Full span.
        span: Span,
    },
    /// Classic `for (init; cond; update) body`.
    For(Box<ForStmt>),
    /// Enhanced `for (T x : iterable) body`.
    EnhancedFor(Box<EnhancedForStmt>),
    /// `try [(resources)] { ... } [catch ...] [finally { ... }]`
    Try(Box<TryStmt>),
    /// `synchronized (expr) { ... }`
    Synchronized(Box<SynchronizedStmt>),
    /// `return [expr];`
    Return {
        /// Optional return expression.
        value: Option<ExprId>,
        /// Full span.
        span: Span,
    },
    /// `throw expr;`
    Throw {
        /// Thrown expression.
        value: ExprId,
        /// Full span.
        span: Span,
    },
    /// `break [label];`
    Break {
        /// Optional target label.
        label: Option<Ident>,
        /// Full span.
        span: Span,
    },
    /// `continue [label];`
    Continue {
        /// Optional target label.
        label: Option<Ident>,
        /// Full span.
        span: Span,
    },
    /// `yield expr;` (Java 14+ switch expression value yield).
    Yield {
        /// Yielded value expression.
        value: ExprId,
        /// Full span.
        span: Span,
    },
    /// `assert cond [: message];`
    Assert {
        /// Condition expression.
        cond: ExprId,
        /// Optional failure detail expression.
        message: Option<ExprId>,
        /// Full span.
        span: Span,
    },
    /// `label: stmt`
    Labeled {
        /// Statement label.
        label: Ident,
        /// Labeled statement.
        stmt: StmtId,
        /// Full span.
        span: Span,
    },
    /// Explicit constructor invocation (`this(...)`, `super(...)`, `qual.<T>super(...)`).
    ExplicitConstructorCall(Box<ExplicitConstructorCallStmt>),
    /// Empty statement `;`.
    Empty(Span),
    /// Error placeholder.
    Error(Span),
}

impl Stmt {
    /// Return the source span of this statement.
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Block(b) => b.span,
            Self::LocalVar(_, span)
            | Self::Expr(_, span)
            | Self::If { span, .. }
            | Self::While { span, .. }
            | Self::DoWhile { span, .. }
            | Self::Return { span, .. }
            | Self::Throw { span, .. }
            | Self::Break { span, .. }
            | Self::Continue { span, .. }
            | Self::Yield { span, .. }
            | Self::Assert { span, .. }
            | Self::Labeled { span, .. }
            | Self::Empty(span)
            | Self::Error(span) => *span,
            Self::LocalType(t) => t.span(),
            Self::Switch(s) => s.span,
            Self::For(f) => f.span,
            Self::EnhancedFor(ef) => ef.span,
            Self::Try(t) => t.span,
            Self::Synchronized(s) => s.span,
            Self::ExplicitConstructorCall(c) => c.span,
        }
    }
}

/// Initializer part of a classic `for` loop.
#[derive(Clone, Debug)]
pub enum ForInit {
    /// Local variable declaration (`for (int i = 0, j = 1; ...)`).
    LocalVar(LocalVarDecl),
    /// Comma-separated statement expressions (`for (i = 0, j = 1; ...)`).
    Exprs(ExprList),
}

/// Resource specification inside a `try (...)` header.
#[derive(Clone, Debug)]
pub enum TryResource {
    /// New variable declaration (`AutoCloseable r = expr`).
    VarDecl {
        /// Modifiers and annotations.
        modifiers: Modifiers,
        /// Resource type (or `var`).
        ty: TypeRef,
        /// Variable name.
        name: Ident,
        /// Initializer expression.
        init: ExprId,
        /// Span.
        span: Span,
    },
    /// Existing effectively-final variable or field access (Java 9+).
    Expr(ExprId),
}

/// `catch (final A | B e) { ... }` clause.
#[derive(Clone, Debug)]
pub struct CatchClause {
    /// Modifiers and annotations.
    pub modifiers: Modifiers,
    /// Catch exception type (single type or `TypeRef::Union`).
    pub ty: TypeRef,
    /// Catch variable name (may be `_` in Java 22+).
    pub name: Ident,
    /// Catch block body.
    pub body: Block,
    /// Full span.
    pub span: Span,
}

/// Shared representation for `switch` statements and `switch` expressions.
#[derive(Clone, Debug)]
pub struct SwitchBlock {
    /// Selector expression (`switch (selector)`).
    pub selector: ExprId,
    /// Switch arms (either arrow rules or colon statement groups).
    pub arms: Vec<SwitchArm>,
    /// `true` if arrow rules (`->`) are used, `false` for traditional colon (`:`) groups.
    pub is_rule_style: bool,
    /// Full span.
    pub span: Span,
}

/// A single arm or statement group in a [`SwitchBlock`].
#[derive(Clone, Debug)]
pub struct SwitchArm {
    /// Labels triggering this arm (`case ...` or `default`).
    pub labels: Vec<SwitchLabel>,
    /// Optional `when` guard expression (Java 21+).
    pub guard: Option<ExprId>,
    /// Body of the arm.
    pub body: SwitchArmBody,
    /// Full span.
    pub span: Span,
}

/// A single label inside a `case` or `default` clause.
#[derive(Clone, Debug)]
pub enum SwitchLabel {
    /// Constant / enum expression (`case 1`, `case RED`).
    Expr(ExprId),
    /// Pattern (`case String s`, `case Point(var x, var y)`).
    Pattern(Pattern),
    /// `case null` (Java 21+).
    Null(Span),
    /// `default` label (or `case null, default`).
    Default(Span),
}

/// Body of a [`SwitchArm`].
#[derive(Clone, Debug)]
pub enum SwitchArmBody {
    /// Arrow rule expression (`-> expr;`).
    Expr(ExprId),
    /// Arrow rule throw (`-> throw expr;`).
    Throw(ExprId, Span),
    /// Arrow rule block (`-> { ... }`).
    Block(Block),
    /// Colon group statements (`: stmt1; stmt2;`).
    Stmts(StmtList),
}

/// Pattern in `instanceof` or `switch` (Java 16–25).
#[derive(Clone, Debug)]
pub enum Pattern {
    /// Type pattern (`final String s` or `String _`).
    Type {
        /// Modifiers (`final`) and annotations.
        modifiers: Modifiers,
        /// Matched type (or `var` inside record pattern).
        ty: TypeRef,
        /// Bound variable name (`None` for `_`).
        name: Option<Ident>,
        /// Full span.
        span: Span,
    },
    /// Record deconstruction pattern (`Point(int x, var y)` or `Box<String>(var s)`).
    Record {
        /// Record type.
        ty: TypeRef,
        /// Nested component patterns.
        components: Vec<Self>,
        /// Full span.
        span: Span,
    },
    /// Unnamed match-all pattern `_` (Java 22+).
    Unnamed(Span),
}

impl Pattern {
    /// Return the span of this pattern.
    #[must_use]
    pub const fn span(&self) -> Span {
        match self {
            Self::Type { span, .. } | Self::Record { span, .. } | Self::Unnamed(span) => *span,
        }
    }
}

/// Compact `Copy` literal value parsed from a literal token (zero heap allocations for numbers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Literal {
    /// Valid `int` literal value.
    Int(i32),
    /// Valid `long` literal value.
    Long(i64),
    /// Decimal `2147483648` (valid ONLY when immediately negated as `-2147483648`).
    NegOnlyIntMin(Symbol),
    /// Decimal `9223372036854775808L` (valid ONLY when immediately negated as `-9223372036854775808L`).
    NegOnlyLongMin(Symbol),
    /// Out-of-range or malformed integer literal (rare error path).
    InvalidInt {
        /// Raw token spelling.
        raw: Symbol,
        /// `true` if `L` or `l` suffix was present.
        is_long: bool,
    },
    /// Valid `float` literal value (IEEE-754 bits).
    Float(u32),
    /// Valid `double` literal value (IEEE-754 bits).
    Double(u64),
    /// Out-of-range or malformed floating-point literal (rare error path).
    InvalidFloat {
        /// Raw token spelling.
        raw: Symbol,
        /// `true` if `F` or `f` suffix was present.
        is_float: bool,
    },
    /// Character literal UTF-16 code unit.
    Char(u16),
    /// Decoded string or text-block literal (indexed into [`AstArena::strings`]).
    String(StringLitId),
    /// Boolean literal (`true` / `false`).
    Bool(bool),
    /// `null` literal.
    Null,
}

/// Unary operator.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UnaryOp {
    /// `+x`
    Plus,
    /// `-x`
    Neg,
    /// `~x`
    BitNot,
    /// `!x`
    LogNot,
    /// `++x`
    PreInc,
    /// `--x`
    PreDec,
    /// `x++`
    PostInc,
    /// `x--`
    PostDec,
}

/// Binary operator.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BinaryOp {
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `>>>`
    Ushr,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `&`
    BitAnd,
    /// `^`
    BitXor,
    /// `|`
    BitOr,
    /// `&&`
    LogAnd,
    /// `||`
    LogOr,
}

/// Assignment operator (`=` or compound assignment).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AssignOp {
    /// `=`
    Assign,
    /// `+=`
    AddAssign,
    /// `-=`
    SubAssign,
    /// `*=`
    MulAssign,
    /// `/=`
    DivAssign,
    /// `%=`
    RemAssign,
    /// `&=`
    BitAndAssign,
    /// `|=`
    BitOrAssign,
    /// `^=`
    BitXorAssign,
    /// `<<=`
    ShlAssign,
    /// `>>=`
    ShrAssign,
    /// `>>>=`
    UshrAssign,
}

impl AssignOp {
    /// Return the corresponding binary operator for compound assignments, or `None` for plain `=`.
    #[must_use]
    pub const fn binary_op(self) -> Option<BinaryOp> {
        match self {
            Self::Assign => None,
            Self::AddAssign => Some(BinaryOp::Add),
            Self::SubAssign => Some(BinaryOp::Sub),
            Self::MulAssign => Some(BinaryOp::Mul),
            Self::DivAssign => Some(BinaryOp::Div),
            Self::RemAssign => Some(BinaryOp::Rem),
            Self::BitAndAssign => Some(BinaryOp::BitAnd),
            Self::BitOrAssign => Some(BinaryOp::BitOr),
            Self::BitXorAssign => Some(BinaryOp::BitXor),
            Self::ShlAssign => Some(BinaryOp::Shl),
            Self::ShrAssign => Some(BinaryOp::Shr),
            Self::UshrAssign => Some(BinaryOp::Ushr),
        }
    }
}

/// Right-hand side of an `instanceof` expression.
#[derive(Clone, Debug)]
pub enum InstanceOfCheck {
    /// Traditional type test (`x instanceof String`).
    Type(TypeRef),
    /// Pattern test (`x instanceof String s` or `x instanceof Point(var a, var b)`).
    Pattern(Pattern),
}

/// Array initializer `{ e1, e2, ... }` (`20 B`, `Copy`).
#[derive(Clone, Copy, Debug)]
pub struct ArrayInit {
    /// Elements (slice handle into [`AstArena::expr_ids`]; may include nested `ExprKind::ArrayInit`).
    pub elements: ExprList,
    /// Full span including braces.
    pub span: Span,
}

/// Lambda parameter list.
#[derive(Clone, Debug)]
pub enum LambdaParams {
    /// Single inferred identifier without parentheses (`x -> ...`).
    SingleInferred(Ident),
    /// Parenthesized inferred identifiers (`(a, b) -> ...` or `() -> ...`).
    Inferred(Vec<Ident>),
    /// Explicitly typed or `var`-typed parameters (`(int a, String b) -> ...`, `(var a) -> ...`).
    Typed(Vec<Param>),
}

/// Lambda body.
#[derive(Clone, Debug)]
pub enum LambdaBody {
    /// Expression body (`x -> x + 1`).
    Expr(ExprId),
    /// Block body (`x -> { return x + 1; }`).
    Block(Block),
}

/// Receiver of a method or constructor reference (`Foo::bar`, `expr::bar`, `super::bar`, `int[]::new`).
#[derive(Clone, Debug)]
pub enum MethodRefReceiver {
    /// Type receiver (`String::valueOf`, `List<String>::size`, `int[]::new`).
    Type(TypeRef),
    /// Expression receiver (`System.out::println`, `this::foo`).
    Expr(ExprId),
    /// `super` or `Outer.super` receiver.
    Super(Option<QualifiedName>, Span),
}

/// Method invocation payload (`foo(a)`, `expr.<T>bar(a)`) stored in [`AstArena::method_calls`].
#[derive(Clone, Debug)]
pub struct MethodCallExpr {
    /// Optional receiver (`None` for unqualified call).
    pub receiver: Option<ExprId>,
    /// Explicit method type arguments (`<T>`).
    pub type_args: Vec<TypeRef>,
    /// Method name.
    pub name: Ident,
    /// Call arguments (slice handle into [`AstArena::expr_ids`]).
    pub args: ExprList,
}

/// Class instance creation payload (`[qual.]new [<T>] Type(args) [{ anon_body }]`).
#[derive(Clone, Debug)]
pub struct NewClassExpr {
    /// Optional enclosing instance qualifier (`outer.new Inner()`).
    pub qualifier: Option<ExprId>,
    /// Explicit constructor type arguments.
    pub constructor_type_args: Vec<TypeRef>,
    /// Instantiated class/interface type (may have diamond `<>`).
    pub ty: TypeRef,
    /// Constructor arguments (slice handle into [`AstArena::expr_ids`]).
    pub args: ExprList,
    /// Optional anonymous class body.
    pub anonymous_body: Option<Vec<MemberDecl>>,
}

/// Array creation payload (`new int[3][]`, `new String[] { "a", "b" }`).
#[derive(Clone, Debug)]
pub struct NewArrayExpr {
    /// Base element type.
    pub element_type: TypeRef,
    /// Dimension expressions (`Some(len)` for `[len]`, `None` for `[]`).
    pub dims: Vec<Option<ExprId>>,
    /// Optional array initializer.
    pub initializer: Option<ArrayInit>,
}

/// `instanceof` test or pattern match payload.
#[derive(Clone, Debug)]
pub struct InstanceOfExpr {
    /// Tested expression.
    pub expr: ExprId,
    /// Type or pattern check.
    pub check: InstanceOfCheck,
}

/// Lambda expression payload (Java 8+).
#[derive(Clone, Debug)]
pub struct LambdaExpr {
    /// Lambda parameters.
    pub params: LambdaParams,
    /// Lambda body.
    pub body: LambdaBody,
}

/// Method or constructor reference payload (`Type::method`, `Type::new`, Java 8+).
#[derive(Clone, Debug)]
pub struct MethodRefExpr {
    /// Reference receiver.
    pub receiver: MethodRefReceiver,
    /// Explicit type arguments (`::<T>foo`).
    pub type_args: Vec<TypeRef>,
    /// Target method name or `"new"` for constructor reference.
    pub name: Ident,
}

/// A compact Java expression node (`40 B`) with dense [`ExprId`] and source [`Span`].
#[derive(Clone, Debug)]
pub struct Expr {
    /// Dense expression ID unique within its [`CompilationUnit`].
    pub id: ExprId,
    /// Expression variant (`24 B`).
    pub kind: ExprKind,
    /// Full source span.
    pub span: Span,
}

/// Compact variants of a Java expression (`24 B`).
#[derive(Clone, Debug)]
pub enum ExprKind {
    /// Literal constant.
    Literal(Literal),
    /// Simple identifier reference.
    Ident(Ident),
    /// `this` or `Outer.this`.
    This(Option<Box<QualifiedName>>),
    /// `super` or `Outer.super` (as receiver for field/method access).
    Super(Option<Box<QualifiedName>>),
    /// Field selection (`expr.field` or `Type.field`).
    FieldAccess {
        /// Receiver expression.
        receiver: ExprId,
        /// Field name.
        name: Ident,
    },
    /// Method invocation (`foo(a)`, `expr.<T>bar(a)`), stored in [`AstArena::method_calls`].
    MethodCall(MethodCallId),
    /// Class instance creation (`[qual.]new [<T>] Type(args) [{ anon_body }]`).
    NewClass(Box<NewClassExpr>),
    /// Array creation (`new int[3][]`, `new String[] { "a", "b" }`).
    NewArray(Box<NewArrayExpr>),
    /// Bare array initializer (`{ 1, 2, 3 }`).
    ArrayInit(ArrayInit),
    /// Array element indexing (`arr[i]`).
    ArrayAccess {
        /// Array expression.
        array: ExprId,
        /// Index expression.
        index: ExprId,
    },
    /// Type cast (`(T) expr` or `(A & B) expr`).
    Cast {
        /// Target cast type.
        ty: Box<TypeRef>,
        /// Cast operand.
        expr: ExprId,
    },
    /// `instanceof` test or pattern match.
    InstanceOf(Box<InstanceOfExpr>),
    /// Unary operation.
    Unary {
        /// Unary operator.
        op: UnaryOp,
        /// Operand.
        expr: ExprId,
    },
    /// Binary operation.
    Binary {
        /// Binary operator.
        op: BinaryOp,
        /// Left-hand operand.
        left: ExprId,
        /// Right-hand operand.
        right: ExprId,
    },
    /// Assignment or compound assignment.
    Assign {
        /// Assignment operator.
        op: AssignOp,
        /// Assignment target (variable, field, or array element).
        target: ExprId,
        /// Right-hand value.
        value: ExprId,
    },
    /// Ternary conditional (`cond ? then_expr : else_expr`).
    Conditional {
        /// Condition expression.
        cond: ExprId,
        /// True branch expression.
        then_expr: ExprId,
        /// False branch expression.
        else_expr: ExprId,
    },
    /// `switch` expression (Java 14+).
    Switch(Box<SwitchBlock>),
    /// Lambda expression (Java 8+).
    Lambda(Box<LambdaExpr>),
    /// Method or constructor reference (`Type::method`, `Type::new`, Java 8+).
    MethodRef(Box<MethodRefExpr>),
    /// Class literal (`String.class`, `int[].class`, `void.class`).
    ClassLiteral(Box<TypeRef>),
    /// Parenthesized expression `(expr)`.
    Paren(ExprId),
    /// Error placeholder.
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ast_list_lens_and_wrap_array_dims() {
        assert_eq!(ExprList::EMPTY.len(), 0);
        assert_eq!(StmtList::EMPTY.len(), 0);
        let sp = Span::SYNTHETIC;
        let prim = TypeRef::Primitive {
            kind: PrimitiveKind::Int,
            annotations: Vec::new(),
            span: sp,
        };
        let arr2 = prim.wrap_array_dims(2, sp);
        assert!(matches!(arr2, TypeRef::Array { .. }));
        assert!(TypeDecl::Error(sp).name().is_none());
    }
}
