//! Full Java 1.0–25 statement, expression, pattern, switch, try-with-resources, lambda,
//! method reference, and string concatenation bytecode emitter.

use crate::ast::{
    AssignOp, AstArena, BinaryOp, Block, ExprId, ExprKind, ForInit, InstanceOfCheck, LambdaBody,
    LambdaParams, Literal, LocalVarDecl, MemberDecl, MethodRefReceiver, ModifierFlags, Pattern,
    PrimitiveKind, Stmt, StmtId, SwitchArmBody, SwitchBlock, SwitchLabel, TryResource, TypeRef,
    UnaryOp,
};
use crate::codegen::code::{BranchKind, CodeBuilder, Label};
use crate::codegen::cp::{ConstantPoolBuilder, EnumSwitchMapTable};
use crate::codegen::emit_class::code_type_annotations;
use crate::codegen::private_access::{PrivateAccessKey, PrivateAccessTable};
use crate::error::Result;
use crate::intern::Symbol;
use crate::sema::const_eval::ConstValue;
use crate::sema::env::{
    FunctionalTarget, MethodRefKind, MethodRefTarget, Resolution, SymbolTable, UnitSema,
};
use crate::span::SourceFile;
use crate::types::hierarchy::{
    binary_numeric_promotion, is_erased_subtype, unary_numeric_promotion,
};
use crate::types::{Type, method_descriptor};
use crate::version::TargetVersion;
use ahash::{AHashMap, AHashSet};
use ristretto_classfile::ReferenceKind;
use ristretto_classfile::attributes::{ArrayType, Instruction};
use std::borrow::Cow;
use std::sync::Arc;

/// Body of a synthetic functional interface implementation.
#[derive(Debug)]
pub enum ImplementationBody {
    /// Source lambda.
    Lambda(LambdaBody),
    /// Invocation requiring Java argument packing or special dispatch.
    Adapter(Box<MethodRefTarget>),
}

/// Synthetic lambda helper method collected during body emission and appended to the enclosing class.
#[derive(Debug)]
pub struct PendingLambdaMethod {
    /// Synthetic method name (e.g. `"lambda$main$0"`).
    pub name: String,
    /// Whether this synthetic lambda method is `static` (false if it captures `this`).
    pub is_static: bool,
    /// Captured locals prepended as leading parameters.
    pub captures: Vec<LocalSlot>,
    /// Lambda parameters and their original declarations (absent for synthetic adapters).
    pub params: Vec<(String, Type, Option<crate::Span>)>,
    /// Return type.
    pub return_type: Type,
    /// JVM descriptor `(captured..., params...)ret`.
    pub descriptor: String,
    /// Body AST.
    pub body: ImplementationBody,
    /// Captured local variable metadata for any local classes in scope (maps local class internal name -> captured `(name, ty)`).
    pub local_class_captures: AHashMap<Symbol, Vec<LocalSlot>>,
}

/// Pending anonymous class collected during body emission to be emitted as a sibling `.class` file.
#[derive(Debug)]
pub struct PendingAnonClass {
    /// Synthetic JVM internal name (`Outer$1`).
    pub internal_name: String,
    /// Synthetic arguments required by local constructors visible here.
    pub local_class_captures: AHashMap<Symbol, Vec<LocalSlot>>,
    /// Superclass internal name (`Object` when implementing an interface).
    pub super_class: String,
    /// Implemented interfaces.
    pub interfaces: Vec<String>,
    /// Enclosing class internal name.
    pub enclosing_class: String,
    /// Whether this anonymous class captures an enclosing `this$0` instance.
    pub has_outer_this: bool,
    /// Captured outer variables stored in synthetic fields.
    pub captures: Vec<CaptureField>,
    /// Superclass `<init>` JVM descriptor to call (e.g. `"()V"`, `"(I)V"`).
    pub super_ctor_desc: String,
    /// Superclass `<init>` erased parameter types forwarded from the anonymous class constructor.
    pub super_ctor_params: Vec<Type>,
    /// Enclosing method name & descriptor.
    pub enclosing_method: Option<(String, String)>,
    /// Enclosing owner type forwarded from an explicit `qual.new Inner(...) { ... }` qualifier.
    pub super_outer: Option<String>,
    /// Anonymous class body members.
    pub members: Vec<MemberDecl>,
}

/// Synthetic array constructor helper method (`lambda$method$N(I)[T`) for `T[]::new` method references.
#[derive(Clone, Debug)]
pub struct PendingArrayCtor {
    /// Synthetic method name.
    pub name: String,
    /// Array type (`Type::Array(elem)`).
    pub array_type: Type,
}

/// Pending local class (`Stmt::LocalType`) collected during body emission to be emitted as a sibling `.class`.
#[derive(Debug)]
pub struct PendingLocalClass {
    /// Synthetic arguments required by local constructors visible here.
    pub local_class_captures: AHashMap<Symbol, Vec<LocalSlot>>,
    /// Assigned JVM internal name (`Outer$1Local`).
    pub internal_name: Symbol,
    /// Local type declaration AST.
    pub decl: crate::ast::TypeDecl,
    /// Whether the enclosing method/block is in an instance context (`this$0` available).
    pub has_outer_this: bool,
    /// Captured outer variables stored in synthetic fields.
    pub captures: Vec<CaptureField>,
    /// Enclosing class internal name.
    pub enclosing_class: String,
    /// Enclosing method name & descriptor.
    pub enclosing_method: Option<(String, String)>,
}

/// Local variable binding inside a method's bytecode frame.
#[derive(Clone, Debug)]
pub struct LocalSlot {
    pub declaration: Option<crate::Span>,
    pub name: String,
    pub slot: u16,
    pub ty: Type,
    pub start_label: Label,
}

impl LocalSlot {
    fn debug_visible(&self, sema: &UnitSema) -> bool {
        !self.name.starts_with('$')
            && self.name != EARLY_OUTER
            && !(self.declaration == Some(crate::Span::SYNTHETIC) && self.name.starts_with("val$"))
            && (self.name != "_"
                || self
                    .declaration
                    .is_some_and(|s| sema.get_local_decl_type(s).is_some()))
    }

    fn same_declaration(&self, other: &Self) -> bool {
        self.declaration == other.declaration && self.name == other.name
    }
}

/// A hidden constructor argument and the field that stores it.
#[derive(Clone, Debug)]
pub struct CaptureField {
    pub local: LocalSlot,
    pub field_name: String,
}

// This binding cannot collide with a Java source identifier. In constructor
// arguments it represents the initialized enclosing instance, never slot 0.
const EARLY_OUTER: &str = "<enclosing>";

fn capture_fields(
    slots: &[LocalSlot],
    class: Option<&crate::sema::env::ClassSymbol>,
) -> Vec<CaptureField> {
    let mut used = AHashSet::new();
    slots
        .iter()
        .map(|local| {
            let mut field_name = format!("val${}", local.name);
            while class.is_some_and(|cls| cls.fields.iter().any(|f| f.name == field_name.as_str()))
                || !used.insert(field_name.clone())
            {
                field_name.push('$');
            }
            CaptureField {
                local: local.clone(),
                field_name,
            }
        })
        .collect()
}

/// How a switch expression delivers its yielded value.
#[derive(Clone, Debug)]
enum YieldTarget {
    /// Leave the yielded value directly on the operand stack (no local slot needed).
    Stack(Type),
    /// Spill the yielded value to a local slot (needed when `try`/`synchronized` cleanup runs).
    Slot(u16, Type),
    /// Branch on one outcome, taking the switch's end label for the other.
    Branch { target: Label, when_true: bool },
}

/// Active loop/switch target for `break` / `continue`.
#[derive(Clone, Debug)]
struct ControlTarget {
    label_name: Option<String>,
    break_label: Label,
    reached_by_break: bool,
    continue_label: Option<Label>,
    yield_target: Option<YieldTarget>,
    cleanup_depth: usize,
}

#[derive(Clone, Copy, Debug)]
struct RangeId(usize);

#[derive(Debug)]
struct ProtectedRange {
    segments: Vec<(Label, Label)>,
    current_start: Option<Label>,
}

#[derive(Clone, Debug)]
enum CleanupAction {
    Finally {
        block: Block,
        target_depth: usize,
        range: RangeId,
    },
    CloseResource {
        slot: u16,
        range: RangeId,
    },
    MonitorExit {
        lock_slot: u16,
        range: RangeId,
    },
    /// Catch-only `try` with no `finally`: emits no cleanup code itself, but pauses its
    /// protected range while an abrupt exit unwinds through it to an enclosing cleanup.
    TryGuard {
        range: RangeId,
    },
}

impl CleanupAction {
    const fn range(&self) -> RangeId {
        match self {
            Self::Finally { range, .. }
            | Self::CloseResource { range, .. }
            | Self::MonitorExit { range, .. }
            | Self::TryGuard { range } => *range,
        }
    }

    const fn is_executable(&self) -> bool {
        !matches!(self, Self::TryGuard { .. })
    }
}

#[derive(Clone, Copy, Debug)]
enum AssignRhs {
    Expr(ExprId),
    IntOne,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeaveValue {
    None,
    Before,
    After,
}

/// Context for emitting a single method, constructor, or initializer body.
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "BodyEmitter tracks independent method codegen state flags"
)]
pub struct BodyEmitter<'a> {
    pub class_name: &'a str,
    pub method_name: &'a str,
    pub is_static: bool,
    pub return_type: Type,
    pub target: TargetVersion,
    pub arena: &'a AstArena,
    pub file: &'a SourceFile,
    pub table: &'a SymbolTable,
    pub sema: &'a UnitSema,
    pub private_access: &'a PrivateAccessTable,
    pub cp: &'a mut ConstantPoolBuilder,
    /// Shared per-top-level-class `$SwitchMap$` enum switch table.
    pub enum_switch_maps: &'a mut EnumSwitchMapTable,
    pub code: CodeBuilder,
    pub scopes: Vec<Vec<LocalSlot>>,
    annotated_local_ends: AHashMap<crate::span::Span, Label>,
    targets: Vec<ControlTarget>,
    cleanup_stack: Vec<CleanupAction>,
    protected_ranges: Vec<ProtectedRange>,
    /// Synthetic lambda methods emitted by this body.
    pub pending_lambdas: Vec<PendingLambdaMethod>,
    /// Synthetic anonymous classes emitted by this body.
    pub pending_anons: Vec<PendingAnonClass>,
    /// Synthetic array-constructor helper methods (`T[]::new`), shared across the enclosing class for deduplication.
    pub pending_array_ctors: &'a mut Vec<PendingArrayCtor>,
    /// Synthetic local classes declared inside blocks (`Stmt::LocalType`).
    pub pending_locals: Vec<PendingLocalClass>,
    /// Captured outer local slots keyed by local class internal name for `new Local(...)` call sites.
    pub local_class_captures: AHashMap<Symbol, Vec<LocalSlot>>,
    /// Captured outer local variables accessible as `this.val$<name>` fields (inside anonymous/local classes).
    pub captured_local_fields: Vec<CaptureField>,
    enclosing_captures: Vec<(Symbol, &'a CaptureField)>,
    /// Counter for synthetic lambda names within the enclosing class.
    pub lambda_counter: &'a mut u32,
    /// Set to `true` if `assert` was emitted (signals class emitter to synthesize `$assertionsDisabled`).
    pub uses_assertions: &'a mut bool,
    /// Whether normal fallthrough is currently reachable.
    pub alive: bool,
    /// True while emitting constructor prologue / explicit `super(...)` / `this(...)` before `this` is initialized.
    pub in_early_ctor: bool,
    /// Whether `-g:vars` local-variable debug metadata is enabled (skips label/descriptor work when `false`).
    pub emit_local_vars: bool,
    pub enclosing_method: Option<(&'a str, &'a str)>,
}

impl<'a> BodyEmitter<'a> {
    #[expect(clippy::too_many_arguments, reason = "body emission environment")]
    pub fn new(
        class_name: &'a str,
        method_name: &'a str,
        method_desc: &'a str,
        is_static: bool,
        return_type: Type,
        initial_slots: u16,
        target: TargetVersion,
        arena: &'a AstArena,
        file: &'a SourceFile,
        table: &'a SymbolTable,
        sema: &'a UnitSema,
        private_access: &'a PrivateAccessTable,
        cp: &'a mut ConstantPoolBuilder,
        enum_switch_maps: &'a mut EnumSwitchMapTable,
        lambda_counter: &'a mut u32,
        uses_assertions: &'a mut bool,
        pending_array_ctors: &'a mut Vec<PendingArrayCtor>,
    ) -> Self {
        let mut enclosing_captures = Vec::new();
        if !is_static && !private_access.capture_fields.is_empty() {
            let mut current = table.get_source_class(class_name);
            while let Some(owner) = current.and_then(|c| c.enclosing_class) {
                if let Some(fields) = private_access.capture_fields.get(&owner) {
                    enclosing_captures.extend(fields.iter().map(|f| (owner, f)));
                }
                current = table.get_source_class_sym(owner);
            }
        }
        Self {
            class_name,
            method_name,
            is_static,
            return_type,
            target,
            arena,
            file,
            table,
            sema,
            private_access,
            cp,
            enum_switch_maps,
            code: CodeBuilder::new(initial_slots),
            scopes: vec![Vec::new()],
            annotated_local_ends: AHashMap::new(),
            targets: Vec::new(),
            cleanup_stack: Vec::new(),
            protected_ranges: Vec::new(),
            pending_lambdas: Vec::new(),
            pending_anons: Vec::new(),
            pending_array_ctors,
            pending_locals: Vec::new(),
            local_class_captures: AHashMap::new(),
            captured_local_fields: Vec::new(),
            enclosing_captures,
            lambda_counter,
            uses_assertions,
            alive: true,
            in_early_ctor: false,
            emit_local_vars: false,
            enclosing_method: (method_name != "<clinit>").then_some((method_name, method_desc)),
        }
    }

    pub fn bind_param_local(&mut self, name: String, slot: u16, ty: Type, start_label: Label) {
        self.bind_declared_param(name, slot, ty, start_label, None);
    }

    pub(super) fn bind_declared_param(
        &mut self,
        name: String,
        slot: u16,
        ty: Type,
        start_label: Label,
        declaration: Option<crate::Span>,
    ) {
        if let Some(top) = self.scopes.last_mut() {
            top.push(LocalSlot {
                declaration,
                name,
                slot,
                ty,
                start_label,
            });
        }
    }

    /// Close any remaining open scopes (such as `this` and method parameters) so `LocalVariableTable`
    /// records them when debug variable info (`-g` / `-g:vars`) is enabled.
    pub fn finish_root_scope(&mut self) {
        for (_, end) in self.annotated_local_ends.drain() {
            self.code.bind(end);
        }
        if !self.emit_local_vars {
            self.scopes.clear();
            return;
        }
        let end_lbl = self.code.new_label();
        self.code.bind(end_lbl);
        while let Some(locals) = self.scopes.pop() {
            for lv in locals {
                if lv.debug_visible(self.sema) {
                    self.code.record_local_var(
                        lv.start_label,
                        end_lbl,
                        lv.name,
                        lv.ty.descriptor(),
                        lv.slot,
                    );
                }
            }
        }
    }

    fn push_scope(&mut self) -> u16 {
        let wm = self.code.save_slot_watermark();
        self.scopes.push(Vec::new());
        wm
    }

    fn annotate_local(
        &mut self,
        ty: &TypeRef,
        modifiers: &crate::ast::Modifiers,
        extra_dims: u8,
        slot: u16,
        tag: u8,
    ) -> Result<()> {
        let annotations = code_type_annotations(
            self,
            ty,
            &modifiers.annotations,
            extra_dims,
            "LOCAL_VARIABLE",
        )?;
        if !annotations.is_empty() {
            // Follow the binding rather than the temporary scope in which it
            // was created. Pattern locals can move to another branch or arm.
            if let Some(span) = self
                .scopes
                .last()
                .and_then(|s| s.last())
                .filter(|lv| lv.slot == slot)
                .and_then(|lv| lv.declaration)
            {
                let end = self.code.new_label();
                self.annotated_local_ends.insert(span, end);
                self.code.annotate_local(tag, slot, end, annotations);
            }
        }
        Ok(())
    }

    fn annotate_instruction(
        &mut self,
        ty: &TypeRef,
        extra_dims: u8,
        tag: u8,
        argument: Option<u8>,
    ) -> Result<()> {
        let annotations = code_type_annotations(self, ty, &[], extra_dims, "")?;
        self.code.annotate_instruction(tag, argument, annotations);
        Ok(())
    }

    fn annotate_type_arguments(&mut self, args: &[TypeRef], tag: u8) -> Result<()> {
        for (index, ty) in args.iter().enumerate() {
            self.annotate_instruction(ty, 0, tag, Some(u8::try_from(index).unwrap_or(u8::MAX)))?;
        }
        Ok(())
    }

    fn pop_scope(&mut self, watermark: u16) {
        if !self.annotated_local_ends.is_empty()
            && let Some(locals) = self.scopes.last()
        {
            for span in locals.iter().filter_map(|local| local.declaration) {
                if let Some(end) = self.annotated_local_ends.remove(&span) {
                    self.code.bind(end);
                }
            }
        }
        if let Some(locals) = self.scopes.pop()
            && self.emit_local_vars
            && locals.iter().any(|lv| lv.debug_visible(self.sema))
        {
            let end_lbl = self.code.new_label();
            self.code.bind(end_lbl);
            for lv in locals {
                if lv.debug_visible(self.sema) {
                    self.code.record_local_var(
                        lv.start_label,
                        end_lbl,
                        lv.name,
                        lv.ty.descriptor(),
                        lv.slot,
                    );
                }
            }
        }
        self.code.restore_slot_watermark(watermark);
    }

    fn pop_loop_scope(&mut self, mut watermark: u16, cond: Option<ExprId>) {
        if let Some(id) = cond
            && self.sema.exiting_patterns.contains_key(&id)
            && let Some((scope, parents)) = self.scopes.split_last_mut()
            && !scope.is_empty()
            && let Some(parent) = parents.last_mut()
        {
            let mut names = Vec::new();
            collect_cond_pattern_names(id, self.arena, false, &mut names);
            for local in scope.extract_if(.., |lv| names.contains(&lv.name)) {
                watermark = watermark.max(local.slot + local.ty.slot_size());
                parent.push(local);
            }
        }
        self.pop_scope(watermark);
    }

    fn bind_allocated_local(&mut self, id: &crate::ast::Ident, slot: u16, ty: Type) {
        let start = if self.emit_local_vars {
            let lbl = self.code.new_label();
            self.code.bind(lbl);
            lbl
        } else {
            Label(u32::MAX)
        };
        if let Some(top) = self.scopes.last_mut() {
            top.push(LocalSlot {
                declaration: Some(id.span),
                name: id.name.as_str().to_string(),
                slot,
                ty,
                start_label: start,
            });
        }
    }

    fn alloc_and_bind_local(&mut self, id: &crate::ast::Ident, ty: Type) -> u16 {
        let slot = self.code.alloc_local(ty.slot_size().max(1));
        self.bind_allocated_local(id, slot, ty);
        slot
    }

    pub fn mark_parameter_spans(&mut self, params: &[crate::ast::Param]) {
        if let Some(scope) = self.scopes.last_mut() {
            for lv in scope {
                lv.declaration = params
                    .iter()
                    .find(|p| p.name.name == lv.name)
                    .map(|p| p.name.span);
            }
        }
    }

    fn resolved_local(&self, id: ExprId) -> Option<&LocalSlot> {
        let Resolution::Local {
            name, decl_span, ..
        } = self.sema.get_resolution(id)?
        else {
            return None;
        };
        self.scopes
            .iter()
            .rev()
            .flatten()
            .find(|lv| lv.name == name.as_str() && lv.declaration.is_none_or(|s| s == *decl_span))
    }

    fn lookup_local(&self, name: &str) -> Option<&LocalSlot> {
        for scope in self.scopes.iter().rev() {
            if let Some(lv) = scope.iter().rev().find(|l| l.name == name) {
                return Some(lv);
            }
        }
        None
    }

    fn hidden_parameter(&self, name: &str) -> Option<&LocalSlot> {
        self.scopes
            .first()?
            .iter()
            .find(|lv| lv.declaration == Some(crate::Span::SYNTHETIC) && lv.name == name)
    }

    pub(super) fn mark_span(&mut self, span: crate::span::Span) {
        if !span.file.is_synthetic() {
            let line = self.file.line_index().line_number(span.range.start);
            self.code.mark_line(line);
        }
    }

    /// Emit bytecode for a block statement in a new lexical scope.
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    pub fn emit_block(&mut self, block: &Block) -> Result<()> {
        let wm = self.push_scope();
        for &stmt_id in self.arena.stmt_list(block.stmts) {
            if !self.alive {
                self.collect_dead_branch_classes_stmt(stmt_id);
                continue;
            }
            self.emit_stmt_id(stmt_id)?;
        }
        self.pop_scope(wm);
        Ok(())
    }

    /// Emit bytecode for a single Java statement identified by [`StmtId`].
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    pub fn emit_stmt_id(&mut self, stmt_id: StmtId) -> Result<()> {
        let stmt = self.arena.stmt(stmt_id);
        self.emit_stmt(stmt)
    }

    fn emit_local_var(&mut self, decl: &LocalVarDecl) -> Result<()> {
        let is_final = decl.modifiers.flags.contains(ModifierFlags::FINAL);
        for vd in &decl.declarators {
            let ty = self
                .sema
                .get_local_decl_type(vd.name.span)
                .filter(|t| !t.is_error())
                .cloned()
                .or_else(|| {
                    let init_id = vd.init?;
                    matches!(decl.ty, TypeRef::Var(_)).then(|| self.sema.get_type(init_id).clone())
                })
                .unwrap_or_else(|| {
                    let mut t = self.resolve_local_or_type_erased(&decl.ty);
                    for _ in 0..vd.extra_dims {
                        t = Type::Array(Arc::new(t));
                    }
                    t
                });
            // Only unnamed declarations lack a binding. At source 8 and below
            // an underscore is an ordinary name, even with a newer target.
            if vd.name.name == "_" && self.sema.get_local_decl_type(vd.name.span).is_none() {
                if let Some(init_id) = vd.init {
                    self.emit_expr_converted(init_id, &ty)?;
                    self.code.emit_pop(&ty);
                }
                continue;
            }
            if is_final
                && (ty.is_primitive() || ty.is_string())
                && let Some(init_id) = vd.init
                && self
                    .sema
                    .get_const(init_id)
                    .and_then(|v| v.for_declaration(&ty))
                    .is_some()
            {
                // Compile-time constant `final` local: all reads are already constant-inlined
                // during semantic analysis, so elide slot allocation and dead store (matching javac).
                continue;
            }
            // A declarator is in scope in its own initializer (JLS 6.3).
            let slot = self.alloc_and_bind_local(&vd.name, ty.clone());
            if let Some(init_id) = vd.init {
                self.emit_expr_converted(init_id, &ty)?;
                self.code.emit_store(&ty, slot);
            }
            let ann_ty = vd.annotated_ty.as_deref().unwrap_or(&decl.ty);
            let ann_extra_dims = if vd.annotated_ty.is_some() {
                0
            } else {
                vd.extra_dims
            };
            self.annotate_local(ann_ty, &decl.modifiers, ann_extra_dims, slot, 0x40)?;
        }
        Ok(())
    }

    /// Emit bytecode for a single Java statement.
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    pub fn emit_stmt(&mut self, stmt: &Stmt) -> Result<()> {
        self.emit_stmt_with_label(stmt, None)
    }

    fn emit_stmt_with_label(&mut self, stmt: &Stmt, loop_label: Option<&str>) -> Result<()> {
        crate::grow_stack(|| self.emit_stmt_inner(stmt, loop_label))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "full Java statement bytecode emission"
    )]
    fn emit_stmt_inner(&mut self, stmt: &Stmt, loop_label: Option<&str>) -> Result<()> {
        if !self.alive {
            return Ok(());
        }
        self.mark_span(stmt.span());
        match stmt {
            Stmt::Empty(_) | Stmt::Error(_) => {}
            Stmt::LocalType(decl) => {
                self.register_local_class(decl);
            }
            Stmt::Block(b) => self.emit_block(b)?,
            Stmt::LocalVar(id, _) => self.emit_local_var(self.arena.local_var(*id))?,
            Stmt::Expr(expr, _) => {
                let ty = self.emit_expr_for_effect(*expr)?;
                self.code.emit_pop(&ty);
            }
            Stmt::Return { value, .. } => {
                let ret_ty = self.return_type.clone();
                let pure_const_after_cleanup = value.is_some_and(|expr| {
                    let mut stripped = expr;
                    while let ExprKind::Paren(inner) = &self.arena.expr(stripped).kind {
                        stripped = *inner;
                    }
                    if matches!(
                        self.arena.expr(stripped).kind,
                        ExprKind::Literal(Literal::Null)
                    ) {
                        return ret_ty.is_reference();
                    }
                    self.sema.get_const(expr).is_some_and(|cv| {
                        ret_ty.is_primitive()
                            || (matches!(cv, ConstValue::String(_)) && ret_ty.is_reference())
                    })
                });
                if self.has_executable_cleanup_above(0) {
                    if let Some(expr) = value
                        && pure_const_after_cleanup
                    {
                        self.emit_cleanup_and_transfer(0, |this| {
                            this.emit_expr_converted(*expr, &ret_ty)?;
                            this.code.emit_return(&ret_ty);
                            Ok(())
                        })?;
                    } else {
                        if let Some(expr) = value {
                            self.emit_expr_converted(*expr, &ret_ty)?;
                        }
                        let wm = self.code.save_slot_watermark();
                        let tmp = (ret_ty != Type::Void).then(|| {
                            let slot = self.code.alloc_local(ret_ty.slot_size().max(1));
                            self.code.emit_store(&ret_ty, slot);
                            slot
                        });
                        self.emit_cleanup_and_transfer(0, |this| {
                            if let Some(slot) = tmp {
                                this.code.emit_load(&ret_ty, slot);
                            }
                            this.code.emit_return(&ret_ty);
                            Ok(())
                        })?;
                        self.code.restore_slot_watermark(wm);
                    }
                } else {
                    if let Some(expr) = value {
                        self.emit_expr_converted(*expr, &ret_ty)?;
                    }
                    self.code.emit_return(&ret_ty);
                    self.alive = false;
                }
            }
            Stmt::Throw { value, .. } => {
                self.emit_expr(*value)?;
                self.code.emit(Instruction::Athrow);
                self.alive = false;
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                // Constant boolean branch folding avoids unreachable bytecode blocks while still
                // registering any anonymous/local classes declared inside the untaken branch
                // (JLS §14.22 conditional compilation, matching OpenJDK `javac`).
                if let Some(ConstValue::Bool(val)) = self.sema.get_const(*cond) {
                    if *val {
                        self.emit_stmt_id(*then_branch)?;
                        if let Some(eb) = else_branch {
                            self.collect_dead_branch_classes_stmt(*eb);
                        }
                    } else {
                        self.collect_dead_branch_classes_stmt(*then_branch);
                        if let Some(eb) = else_branch {
                            self.emit_stmt_id(*eb)?;
                        }
                    }
                    return Ok(());
                }
                let else_lbl = self.code.new_label();
                let end_lbl = self.code.new_label();
                let cond_wm = self.push_scope();
                self.emit_branch_if_false(*cond, else_lbl)?;
                let cond_locals = self.scopes.pop().unwrap_or_default();
                let (true_names, false_names) = if cond_locals.is_empty() {
                    (Vec::new(), Vec::new())
                } else {
                    let mut tn = Vec::new();
                    let mut fn_ = Vec::new();
                    collect_cond_pattern_names(*cond, self.arena, true, &mut tn);
                    collect_cond_pattern_names(*cond, self.arena, false, &mut fn_);
                    (tn, fn_)
                };
                let surviving_when = self.sema.exiting_patterns.get(cond).copied();
                let surviving_names: &[String] = match surviving_when {
                    Some(true) => &true_names,
                    Some(false) => &false_names,
                    None => &[],
                };
                let then_wm = self.push_scope();
                if !true_names.is_empty()
                    && let Some(top) = self.scopes.last_mut()
                {
                    for lv in &cond_locals {
                        if true_names.iter().any(|n| n == &lv.name) {
                            top.push(lv.clone());
                        }
                    }
                }
                self.emit_stmt_id(*then_branch)?;
                let then_alive = self.alive;
                if then_alive && else_branch.is_some() {
                    self.code.branch(BranchKind::Goto, end_lbl);
                }
                if surviving_when == Some(true)
                    && !surviving_names.is_empty()
                    && let Some(top) = self.scopes.last_mut()
                {
                    top.retain(|lv| {
                        !cond_locals.iter().any(|cl| {
                            surviving_names.iter().any(|n| n == &cl.name) && lv.same_declaration(cl)
                        })
                    });
                }
                self.pop_scope(then_wm);
                self.code.bind(else_lbl);
                self.alive = true;
                if let Some(eb) = else_branch {
                    let else_wm = self.push_scope();
                    if !false_names.is_empty()
                        && let Some(top) = self.scopes.last_mut()
                    {
                        for lv in &cond_locals {
                            if false_names.iter().any(|n| n == &lv.name) {
                                top.push(lv.clone());
                            }
                        }
                    }
                    self.emit_stmt_id(*eb)?;
                    let else_alive = self.alive;
                    if surviving_when == Some(false)
                        && !surviving_names.is_empty()
                        && let Some(top) = self.scopes.last_mut()
                    {
                        top.retain(|lv| {
                            !cond_locals.iter().any(|cl| {
                                surviving_names.iter().any(|n| n == &cl.name)
                                    && lv.same_declaration(cl)
                            })
                        });
                    }
                    self.pop_scope(else_wm);
                    self.code.bind(end_lbl);
                    self.alive = then_alive || else_alive;
                }
                // JLS §6.3.1.5: promote surviving pattern bindings into the enclosing scope;
                // otherwise bind any remaining annotation ends and restore the condition's slot watermark.
                let mut promoted = false;
                if !surviving_names.is_empty()
                    && let Some(parent) = self.scopes.last_mut()
                {
                    for lv in cond_locals {
                        if surviving_names.iter().any(|n| n == &lv.name) {
                            parent.push(lv);
                            promoted = true;
                        } else if let Some(span) = lv.declaration
                            && let Some(end) = self.annotated_local_ends.remove(&span)
                        {
                            self.code.bind(end);
                        }
                    }
                } else {
                    for lv in &cond_locals {
                        if let Some(span) = lv.declaration
                            && let Some(end) = self.annotated_local_ends.remove(&span)
                        {
                            self.code.bind(end);
                        }
                    }
                }
                if !promoted {
                    self.code.restore_slot_watermark(cond_wm);
                }
            }
            Stmt::While { cond, body, .. } => {
                if matches!(self.sema.get_const(*cond), Some(ConstValue::Bool(false))) {
                    self.collect_dead_branch_classes_stmt(*body);
                    return Ok(());
                }
                let start_lbl = self.code.new_label();
                let end_lbl = self.code.new_label();
                self.targets.push(ControlTarget {
                    label_name: loop_label.map(str::to_owned),
                    break_label: end_lbl,
                    reached_by_break: false,
                    continue_label: Some(start_lbl),
                    yield_target: None,
                    cleanup_depth: self.cleanup_stack.len(),
                });
                let wm = self.push_scope();
                self.code.bind(start_lbl);
                let is_const_true =
                    matches!(self.sema.get_const(*cond), Some(ConstValue::Bool(true)));
                if !is_const_true {
                    self.emit_branch_if_false(*cond, end_lbl)?;
                }
                self.emit_stmt_id(*body)?;
                if self.alive {
                    self.code.branch(BranchKind::Goto, start_lbl);
                }
                self.pop_loop_scope(wm, Some(*cond));
                self.code.bind(end_lbl);
                let _ = self.targets.pop();
                self.alive = true;
            }
            Stmt::DoWhile { body, cond, .. } => {
                let start_lbl = self.code.new_label();
                let cond_lbl = self.code.new_label();
                let end_lbl = self.code.new_label();
                self.targets.push(ControlTarget {
                    label_name: loop_label.map(str::to_owned),
                    break_label: end_lbl,
                    reached_by_break: false,
                    continue_label: Some(cond_lbl),
                    yield_target: None,
                    cleanup_depth: self.cleanup_stack.len(),
                });
                self.code.bind(start_lbl);
                self.emit_stmt_id(*body)?;
                self.code.bind(cond_lbl);
                self.alive = true;
                let wm = self.push_scope();
                self.emit_branch_if_true(*cond, start_lbl)?;
                self.pop_loop_scope(wm, Some(*cond));
                self.code.bind(end_lbl);
                let _ = self.targets.pop();
                self.alive = true;
            }
            Stmt::For(f) => {
                let wm = self.push_scope();
                if let Some(fi) = &f.init {
                    match fi {
                        ForInit::LocalVar(v) => self.emit_local_var(v)?,
                        ForInit::Exprs(es) => {
                            for &e in self.arena.expr_list(*es) {
                                let t = self.emit_expr_for_effect(e)?;
                                self.code.emit_pop(&t);
                            }
                        }
                    }
                }
                if f.cond.is_some_and(|c| {
                    matches!(self.sema.get_const(c), Some(ConstValue::Bool(false)))
                }) {
                    self.collect_dead_branch_classes_stmt(f.body);
                    for &u in self.arena.expr_list(f.update) {
                        self.collect_dead_branch_classes_expr(u);
                    }
                    self.pop_scope(wm);
                    return Ok(());
                }
                let cond_lbl = self.code.new_label();
                let update_lbl = self.code.new_label();
                let end_lbl = self.code.new_label();
                self.targets.push(ControlTarget {
                    label_name: loop_label.map(str::to_owned),
                    break_label: end_lbl,
                    reached_by_break: false,
                    continue_label: Some(update_lbl),
                    yield_target: None,
                    cleanup_depth: self.cleanup_stack.len(),
                });
                self.code.bind(cond_lbl);
                if let Some(c) = f.cond {
                    let is_const_true =
                        matches!(self.sema.get_const(c), Some(ConstValue::Bool(true)));
                    if !is_const_true {
                        self.emit_branch_if_false(c, end_lbl)?;
                    }
                }
                self.emit_stmt_id(f.body)?;
                self.code.bind(update_lbl);
                self.alive = true;
                for &u in self.arena.expr_list(f.update) {
                    let t = self.emit_expr_for_effect(u)?;
                    self.code.emit_pop(&t);
                }
                self.code.branch(BranchKind::Goto, cond_lbl);
                self.code.bind(end_lbl);
                let _ = self.targets.pop();
                self.pop_loop_scope(wm, f.cond);
                self.alive = true;
            }
            Stmt::EnhancedFor(ef) => {
                self.emit_enhanced_for(loop_label, ef)?;
            }
            Stmt::Switch(sw) => {
                let _ = self.emit_switch(sw, None)?;
            }
            Stmt::Break { label, .. } => {
                let target = self.find_break_target(label.as_ref().map(|l| l.name.as_str()));
                if let Some((lbl, depth)) = target {
                    self.emit_cleanup_and_transfer(depth, |this| {
                        if let Some(target) =
                            this.targets.iter_mut().rev().find(|t| t.break_label == lbl)
                        {
                            target.reached_by_break = true;
                        }
                        this.code.branch(BranchKind::Goto, lbl);
                        Ok(())
                    })?;
                } else {
                    self.alive = false;
                }
            }
            Stmt::Continue { label, .. } => {
                let target = self.find_continue_target(label.as_ref().map(|l| l.name.as_str()));
                if let Some((lbl, depth)) = target {
                    self.emit_cleanup_and_transfer(depth, |this| {
                        this.code.branch(BranchKind::Goto, lbl);
                        Ok(())
                    })?;
                } else {
                    self.alive = false;
                }
            }
            Stmt::Yield { value, .. } => {
                let target = self
                    .targets
                    .iter()
                    .rev()
                    .find(|t| t.yield_target.is_some())
                    .cloned();
                if let Some(t) = target
                    && let Some(yt) = t.yield_target
                {
                    match yt {
                        YieldTarget::Stack(yty) => {
                            self.emit_expr_converted(*value, &yty)?;
                            self.code.branch(BranchKind::Goto, t.break_label);
                            self.alive = false;
                        }
                        YieldTarget::Branch { target, when_true } => {
                            self.emit_boolean_yield(
                                *value,
                                target,
                                when_true,
                                t.break_label,
                                t.cleanup_depth,
                            )?;
                        }
                        YieldTarget::Slot(slot, yty) => {
                            self.emit_expr_converted(*value, &yty)?;
                            self.code.emit_store(&yty, slot);
                            self.emit_cleanup_and_transfer(t.cleanup_depth, |this| {
                                this.code.branch(BranchKind::Goto, t.break_label);
                                Ok(())
                            })?;
                        }
                    }
                } else {
                    self.alive = false;
                }
            }
            Stmt::Labeled {
                label, stmt: inner, ..
            } => {
                let end_lbl = self.code.new_label();
                // If wrapping a loop, register the label name so `break lbl;` and `continue lbl;` work!
                let inner_stmt = self.arena.stmt(*inner);
                let is_loop = matches!(
                    inner_stmt,
                    Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For(_) | Stmt::EnhancedFor(_)
                );
                if is_loop {
                    self.emit_stmt_with_label(inner_stmt, Some(&label.name))?;
                } else {
                    self.targets.push(ControlTarget {
                        label_name: Some(label.name.as_str().to_string()),
                        break_label: end_lbl,
                        reached_by_break: false,
                        continue_label: None,
                        yield_target: None,
                        cleanup_depth: self.cleanup_stack.len(),
                    });
                    self.emit_stmt(inner_stmt)?;
                    self.code.bind(end_lbl);
                    self.alive |= self.targets.pop().is_some_and(|t| t.reached_by_break);
                }
            }
            Stmt::Synchronized(s) => {
                let sync_wm = self.code.save_slot_watermark();
                self.emit_expr(s.expr)?;
                let lock_slot = self.code.alloc_local(1);
                self.code.emit(Instruction::Dup);
                self.code.emit_store(&Type::object(), lock_slot);
                self.code.emit(Instruction::Monitorenter);

                let handler = self.code.new_label();
                let after = self.code.new_label();

                let sync_range = self.open_range();
                self.cleanup_stack.push(CleanupAction::MonitorExit {
                    lock_slot,
                    range: sync_range,
                });
                self.emit_block(&s.body)?;
                let _ = self.cleanup_stack.pop();
                let sync_segments = self.close_range(sync_range);
                let normal_alive = self.alive;
                if normal_alive {
                    self.code.emit_load(&Type::object(), lock_slot);
                    self.code.emit(Instruction::Monitorexit);
                    self.code.branch(BranchKind::Goto, after);
                }

                for (s, e) in sync_segments {
                    self.code.add_exception(s, e, handler, 0);
                }
                self.code.bind(handler);
                self.alive = true;
                let hwm = self.code.save_slot_watermark();
                let ex_slot = self.code.alloc_local(1);
                self.code.emit_store(&Type::throwable(), ex_slot);
                self.code.emit_load(&Type::object(), lock_slot);
                self.code.emit(Instruction::Monitorexit);
                // JVMS §3.14: handler self-covers [handler, after_exit) for async exceptions.
                let after_exit = self.code.new_label();
                self.code.bind(after_exit);
                self.code.add_exception(handler, after_exit, handler, 0);
                self.code.emit_load(&Type::throwable(), ex_slot);
                self.code.emit(Instruction::Athrow);
                self.code.restore_slot_watermark(hwm);

                self.code.bind(after);
                self.code.restore_slot_watermark(sync_wm);
                self.alive = normal_alive;
            }
            Stmt::Try(t) => {
                self.emit_try(&t.resources, &t.body, &t.catches, t.finally.as_ref())?;
            }
            Stmt::Assert { cond, message, .. } => {
                *self.uses_assertions = true;
                let ok_lbl = self.code.new_label();
                let name = self
                    .table
                    .get_source_class(self.class_name)
                    .map_or(Cow::Borrowed("$assertionsDisabled"), |cls| {
                        super::synthetic_field_name(cls, "$assertionsDisabled")
                    });
                let field_ref = self.cp.field_ref(self.class_name, &name, "Z")?;
                self.code.emit(Instruction::Getstatic(field_ref));
                self.code.branch(BranchKind::Ifne, ok_lbl);
                self.emit_branch_if_true(*cond, ok_lbl)?;
                let err_cls = self.cp.class("java/lang/AssertionError")?;
                self.code.emit(Instruction::New(err_cls));
                self.code.emit(Instruction::Dup);
                if let Some(msg) = message {
                    let mt = self.emit_expr(*msg)?;
                    let ctor_desc = match mt {
                        Type::Primitive(PrimitiveKind::Boolean) => "(Z)V",
                        Type::Primitive(PrimitiveKind::Char) => "(C)V",
                        Type::Primitive(
                            PrimitiveKind::Int | PrimitiveKind::Byte | PrimitiveKind::Short,
                        ) => "(I)V",
                        Type::Primitive(PrimitiveKind::Long) => "(J)V",
                        Type::Primitive(PrimitiveKind::Float) => "(F)V",
                        Type::Primitive(PrimitiveKind::Double) => "(D)V",
                        _ => "(Ljava/lang/Object;)V",
                    };
                    let ctor_ref =
                        self.cp
                            .method_ref("java/lang/AssertionError", "<init>", ctor_desc)?;
                    self.code.emit(Instruction::Invokespecial(ctor_ref));
                } else {
                    let ctor_ref =
                        self.cp
                            .method_ref("java/lang/AssertionError", "<init>", "()V")?;
                    self.code.emit(Instruction::Invokespecial(ctor_ref));
                }
                self.code.emit(Instruction::Athrow);
                self.code.bind(ok_lbl);
            }
            Stmt::ExplicitConstructorCall(c) => {
                self.annotate_type_arguments(&c.type_args, 0x48)?;
                let args = self.arena.expr_list(c.args);
                self.code.emit(Instruction::Aload_0);
                let target_class = if c.is_super {
                    self.table
                        .get_class(self.class_name)
                        .and_then(|cls| cls.super_class.as_ref().map(Type::internal_name))
                        .unwrap_or_else(|| "java/lang/Object".to_string())
                } else {
                    self.class_name.to_string()
                };
                let target_cls_sym = self.table.get_class(&target_class);
                let target_is_enum = target_cls_sym
                    .as_ref()
                    .is_some_and(|cls| cls.kind == crate::sema::env::ClassKind::Enum);
                let target_outer_this = target_cls_sym
                    .as_ref()
                    .and_then(|cls| self.sema.constructor_outer(cls));
                if target_is_enum {
                    // Forward implicit `(String name, int ordinal)` slots 1 and 2 to enum `this(...)` / `super(...)`.
                    self.code.emit(Instruction::Aload_1);
                    self.code.emit(Instruction::Iload_2);
                } else if let Some(outer_enc) = target_outer_this {
                    if let Some(q) = c.qualifier {
                        self.emit_expr(q)?;
                        self.emit_stack_null_check()?;
                    } else if !c.is_super {
                        // `this(...)` inside a non-static inner class forwards its own slot-1 `this$0`!
                        self.code.emit(Instruction::Aload_1);
                    } else {
                        self.emit_super_outer(&outer_enc)?;
                    }
                }
                let mut prefix = if target_is_enum {
                    "Ljava/lang/String;I".to_string()
                } else if let Some(outer_enc) = target_outer_this {
                    format!("L{outer_enc};")
                } else {
                    String::new()
                };
                if c.is_super {
                    for ty in self.emit_local_captures(Symbol::intern(&target_class), true)? {
                        prefix.push_str(&ty.descriptor());
                    }
                } else {
                    for capture in &self.captured_local_fields {
                        let param =
                            self.hidden_parameter(&capture.field_name).ok_or_else(|| {
                                crate::Error::Internal(format!(
                                    "missing capture for {}",
                                    capture.local.name
                                ))
                            })?;
                        self.code.emit_load(&capture.local.ty, param.slot);
                        prefix.push_str(&capture.local.ty.descriptor());
                    }
                }
                if let Some(Resolution::Method(m)) = self.sema.ctor_call_resolutions.get(&c.span) {
                    let m = Arc::clone(m);
                    self.emit_call_arguments(args, &m.param_types, m.varargs_elem_type.as_ref())?;
                    let full_desc: Cow<'_, str> = if !prefix.is_empty()
                        && count_method_desc_params(&m.descriptor) == m.param_types.len()
                    {
                        Cow::Owned(format!(
                            "({prefix}{}",
                            m.descriptor
                                .strip_prefix('(')
                                .unwrap_or(m.descriptor.as_str())
                        ))
                    } else {
                        Cow::Borrowed(m.descriptor.as_str())
                    };
                    self.emit_ctor_invoke(Symbol::intern(&target_class), &full_desc)?;
                } else {
                    let mut arg_types = Vec::with_capacity(args.len());
                    for &a in args {
                        arg_types.push(self.sema.get_type(a).clone());
                    }
                    let chosen = self.find_matching_ctor(&target_class, &arg_types);
                    let (ctor_desc, param_tys) = chosen.unwrap_or_else(|| {
                        (
                            method_descriptor(&arg_types, &Type::Void),
                            arg_types.clone(),
                        )
                    });
                    for (&a, pt) in args.iter().zip(param_tys.iter()) {
                        self.emit_expr_converted(a, pt)?;
                    }
                    let full_desc = if !prefix.is_empty()
                        && count_method_desc_params(&ctor_desc) == param_tys.len()
                    {
                        format!(
                            "({prefix}{}",
                            ctor_desc.strip_prefix('(').unwrap_or(&ctor_desc)
                        )
                    } else {
                        ctor_desc
                    };
                    self.emit_ctor_invoke(Symbol::intern(&target_class), &full_desc)?;
                }
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Emits both array-indexed and Iterable.iterator() enhanced-for loop desugarings"
    )]
    fn emit_enhanced_for(
        &mut self,
        loop_label: Option<&str>,
        ef: &crate::ast::EnhancedForStmt,
    ) -> Result<()> {
        let ty = &ef.ty;
        let variable = &ef.name;
        let extra_dims = ef.extra_dims;
        let iterable = ef.iterable;
        let body = ef.body;
        let iter_ty = self.sema.get_type(iterable).clone();
        let wm = self.push_scope();
        let start_lbl = self.code.new_label();
        let cont_lbl = self.code.new_label();
        let end_lbl = self.code.new_label();
        let sema_var_ty = self
            .sema
            .get_local_decl_type(variable.span)
            .filter(|t| !t.is_error())
            .cloned();

        if let Type::Array(elem_ty) = iter_ty {
            let var_ty = if let Some(t) = sema_var_ty {
                t
            } else if matches!(ty, TypeRef::Var(_)) {
                (*elem_ty).clone()
            } else {
                let mut t = self.resolve_local_or_type_erased(ty);
                for _ in 0..extra_dims {
                    t = Type::Array(Arc::new(t));
                }
                t
            };
            self.emit_expr(iterable)?;
            let arr_slot = self.code.alloc_local(1);
            self.code.emit(Instruction::Dup);
            self.code
                .emit_store(&Type::Array(elem_ty.clone()), arr_slot);
            self.code.emit(Instruction::Arraylength);
            let len_slot = self.code.alloc_local(1);
            self.code
                .emit_store(&Type::Primitive(PrimitiveKind::Int), len_slot);
            self.code.emit(Instruction::Iconst_0);
            let idx_slot = self.code.alloc_local(1);
            self.code
                .emit_store(&Type::Primitive(PrimitiveKind::Int), idx_slot);

            self.targets.push(ControlTarget {
                label_name: loop_label.map(str::to_owned),
                break_label: end_lbl,
                reached_by_break: false,
                continue_label: Some(cont_lbl),
                yield_target: None,
                cleanup_depth: self.cleanup_stack.len(),
            });
            self.code.bind(start_lbl);
            self.code
                .emit_load(&Type::Primitive(PrimitiveKind::Int), idx_slot);
            self.code
                .emit_load(&Type::Primitive(PrimitiveKind::Int), len_slot);
            self.code.branch(BranchKind::IfIcmpge, end_lbl);

            if variable.name == "_" && self.sema.get_local_decl_type(variable.span).is_none() {
                // Unnamed loop variable: still evaluate element access & conversion if needed.
                if *elem_ty != var_ty {
                    self.code.emit_load(&Type::Array(elem_ty.clone()), arr_slot);
                    self.code
                        .emit_load(&Type::Primitive(PrimitiveKind::Int), idx_slot);
                    emit_array_load(&mut self.code, &elem_ty);
                    self.emit_conversion(&elem_ty, &var_ty)?;
                    self.code.emit_pop(&var_ty);
                }
            } else {
                self.code.emit_load(&Type::Array(elem_ty.clone()), arr_slot);
                self.code
                    .emit_load(&Type::Primitive(PrimitiveKind::Int), idx_slot);
                emit_array_load(&mut self.code, &elem_ty);
                self.emit_conversion(&elem_ty, &var_ty)?;
                let var_slot = self.alloc_and_bind_local(variable, var_ty.clone());
                self.code.emit_store(&var_ty, var_slot);
                self.annotate_local(ty, &ef.modifiers, extra_dims, var_slot, 0x40)?;
            }

            self.emit_stmt_id(body)?;
            self.code.bind(cont_lbl);
            self.alive = true;
            if let Ok(idx_u8) = u8::try_from(idx_slot) {
                self.code.emit(Instruction::Iinc(idx_u8, 1));
            } else {
                self.code.emit(Instruction::Iinc_w(idx_slot, 1));
            }
            self.code.branch(BranchKind::Goto, start_lbl);
        } else {
            // Recover the element type before applying loop-variable assignment conversion.
            let elem_ty = crate::types::hierarchy::iterable_element(self.table, &iter_ty)
                .unwrap_or_else(Type::object);
            let var_ty = if let Some(t) = sema_var_ty {
                t
            } else if matches!(ty, TypeRef::Var(_)) {
                elem_ty.clone()
            } else {
                let mut t = self.resolve_local_or_type_erased(ty);
                for _ in 0..extra_dims {
                    t = Type::Array(Arc::new(t));
                }
                t
            };
            self.emit_expr(iterable)?;
            let iter_mref = self.cp.interface_method_ref(
                "java/lang/Iterable",
                "iterator",
                "()Ljava/util/Iterator;",
            )?;
            self.code.emit(Instruction::Invokeinterface(iter_mref, 1));
            let iter_slot = self.code.alloc_local(1);
            self.code
                .emit_store(&Type::class("java/util/Iterator"), iter_slot);

            self.targets.push(ControlTarget {
                label_name: loop_label.map(str::to_owned),
                break_label: end_lbl,
                reached_by_break: false,
                continue_label: Some(start_lbl),
                yield_target: None,
                cleanup_depth: self.cleanup_stack.len(),
            });
            self.code.bind(start_lbl);
            self.code
                .emit_load(&Type::class("java/util/Iterator"), iter_slot);
            let has_next = self
                .cp
                .interface_method_ref("java/util/Iterator", "hasNext", "()Z")?;
            self.code.emit(Instruction::Invokeinterface(has_next, 1));
            self.code.branch(BranchKind::Ifeq, end_lbl);

            self.code
                .emit_load(&Type::class("java/util/Iterator"), iter_slot);
            let next_m = self.cp.interface_method_ref(
                "java/util/Iterator",
                "next",
                "()Ljava/lang/Object;",
            )?;
            self.code.emit(Instruction::Invokeinterface(next_m, 1));
            let boxed_var = if var_ty.is_primitive() {
                elem_ty.erasure()
            } else {
                var_ty.clone()
            };
            if !boxed_var.is_object() {
                let cidx = self.cp.class(&boxed_var.internal_name())?;
                self.code.emit(Instruction::Checkcast(cidx));
            }
            self.emit_conversion(&boxed_var, &var_ty)?;
            let var_slot = self.alloc_and_bind_local(variable, var_ty.clone());
            self.code.emit_store(&var_ty, var_slot);
            self.annotate_local(ty, &ef.modifiers, extra_dims, var_slot, 0x40)?;

            self.emit_stmt_id(body)?;
            if self.alive {
                self.code.branch(BranchKind::Goto, start_lbl);
            }
        }

        self.code.bind(end_lbl);
        let _ = self.targets.pop();
        self.pop_scope(wm);
        self.alive = true;
        Ok(())
    }

    fn emit_try(
        &mut self,
        resources: &[TryResource],
        body: &Block,
        catches: &[crate::ast::CatchClause],
        finally: Option<&Block>,
    ) -> Result<()> {
        if resources.is_empty() {
            self.emit_try_catch_finally(|this| this.emit_block(body), catches, finally)
        } else if catches.is_empty() && finally.is_none() {
            self.emit_basic_twr(resources, body)
        } else {
            // JLS §14.20.3.2: an extended try-with-resources statement is lowered as an outer
            // try-catch-finally wrapping the basic try-with-resources statement so resource
            // initialization and close exceptions are covered by the outer catch and finally.
            self.emit_try_catch_finally(
                |this| this.emit_basic_twr(resources, body),
                catches,
                finally,
            )
        }
    }

    fn emit_try_resource(&mut self, resource: &TryResource) -> Result<u16> {
        let slot = match resource {
            TryResource::VarDecl {
                ty,
                name,
                init,
                modifiers,
                ..
            } => {
                let rty = self
                    .sema
                    .get_local_decl_type(name.span)
                    .cloned()
                    .unwrap_or_else(|| {
                        if matches!(ty, TypeRef::Var(_)) {
                            self.sema.get_type(*init).clone()
                        } else {
                            self.resolve_local_or_type_erased(ty)
                        }
                    });
                self.emit_expr_converted(*init, &rty)?;
                let slot = self.alloc_and_bind_local(name, rty.clone());
                self.code.emit_store(&rty, slot);
                self.annotate_local(ty, modifiers, 0, slot, 0x41)?;
                slot
            }
            TryResource::Expr(expr) => {
                let mut stripped = *expr;
                while let ExprKind::Paren(inner) = &self.arena.expr(stripped).kind {
                    stripped = *inner;
                }
                if let ExprKind::Ident(_) = &self.arena.expr(stripped).kind
                    && let Some(lv) = self.resolved_local(stripped)
                {
                    lv.slot
                } else {
                    let rty = self.emit_expr(*expr)?;
                    let slot = self.code.alloc_local(1);
                    self.code.emit_store(&rty, slot);
                    slot
                }
            }
        };
        Ok(slot)
    }

    fn emit_basic_twr(&mut self, resources: &[TryResource], body: &Block) -> Result<()> {
        let Some((first, rest)) = resources.split_first() else {
            return self.emit_block(body);
        };
        let wm = self.push_scope();
        let res_slot = self.emit_try_resource(first)?;
        let r_range = self.open_range();
        self.cleanup_stack.push(CleanupAction::CloseResource {
            slot: res_slot,
            range: r_range,
        });
        self.emit_basic_twr(rest, body)?;
        let _ = self.cleanup_stack.pop();
        let r_segments = self.close_range(r_range);
        let normal_alive = self.alive;
        let after_r = self.code.new_label();

        if normal_alive {
            // Normal-exit close is OUTSIDE `r_range` (so an exception from close() does not
            // double-close this resource) and INSIDE any outer resource/try ranges.
            self.emit_close_resource(res_slot)?;
            self.code.branch(BranchKind::Goto, after_r);
        }

        let r_handler = self.code.new_label();
        for (s, e) in r_segments {
            self.code.add_exception(s, e, r_handler, 0);
        }
        self.code.bind(r_handler);
        self.alive = true;
        let hwm = self.code.save_slot_watermark();
        let primary_ex = self.code.alloc_local(1);
        self.code.emit_store(&Type::throwable(), primary_ex);

        let skip_close = self.code.new_label();
        let c_start = self.code.new_label();
        let c_end = self.code.new_label();
        let c_catch = self.code.new_label();
        self.code.emit_load(&Type::object(), res_slot);
        self.code.branch(BranchKind::Ifnull, skip_close);
        self.code.bind(c_start);
        self.code.emit_load(&Type::object(), res_slot);
        let close_ref = self
            .cp
            .interface_method_ref("java/lang/AutoCloseable", "close", "()V")?;
        self.code.emit(Instruction::Invokeinterface(close_ref, 1));
        self.code.bind(c_end);
        self.code.branch(BranchKind::Goto, skip_close);
        self.code.add_exception(c_start, c_end, c_catch, 0);
        self.code.bind(c_catch);
        self.code.emit_load(&Type::throwable(), primary_ex);
        self.code.emit(Instruction::Swap);
        let add_sup = self.cp.method_ref(
            "java/lang/Throwable",
            "addSuppressed",
            "(Ljava/lang/Throwable;)V",
        )?;
        self.code.emit(Instruction::Invokevirtual(add_sup));
        self.code.bind(skip_close);
        self.code.emit_load(&Type::throwable(), primary_ex);
        self.code.emit(Instruction::Athrow);
        self.code.restore_slot_watermark(hwm);

        self.code.bind(after_r);
        self.pop_scope(wm);
        self.alive = normal_alive;
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "emits try/catch/finally with split protected ranges for catches and inlined cleanups"
    )]
    fn emit_try_catch_finally<F>(
        &mut self,
        emit_body: F,
        catches: &[crate::ast::CatchClause],
        finally: Option<&Block>,
    ) -> Result<()>
    where
        F: FnOnce(&mut Self) -> Result<()>,
    {
        let after_all = self.code.new_label();
        let mut any_alive = false;

        let try_range = self.open_range();
        let pushed_try_cleanup = if let Some(fin) = finally {
            self.cleanup_stack.push(CleanupAction::Finally {
                block: *fin,
                target_depth: self.targets.len(),
                range: try_range,
            });
            true
        } else if !catches.is_empty() {
            self.cleanup_stack
                .push(CleanupAction::TryGuard { range: try_range });
            true
        } else {
            false
        };

        emit_body(self)?;

        if pushed_try_cleanup {
            let _ = self.cleanup_stack.pop();
        }
        let try_segments = self.close_range(try_range);
        let mut fin_ranges = try_segments.clone();

        if self.alive {
            if let Some(fin) = finally {
                // Normal-exit `finally` runs OUTSIDE `try_range` so exceptions it throws are not
                // caught by this try's own catch clauses or finally handler.
                self.emit_block(fin)?;
            }
            if self.alive {
                any_alive = true;
                self.code.branch(BranchKind::Goto, after_all);
            }
        }

        // Emit catch clauses (each covers only `try_segments`, and when `finally` is present,
        // each catch body has its own protected range added to `fin_ranges`).
        for catch in catches {
            let handler = self.code.new_label();
            let exc_types = match &catch.ty {
                TypeRef::Union(alts, _) => alts
                    .iter()
                    .map(|a| self.resolve_local_or_type_erased(a))
                    .collect::<Vec<_>>(),
                other => vec![self.resolve_local_or_type_erased(other)],
            };
            let alternatives: &[TypeRef] = match &catch.ty {
                TypeRef::Union(alts, _) => alts,
                single => std::slice::from_ref(single),
            };
            for (idx, (et, ty)) in exc_types.iter().zip(alternatives).enumerate() {
                let cidx = self.cp.class(&et.internal_name())?;
                let modifiers = if idx == 0 {
                    catch.modifiers.annotations.as_slice()
                } else {
                    &[]
                };
                let annotations = code_type_annotations(self, ty, modifiers, 0, "PARAMETER")?;
                for &(s, e) in &try_segments {
                    self.code.add_exception(s, e, handler, cidx);
                    self.code.annotate_catch(&annotations);
                }
            }
            self.code.bind(handler);
            self.alive = true;
            let cwm = self.push_scope();
            let catch_range = finally.map(|fin| {
                let range = self.open_range();
                self.cleanup_stack.push(CleanupAction::Finally {
                    block: *fin,
                    target_depth: self.targets.len(),
                    range,
                });
                range
            });
            let var_ty = if exc_types.len() == 1 {
                exc_types.first().cloned().unwrap_or_else(Type::throwable)
            } else {
                self.sema
                    .get_local_decl_type(catch.name.span)
                    .filter(|t| !t.is_error())
                    .map_or_else(Type::throwable, Type::erasure)
            };
            let var_slot = self.alloc_and_bind_local(&catch.name, var_ty.clone());
            self.code.emit_store(&var_ty, var_slot);
            self.emit_block(&catch.body)?;
            self.pop_scope(cwm);
            if let Some(range) = catch_range {
                let _ = self.cleanup_stack.pop();
                let catch_segments = self.close_range(range);
                fin_ranges.extend(catch_segments);
            }
            if self.alive {
                if let Some(fin) = finally {
                    self.emit_block(fin)?;
                }
                if self.alive {
                    any_alive = true;
                    self.code.branch(BranchKind::Goto, after_all);
                }
            }
        }

        if let Some(fin) = finally {
            let fin_handler = self.code.new_label();
            for (s, e) in fin_ranges {
                self.code.add_exception(s, e, fin_handler, 0);
            }
            self.code.bind(fin_handler);
            self.alive = true;
            let fwm = self.code.save_slot_watermark();
            let ex_slot = self.code.alloc_local(1);
            self.code.emit_store(&Type::throwable(), ex_slot);
            self.emit_block(fin)?;
            if self.alive {
                self.code.emit_load(&Type::throwable(), ex_slot);
                self.code.emit(Instruction::Athrow);
            }
            self.code.restore_slot_watermark(fwm);
        }

        self.code.bind(after_all);
        self.alive = any_alive;
        Ok(())
    }

    fn emit_close_resource(&mut self, slot: u16) -> Result<()> {
        let skip = self.code.new_label();
        self.code.emit_load(&Type::object(), slot);
        self.code.branch(BranchKind::Ifnull, skip);
        self.code.emit_load(&Type::object(), slot);
        let close_ref = self
            .cp
            .interface_method_ref("java/lang/AutoCloseable", "close", "()V")?;
        self.code.emit(Instruction::Invokeinterface(close_ref, 1));
        self.code.bind(skip);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles int, enum, String, and pattern switch expressions/statements"
    )]
    fn emit_switch(&mut self, sw: &SwitchBlock, result: Option<YieldTarget>) -> Result<Type> {
        let switch_wm = self.code.save_slot_watermark();
        let has_try_or_sync = result.is_some()
            && self.arena.stmts.iter().any(|s| {
                matches!(s, Stmt::Try(_) | Stmt::Synchronized(_))
                    && sw.span.range.contains(s.span().range.start)
            });
        let saved_stack = if has_try_or_sync {
            self.code.spill_operands(self.cp)?
        } else {
            Vec::new()
        };
        let sel_ty = self.sema.get_type(sw.selector).clone();
        let mut reload_branch = None;
        let yield_target = match result {
            Some(YieldTarget::Stack(Type::Void)) => None,
            Some(YieldTarget::Stack(ty)) if has_try_or_sync => Some(YieldTarget::Slot(
                self.code.alloc_local(ty.slot_size().max(1)),
                ty,
            )),
            Some(YieldTarget::Branch { target, when_true }) if !saved_stack.is_empty() => {
                let reload = self.code.new_label();
                reload_branch = Some((reload, target));
                Some(YieldTarget::Branch {
                    target: reload,
                    when_true,
                })
            }
            other => other,
        };

        let switch_scope = self.push_scope();
        let end_lbl = self.code.new_label();
        self.targets.push(ControlTarget {
            label_name: None,
            break_label: end_lbl,
            reached_by_break: false,
            continue_label: None,
            yield_target: yield_target.clone(),
            cleanup_depth: self.cleanup_stack.len(),
        });

        let has_patterns_or_guards = sw.arms.iter().any(|arm| {
            arm.guard.is_some()
                || arm
                    .labels
                    .iter()
                    .any(|l| matches!(l, SwitchLabel::Pattern(_)))
        });
        let has_null_label = sw
            .arms
            .iter()
            .any(|arm| arm.labels.iter().any(|l| matches!(l, SwitchLabel::Null(_))));
        let has_patterns_or_null = has_patterns_or_guards || has_null_label;

        let erased_sel = sel_ty.erasure();
        let reference_dispatch = erased_sel.is_reference() && erased_sel.unboxed().is_none();

        let emitted_specialized = if !has_patterns_or_guards && erased_sel.is_string() {
            self.try_emit_string_switch(sw, &sel_ty, yield_target.as_ref(), end_lbl)?
        } else if !has_patterns_or_guards && self.is_concrete_enum(&erased_sel) {
            self.try_emit_enum_switch(sw, &sel_ty, &erased_sel, yield_target.as_ref(), end_lbl)?
        } else {
            has_patterns_or_null
                && reference_dispatch
                && self.target.supports_switch_bootstraps()
                && self.try_emit_type_switch(
                    sw,
                    &sel_ty,
                    &erased_sel,
                    yield_target.as_ref(),
                    end_lbl,
                )?
        };

        if emitted_specialized {
            // Specialized switch lowering already emitted selector, dispatch, and arm bodies.
        } else if has_patterns_or_null || reference_dispatch {
            let sel_wm = self.code.save_slot_watermark();
            self.emit_expr(sw.selector)?;
            // General linear dispatch chain (handles 1-case String/enum switches, pre-Java 21
            // boxed-null switches, primitive patterns, and rare qualified-enum-on-Object switches).
            let sel_slot = self.code.alloc_local(sel_ty.slot_size().max(1));
            self.code.emit_store(&sel_ty, sel_slot);

            let mut arm_labels: Vec<Label> = Vec::with_capacity(sw.arms.len());
            for _ in &sw.arms {
                arm_labels.push(self.code.new_label());
            }
            let mut default_lbl = end_lbl;
            let mut default_arm_idx: Option<usize> = None;

            // JLS §14.11.3 / §15.28.2: handle `null` selector upfront before any case comparison
            // or pattern/guard evaluation. If there is an explicit `case null`, jump to it;
            // otherwise any reference selector MUST throw `NullPointerException` on null.
            let null_arm_lbl = sw.arms.iter().enumerate().find_map(|(idx, arm)| {
                arm.labels
                    .iter()
                    .any(|l| matches!(l, SwitchLabel::Null(_)))
                    .then(|| arm_labels.get(idx).copied().unwrap_or(end_lbl))
            });
            if let Some(nlbl) = null_arm_lbl {
                self.code.emit_load(&sel_ty, sel_slot);
                self.code.branch(BranchKind::Ifnull, nlbl);
            } else if erased_sel.is_reference() {
                self.emit_switch_null_check(&sel_ty, sel_slot)?;
            }

            // Reserve pattern slots through dispatch. A successful guard jumps to the group's
            // body, where its bindings are visible, while fallthrough skips the next test.
            let mut bindings = Vec::with_capacity(sw.arms.len());
            for (idx, arm) in sw.arms.iter().enumerate() {
                let mut group_bindings = Vec::new();
                let target_lbl = arm_labels.get(idx).copied().unwrap_or(end_lbl);
                for label in &arm.labels {
                    match label {
                        SwitchLabel::Default(_) => {
                            default_lbl = target_lbl;
                            default_arm_idx = Some(idx);
                        }
                        SwitchLabel::Null(_) => {
                            // Already dispatched upfront above.
                        }
                        SwitchLabel::Expr(e) => {
                            let label_ty = self.sema.get_type(*e).erasure();
                            if erased_sel.is_string() {
                                let eq_ref = self.cp.method_ref(
                                    "java/lang/String",
                                    "equals",
                                    "(Ljava/lang/Object;)Z",
                                )?;
                                self.code.emit_load(&sel_ty, sel_slot);
                                self.emit_expr(*e)?;
                                self.code.emit(Instruction::Invokevirtual(eq_ref));
                                self.code.branch(BranchKind::Ifne, target_lbl);
                            } else if let Some(prim) = erased_sel.unboxed() {
                                let cmp_ty = match prim {
                                    PrimitiveKind::Byte
                                    | PrimitiveKind::Short
                                    | PrimitiveKind::Char
                                    | PrimitiveKind::Int => Type::Primitive(PrimitiveKind::Int),
                                    other => Type::Primitive(other),
                                };
                                self.code.emit_load(&sel_ty, sel_slot);
                                self.emit_conversion(&erased_sel, &cmp_ty)?;
                                self.emit_expr_converted(*e, &cmp_ty)?;
                                self.emit_primitive_eq_branch(&cmp_ty, target_lbl);
                            } else if erased_sel.is_reference() {
                                if label_ty.is_string() {
                                    let eq_ref = self.cp.method_ref(
                                        "java/lang/String",
                                        "equals",
                                        "(Ljava/lang/Object;)Z",
                                    )?;
                                    self.emit_expr(*e)?;
                                    self.code.emit_load(&sel_ty, sel_slot);
                                    self.code.emit(Instruction::Invokevirtual(eq_ref));
                                    self.code.branch(BranchKind::Ifne, target_lbl);
                                } else if let Some(Resolution::Field { owner, name, .. }) =
                                    self.sema.get_resolution(*e)
                                    && self.is_concrete_enum(&Type::class_sym(*owner))
                                {
                                    self.emit_enum_label(
                                        sel_slot, &sel_ty, *owner, *name, target_lbl,
                                    )?;
                                } else {
                                    self.code.emit_load(&sel_ty, sel_slot);
                                    self.emit_expr(*e)?;
                                    self.code.branch(BranchKind::IfAcmpeq, target_lbl);
                                }
                            } else {
                                let cmp_ty = match &erased_sel {
                                    Type::Primitive(
                                        PrimitiveKind::Byte
                                        | PrimitiveKind::Short
                                        | PrimitiveKind::Char
                                        | PrimitiveKind::Int,
                                    ) => Type::Primitive(PrimitiveKind::Int),
                                    other => other.clone(),
                                };
                                self.code.emit_load(&sel_ty, sel_slot);
                                self.emit_conversion(&erased_sel, &cmp_ty)?;
                                self.emit_expr_converted(*e, &cmp_ty)?;
                                self.emit_primitive_eq_branch(&cmp_ty, target_lbl);
                            }
                        }
                        SwitchLabel::Pattern(pat) => {
                            let next_check = self.code.new_label();
                            self.scopes.push(Vec::new());
                            self.emit_pattern_match(sel_slot, &sel_ty, pat, next_check)?;
                            if let Some(guard) = arm.guard {
                                self.emit_branch_if_false(guard, next_check)?;
                            }
                            self.code.branch(BranchKind::Goto, target_lbl);
                            group_bindings.extend(self.scopes.pop().unwrap_or_default());
                            self.code.bind(next_check);
                            self.alive = true;
                        }
                    }
                }
                bindings.push(group_bindings);
            }
            if default_arm_idx.is_none()
                && (yield_target.is_some() || self.sema.exhaustive_switches.contains(&sw.span))
            {
                // Exhaustive switch without a `default` arm (e.g. sealed hierarchy):
                // JLS §14.11.3 / §15.28.2 requires throwing `MatchException` (Java 21+) or
                // `IncompatibleClassChangeError` rather than falling through.
                self.emit_exhaustive_switch_throw()?;
            } else {
                self.code.branch(BranchKind::Goto, default_lbl);
            }

            if bindings.iter().all(Vec::is_empty) {
                self.code.restore_slot_watermark(sel_wm);
            }
            for ((arm, lbl), locals) in sw.arms.iter().zip(arm_labels).zip(bindings) {
                let arm_wm = self.code.save_slot_watermark();
                let count = locals.len();
                self.scopes.push(locals);
                self.code.bind(lbl);
                self.alive = true;
                self.emit_switch_arm_body(
                    &arm.body,
                    yield_target.as_ref(),
                    end_lbl,
                    sw.is_rule_style,
                )?;
                // Ordinary colon-group locals remain in the enclosing switch scope.
                let mut promoted_decl = false;
                if let Some(scope) = self.scopes.last_mut() {
                    let declarations = scope.split_off(count);
                    if !declarations.is_empty() {
                        promoted_decl = true;
                        if let Some(parent) = self.scopes.iter_mut().rev().nth(1) {
                            parent.extend(declarations);
                        }
                    }
                }
                self.pop_scope(if promoted_decl && !sw.is_rule_style {
                    self.code.save_slot_watermark()
                } else {
                    arm_wm
                });
            }
        } else {
            // Classic `int`/`byte`/`short`/`char` switch -> `if_icmpeq` / `tableswitch` / `lookupswitch`!
            self.emit_expr(sw.selector)?;

            if sel_ty.unboxed().is_some() {
                self.emit_conversion(&sel_ty, &Type::Primitive(PrimitiveKind::Int))?;
            } else if sel_ty.erasure().is_reference() {
                // Non-enum, non-boxed reference switch (e.g. `switch (obj) { default -> ...; }`)
                // still requires an NPE check when selector evaluates to null (JLS §14.11.3).
                self.emit_stack_null_check()?;
            }

            let mut arm_labels: Vec<Label> = Vec::with_capacity(sw.arms.len());
            for _ in &sw.arms {
                arm_labels.push(self.code.new_label());
            }
            let mut default_lbl = end_lbl;
            let mut has_default = false;
            let mut pairs: Vec<(i32, Label)> = Vec::new();

            for (idx, arm) in sw.arms.iter().enumerate() {
                let lbl = arm_labels.get(idx).copied().unwrap_or(end_lbl);
                for label in &arm.labels {
                    match label {
                        SwitchLabel::Default(_) => {
                            default_lbl = lbl;
                            has_default = true;
                        }
                        SwitchLabel::Expr(e) => {
                            if let Some(cv) = self.sema.get_const(*e)
                                && let Some(iv) = cv.as_i32()
                            {
                                pairs.push((iv, lbl));
                            }
                        }
                        _ => {}
                    }
                }
            }

            let throw_default_lbl = (!has_default && yield_target.is_some()).then(|| {
                let l = self.code.new_label();
                default_lbl = l;
                l
            });

            self.emit_int_dispatch(default_lbl, pairs)?;

            for (idx, arm) in sw.arms.iter().enumerate() {
                let lbl = arm_labels.get(idx).copied().unwrap_or(end_lbl);
                self.code.bind(lbl);
                self.alive = true;
                self.emit_switch_arm_body(
                    &arm.body,
                    yield_target.as_ref(),
                    end_lbl,
                    sw.is_rule_style,
                )?;
            }

            if let Some(tlbl) = throw_default_lbl {
                self.code.bind(tlbl);
                self.alive = true;
                self.emit_exhaustive_switch_throw()?;
            }
        }

        if let Some((reload, target)) = reload_branch {
            self.code.bind(reload);
            for (slot, ty) in saved_stack.iter().rev() {
                self.code.emit_load(ty, *slot);
            }
            self.code.branch(BranchKind::Goto, target);
        }
        self.code.bind(end_lbl);
        let _ = self.targets.pop();
        self.pop_scope(switch_scope);
        self.alive = true;

        for (slot, ty) in saved_stack.into_iter().rev() {
            self.code.emit_load(&ty, slot);
        }
        let ret = match yield_target {
            Some(YieldTarget::Slot(slot, yty)) => {
                self.code.emit_load(&yty, slot);
                yty
            }
            Some(YieldTarget::Stack(yty)) => yty,
            Some(YieldTarget::Branch { .. }) | None => Type::Void,
        };
        self.code.restore_slot_watermark(switch_wm);
        Ok(ret)
    }

    /// Emit optimal integer switch dispatch (`pop`/`if_icmpeq`/`tableswitch`/`lookupswitch`)
    /// using `javac`'s exact space-time cost heuristic.
    fn emit_int_dispatch(
        &mut self,
        default_lbl: Label,
        mut pairs: Vec<(i32, Label)>,
    ) -> Result<()> {
        if pairs.is_empty() {
            self.code.emit(Instruction::Pop);
            self.code.branch(BranchKind::Goto, default_lbl);
            return Ok(());
        }
        pairs.sort_by_key(|(k, _)| *k);
        pairs.dedup_by_key(|(k, _)| *k);
        if let [(key, target)] = pairs.as_slice() {
            self.code.emit_int_const(self.cp, *key)?;
            self.code.branch(BranchKind::IfIcmpeq, *target);
            self.code.branch(BranchKind::Goto, default_lbl);
            return Ok(());
        }
        let low = pairs.first().map_or(0, |(k, _)| *k);
        let high = pairs.last().map_or(0, |(k, _)| *k);
        let span = i64::from(high) - i64::from(low) + 1;
        let n = i64::try_from(pairs.len()).unwrap_or(i64::MAX);
        // `javac` Gen.java cost model: table_space + 3 * table_time <= lookup_space + 3 * lookup_time
        let use_table = span > 0 && span <= 16_384 && {
            let table_cost = (4 + span) + 3 * 3;
            let lookup_cost = (3 + 2 * n) + 3 * n;
            table_cost <= lookup_cost
        };
        if use_table {
            let mut targets = vec![default_lbl; usize::try_from(span).unwrap_or(0)];
            for (k, lbl) in &pairs {
                let off = usize::try_from(i64::from(*k) - i64::from(low)).unwrap_or(0);
                if let Some(slot) = targets.get_mut(off) {
                    *slot = *lbl;
                }
            }
            self.code.table_switch(default_lbl, low, high, targets);
        } else {
            self.code.lookup_switch(default_lbl, pairs);
        }
        Ok(())
    }

    // Avoid reading the static field: unrelated selectors must not initialize
    // the enum and a constant removed since compilation simply cannot match.
    fn emit_enum_label(
        &mut self,
        slot: u16,
        ty: &Type,
        owner: Symbol,
        name: Symbol,
        target: Label,
    ) -> Result<()> {
        let next = self.code.new_label();
        let class = self.cp.class(&owner)?;
        self.code.emit_load(ty, slot);
        self.code.emit(Instruction::Instanceof(class));
        self.code.branch(BranchKind::Ifeq, next);
        self.code.emit_load(ty, slot);
        self.code.emit(Instruction::Checkcast(class));
        let get_name = self
            .cp
            .method_ref("java/lang/Enum", "name", "()Ljava/lang/String;")?;
        self.code.emit(Instruction::Invokevirtual(get_name));
        self.code.emit_ldc(self.cp.string(name.as_str())?);
        let equals = self
            .cp
            .method_ref("java/lang/String", "equals", "(Ljava/lang/Object;)Z")?;
        self.code.emit(Instruction::Invokevirtual(equals));
        self.code.branch(BranchKind::Ifne, target);
        self.code.bind(next);
        Ok(())
    }

    fn is_concrete_enum(&self, erased: &Type) -> bool {
        matches!(erased, Type::Class(ct)
            if self
                .table
                .get_class_sym(ct.internal_name)
                .is_some_and(|c| c.kind == crate::sema::env::ClassKind::Enum))
    }

    /// Lower `String` switches with `>= 2` constant string labels using Java `String.hashCode()`
    /// + `tableswitch`/`lookupswitch` -> per-bucket `String.equals()` jumping directly to the arm.
    fn try_emit_string_switch(
        &mut self,
        sw: &SwitchBlock,
        sel_ty: &Type,
        yield_target: Option<&YieldTarget>,
        end_lbl: Label,
    ) -> Result<bool> {
        let mut string_cases: Vec<(i32, Vec<u16>, usize)> = Vec::new();
        let mut default_arm_idx: Option<usize> = None;
        let mut null_arm_idx: Option<usize> = None;
        for (idx, arm) in sw.arms.iter().enumerate() {
            for label in &arm.labels {
                match label {
                    SwitchLabel::Default(_) => default_arm_idx = Some(idx),
                    SwitchLabel::Null(_) => null_arm_idx = Some(idx),
                    SwitchLabel::Expr(e) => {
                        let Some(cv) = self.sema.get_const(*e) else {
                            return Ok(false);
                        };
                        let units = cv.string_units();
                        let hash = java_utf16_hash(&units);
                        string_cases.push((hash, units, idx));
                    }
                    SwitchLabel::Pattern(_) => return Ok(false),
                }
            }
        }
        if string_cases.len() < 2 {
            return Ok(false);
        }

        let sel_wm = self.code.save_slot_watermark();
        self.emit_expr(sw.selector)?;
        let sel_slot = self.code.alloc_local(1);
        self.code.emit_store(sel_ty, sel_slot);

        let arm_labels: Vec<Label> = std::iter::repeat_with(|| self.code.new_label())
            .take(sw.arms.len())
            .collect();
        let mut default_lbl = default_arm_idx
            .and_then(|i| arm_labels.get(i).copied())
            .unwrap_or(end_lbl);
        let throw_default_lbl = (default_arm_idx.is_none()
            && (yield_target.is_some() || self.sema.exhaustive_switches.contains(&sw.span)))
        .then(|| {
            let l = self.code.new_label();
            default_lbl = l;
            l
        });

        if let Some(nidx) = null_arm_idx {
            let nlbl = arm_labels.get(nidx).copied().unwrap_or(end_lbl);
            self.code.emit_load(sel_ty, sel_slot);
            self.code.branch(BranchKind::Ifnull, nlbl);
        } else {
            self.emit_switch_null_check(sel_ty, sel_slot)?;
        }

        let mut buckets: std::collections::BTreeMap<i32, Vec<(Vec<u16>, Label)>> =
            std::collections::BTreeMap::new();
        for (hash, units, arm_idx) in string_cases {
            let albl = arm_labels.get(arm_idx).copied().unwrap_or(end_lbl);
            buckets.entry(hash).or_default().push((units, albl));
        }

        let hash_ref = self.cp.method_ref("java/lang/String", "hashCode", "()I")?;
        let eq_ref = self
            .cp
            .method_ref("java/lang/String", "equals", "(Ljava/lang/Object;)Z")?;

        self.code.emit_load(sel_ty, sel_slot);
        self.code.emit(Instruction::Invokevirtual(hash_ref));

        let mut hash_pairs = Vec::with_capacity(buckets.len());
        let mut bucket_targets = Vec::with_capacity(buckets.len());
        for (hash, entries) in buckets {
            let blbl = self.code.new_label();
            hash_pairs.push((hash, blbl));
            bucket_targets.push((blbl, entries));
        }
        self.emit_int_dispatch(default_lbl, hash_pairs)?;

        for (blbl, entries) in bucket_targets {
            self.code.bind(blbl);
            self.alive = true;
            for (units, albl) in entries {
                self.code.emit_load(sel_ty, sel_slot);
                self.emit_const_value(&ConstValue::String(units))?;
                self.code.emit(Instruction::Invokevirtual(eq_ref));
                self.code.branch(BranchKind::Ifne, albl);
            }
            self.code.branch(BranchKind::Goto, default_lbl);
        }

        // Dispatch is complete; release `sel_slot` so arm bodies can reuse it.
        self.code.restore_slot_watermark(sel_wm);

        for (idx, arm) in sw.arms.iter().enumerate() {
            let lbl = arm_labels.get(idx).copied().unwrap_or(end_lbl);
            self.code.bind(lbl);
            self.alive = true;
            self.emit_switch_arm_body(&arm.body, yield_target, end_lbl, sw.is_rule_style)?;
        }
        if let Some(tlbl) = throw_default_lbl {
            self.code.bind(tlbl);
            self.alive = true;
            self.emit_exhaustive_switch_throw()?;
        }
        Ok(true)
    }

    /// Lower binary-compatible enum switches:
    /// - Classic enum switches (no `case null`, no patterns/guards): shared per-top-level
    ///   synthetic `$SwitchMap$` holder + `tableswitch`/`lookupswitch`/`if_icmpeq` (matching `javac`).
    /// - Nullable enum switches (`case null`) on Java 21+: `invokedynamic SwitchBootstraps.enumSwitch` + `tableswitch`.
    #[expect(
        clippy::too_many_lines,
        reason = "Emits both shared $SwitchMap$ classic enum switches and Java 21+ SwitchBootstraps.enumSwitch"
    )]
    fn try_emit_enum_switch(
        &mut self,
        sw: &SwitchBlock,
        sel_ty: &Type,
        erased_sel: &Type,
        yield_target: Option<&YieldTarget>,
        end_lbl: Label,
    ) -> Result<bool> {
        let enum_internal = erased_sel.internal_name();
        let mut const_cases: Vec<(String, usize)> = Vec::new();
        let mut default_arm_idx: Option<usize> = None;
        let mut null_arm_idx: Option<usize> = None;

        for (idx, arm) in sw.arms.iter().enumerate() {
            for label in &arm.labels {
                match label {
                    SwitchLabel::Default(_) => default_arm_idx = Some(idx),
                    SwitchLabel::Null(_) => null_arm_idx = Some(idx),
                    SwitchLabel::Expr(e) => {
                        let Some(Resolution::Field {
                            owner,
                            name,
                            is_static: true,
                            ..
                        }) = self.sema.get_resolution(*e)
                        else {
                            return Ok(false);
                        };
                        if owner.as_str() != enum_internal {
                            return Ok(false);
                        }
                        const_cases.push((name.as_str().to_string(), idx));
                    }
                    SwitchLabel::Pattern(_) => return Ok(false),
                }
            }
        }

        // The enum's $VALUES field is not ready while its constants are
        // constructed. Use the name-based dispatch below in the enum itself.
        if const_cases.is_empty() || self.class_name == enum_internal {
            return Ok(false);
        }

        let arm_labels: Vec<Label> = std::iter::repeat_with(|| self.code.new_label())
            .take(sw.arms.len())
            .collect();
        let mut default_lbl = default_arm_idx
            .and_then(|i| arm_labels.get(i).copied())
            .unwrap_or(end_lbl);
        let throw_default_lbl = (default_arm_idx.is_none()
            && (yield_target.is_some() || self.sema.exhaustive_switches.contains(&sw.span)))
        .then(|| {
            let l = self.code.new_label();
            default_lbl = l;
            l
        });

        if null_arm_idx.is_none() {
            let map = self.enum_switch_maps.map_for(&enum_internal, self.table);
            let mut pairs = Vec::with_capacity(const_cases.len());
            for (cname, arm_idx) in &const_cases {
                let (index, _) = map.constants.insert_full(cname.clone());
                let mapped_idx = i32::try_from(index + 1).unwrap_or(1);
                let albl = arm_labels.get(*arm_idx).copied().unwrap_or(end_lbl);
                pairs.push((mapped_idx, albl));
            }
            let fref = self
                .cp
                .field_ref(&map.helper_class, &map.field_name, "[I")?;
            let ord_ref = self.cp.method_ref(&enum_internal, "ordinal", "()I")?;
            self.emit_expr(sw.selector)?;
            if sel_ty.erasure() != *erased_sel {
                self.emit_cast_conversion(&sel_ty.erasure(), erased_sel)?;
            }
            self.code.emit(Instruction::Invokevirtual(ord_ref));
            // Evaluate and null-check the selector before the holder is initialized.
            self.code.emit(Instruction::Getstatic(fref));
            self.code.emit(Instruction::Swap);
            self.code.emit(Instruction::Iaload);
            self.emit_int_dispatch(default_lbl, pairs)?;
        } else if self.target.supports_switch_bootstraps() && const_cases.len() <= 240 {
            self.emit_expr(sw.selector)?;
            if sel_ty.erasure() != *erased_sel {
                self.emit_cast_conversion(&sel_ty.erasure(), erased_sel)?;
            }
            self.code.emit(Instruction::Iconst_0);

            let bsm_mref = self.cp.method_ref(
                "java/lang/runtime/SwitchBootstraps",
                "enumSwitch",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
            )?;
            let bsm_handle = self
                .cp
                .method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
            let mut bsm_args = Vec::with_capacity(const_cases.len());
            for (cname, _) in &const_cases {
                bsm_args.push(self.cp.string(cname)?);
            }
            let bsm_idx = self.cp.add_bootstrap_method(bsm_handle, bsm_args)?;
            let indy_desc = format!("(L{enum_internal};I)I");
            let indy = self.cp.invoke_dynamic(bsm_idx, "enumSwitch", &indy_desc)?;
            self.code.emit(Instruction::Invokedynamic(indy));

            let high = i32::try_from(const_cases.len() - 1).unwrap_or(0);
            let (low, mut targets) = if let Some(nidx) = null_arm_idx {
                let mut ts = Vec::with_capacity(const_cases.len() + 1);
                ts.push(arm_labels.get(nidx).copied().unwrap_or(end_lbl));
                (-1i32, ts)
            } else {
                (0i32, Vec::with_capacity(const_cases.len()))
            };
            for (_, arm_idx) in &const_cases {
                targets.push(arm_labels.get(*arm_idx).copied().unwrap_or(end_lbl));
            }
            self.code.table_switch(default_lbl, low, high, targets);
        } else {
            return Ok(false);
        }

        for (idx, arm) in sw.arms.iter().enumerate() {
            let lbl = arm_labels.get(idx).copied().unwrap_or(end_lbl);
            self.code.bind(lbl);
            self.alive = true;
            self.emit_switch_arm_body(&arm.body, yield_target, end_lbl, sw.is_rule_style)?;
        }
        if let Some(tlbl) = throw_default_lbl {
            self.code.bind(tlbl);
            self.alive = true;
            self.emit_exhaustive_switch_throw()?;
        }
        Ok(true)
    }

    /// Lower Java 21+ pattern switches using `invokedynamic SwitchBootstraps.typeSwitch` +
    /// `tableswitch`, with a restart-index loop whenever any arm has a `when` guard or record pattern.
    #[expect(
        clippy::too_many_lines,
        reason = "Emits SwitchBootstraps.typeSwitch BSM args, tableswitch, per-case bindings/guards/record patterns, and arm bodies"
    )]
    fn try_emit_type_switch(
        &mut self,
        sw: &SwitchBlock,
        sel_ty: &Type,
        erased_sel: &Type,
        yield_target: Option<&YieldTarget>,
        end_lbl: Label,
    ) -> Result<bool> {
        enum TypeSwitchCase<'a> {
            StringConst(Vec<u16>),
            IntConst(i32),
            TypePat {
                target_ty: Type,
                ty: &'a TypeRef,
                modifiers: &'a crate::ast::Modifiers,
                name: Option<&'a crate::ast::Ident>,
            },
            RecordPat {
                rec_ty: Type,
                components: &'a [Pattern],
            },
        }

        if self.is_concrete_enum(erased_sel) {
            return Ok(false);
        }
        let sel_is_integer = erased_sel.internal_symbol().as_str() == "java/lang/Integer";
        let mut cases: Vec<(TypeSwitchCase<'_>, usize, Option<ExprId>)> = Vec::new();
        let mut default_arm_idx: Option<usize> = None;
        let mut null_arm_idx: Option<usize> = None;
        let mut needs_restart = false;

        for (idx, arm) in sw.arms.iter().enumerate() {
            if arm.guard.is_some() {
                needs_restart = true;
            }
            for label in &arm.labels {
                match label {
                    SwitchLabel::Default(_) => default_arm_idx = Some(idx),
                    SwitchLabel::Null(_) => null_arm_idx = Some(idx),
                    SwitchLabel::Expr(e) => {
                        let Some(cv) = self.sema.get_const(*e) else {
                            return Ok(false);
                        };
                        match cv {
                            ConstValue::String(units) => {
                                cases.push((
                                    TypeSwitchCase::StringConst(units.clone()),
                                    idx,
                                    arm.guard,
                                ));
                            }
                            ConstValue::Int(v) if sel_is_integer => {
                                cases.push((TypeSwitchCase::IntConst(*v), idx, arm.guard));
                            }
                            _ => return Ok(false),
                        }
                    }
                    SwitchLabel::Pattern(pat) => match pat {
                        Pattern::Type {
                            ty,
                            name,
                            modifiers,
                            ..
                        } => {
                            if matches!(ty, TypeRef::Var(_)) {
                                return Ok(false);
                            }
                            let target_ty = self.resolve_local_or_type_erased(ty);
                            if !target_ty.is_reference() {
                                return Ok(false);
                            }
                            cases.push((
                                TypeSwitchCase::TypePat {
                                    target_ty,
                                    ty,
                                    modifiers,
                                    name: name.as_ref(),
                                },
                                idx,
                                arm.guard,
                            ));
                        }
                        Pattern::Record { ty, components, .. } => {
                            let rec_ty = self.resolve_local_or_type_erased(ty);
                            if !rec_ty.is_reference() {
                                return Ok(false);
                            }
                            needs_restart = true;
                            cases.push((
                                TypeSwitchCase::RecordPat { rec_ty, components },
                                idx,
                                arm.guard,
                            ));
                        }
                        Pattern::Unnamed(_) => return Ok(false),
                    },
                }
            }
        }

        if cases.is_empty() || cases.len() > 240 {
            return Ok(false);
        }

        // Build BSM constant pool arguments before emitting code.
        let mut bsm_args = Vec::with_capacity(cases.len());
        for (case_kind, _, _) in &cases {
            let arg = match case_kind {
                TypeSwitchCase::StringConst(units) => self.cp.literal_string(units)?,
                TypeSwitchCase::IntConst(v) => self.cp.integer(*v)?,
                TypeSwitchCase::TypePat { target_ty, .. } => {
                    self.cp.class(&target_ty.internal_name())?
                }
                TypeSwitchCase::RecordPat { rec_ty, .. } => {
                    self.cp.class(&rec_ty.internal_name())?
                }
            };
            bsm_args.push(arg);
        }

        let sel_wm = self.code.save_slot_watermark();
        self.emit_expr(sw.selector)?;
        let sel_slot = self.code.alloc_local(1);
        self.code.emit_store(sel_ty, sel_slot);

        let arm_labels: Vec<Label> = std::iter::repeat_with(|| self.code.new_label())
            .take(sw.arms.len())
            .collect();
        let mut default_lbl = default_arm_idx
            .and_then(|i| arm_labels.get(i).copied())
            .unwrap_or(end_lbl);
        let throw_default_lbl = (default_arm_idx.is_none()
            && (yield_target.is_some() || self.sema.exhaustive_switches.contains(&sw.span)))
        .then(|| {
            let l = self.code.new_label();
            default_lbl = l;
            l
        });

        if null_arm_idx.is_none() {
            self.emit_switch_null_check(sel_ty, sel_slot)?;
        }

        let dispatch_lbl = self.code.new_label();
        let restart_slot = needs_restart.then(|| {
            let s = self.code.alloc_local(1);
            self.code.emit(Instruction::Iconst_0);
            self.code
                .emit_store(&Type::Primitive(PrimitiveKind::Int), s);
            s
        });

        self.code.bind(dispatch_lbl);
        self.code.emit_load(sel_ty, sel_slot);
        if let Some(rslot) = restart_slot {
            self.code
                .emit_load(&Type::Primitive(PrimitiveKind::Int), rslot);
        } else {
            self.code.emit(Instruction::Iconst_0);
        }

        let bsm_mref = self.cp.method_ref(
            "java/lang/runtime/SwitchBootstraps",
            "typeSwitch",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_handle = self
            .cp
            .method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let bsm_idx = self.cp.add_bootstrap_method(bsm_handle, bsm_args)?;
        // OpenJDK 21's SwitchBootstraps.typeSwitch returns a MethodHandle(Object, int)int without
        // adapting a narrower reference parameter type; match javac by erasing reference selectors
        // to Ljava/lang/Object;.
        let indy_desc = if erased_sel.is_reference() {
            "(Ljava/lang/Object;I)I".to_string()
        } else {
            format!("({}I)I", erased_sel.descriptor())
        };
        let indy = self.cp.invoke_dynamic(bsm_idx, "typeSwitch", &indy_desc)?;
        self.code.emit(Instruction::Invokedynamic(indy));

        // Direct target if a case needs neither bindings nor guard nor record deconstruction.
        let mut stub_labels: Vec<Option<Label>> = Vec::with_capacity(cases.len());
        let high = i32::try_from(cases.len() - 1).unwrap_or(0);
        let (low, mut targets) = if let Some(nidx) = null_arm_idx {
            let mut ts = Vec::with_capacity(cases.len() + 1);
            ts.push(arm_labels.get(nidx).copied().unwrap_or(end_lbl));
            (-1i32, ts)
        } else {
            (0i32, Vec::with_capacity(cases.len()))
        };
        for (case_kind, arm_idx, guard) in &cases {
            let needs_stub = guard.is_some()
                || matches!(
                    case_kind,
                    TypeSwitchCase::TypePat { name: Some(_), .. }
                        | TypeSwitchCase::RecordPat { .. }
                );
            if needs_stub {
                let slbl = self.code.new_label();
                stub_labels.push(Some(slbl));
                targets.push(slbl);
            } else {
                stub_labels.push(None);
                targets.push(arm_labels.get(*arm_idx).copied().unwrap_or(end_lbl));
            }
        }
        self.code.table_switch(default_lbl, low, high, targets);

        // Emit per-case dispatch stubs (bindings, record deconstruction, guard + restart jump).
        let stub_wm = self.code.save_slot_watermark();
        let mut arm_bindings: Vec<Vec<LocalSlot>> = vec![Vec::new(); sw.arms.len()];
        for (case_idx, ((case_kind, arm_idx, guard), slbl_opt)) in
            cases.iter().zip(stub_labels.iter()).enumerate()
        {
            let Some(slbl) = slbl_opt else {
                continue;
            };
            self.code.restore_slot_watermark(stub_wm);
            let target_lbl = arm_labels.get(*arm_idx).copied().unwrap_or(end_lbl);
            self.code.bind(*slbl);
            self.alive = true;
            self.scopes.push(Vec::new());
            let retry_lbl = needs_restart.then(|| self.code.new_label());

            match case_kind {
                TypeSwitchCase::TypePat {
                    target_ty,
                    name,
                    ty,
                    modifiers,
                } => {
                    if let Some(id) = name {
                        self.code.emit_load(sel_ty, sel_slot);
                        if !target_ty.is_object()
                            && !crate::types::hierarchy::is_subtype(
                                self.table,
                                erased_sel,
                                &target_ty.erasure(),
                            )
                        {
                            let cidx = self.cp.class(&target_ty.internal_name())?;
                            self.code.emit(Instruction::Checkcast(cidx));
                        }
                        let bslot = self.alloc_and_bind_local(id, target_ty.clone());
                        self.code.emit_store(target_ty, bslot);
                        self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                    }
                }
                TypeSwitchCase::RecordPat { rec_ty, components } => {
                    let rlbl = retry_lbl.unwrap_or(default_lbl);
                    self.emit_record_deconstruction(
                        sel_slot, sel_ty, rec_ty, components, rlbl, true, false,
                    )?;
                }
                TypeSwitchCase::StringConst(_) | TypeSwitchCase::IntConst(_) => {}
            }

            if let Some(g) = guard {
                let rlbl = retry_lbl.unwrap_or(default_lbl);
                self.emit_branch_if_false(*g, rlbl)?;
            }
            self.code.branch(BranchKind::Goto, target_lbl);

            let popped = self.scopes.pop().unwrap_or_default();
            if let Some(slot) = arm_bindings.get_mut(*arm_idx) {
                slot.extend(popped);
            }

            if let (Some(rlbl), Some(rslot)) = (retry_lbl, restart_slot) {
                self.code.bind(rlbl);
                self.alive = true;
                self.code
                    .emit_int_const(self.cp, i32::try_from(case_idx + 1).unwrap_or(0))?;
                self.code
                    .emit_store(&Type::Primitive(PrimitiveKind::Int), rslot);
                self.code.branch(BranchKind::Goto, dispatch_lbl);
            }
        }

        let mut colon_wm = if sw.is_rule_style {
            sel_wm
        } else {
            arm_bindings
                .iter()
                .flatten()
                .map(|lv| lv.slot + lv.ty.slot_size().max(1))
                .max()
                .unwrap_or(sel_wm)
        };
        for ((arm, lbl), locals) in sw.arms.iter().zip(arm_labels).zip(arm_bindings) {
            let binding_wm = locals
                .iter()
                .map(|lv| lv.slot + lv.ty.slot_size().max(1))
                .max()
                .unwrap_or(sel_wm);
            let arm_wm = if sw.is_rule_style {
                binding_wm
            } else {
                colon_wm.max(binding_wm)
            };
            self.code.restore_slot_watermark(arm_wm);
            let count = locals.len();
            self.scopes.push(locals);
            self.code.bind(lbl);
            self.alive = true;
            self.emit_switch_arm_body(&arm.body, yield_target, end_lbl, sw.is_rule_style)?;
            let mut promoted_decl = false;
            if let Some(scope) = self.scopes.last_mut() {
                let declarations = scope.split_off(count);
                if !declarations.is_empty() {
                    promoted_decl = true;
                    if let Some(parent) = self.scopes.iter_mut().rev().nth(1) {
                        parent.extend(declarations);
                    }
                }
            }
            if promoted_decl && !sw.is_rule_style {
                colon_wm = colon_wm.max(self.code.save_slot_watermark());
                self.pop_scope(colon_wm);
            } else {
                self.pop_scope(arm_wm);
            }
        }

        if let Some(tlbl) = throw_default_lbl {
            self.code.bind(tlbl);
            self.alive = true;
            self.emit_exhaustive_switch_throw()?;
        }
        Ok(true)
    }

    fn emit_exhaustive_switch_throw(&mut self) -> Result<()> {
        if self.target.0 >= crate::version::SourceVersion::Java21 {
            let cls = self.cp.class("java/lang/MatchException")?;
            let init = self.cp.method_ref(
                "java/lang/MatchException",
                "<init>",
                "(Ljava/lang/String;Ljava/lang/Throwable;)V",
            )?;
            self.code.emit(Instruction::New(cls));
            self.code.emit(Instruction::Dup);
            self.code.emit(Instruction::Aconst_null);
            self.code.emit(Instruction::Aconst_null);
            self.code.emit(Instruction::Invokespecial(init));
        } else {
            let cls = self.cp.class("java/lang/IncompatibleClassChangeError")?;
            let init =
                self.cp
                    .method_ref("java/lang/IncompatibleClassChangeError", "<init>", "()V")?;
            self.code.emit(Instruction::New(cls));
            self.code.emit(Instruction::Dup);
            self.code.emit(Instruction::Invokespecial(init));
        }
        self.code.emit(Instruction::Athrow);
        self.alive = false;
        Ok(())
    }

    // A common boolean value join would lose locals assigned on only one outcome.
    // Test the result before running any finally blocks, then leave by the matching path.
    fn emit_boolean_yield(
        &mut self,
        value: ExprId,
        target: Label,
        when_true: bool,
        end: Label,
        cleanup_depth: usize,
    ) -> Result<()> {
        let transfer = |this: &mut Self, destination| {
            this.emit_cleanup_and_transfer(cleanup_depth, |this| {
                this.code.branch(BranchKind::Goto, destination);
                Ok(())
            })
        };
        if let Some(ConstValue::Bool(v)) = self.sema.get_const(value) {
            return transfer(self, if *v == when_true { target } else { end });
        }
        let cleanup = self.has_executable_cleanup_above(cleanup_depth);
        let taken = if cleanup {
            self.code.new_label()
        } else {
            target
        };
        if when_true {
            self.emit_branch_if_true(value, taken)?;
        } else {
            self.emit_branch_if_false(value, taken)?;
        }
        transfer(self, end)?;
        if cleanup {
            self.code.bind(taken);
            self.alive = true;
            transfer(self, target)?;
        }
        Ok(())
    }

    fn emit_switch_arm_body(
        &mut self,
        body: &SwitchArmBody,
        yield_target: Option<&YieldTarget>,
        end_lbl: Label,
        is_rule: bool,
    ) -> Result<()> {
        match body {
            SwitchArmBody::Expr(e) => {
                self.mark_span(self.arena.expr(*e).span);
                match yield_target {
                    Some(YieldTarget::Branch { target, when_true }) => {
                        return self.emit_boolean_yield(
                            *e,
                            *target,
                            *when_true,
                            end_lbl,
                            self.cleanup_stack.len(),
                        );
                    }
                    Some(YieldTarget::Slot(slot, yty)) => {
                        self.emit_expr_converted(*e, yty)?;
                        self.code.emit_store(yty, *slot);
                    }
                    Some(YieldTarget::Stack(yty)) => {
                        self.emit_expr_converted(*e, yty)?;
                    }
                    None => {
                        let t = self.emit_expr_for_effect(*e)?;
                        self.code.emit_pop(&t);
                    }
                }
                self.code.branch(BranchKind::Goto, end_lbl);
                self.alive = false;
            }
            SwitchArmBody::Throw(e, span) => {
                self.mark_span(*span);
                self.emit_expr(*e)?;
                self.code.emit(Instruction::Athrow);
                self.alive = false;
            }
            SwitchArmBody::Block(b) => {
                self.emit_block(b)?;
                if is_rule && self.alive {
                    self.code.branch(BranchKind::Goto, end_lbl);
                    self.alive = false;
                }
            }
            SwitchArmBody::Stmts(stmts) => {
                for &s in self.arena.stmt_list(*stmts) {
                    if !self.alive {
                        self.collect_dead_branch_classes_stmt(s);
                        continue;
                    }
                    self.emit_stmt_id(s)?;
                }
            }
        }
        Ok(())
    }

    /// Emit a pattern `instanceof` test, jumping to `fail_lbl` if it fails and binding pattern
    /// variables into the current lexical scope if it succeeds. Reuses existing local slots or
    /// overwrites the temporary slot in place to avoid leaking extra local slots.
    fn emit_instanceof_pattern(
        &mut self,
        inner: ExprId,
        pat: &Pattern,
        fail_lbl: Label,
    ) -> Result<()> {
        let mut stripped = inner;
        while let ExprKind::Paren(e) = &self.arena.expr(stripped).kind {
            stripped = *e;
        }
        // Fast path 1: existing local variable -> test directly without copying to a temp slot.
        if self.sema.get_const(stripped).is_none()
            && let ExprKind::Ident(_) = &self.arena.expr(stripped).kind
            && let Some(lv) = self.resolved_local(stripped).cloned()
        {
            return self.emit_pattern_match(lv.slot, &lv.ty, pat, fail_lbl);
        }
        // Fast path 2: `this` -> slot 0 directly without copying to a temp slot.
        if !self.is_static && matches!(self.arena.expr(stripped).kind, ExprKind::This(None)) {
            let this_ty = Type::class(self.class_name);
            return self.emit_pattern_match(0, &this_ty, pat, fail_lbl);
        }

        // General expression: avoid allocating separate `tmp` and binding/record slots.
        match pat {
            Pattern::Unnamed(_) => {
                let src_ty = self.emit_expr(inner)?;
                self.code.emit_pop(&src_ty);
                Ok(())
            }
            Pattern::Type {
                ty,
                name,
                modifiers,
                ..
            } => {
                let src_ty = self.emit_value(inner, true)?;
                let target_ty = if matches!(ty, TypeRef::Var(_)) {
                    name.as_ref()
                        .and_then(|id| self.sema.get_local_decl_type(id.span))
                        .cloned()
                        .unwrap_or_else(|| src_ty.clone())
                } else {
                    self.resolve_local_or_type_erased(ty)
                };
                if target_ty.is_reference() {
                    let cidx = self.cp.class(&target_ty.internal_name())?;
                    if let Some(id) = name {
                        let bslot = self.code.alloc_local(1);
                        self.code.emit_store(&src_ty, bslot);
                        self.code.emit_load(&src_ty, bslot);
                        self.code.emit(Instruction::Instanceof(cidx));
                        self.code.branch(BranchKind::Ifeq, fail_lbl);
                        if !target_ty.is_object()
                            && !crate::types::hierarchy::is_subtype(
                                self.table,
                                &src_ty.erasure(),
                                &target_ty.erasure(),
                            )
                        {
                            self.code.emit_load(&src_ty, bslot);
                            self.code.emit(Instruction::Checkcast(cidx));
                            self.code.emit_store(&target_ty, bslot);
                        }
                        self.bind_allocated_local(id, bslot, target_ty);
                        self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                    } else {
                        self.code.emit(Instruction::Instanceof(cidx));
                        self.code.branch(BranchKind::Ifeq, fail_lbl);
                    }
                } else if let Some(id) = name {
                    self.emit_conversion(&src_ty, &target_ty)?;
                    let bslot = self.alloc_and_bind_local(id, target_ty.clone());
                    self.code.emit_store(&target_ty, bslot);
                    self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                } else {
                    self.code.emit_pop(&src_ty);
                }
                Ok(())
            }
            Pattern::Record { ty, components, .. } => {
                let src_ty = self.emit_value(inner, true)?;
                let rec_ty = self.resolve_local_or_type_erased(ty);
                let tmp = self.code.alloc_local(src_ty.slot_size().max(1));
                self.code.emit_store(&src_ty, tmp);
                self.emit_record_deconstruction(
                    tmp, &src_ty, &rec_ty, components, fail_lbl, false, true,
                )
            }
        }
    }

    /// Emit a pattern match test on local `val_slot` (of `val_ty`), jumping to `fail_lbl` if it fails
    /// and binding all pattern variables into the current lexical scope if it succeeds!
    fn emit_pattern_match(
        &mut self,
        val_slot: u16,
        val_ty: &Type,
        pat: &Pattern,
        fail_lbl: Label,
    ) -> Result<()> {
        self.emit_pattern_test(val_slot, val_ty, pat, fail_lbl, false)
    }

    fn emit_pattern_test(
        &mut self,
        val_slot: u16,
        val_ty: &Type,
        pat: &Pattern,
        fail_lbl: Label,
        component: bool,
    ) -> Result<()> {
        match pat {
            Pattern::Unnamed(_) => Ok(()),
            Pattern::Type {
                ty,
                name,
                modifiers,
                ..
            } => {
                let inferred = matches!(ty, TypeRef::Var(_));
                let target_ty = if inferred {
                    name.as_ref()
                        .and_then(|id| self.sema.get_local_decl_type(id.span))
                        .cloned()
                        .unwrap_or_else(|| val_ty.clone())
                } else {
                    self.resolve_local_or_type_erased(ty)
                };
                if target_ty.is_reference() {
                    let cidx = self.cp.class(&target_ty.internal_name())?;
                    if !component
                        || !inferred
                            && !crate::types::hierarchy::is_subtype(self.table, val_ty, &target_ty)
                    {
                        self.code.emit_load(val_ty, val_slot);
                        self.code.emit(Instruction::Instanceof(cidx));
                        self.code.branch(BranchKind::Ifeq, fail_lbl);
                    }
                    if let Some(id) = name {
                        self.code.emit_load(val_ty, val_slot);
                        if !target_ty.is_object()
                            && !crate::types::hierarchy::is_subtype(
                                self.table,
                                &val_ty.erasure(),
                                &target_ty.erasure(),
                            )
                        {
                            self.code.emit(Instruction::Checkcast(cidx));
                        }
                        let bslot = self.alloc_and_bind_local(id, target_ty.clone());
                        self.code.emit_store(&target_ty, bslot);
                        self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                    }
                } else if let Some(id) = name {
                    self.code.emit_load(val_ty, val_slot);
                    self.emit_conversion(val_ty, &target_ty)?;
                    let bslot = self.alloc_and_bind_local(id, target_ty.clone());
                    self.code.emit_store(&target_ty, bslot);
                    self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                }
                Ok(())
            }
            Pattern::Record { ty, components, .. } => {
                let rec_ty = self.resolve_local_or_type_erased(ty);
                self.emit_record_deconstruction(
                    val_slot, val_ty, &rec_ty, components, fail_lbl, false, false,
                )
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "record pattern deconstruction state"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "Emits JLS §14.30.2 record deconstruction with instanceof, accessor calls, and nested patterns"
    )]
    fn emit_record_deconstruction(
        &mut self,
        val_slot: u16,
        val_ty: &Type,
        rec_ty: &Type,
        components: &[Pattern],
        fail_lbl: Label,
        skip_instanceof: bool,
        reuse_val_slot: bool,
    ) -> Result<()> {
        let rec_internal = rec_ty.internal_name();
        let cidx = self.cp.class(&rec_internal)?;
        if !skip_instanceof {
            self.code.emit_load(val_ty, val_slot);
            self.code.emit(Instruction::Instanceof(cidx));
            self.code.branch(BranchKind::Ifeq, fail_lbl);
        }
        let needs_cast =
            !crate::types::hierarchy::is_subtype(self.table, &val_ty.erasure(), &rec_ty.erasure());
        let rec_slot = if reuse_val_slot {
            if needs_cast {
                self.code.emit_load(val_ty, val_slot);
                self.code.emit(Instruction::Checkcast(cidx));
                self.code.emit_store(rec_ty, val_slot);
            }
            val_slot
        } else if !needs_cast {
            val_slot
        } else {
            self.code.emit_load(val_ty, val_slot);
            self.code.emit(Instruction::Checkcast(cidx));
            let s = self.code.alloc_local(1);
            self.code.emit_store(rec_ty, s);
            s
        };

        let comp_infos: Vec<(String, Type)> =
            self.table
                .get_class(&rec_internal)
                .map_or_else(Vec::new, |cls| {
                    cls.record_components
                        .iter()
                        .map(|rc| (rc.name.clone(), rc.ty.clone()))
                        .collect()
                });

        for (sub_pat, (comp_name, comp_ty)) in components.iter().zip(comp_infos.iter()) {
            self.code.emit_load(rec_ty, rec_slot);
            let acc_desc = format!("(){}", comp_ty.descriptor());
            let mref = self.cp.method_ref(&rec_internal, comp_name, &acc_desc)?;
            // JLS 14.30.2 wraps only failures of the component accessor.
            let start = self.code.new_label();
            let end = self.code.new_label();
            let handler = self.code.new_label();
            let success = self.code.new_label();
            self.code.bind(start);
            self.code.emit(Instruction::Invokevirtual(mref));
            self.code.bind(end);
            self.code.branch(BranchKind::Goto, success);
            self.code.add_exception(start, end, handler, 0);
            self.code.bind(handler);
            let hwm = self.code.save_slot_watermark();
            let cause = self.code.alloc_local(1);
            self.code.emit_store(&Type::object(), cause);
            let cls = self.cp.class("java/lang/MatchException")?;
            let init = self.cp.method_ref(
                "java/lang/MatchException",
                "<init>",
                "(Ljava/lang/String;Ljava/lang/Throwable;)V",
            )?;
            self.code.emit(Instruction::New(cls));
            self.code.emit(Instruction::Dup);
            self.code.emit_load(&Type::object(), cause);
            let message =
                self.cp
                    .method_ref("java/lang/Throwable", "toString", "()Ljava/lang/String;")?;
            self.code.emit(Instruction::Invokevirtual(message));
            self.code.emit_load(&Type::object(), cause);
            self.code.emit(Instruction::Invokespecial(init));
            self.code.emit(Instruction::Athrow);
            self.code.restore_slot_watermark(hwm);
            self.code.bind(success);
            match sub_pat {
                Pattern::Unnamed(_) => {
                    self.code.emit_pop(comp_ty);
                }
                Pattern::Type {
                    ty,
                    name,
                    modifiers,
                    ..
                } => {
                    let inferred = matches!(ty, TypeRef::Var(_));
                    let target_ty = if inferred {
                        name.as_ref()
                            .and_then(|id| self.sema.get_local_decl_type(id.span))
                            .cloned()
                            .unwrap_or_else(|| comp_ty.clone())
                    } else {
                        self.resolve_local_or_type_erased(ty)
                    };
                    if target_ty.is_reference() {
                        // Test unconditionality against the instantiated type, but
                        // the accessor and verifier still see the erased declaration.
                        let instantiated = self
                            .sema
                            .pattern_component_types
                            .get(&sub_pat.span())
                            .map_or(comp_ty, |&id| self.sema.type_arena.get(id));
                        let need_inst = !inferred
                            && !crate::types::hierarchy::is_subtype(
                                self.table,
                                instantiated,
                                &target_ty,
                            );
                        let comp_needs_cast = !target_ty.is_object()
                            && !crate::types::hierarchy::is_subtype(
                                self.table,
                                &comp_ty.erasure(),
                                &target_ty.erasure(),
                            );
                        if let Some(id) = name {
                            let bslot = self.code.alloc_local(1);
                            if !need_inst && !comp_needs_cast {
                                self.code.emit_store(&target_ty, bslot);
                            } else {
                                let cidx = self.cp.class(&target_ty.internal_name())?;
                                self.code.emit_store(comp_ty, bslot);
                                if need_inst {
                                    self.code.emit_load(comp_ty, bslot);
                                    self.code.emit(Instruction::Instanceof(cidx));
                                    self.code.branch(BranchKind::Ifeq, fail_lbl);
                                }
                                if comp_needs_cast {
                                    self.code.emit_load(comp_ty, bslot);
                                    self.code.emit(Instruction::Checkcast(cidx));
                                    self.code.emit_store(&target_ty, bslot);
                                }
                            }
                            self.bind_allocated_local(id, bslot, target_ty);
                            self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                        } else if need_inst {
                            let cidx = self.cp.class(&target_ty.internal_name())?;
                            self.code.emit(Instruction::Instanceof(cidx));
                            self.code.branch(BranchKind::Ifeq, fail_lbl);
                        } else {
                            self.code.emit_pop(comp_ty);
                        }
                    } else if let Some(id) = name {
                        self.emit_conversion(comp_ty, &target_ty)?;
                        let bslot = self.alloc_and_bind_local(id, target_ty.clone());
                        self.code.emit_store(&target_ty, bslot);
                        self.annotate_local(ty, modifiers, 0, bslot, 0x40)?;
                    } else {
                        self.code.emit_pop(comp_ty);
                    }
                }
                Pattern::Record {
                    ty,
                    components: nested_comps,
                    ..
                } => {
                    let nested_ty = self.resolve_local_or_type_erased(ty);
                    let cslot = self.code.alloc_local(comp_ty.slot_size().max(1));
                    self.code.emit_store(comp_ty, cslot);
                    self.emit_record_deconstruction(
                        cslot,
                        comp_ty,
                        &nested_ty,
                        nested_comps,
                        fail_lbl,
                        false,
                        true,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// Emit a field read through a synthetic getter when required.
    ///
    /// # Errors
    /// Returns an error if constant pool generation fails.
    pub fn emit_field_get(
        &mut self,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    ) -> Result<()> {
        self.emit_field_get_from(owner, owner, name, descriptor, is_static)
    }

    fn emit_field_get_from(
        &mut self,
        host: Symbol,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    ) -> Result<()> {
        let key = PrivateAccessKey::FieldGet {
            name,
            descriptor,
            is_static,
        };
        if let Some(acc) = self
            .private_access
            .lookup_member(self.class_name, host, owner, key)
        {
            let mref = acc.method_ref(self.cp)?;
            self.code.emit(Instruction::Invokestatic(mref));
            return Ok(());
        }
        let fref = self.cp.field_ref(&owner, &name, &descriptor)?;
        self.code.emit(if is_static {
            Instruction::Getstatic(fref)
        } else {
            Instruction::Getfield(fref)
        });
        Ok(())
    }

    /// Emit a field write through a synthetic setter when required.
    ///
    /// # Errors
    /// Returns an error if constant pool generation fails.
    pub fn emit_field_set(
        &mut self,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    ) -> Result<()> {
        self.emit_field_set_from(owner, owner, name, descriptor, is_static)
    }

    fn emit_field_set_from(
        &mut self,
        host: Symbol,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    ) -> Result<()> {
        let key = PrivateAccessKey::FieldSet {
            name,
            descriptor,
            is_static,
        };
        if let Some(acc) = self
            .private_access
            .lookup_member(self.class_name, host, owner, key)
        {
            let mref = acc.method_ref(self.cp)?;
            self.code.emit(Instruction::Invokestatic(mref));
            return Ok(());
        }
        let fref = self.cp.field_ref(&owner, &name, &descriptor)?;
        self.code.emit(if is_static {
            Instruction::Putstatic(fref)
        } else {
            Instruction::Putfield(fref)
        });
        Ok(())
    }

    /// Emit a constructor `invokespecial`, routing through a pre-nestmate synthetic bridge when needed.
    ///
    /// # Errors
    /// Returns an error if constant pool generation fails.
    pub fn emit_ctor_invoke(&mut self, owner: Symbol, full_desc: &str) -> Result<()> {
        if let Some(acc) = self
            .private_access
            .lookup_ctor_bridge(self.class_name, owner, full_desc)
        {
            self.code.emit(Instruction::Aconst_null);
            let mref = self
                .cp
                .method_ref(&acc.owner, "<init>", &acc.accessor_descriptor)?;
            self.code.emit(Instruction::Invokespecial(mref));
            return Ok(());
        }
        let mref = self.cp.method_ref(&owner, "<init>", full_desc)?;
        self.code.emit(Instruction::Invokespecial(mref));
        Ok(())
    }

    fn emit_switch_null_check(&mut self, sel_ty: &Type, sel_slot: u16) -> Result<()> {
        self.code.emit_load(sel_ty, sel_slot);
        if self.target.0 >= crate::version::SourceVersion::Java7 {
            let req = self.cp.method_ref(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            )?;
            self.code.emit(Instruction::Invokestatic(req));
        } else {
            let get_cls =
                self.cp
                    .method_ref("java/lang/Object", "getClass", "()Ljava/lang/Class;")?;
            self.code.emit(Instruction::Invokevirtual(get_cls));
        }
        self.code.emit(Instruction::Pop);
        Ok(())
    }

    /// Null-check the reference value on top of the stack, leaving it on top of the stack.
    fn emit_stack_null_check(&mut self) -> Result<()> {
        if self.target.0 >= crate::version::SourceVersion::Java7 {
            let req = self.cp.method_ref(
                "java/util/Objects",
                "requireNonNull",
                "(Ljava/lang/Object;)Ljava/lang/Object;",
            )?;
            self.code.emit(Instruction::Dup);
            self.code.emit(Instruction::Invokestatic(req));
        } else {
            let get_cls =
                self.cp
                    .method_ref("java/lang/Object", "getClass", "()Ljava/lang/Class;")?;
            self.code.emit(Instruction::Dup);
            self.code.emit(Instruction::Invokevirtual(get_cls));
        }
        self.code.emit(Instruction::Pop);
        Ok(())
    }

    fn emit_primitive_eq_branch(&mut self, cmp_ty: &Type, target: Label) {
        match cmp_ty {
            Type::Primitive(PrimitiveKind::Long) => {
                self.code.emit(Instruction::Lcmp);
                self.code.branch(BranchKind::Ifeq, target);
            }
            Type::Primitive(PrimitiveKind::Float) => {
                self.code.emit(Instruction::Fcmpl);
                self.code.branch(BranchKind::Ifeq, target);
            }
            Type::Primitive(PrimitiveKind::Double) => {
                self.code.emit(Instruction::Dcmpl);
                self.code.branch(BranchKind::Ifeq, target);
            }
            _ => {
                self.code.branch(BranchKind::IfIcmpeq, target);
            }
        }
    }

    fn open_range(&mut self) -> RangeId {
        let start = self.code.new_label();
        self.code.bind(start);
        let id = RangeId(self.protected_ranges.len());
        self.protected_ranges.push(ProtectedRange {
            segments: Vec::new(),
            current_start: Some(start),
        });
        id
    }

    fn pause_range(&mut self, id: RangeId) -> bool {
        if let Some(range) = self.protected_ranges.get_mut(id.0)
            && let Some(start) = range.current_start.take()
        {
            let end = self.code.new_label();
            self.code.bind(end);
            range.segments.push((start, end));
            return true;
        }
        false
    }

    fn resume_range(&mut self, id: RangeId, lbl: Label) {
        if let Some(range) = self.protected_ranges.get_mut(id.0) {
            range.current_start = Some(lbl);
        }
    }

    fn close_range(&mut self, id: RangeId) -> Vec<(Label, Label)> {
        let _ = self.pause_range(id);
        self.protected_ranges
            .get_mut(id.0)
            .map_or_else(Vec::new, |r| std::mem::take(&mut r.segments))
    }

    fn has_executable_cleanup_above(&self, target_depth: usize) -> bool {
        self.cleanup_stack
            .get(target_depth..)
            .is_some_and(|slice| slice.iter().any(CleanupAction::is_executable))
    }

    /// Emit enclosing `finally`, try-with-resources `close()`, and `monitorexit` cleanups down to
    /// `target_depth` from innermost to outermost while pausing each unwound protected range so
    /// inlined cleanup code and the final transfer instruction are excluded from their own
    /// exception handlers.
    fn emit_cleanup_and_transfer<F>(&mut self, target_depth: usize, emit_transfer: F) -> Result<()>
    where
        F: FnOnce(&mut Self) -> Result<()>,
    {
        if !self.has_executable_cleanup_above(target_depth) {
            emit_transfer(self)?;
            self.alive = false;
            return Ok(());
        }
        let saved_stack = std::mem::take(&mut self.cleanup_stack);
        let mut paused_ranges: Vec<RangeId> = Vec::new();
        let mut aborted = false;
        for i in (target_depth..saved_stack.len()).rev() {
            self.cleanup_stack = saved_stack.get(..i).unwrap_or(&[]).to_vec();
            if let Some(action) = saved_stack.get(i) {
                let range_id = action.range();
                if self.pause_range(range_id) {
                    paused_ranges.push(range_id);
                }
                match action {
                    CleanupAction::TryGuard { .. } => {}
                    CleanupAction::Finally {
                        block: fin,
                        target_depth,
                        ..
                    } => {
                        // Targets introduced inside the try/catch are out of scope in finally.
                        let inner = self.targets.split_off(*target_depth);
                        let result = self.emit_block(fin);
                        self.targets.extend(inner);
                        result?;
                        if !self.alive {
                            aborted = true;
                            break;
                        }
                    }
                    CleanupAction::CloseResource { slot, .. } => {
                        self.emit_close_resource(*slot)?;
                    }
                    CleanupAction::MonitorExit { lock_slot, .. } => {
                        self.code.emit_load(&Type::object(), *lock_slot);
                        self.code.emit(Instruction::Monitorexit);
                    }
                }
            }
        }
        if !aborted {
            emit_transfer(self)?;
            self.alive = false;
        }
        if !paused_ranges.is_empty() {
            let resume_lbl = self.code.new_label();
            self.code.bind(resume_lbl);
            for range_id in paused_ranges {
                self.resume_range(range_id, resume_lbl);
            }
        }
        self.cleanup_stack = saved_stack;
        Ok(())
    }

    fn find_break_target(&self, name: Option<&str>) -> Option<(Label, usize)> {
        if let Some(n) = name {
            self.targets
                .iter()
                .rev()
                .find(|t| t.label_name.as_deref() == Some(n))
                .map(|t| (t.break_label, t.cleanup_depth))
        } else {
            self.targets
                .iter()
                .rev()
                .find(|t| {
                    t.yield_target.is_none()
                        && (t.label_name.is_none() || t.continue_label.is_some())
                })
                .map(|t| (t.break_label, t.cleanup_depth))
        }
    }

    fn find_continue_target(&self, name: Option<&str>) -> Option<(Label, usize)> {
        if let Some(n) = name {
            self.targets
                .iter()
                .rev()
                .find(|t| t.label_name.as_deref() == Some(n) && t.continue_label.is_some())
                .and_then(|t| t.continue_label.map(|l| (l, t.cleanup_depth)))
        } else {
            self.targets
                .iter()
                .rev()
                .find_map(|t| t.continue_label.map(|l| (l, t.cleanup_depth)))
        }
    }

    fn find_matching_ctor(&self, owner: &str, arg_types: &[Type]) -> Option<(String, Vec<Type>)> {
        let cls = self.table.get_class(owner)?;
        for m in &cls.methods {
            if m.is_constructor() && m.params.len() == arg_types.len() {
                return Some((m.descriptor.as_str().to_string(), m.params.clone()));
            }
        }
        cls.methods
            .iter()
            .find(|m| m.is_constructor())
            .map(|m| (m.descriptor.as_str().to_string(), m.params.clone()))
    }

    /// Emit `expr_id` leaving its value on the operand stack and return its semantic [`Type`].
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    /// Emit bytecode for `expr_id`, leaving its value on the operand stack (if non-void).
    pub fn emit_expr(&mut self, expr_id: ExprId) -> Result<Type> {
        self.emit_value(expr_id, false)
    }

    // In a reference conversion the consumer determines the required JVM type.
    // Keep the erased result of generic reads until that conversion is emitted.
    fn emit_value(&mut self, expr_id: ExprId, erased_read: bool) -> Result<Type> {
        crate::grow_stack(|| self.emit_expr_inner(expr_id, erased_read))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "complete Java expression bytecode emitter"
    )]
    fn emit_expr_inner(&mut self, expr_id: ExprId, erased_read: bool) -> Result<Type> {
        let expr = self.arena.expr(expr_id);
        let expr_ty = self.sema.get_type(expr_id).clone();

        // Fast path: compile-time constant expression!
        if let Some(cv) = self.sema.get_const(expr_id).cloned()
            && !matches!(
                expr.kind,
                ExprKind::Assign { .. }
                    | ExprKind::Unary {
                        op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec,
                        ..
                    }
            )
        {
            self.emit_const_value(&cv)?;
            return Ok(cv.ty());
        }

        match &expr.kind {
            ExprKind::Error => {
                self.code.emit(Instruction::Aconst_null);
                Ok(Type::Error)
            }
            ExprKind::Paren(inner) => self.emit_value(*inner, erased_read),
            ExprKind::Literal(lit) => match lit {
                Literal::Null => {
                    self.code.emit(Instruction::Aconst_null);
                    Ok(Type::Null)
                }
                Literal::Bool(b) => {
                    self.code.emit(if *b {
                        Instruction::Iconst_1
                    } else {
                        Instruction::Iconst_0
                    });
                    Ok(Type::Primitive(PrimitiveKind::Boolean))
                }
                Literal::Char(c) => {
                    self.code.emit_int_const(self.cp, i32::from(*c))?;
                    Ok(Type::Primitive(PrimitiveKind::Char))
                }
                Literal::String(id) => {
                    let idx = self.cp.literal_string(self.arena.string(*id))?;
                    self.code.emit_ldc(idx);
                    Ok(Type::string())
                }
                Literal::Int(v) => {
                    self.code.emit_int_const(self.cp, *v)?;
                    Ok(Type::Primitive(PrimitiveKind::Int))
                }
                Literal::Long(v) => {
                    self.code.emit_long_const(self.cp, *v)?;
                    Ok(Type::Primitive(PrimitiveKind::Long))
                }
                Literal::NegOnlyIntMin(_) | Literal::InvalidInt { is_long: false, .. } => {
                    self.code.emit_int_const(self.cp, 0)?;
                    Ok(Type::Primitive(PrimitiveKind::Int))
                }
                Literal::NegOnlyLongMin(_) | Literal::InvalidInt { is_long: true, .. } => {
                    self.code.emit_long_const(self.cp, 0)?;
                    Ok(Type::Primitive(PrimitiveKind::Long))
                }
                Literal::Float(bits) => {
                    let f = f32::from_bits(*bits);
                    self.emit_const_value(&ConstValue::Float(f))?;
                    Ok(Type::Primitive(PrimitiveKind::Float))
                }
                Literal::Double(bits) => {
                    let d = f64::from_bits(*bits);
                    self.emit_const_value(&ConstValue::Double(d))?;
                    Ok(Type::Primitive(PrimitiveKind::Double))
                }
                Literal::InvalidFloat { is_float, .. } => {
                    if *is_float {
                        self.emit_const_value(&ConstValue::Float(0.0))?;
                        Ok(Type::Primitive(PrimitiveKind::Float))
                    } else {
                        self.emit_const_value(&ConstValue::Double(0.0))?;
                        Ok(Type::Primitive(PrimitiveKind::Double))
                    }
                }
            },
            ExprKind::This(qual) => {
                if qual.is_some() {
                    self.emit_enclosing_instance(&expr_ty.internal_name(), true)?;
                } else {
                    self.code.emit(Instruction::Aload_0);
                }
                Ok(expr_ty)
            }
            ExprKind::Super(qual) => {
                if let Some(qn) = qual {
                    let segs: Vec<&str> = qn.parts.iter().map(|p| p.name.as_str()).collect();
                    if let Some(enc) = crate::sema::enter::resolve_type_name(
                        &segs,
                        self.class_name,
                        self.file.id,
                        self.table,
                    ) {
                        // I.super on a direct superinterface denotes this. A class
                        // qualifier denotes that exact lexically enclosing instance.
                        let interface =
                            self.table.get_class(&enc).is_some_and(|c| c.is_interface());
                        self.emit_enclosing_instance(&enc, !interface)?;
                        return Ok(expr_ty);
                    }
                }
                self.code.emit(Instruction::Aload_0);
                Ok(expr_ty)
            }
            ExprKind::ClassLiteral(tr) => {
                let target = self.resolve_local_or_type_erased(tr);
                match target {
                    Type::Void => {
                        let fref =
                            self.cp
                                .field_ref("java/lang/Void", "TYPE", "Ljava/lang/Class;")?;
                        self.code.emit(Instruction::Getstatic(fref));
                    }
                    Type::Primitive(p) => {
                        let wrapper = crate::types::boxed_internal_name(p);
                        let fref = self.cp.field_ref(wrapper, "TYPE", "Ljava/lang/Class;")?;
                        self.code.emit(Instruction::Getstatic(fref));
                    }
                    other => self.emit_reference_class_literal(&other.internal_name())?,
                }
                Ok(expr_ty)
            }
            ExprKind::Ident(id) => match self.sema.get_resolution(expr_id).cloned() {
                Some(Resolution::Local {
                    name,
                    ty,
                    decl_span,
                }) => {
                    if let Some(lv) = self.resolved_local(expr_id).cloned() {
                        self.code.emit_load(&lv.ty, lv.slot);
                        return Ok(lv.ty);
                    }
                    if let Some(field_ty) = self.emit_capture_field(&name, Some(decl_span))? {
                        return Ok(field_ty);
                    }
                    self.emit_default_value(&ty);
                    Ok(ty)
                }
                Some(Resolution::Field {
                    owner,
                    name,
                    is_static,
                    ty,
                    descriptor,
                    ..
                }) => {
                    let host = self.private_access.protected_host(expr_id).unwrap_or(owner);
                    if is_static {
                        self.emit_field_get_from(host, owner, name, descriptor, true)?;
                    } else {
                        self.emit_instance_for_owner(&host)?;
                        self.emit_field_get_from(host, owner, name, descriptor, false)?;
                    }
                    let erased = Type::from_descriptor(&descriptor);
                    if erased_read && ty.is_reference() {
                        return Ok(erased);
                    }
                    self.maybe_checkcast(&erased, &ty)?;
                    Ok(ty)
                }
                _ => {
                    if let Some(lv) = self.lookup_local(&id.name).cloned() {
                        self.code.emit_load(&lv.ty, lv.slot);
                        return Ok(lv.ty);
                    }
                    if let Some(field_ty) = self.emit_capture_field(&id.name, None)? {
                        return Ok(field_ty);
                    }
                    Ok(expr_ty)
                }
            },
            ExprKind::FieldAccess {
                receiver,
                name: field_ident,
            } => match self.sema.get_resolution(expr_id).cloned() {
                Some(Resolution::ArrayLength) => {
                    self.emit_expr(*receiver)?;
                    self.mark_span(field_ident.span);
                    self.code.emit(Instruction::Arraylength);
                    Ok(Type::Primitive(PrimitiveKind::Int))
                }
                Some(Resolution::Field {
                    owner,
                    name,
                    is_static,
                    ty,
                    descriptor,
                    ..
                }) => {
                    let host = self.private_access.protected_host(expr_id).unwrap_or(owner);
                    let is_type_qual = matches!(
                        self.sema.get_resolution(*receiver),
                        Some(Resolution::Type(_))
                    );
                    let field_const = if is_type_qual {
                        None
                    } else {
                        // The symbolic owner can inherit the constant (JLS 13.1).
                        // Keep the receiver effects without triggering class initialization.
                        self.table.get_class_sym(owner).and_then(|cls| {
                            if let Some(field) = cls.find_field(name) {
                                field.const_value.clone()
                            } else {
                                let (field, _) = self.table.lookup_field(
                                    &crate::types::ClassType::simple_sym(owner),
                                    &name,
                                )?;
                                field.const_value
                            }
                        })
                    };
                    if is_static {
                        if !is_type_qual {
                            let rt = self.emit_expr(*receiver)?;
                            self.code.emit_pop(&rt);
                        }
                        if let Some(cv) = field_const {
                            self.emit_const_value(&cv)?;
                            self.emit_conversion(&cv.ty(), &ty)?;
                            return Ok(ty);
                        }
                        self.mark_span(field_ident.span);
                        self.emit_field_get_from(host, owner, name, descriptor, true)?;
                    } else {
                        let recv_actual = self.emit_expr(*receiver)?;
                        self.maybe_checkcast(&recv_actual.erasure(), &Type::class_sym(host))?;
                        if let Some(cv) = field_const {
                            let mut stripped = *receiver;
                            while let ExprKind::Paren(inner) = &self.arena.expr(stripped).kind {
                                stripped = *inner;
                            }
                            let non_null = matches!(
                                self.arena.expr(stripped).kind,
                                ExprKind::This(_) | ExprKind::Super(_)
                            );
                            if !non_null {
                                self.mark_span(field_ident.span);
                                self.emit_stack_null_check()?;
                            }
                            self.code.emit(Instruction::Pop);
                            self.emit_const_value(&cv)?;
                            self.emit_conversion(&cv.ty(), &ty)?;
                            return Ok(ty);
                        }
                        self.mark_span(field_ident.span);
                        self.emit_field_get_from(host, owner, name, descriptor, false)?;
                    }
                    let erased = Type::from_descriptor(&descriptor);
                    if erased_read && ty.is_reference() {
                        return Ok(erased);
                    }
                    self.maybe_checkcast(&erased, &ty)?;
                    Ok(ty)
                }
                _ => Ok(expr_ty),
            },
            ExprKind::MethodCall(id) => {
                let mc = self.arena.method_call(*id);
                self.annotate_type_arguments(&mc.type_args, 0x49)?;
                self.emit_method_call(
                    expr_id,
                    mc.receiver,
                    self.arena.expr_list(mc.args),
                    erased_read,
                )
            }
            ExprKind::NewClass(nc) => {
                self.annotate_type_arguments(&nc.constructor_type_args, 0x48)?;
                let args = self.arena.expr_list(nc.args);
                let ctor_res = match self.sema.get_resolution(expr_id) {
                    Some(Resolution::Method(m)) => Some(Arc::clone(m)),
                    _ => None,
                };
                let ctor_desc: &str = ctor_res.as_deref().map_or("()V", |m| m.descriptor.as_str());
                let param_tys: &[Type] = ctor_res
                    .as_deref()
                    .map_or(&[][..], |m| m.param_types.as_slice());
                let varargs_elem: Option<&Type> = ctor_res
                    .as_deref()
                    .and_then(|m| m.varargs_elem_type.as_ref());

                if let Some((
                    anon_name,
                    has_outer_this,
                    captured_slots,
                    super_outer,
                    anon_ctor_desc,
                )) = nc
                    .anonymous_body
                    .as_deref()
                    .and_then(|body| self.register_anon_class(expr_id, nc.qualifier, body))
                {
                    if super_outer.is_none()
                        && let Some(q) = nc.qualifier
                    {
                        let qt = self.emit_expr(q)?;
                        self.code.emit_pop(&qt);
                    }
                    let cidx = self.cp.class(&anon_name)?;
                    self.annotate_instruction(&nc.ty, 0, 0x44, None)?;
                    self.code.emit(Instruction::New(cidx));
                    self.code.emit(Instruction::Dup);
                    if has_outer_this {
                        self.code.emit(Instruction::Aload_0);
                    }
                    for lv in &captured_slots {
                        self.emit_capture_argument(lv, false)?;
                    }
                    if let Some(sc_enc) = super_outer {
                        if let Some(q) = nc.qualifier {
                            self.emit_expr_converted(q, &Type::class_sym(sc_enc))?;
                            self.emit_stack_null_check()?;
                        } else {
                            self.emit_instance_for_owner(&sc_enc)?;
                        }
                    }
                    self.emit_call_arguments(args, param_tys, varargs_elem)?;
                    let mref = self.cp.method_ref(&anon_name, "<init>", &anon_ctor_desc)?;
                    self.code.emit(Instruction::Invokespecial(mref));
                    return Ok(expr_ty);
                }

                let alloc_class = expr_ty.internal_symbol();
                let outer_this_enc = self
                    .table
                    .get_class_sym(alloc_class)
                    .and_then(|cls| self.sema.constructor_outer(&cls));

                let cidx = self.cp.class(&alloc_class)?;
                self.annotate_instruction(&nc.ty, 0, 0x44, None)?;
                self.code.emit(Instruction::New(cidx));
                self.code.emit(Instruction::Dup);

                let mut prefix_descs = String::new();
                if let Some(enc) = outer_this_enc {
                    if let Some(q) = nc.qualifier {
                        self.emit_expr(q)?;
                        self.emit_stack_null_check()?;
                    } else {
                        self.emit_instance_for_owner(&enc)?;
                    }
                    if count_method_desc_params(ctor_desc) == param_tys.len() {
                        prefix_descs.push('L');
                        prefix_descs.push_str(enc.as_str());
                        prefix_descs.push(';');
                    }
                } else if let Some(q) = nc.qualifier {
                    let qt = self.emit_expr(q)?;
                    self.code.emit_pop(&qt);
                }
                for ty in self.emit_local_captures(alloc_class, false)? {
                    ty.append_descriptor(&mut prefix_descs);
                }
                let full_ctor_desc: Cow<'_, str> = if prefix_descs.is_empty() {
                    Cow::Borrowed(ctor_desc)
                } else {
                    Cow::Owned(format!(
                        "({prefix_descs}{}",
                        ctor_desc.strip_prefix('(').unwrap_or(ctor_desc)
                    ))
                };
                self.emit_call_arguments(args, param_tys, varargs_elem)?;
                self.emit_ctor_invoke(alloc_class, &full_ctor_desc)?;
                Ok(expr_ty)
            }
            ExprKind::NewArray(na) => {
                self.annotate_instruction(
                    &na.element_type,
                    // With annotations on brackets the parser already represents
                    // every dimension as a TypeRef::Array layer.
                    if matches!(na.element_type, TypeRef::Array { .. }) {
                        0
                    } else {
                        u8::try_from(na.dims.len()).unwrap_or(u8::MAX)
                    },
                    0x44,
                    None,
                )?;
                if let Some(init) = &na.initializer {
                    return self.emit_array_initializer(init, &expr_ty);
                }
                let present_dims: Vec<ExprId> = na.dims.iter().copied().flatten().collect();
                for &d in &present_dims {
                    self.emit_expr_converted(d, &Type::Primitive(PrimitiveKind::Int))?;
                }
                if present_dims.len() == 1 {
                    if let Type::Array(elem) = &expr_ty {
                        match elem.as_ref() {
                            Type::Primitive(p) => {
                                self.code
                                    .emit(Instruction::Newarray(prim_to_array_type(*p)));
                            }
                            other => {
                                let cidx = self.cp.class(&other.internal_name())?;
                                self.code.emit(Instruction::Anewarray(cidx));
                            }
                        }
                    }
                } else {
                    let cidx = self.cp.class(&expr_ty.internal_name())?;
                    let dim_u8 = u8::try_from(present_dims.len()).unwrap_or(1);
                    self.code.emit(Instruction::Multianewarray(cidx, dim_u8));
                }
                Ok(expr_ty)
            }
            ExprKind::ArrayInit(init) => self.emit_array_initializer(init, &expr_ty),
            ExprKind::ArrayAccess { array, index } => {
                let arr_ty = self.emit_expr(*array)?;
                self.emit_expr_converted(*index, &Type::Primitive(PrimitiveKind::Int))?;
                let elem_ty = match arr_ty {
                    Type::Array(e) => e.as_ref().clone(),
                    _ => expr_ty.clone(),
                };
                emit_array_load(&mut self.code, &elem_ty);
                self.maybe_checkcast(&elem_ty.erasure(), &expr_ty)?;
                Ok(expr_ty)
            }
            ExprKind::Cast { expr: inner, ty } => {
                let src_ty = self.emit_value(*inner, expr_ty.is_reference())?;
                match ty.as_ref() {
                    TypeRef::Intersection(bounds, _) => {
                        self.annotate_type_arguments(bounds, 0x47)?;
                    }
                    other => self.annotate_instruction(other, 0, 0x47, Some(0))?,
                }
                self.emit_cast_conversion(&src_ty, &expr_ty)?;
                Ok(expr_ty)
            }
            ExprKind::InstanceOf(io) => {
                match &io.check {
                    InstanceOfCheck::Type(tr) => {
                        let target = self.resolve_local_or_type_erased(tr);
                        self.emit_value(io.expr, true)?;
                        self.annotate_instruction(tr, 0, 0x43, None)?;
                        let cidx = self.cp.class(&target.internal_name())?;
                        self.code.emit(Instruction::Instanceof(cidx));
                    }
                    InstanceOfCheck::Pattern(pat) => {
                        let wm = self.push_scope();
                        let fail = self.code.new_label();
                        let done = self.code.new_label();
                        self.emit_instanceof_pattern(io.expr, pat, fail)?;
                        self.code.emit(Instruction::Iconst_1);
                        self.code.branch(BranchKind::Goto, done);
                        self.code.bind(fail);
                        self.code.emit(Instruction::Iconst_0);
                        self.code.bind(done);
                        self.pop_scope(wm);
                    }
                }
                Ok(Type::Primitive(PrimitiveKind::Boolean))
            }
            ExprKind::Unary { op, expr: inner } => self.emit_unary(*op, *inner, &expr_ty),
            ExprKind::Binary { op, left, right } => {
                self.emit_binary(expr_id, *op, *left, *right, &expr_ty)
            }
            ExprKind::Assign { op, target, value } => {
                self.emit_assign(*op, *target, AssignRhs::Expr(*value), LeaveValue::After)
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                if let Some(ConstValue::Bool(val)) = self.sema.get_const(*cond) {
                    if *val {
                        self.emit_expr_converted(*then_expr, &expr_ty)?;
                        self.collect_dead_branch_classes_expr(*else_expr);
                    } else {
                        self.collect_dead_branch_classes_expr(*then_expr);
                        self.emit_expr_converted(*else_expr, &expr_ty)?;
                    }
                    return Ok(expr_ty);
                }
                if expr_ty == Type::Primitive(PrimitiveKind::Boolean) {
                    match (
                        self.sema.get_const(*then_expr),
                        self.sema.get_const(*else_expr),
                    ) {
                        (Some(ConstValue::Bool(true)), Some(ConstValue::Bool(false))) => {
                            self.emit_expr_converted(*cond, &expr_ty)?;
                            return Ok(expr_ty);
                        }
                        (Some(ConstValue::Bool(false)), Some(ConstValue::Bool(true))) => {
                            return self.emit_unary(UnaryOp::LogNot, *cond, &expr_ty);
                        }
                        _ => {}
                    }
                }
                let cond_wm = self.push_scope();
                let else_lbl = self.code.new_label();
                let end_lbl = self.code.new_label();
                self.emit_branch_if_false(*cond, else_lbl)?;
                let cond_locals = self.scopes.pop().unwrap_or_default();
                if cond_locals.is_empty() {
                    self.emit_expr_converted(*then_expr, &expr_ty)?;
                    self.code.branch(BranchKind::Goto, end_lbl);
                    self.code.bind(else_lbl);
                    self.emit_expr_converted(*else_expr, &expr_ty)?;
                    self.code.bind(end_lbl);
                } else {
                    let mut true_names = Vec::new();
                    let mut false_names = Vec::new();
                    collect_cond_pattern_names(*cond, self.arena, true, &mut true_names);
                    collect_cond_pattern_names(*cond, self.arena, false, &mut false_names);
                    let then_wm = self.push_scope();
                    if let Some(top) = self.scopes.last_mut() {
                        for lv in &cond_locals {
                            if true_names.iter().any(|n| n == &lv.name) {
                                top.push(lv.clone());
                            }
                        }
                    }
                    self.emit_expr_converted(*then_expr, &expr_ty)?;
                    self.pop_scope(then_wm);
                    self.code.branch(BranchKind::Goto, end_lbl);
                    self.code.bind(else_lbl);
                    let else_wm = self.push_scope();
                    if let Some(top) = self.scopes.last_mut() {
                        for lv in &cond_locals {
                            if false_names.iter().any(|n| n == &lv.name) {
                                top.push(lv.clone());
                            }
                        }
                    }
                    self.emit_expr_converted(*else_expr, &expr_ty)?;
                    self.pop_scope(else_wm);
                    self.code.bind(end_lbl);
                    for lv in &cond_locals {
                        if let Some(span) = lv.declaration
                            && let Some(end) = self.annotated_local_ends.remove(&span)
                        {
                            self.code.bind(end);
                        }
                    }
                }
                self.code.restore_slot_watermark(cond_wm);
                Ok(expr_ty)
            }
            ExprKind::Switch(sw) => self.emit_switch(sw, Some(YieldTarget::Stack(expr_ty))),
            ExprKind::Lambda(lam) => self.emit_lambda(expr_id, &lam.params, &lam.body),
            ExprKind::MethodRef(mr) => {
                let constructor = mr.name.name == "new";
                if let MethodRefReceiver::Type(ty) = &mr.receiver {
                    self.annotate_instruction(ty, 0, if constructor { 0x45 } else { 0x46 }, None)?;
                }
                self.annotate_type_arguments(&mr.type_args, if constructor { 0x4a } else { 0x4b })?;
                self.emit_method_ref(expr_id, &mr.receiver)
            }
        }
    }

    pub(super) fn emit_expr_for_effect(&mut self, expr_id: ExprId) -> Result<Type> {
        match &self.arena.expr(expr_id).kind {
            ExprKind::Assign { op, target, value } => {
                let _ =
                    self.emit_assign(*op, *target, AssignRhs::Expr(*value), LeaveValue::None)?;
                Ok(Type::Void)
            }
            ExprKind::Unary {
                op: op @ (UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec),
                expr: inner,
            } => {
                let delta: i32 = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
                    1
                } else {
                    -1
                };
                let ty = self.sema.get_type(expr_id).clone();
                let _ = self.emit_inc_dec(*inner, delta, LeaveValue::None, &ty)?;
                Ok(Type::Void)
            }
            ExprKind::MethodCall(id) => {
                let mc = self.arena.method_call(*id);
                self.annotate_type_arguments(&mc.type_args, 0x49)?;
                self.emit_method_call(expr_id, mc.receiver, self.arena.expr_list(mc.args), true)
            }
            _ => self.emit_expr(expr_id),
        }
    }

    /// Emit `expr_id` and convert its value on the operand stack to `target`.
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    pub fn emit_expr_converted(&mut self, expr_id: ExprId, target: &Type) -> Result<()> {
        let actual = self.emit_value(expr_id, target.is_reference())?;
        self.emit_conversion(&actual, target)
    }

    fn emit_const_value(&mut self, cv: &ConstValue) -> Result<()> {
        match cv {
            ConstValue::Bool(b) => self.code.emit(if *b {
                Instruction::Iconst_1
            } else {
                Instruction::Iconst_0
            }),
            ConstValue::Byte(v) => self.code.emit_int_const(self.cp, i32::from(*v))?,
            ConstValue::Short(v) => self.code.emit_int_const(self.cp, i32::from(*v))?,
            ConstValue::Char(v) => self.code.emit_int_const(self.cp, i32::from(*v))?,
            ConstValue::Int(v) => self.code.emit_int_const(self.cp, *v)?,
            ConstValue::Long(v) => self.code.emit_long_const(self.cp, *v)?,
            ConstValue::Float(v) => self.code.emit_float_const(self.cp, *v)?,
            ConstValue::Double(v) => self.code.emit_double_const(self.cp, *v)?,
            ConstValue::String(s) => {
                // JVMS §4.4.7: `CONSTANT_Utf8_info` max length is 65,535 MUTF-8 bytes.
                // Long constant strings (e.g. JDK charset/collation tables) are split into
                // <= 65,535-byte chunks concatenated via `StringBuilder`!
                if s.len() <= 21_845 || mutf8_byte_len(s) <= 65_535 {
                    let idx = self.cp.literal_string(s)?;
                    self.code.emit_ldc(idx);
                } else {
                    self.emit_large_string_const(s)?;
                }
            }
        }
        Ok(())
    }

    fn emit_method_receiver(
        &mut self,
        receiver: Option<ExprId>,
        owner: Symbol,
        is_static: bool,
        is_super_call: bool,
    ) -> Result<()> {
        if !is_static {
            if let Some(recv) = receiver {
                let recv_actual = self.emit_expr(recv)?;
                // Intersection-bounded receiver (e.g. `T extends A & B` invoking `B.m()`):
                // cast from erased first bound (`A`) to target method owner (`B`) if needed!
                if !is_super_call {
                    self.maybe_checkcast(&recv_actual.erasure(), &Type::class_sym(owner))?;
                }
            } else {
                self.emit_instance_for_owner(&owner)?;
            }
        } else if let Some(recv) = receiver
            && !matches!(self.sema.get_resolution(recv), Some(Resolution::Type(_)))
        {
            let rt = self.emit_expr(recv)?;
            self.code.emit_pop(&rt);
        }
        Ok(())
    }

    fn emit_method_call(
        &mut self,
        expr_id: ExprId,
        receiver: Option<ExprId>,
        args: &[ExprId],
        erased_read: bool,
    ) -> Result<Type> {
        let Some(Resolution::Method(m)) = self.sema.get_resolution(expr_id) else {
            return Ok(self.sema.get_type(expr_id).clone());
        };
        let m = Arc::clone(m);
        let name = m.name;
        let descriptor = m.descriptor;
        let owner_is_interface = m.owner_is_interface;
        let is_static = m.is_static;
        let is_private = m.is_private;

        // Qualified `Outer.super.m(...)` from an inner/anonymous class dispatches through a
        // synthetic static accessor on `Outer` so `invokespecial` runs in `Outer` itself.
        if let Some((acc_owner, acc_name, acc_desc)) =
            self.sema.super_accessor_calls.get(&expr_id).cloned()
        {
            self.emit_enclosing_instance(&acc_owner, true)?;
            self.emit_call_arguments(args, &m.param_types, m.varargs_elem_type.as_ref())?;
            let mref = self.cp.method_ref(&acc_owner, &acc_name, &acc_desc)?;
            self.code.emit(Instruction::Invokestatic(mref));
            if erased_read && m.return_type.is_reference() {
                return Ok(m.erased_return_type.clone());
            }
            self.maybe_checkcast(&m.erased_return_type, &m.return_type)?;
            return Ok(m.return_type.clone());
        }

        let owner = self
            .private_access
            .protected_host(expr_id)
            .unwrap_or(m.owner);
        let is_super_call = matches!(
            receiver.map(|r| &self.arena.expr(r).kind),
            Some(ExprKind::Super(_))
        );
        self.emit_method_receiver(receiver, owner, is_static, is_super_call)?;
        self.emit_call_arguments(args, &m.param_types, m.varargs_elem_type.as_ref())?;

        if let ExprKind::MethodCall(id) = &self.arena.expr(expr_id).kind {
            self.mark_span(self.arena.method_call(*id).name.span);
        }

        if let Some(acc) = self.private_access.lookup_member(
            self.class_name,
            owner,
            if is_static && is_super_call {
                m.owner
            } else {
                owner
            },
            PrivateAccessKey::Method {
                name,
                descriptor,
                is_static,
                owner_is_interface,
            },
        ) {
            let mref = acc.method_ref(self.cp)?;
            self.code.emit(Instruction::Invokestatic(mref));
        } else if is_static {
            let mref = if owner_is_interface {
                self.cp.interface_method_ref(&owner, &name, &descriptor)?
            } else {
                self.cp.method_ref(&owner, &name, &descriptor)?
            };
            self.code.emit(Instruction::Invokestatic(mref));
        } else if is_super_call
            || name == Symbol::INIT
            || (is_private
                && owner == self.class_name
                && (!owner_is_interface || self.target.feature() < 11))
        {
            let mref = if owner_is_interface {
                self.cp.interface_method_ref(&owner, &name, &descriptor)?
            } else {
                self.cp.method_ref(&owner, &name, &descriptor)?
            };
            self.code.emit(Instruction::Invokespecial(mref));
        } else if owner_is_interface {
            let mref = self.cp.interface_method_ref(&owner, &name, &descriptor)?;
            let count: u16 = 1 + m
                .param_types
                .iter()
                .map(|p| p.erasure().slot_size())
                .sum::<u16>();
            self.code.emit(Instruction::Invokeinterface(
                mref,
                u8::try_from(count).unwrap_or(1),
            ));
        } else {
            let mref = self.cp.method_ref(&owner, &name, &descriptor)?;
            self.code.emit(Instruction::Invokevirtual(mref));
        }

        if erased_read && m.return_type.is_reference() {
            return Ok(m.erased_return_type.clone());
        }
        self.maybe_checkcast(&m.erased_return_type, &m.return_type)?;
        Ok(m.return_type.clone())
    }

    /// Emit call arguments onto the operand stack, packing trailing varargs if required.
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    pub fn emit_call_arguments(
        &mut self,
        args: &[ExprId],
        param_types: &[Type],
        varargs_elem: Option<&Type>,
    ) -> Result<()> {
        if let Some(elem_ty) = varargs_elem {
            let fixed_count = param_types.len().saturating_sub(1);
            for (&arg, pt) in args.iter().take(fixed_count).zip(param_types.iter()) {
                self.emit_expr_converted(arg, pt)?;
            }
            let tail = args.get(fixed_count..).unwrap_or(&[]);
            self.code
                .emit_int_const(self.cp, i32::try_from(tail.len()).unwrap_or(0))?;
            match elem_ty {
                Type::Primitive(p) => self
                    .code
                    .emit(Instruction::Newarray(prim_to_array_type(*p))),
                other => {
                    let cidx = self.cp.class(&other.internal_name())?;
                    self.code.emit(Instruction::Anewarray(cidx));
                }
            }
            for (i, &arg) in tail.iter().enumerate() {
                self.code.emit(Instruction::Dup);
                self.code
                    .emit_int_const(self.cp, i32::try_from(i).unwrap_or(0))?;
                self.emit_expr_converted(arg, elem_ty)?;
                emit_array_store(&mut self.code, elem_ty);
            }
        } else {
            for (&arg, pt) in args.iter().zip(param_types.iter()) {
                self.emit_expr_converted(arg, pt)?;
            }
        }
        Ok(())
    }

    fn emit_array_initializer(
        &mut self,
        init: &crate::ast::ArrayInit,
        arr_ty: &Type,
    ) -> Result<Type> {
        let elem_ty = match arr_ty {
            Type::Array(e) => e.as_ref().clone(),
            _ => Type::object(),
        };
        let elements = self.arena.expr_list(init.elements);
        self.code
            .emit_int_const(self.cp, i32::try_from(elements.len()).unwrap_or(0))?;
        match &elem_ty {
            Type::Primitive(p) => self
                .code
                .emit(Instruction::Newarray(prim_to_array_type(*p))),
            other => {
                let cidx = self.cp.class(&other.internal_name())?;
                self.code.emit(Instruction::Anewarray(cidx));
            }
        }
        for (idx, &el) in elements.iter().enumerate() {
            self.code.emit(Instruction::Dup);
            self.code
                .emit_int_const(self.cp, i32::try_from(idx).unwrap_or(0))?;
            self.emit_expr_converted(el, &elem_ty)?;
            emit_array_store(&mut self.code, &elem_ty);
        }
        Ok(arr_ty.clone())
    }

    fn emit_unary(&mut self, op: UnaryOp, inner: ExprId, result_ty: &Type) -> Result<Type> {
        match op {
            UnaryOp::Plus => {
                self.emit_expr_converted(inner, result_ty)?;
                Ok(result_ty.clone())
            }
            UnaryOp::Neg => {
                self.emit_expr_converted(inner, result_ty)?;
                match result_ty {
                    Type::Primitive(PrimitiveKind::Long) => self.code.emit(Instruction::Lneg),
                    Type::Primitive(PrimitiveKind::Float) => self.code.emit(Instruction::Fneg),
                    Type::Primitive(PrimitiveKind::Double) => self.code.emit(Instruction::Dneg),
                    _ => self.code.emit(Instruction::Ineg),
                }
                Ok(result_ty.clone())
            }
            UnaryOp::BitNot => {
                self.emit_expr_converted(inner, result_ty)?;
                if matches!(result_ty, Type::Primitive(PrimitiveKind::Long)) {
                    self.code.emit_long_const(self.cp, -1)?;
                    self.code.emit(Instruction::Lxor);
                } else {
                    self.code.emit(Instruction::Iconst_m1);
                    self.code.emit(Instruction::Ixor);
                }
                Ok(result_ty.clone())
            }
            UnaryOp::LogNot => {
                let wm = self.push_scope();
                let true_lbl = self.code.new_label();
                let done_lbl = self.code.new_label();
                self.emit_branch_if_false(inner, true_lbl)?;
                self.code.emit(Instruction::Iconst_0);
                self.code.branch(BranchKind::Goto, done_lbl);
                self.code.bind(true_lbl);
                self.code.emit(Instruction::Iconst_1);
                self.code.bind(done_lbl);
                self.pop_scope(wm);
                Ok(Type::Primitive(PrimitiveKind::Boolean))
            }
            UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec => {
                let delta: i32 = if matches!(op, UnaryOp::PreInc | UnaryOp::PostInc) {
                    1
                } else {
                    -1
                };
                let leave = if matches!(op, UnaryOp::PostInc | UnaryOp::PostDec) {
                    LeaveValue::Before
                } else {
                    LeaveValue::After
                };
                self.emit_inc_dec(inner, delta, leave, result_ty)
            }
        }
    }

    fn emit_inc_dec(
        &mut self,
        target_id: ExprId,
        delta: i32,
        leave: LeaveValue,
        target_ty: &Type,
    ) -> Result<Type> {
        let mut target_id = target_id;
        while let ExprKind::Paren(inner) = &self.arena.expr(target_id).kind {
            target_id = *inner;
        }
        // Fast path: `int` local variable -> `iinc`!
        if matches!(target_ty, Type::Primitive(PrimitiveKind::Int))
            && let ExprKind::Ident(_) = &self.arena.expr(target_id).kind
            && let Some(lv) = self.resolved_local(target_id).cloned()
        {
            if leave == LeaveValue::Before {
                self.code.emit_load(target_ty, lv.slot);
            }
            if let (Ok(s), Ok(d)) = (u8::try_from(lv.slot), i8::try_from(delta)) {
                self.code.emit(Instruction::Iinc(s, d));
            } else {
                self.code.emit(Instruction::Iinc_w(
                    lv.slot,
                    i16::try_from(delta).unwrap_or(1),
                ));
            }
            if leave == LeaveValue::After {
                self.code.emit_load(target_ty, lv.slot);
            }
            return Ok(target_ty.clone());
        }

        // General single-evaluation path for all locals, fields, and array elements.
        let op = if delta > 0 {
            AssignOp::AddAssign
        } else {
            AssignOp::SubAssign
        };
        self.emit_assign(op, target_id, AssignRhs::IntOne, leave)
    }

    fn emit_binary(
        &mut self,
        expr_id: ExprId,
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
        result_ty: &Type,
    ) -> Result<Type> {
        // String concatenation!
        if op == BinaryOp::Add && result_ty.is_string() {
            return self.emit_string_concat(expr_id);
        }

        // Short-circuit `&&` and `||`
        if matches!(op, BinaryOp::LogAnd | BinaryOp::LogOr) {
            let wm = self.push_scope();
            let false_lbl = self.code.new_label();
            let done_lbl = self.code.new_label();
            self.emit_branch_if_false(expr_id, false_lbl)?;
            self.code.emit(Instruction::Iconst_1);
            self.code.branch(BranchKind::Goto, done_lbl);
            self.code.bind(false_lbl);
            self.code.emit(Instruction::Iconst_0);
            self.code.bind(done_lbl);
            self.pop_scope(wm);
            return Ok(Type::Primitive(PrimitiveKind::Boolean));
        }

        // Comparison operators
        if matches!(
            op,
            BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge
        ) {
            let true_lbl = self.code.new_label();
            let done_lbl = self.code.new_label();
            self.emit_comparison_branch(op, left, right, true_lbl, false)?;
            self.code.emit(Instruction::Iconst_0);
            self.code.branch(BranchKind::Goto, done_lbl);
            self.code.bind(true_lbl);
            self.code.emit(Instruction::Iconst_1);
            self.code.bind(done_lbl);
            return Ok(Type::Primitive(PrimitiveKind::Boolean));
        }

        // Shifts (RHS is always `int` masked by JVM!)
        if matches!(op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr) {
            self.emit_expr_converted(left, result_ty)?;
            self.emit_expr_converted(right, &Type::Primitive(PrimitiveKind::Int))?;
            match (op, result_ty) {
                (BinaryOp::Shl, Type::Primitive(PrimitiveKind::Long)) => {
                    self.code.emit(Instruction::Lshl);
                }
                (BinaryOp::Shr, Type::Primitive(PrimitiveKind::Long)) => {
                    self.code.emit(Instruction::Lshr);
                }
                (BinaryOp::Ushr, Type::Primitive(PrimitiveKind::Long)) => {
                    self.code.emit(Instruction::Lushr);
                }
                (BinaryOp::Shl, _) => self.code.emit(Instruction::Ishl),
                (BinaryOp::Shr, _) => self.code.emit(Instruction::Ishr),
                (BinaryOp::Ushr, _) => self.code.emit(Instruction::Iushr),
                _ => {}
            }
            return Ok(result_ty.clone());
        }

        // Arithmetic & Bitwise
        self.emit_expr_converted(left, result_ty)?;
        self.emit_expr_converted(right, result_ty)?;
        emit_binary_op_instr(&mut self.code, op, result_ty);
        Ok(result_ty.clone())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Emits chunked Java 9+ StringConcatFactory (with \\u0002 static args) and coalesced Java 8 StringBuilder"
    )]
    fn emit_string_concat(&mut self, expr_id: ExprId) -> Result<Type> {
        let mut parts: Vec<ExprId> = Vec::new();
        flatten_string_concat(expr_id, self.arena, self.sema, &mut parts);

        // Java 9+: `StringConcatFactory.makeConcatWithConstants` `invokedynamic` with `\u0002`
        // static BSM constants and automatic <=198-slot chunking for arbitrarily large concats.
        if self.target.uses_indy_string_concat() {
            // Fast path: if every part is a compile-time constant, fold directly to a String literal.
            let mut all_const = true;
            let mut folded: Vec<u16> = Vec::new();
            for &p in &parts {
                if let Some(cv) = self.sema.get_const(p) {
                    folded.extend(cv.string_units());
                } else {
                    all_const = false;
                    break;
                }
            }
            if all_const {
                self.emit_const_value(&ConstValue::String(folded))?;
                return Ok(Type::string());
            }

            let mut recipe: Vec<u16> = Vec::new();
            let mut recipe_bytes: usize = 0;
            let mut bsm_consts: Vec<u16> = Vec::new();
            let mut arg_types: Vec<Type> = Vec::new();
            let mut slots: usize = 0;

            let flush_chunk = |this: &mut Self,
                               recipe: &mut Vec<u16>,
                               recipe_bytes: &mut usize,
                               bsm_consts: &mut Vec<u16>,
                               arg_types: &mut Vec<Type>,
                               slots: &mut usize|
             -> Result<()> {
                this.emit_indy_string_concat(recipe, bsm_consts, arg_types)?;
                recipe.clear();
                recipe.push(1);
                *recipe_bytes = 1;
                bsm_consts.clear();
                arg_types.clear();
                arg_types.push(Type::string());
                *slots = 1;
                Ok(())
            };

            let last_non_const = parts
                .iter()
                .rposition(|&p| self.sema.get_const(p).is_none())
                .unwrap_or(0);

            for (idx, &p) in parts.iter().enumerate() {
                if let Some(cv) = self.sema.get_const(p) {
                    let s = cv.string_units();
                    if s.is_empty() {
                        continue;
                    }
                    let s_bytes = mutf8_byte_len(&s);
                    let has_tag = s.contains(&1) || s.contains(&2);
                    if !has_tag && s_bytes <= 60_000 {
                        if recipe_bytes + s_bytes > 60_000 && !arg_types.is_empty() {
                            flush_chunk(
                                self,
                                &mut recipe,
                                &mut recipe_bytes,
                                &mut bsm_consts,
                                &mut arg_types,
                                &mut slots,
                            )?;
                        }
                        if recipe_bytes + s_bytes <= 60_000 {
                            recipe.extend(s);
                            recipe_bytes += s_bytes;
                            continue;
                        }
                    } else if has_tag && s_bytes <= 65_535 {
                        if (bsm_consts.len() >= 198 || recipe_bytes + 1 > 60_000)
                            && !arg_types.is_empty()
                        {
                            flush_chunk(
                                self,
                                &mut recipe,
                                &mut recipe_bytes,
                                &mut bsm_consts,
                                &mut arg_types,
                                &mut slots,
                            )?;
                        }
                        if bsm_consts.len() < 198 && recipe_bytes < 60_000 {
                            let cidx = self.cp.literal_string(&s)?;
                            recipe.push(2);
                            recipe_bytes += 1;
                            bsm_consts.push(cidx);
                            continue;
                        }
                    }
                }
                let est_slots = usize::from(self.sema.get_type(p).erasure().slot_size().max(1));
                if (slots + est_slots > 198 || recipe_bytes + 1 > 60_000) && !arg_types.is_empty() {
                    flush_chunk(
                        self,
                        &mut recipe,
                        &mut recipe_bytes,
                        &mut bsm_consts,
                        &mut arg_types,
                        &mut slots,
                    )?;
                }
                let emitted = self.emit_expr(p)?;
                let has_following = idx < last_non_const;
                let passed = if emitted == Type::Null {
                    Type::object()
                } else if has_following
                    && emitted.is_reference()
                    && !emitted.is_string()
                    && emitted.unboxed().is_none()
                {
                    // JLS §15.18.1 / JDK-8273914: convert mutable reference operands to String
                    // at their original left-to-right evaluation point before later operands
                    // can mutate them.
                    let val_of = self.cp.method_ref(
                        "java/lang/String",
                        "valueOf",
                        "(Ljava/lang/Object;)Ljava/lang/String;",
                    )?;
                    self.code.emit(Instruction::Invokestatic(val_of));
                    Type::string()
                } else {
                    emitted.erasure()
                };
                recipe.push(1);
                recipe_bytes += 1;
                slots += usize::from(passed.slot_size().max(1));
                arg_types.push(passed);
            }

            if arg_types.is_empty() {
                // Only static constants remained (should already be caught by `all_const`).
                self.emit_const_value(&ConstValue::String(recipe))?;
            } else {
                self.emit_indy_string_concat(&recipe, &bsm_consts, &arg_types)?;
            }
            return Ok(Type::string());
        }

        // Java 8 and earlier: `StringBuilder` chain with coalesced adjacent compile-time constants!
        let builder = self.concat_builder();
        let sb_cls = self.cp.class(builder)?;
        let sb_init = self.cp.method_ref(builder, "<init>", "()V")?;
        self.code.emit(Instruction::New(sb_cls));
        self.code.emit(Instruction::Dup);
        self.code.emit(Instruction::Invokespecial(sb_init));

        let str_append_ref = self.append_method(&Type::string())?;
        let mut pending_const: Vec<u16> = Vec::new();
        for p in parts {
            if let Some(cv) = self.sema.get_const(p) {
                pending_const.extend(cv.string_units());
                continue;
            }
            if !pending_const.is_empty() {
                self.emit_const_value(&ConstValue::String(std::mem::take(&mut pending_const)))?;
                self.code.emit(Instruction::Invokevirtual(str_append_ref));
            }
            let pt = self.emit_expr(p)?;
            let append_ref = self.append_method(&pt)?;
            self.code.emit(Instruction::Invokevirtual(append_ref));
        }
        if !pending_const.is_empty() {
            self.emit_const_value(&ConstValue::String(pending_const))?;
            self.code.emit(Instruction::Invokevirtual(str_append_ref));
        }

        let to_str = self
            .cp
            .method_ref(builder, "toString", "()Ljava/lang/String;")?;
        self.code.emit(Instruction::Invokevirtual(to_str));
        Ok(Type::string())
    }

    fn emit_indy_string_concat(
        &mut self,
        recipe: &[u16],
        bsm_consts: &[u16],
        arg_types: &[Type],
    ) -> Result<()> {
        let indy_desc = method_descriptor(arg_types, &Type::string());
        let bsm_mref = self.cp.method_ref(
            "java/lang/invoke/StringConcatFactory",
            "makeConcatWithConstants",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/String;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;",
        )?;
        let bsm_handle = self
            .cp
            .method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let recipe_idx = self.cp.literal_string(recipe)?;
        let mut bsm_args = Vec::with_capacity(1 + bsm_consts.len());
        bsm_args.push(recipe_idx);
        bsm_args.extend_from_slice(bsm_consts);
        let bsm_idx = self.cp.add_bootstrap_method(bsm_handle, bsm_args)?;
        let indy = self
            .cp
            .invoke_dynamic(bsm_idx, "makeConcatWithConstants", &indy_desc)?;
        self.code.emit(Instruction::Invokedynamic(indy));
        Ok(())
    }

    fn emit_assign_rhs_converted(&mut self, value: AssignRhs, target: &Type) -> Result<()> {
        match value {
            AssignRhs::Expr(expr_id) => self.emit_expr_converted(expr_id, target),
            AssignRhs::IntOne => {
                self.code.emit(Instruction::Iconst_1);
                self.emit_conversion(&Type::Primitive(PrimitiveKind::Int), target)
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Emits simple and compound assignments for locals, static/instance fields, and array elements with optional stack dup"
    )]
    fn emit_assign(
        &mut self,
        op: AssignOp,
        target_id: ExprId,
        value: AssignRhs,
        leave: LeaveValue,
    ) -> Result<Type> {
        let mut target_id = target_id;
        while let ExprKind::Paren(inner) = &self.arena.expr(target_id).kind {
            target_id = *inner;
        }
        let target = self.arena.expr(target_id);
        let lhs_ty = self.sema.get_type(target_id).clone();

        // Compound assignment helper: evaluate LHS once, combine with RHS, convert back to `lhs_ty`.
        if let Some(bin_op) = op.binary_op() {
            match &target.kind {
                ExprKind::Ident(_) => {
                    if let Some(lv) = self.resolved_local(target_id).cloned() {
                        // Fast path: `i += k` / `i -= k` on an `int` local with constant delta fitting in `i16` -> `iinc` / `iinc_w`!
                        if lv.ty == Type::Primitive(PrimitiveKind::Int)
                            && matches!(bin_op, BinaryOp::Add | BinaryOp::Sub)
                        {
                            let const_delta: Option<i32> = match value {
                                AssignRhs::IntOne => Some(1),
                                AssignRhs::Expr(rhs_id)
                                    if matches!(
                                        self.sema.get_type(rhs_id),
                                        Type::Primitive(
                                            PrimitiveKind::Byte
                                                | PrimitiveKind::Short
                                                | PrimitiveKind::Char
                                                | PrimitiveKind::Int
                                        )
                                    ) && !matches!(
                                        self.arena.expr(rhs_id).kind,
                                        ExprKind::Assign { .. }
                                            | ExprKind::Unary {
                                                op: UnaryOp::PreInc
                                                    | UnaryOp::PreDec
                                                    | UnaryOp::PostInc
                                                    | UnaryOp::PostDec,
                                                ..
                                            }
                                    ) =>
                                {
                                    self.sema.get_const(rhs_id).and_then(ConstValue::as_i32)
                                }
                                AssignRhs::Expr(_) => None,
                            };
                            let signed_delta = const_delta.and_then(|d| {
                                if bin_op == BinaryOp::Sub {
                                    d.checked_neg()
                                } else {
                                    Some(d)
                                }
                            });
                            if let Some(delta) = signed_delta
                                && let Ok(delta_i16) = i16::try_from(delta)
                            {
                                if leave == LeaveValue::Before {
                                    self.code.emit_load(&lv.ty, lv.slot);
                                }
                                if let (Ok(slot_u8), Ok(delta_i8)) =
                                    (u8::try_from(lv.slot), i8::try_from(delta_i16))
                                {
                                    self.code.emit(Instruction::Iinc(slot_u8, delta_i8));
                                } else {
                                    self.code.emit(Instruction::Iinc_w(lv.slot, delta_i16));
                                }
                                if leave == LeaveValue::After {
                                    self.code.emit_load(&lv.ty, lv.slot);
                                }
                                return Ok(lv.ty);
                            }
                        }
                        self.code.emit_load(&lv.ty, lv.slot);
                        if leave == LeaveValue::Before {
                            self.code.emit_dup(&lv.ty);
                        }
                        self.emit_compound_rhs(bin_op, &lv.ty, value)?;
                        if leave == LeaveValue::After {
                            self.code.emit_dup(&lv.ty);
                        }
                        self.code.emit_store(&lv.ty, lv.slot);
                        return Ok(lv.ty);
                    }
                    if let Some(Resolution::Field {
                        owner,
                        name,
                        is_static,
                        ty,
                        descriptor,
                        ..
                    }) = self.sema.get_resolution(target_id).cloned()
                    {
                        let host = self
                            .private_access
                            .protected_host(target_id)
                            .unwrap_or(owner);
                        if is_static {
                            self.emit_field_get_from(host, owner, name, descriptor, true)?;
                            self.maybe_checkcast(&Type::from_descriptor(&descriptor), &ty)?;
                            if leave == LeaveValue::Before {
                                self.code.emit_dup(&ty);
                            }
                            self.emit_compound_rhs(bin_op, &ty, value)?;
                            if leave == LeaveValue::After {
                                self.code.emit_dup(&ty);
                            }
                            self.emit_field_set_from(host, owner, name, descriptor, true)?;
                        } else {
                            self.emit_instance_for_owner(&host)?;
                            self.code.emit(Instruction::Dup);
                            self.emit_field_get_from(host, owner, name, descriptor, false)?;
                            self.maybe_checkcast(&Type::from_descriptor(&descriptor), &ty)?;
                            if leave == LeaveValue::Before {
                                self.code.emit(if ty.slot_size() == 2 {
                                    Instruction::Dup2_x1
                                } else {
                                    Instruction::Dup_x1
                                });
                            }
                            self.emit_compound_rhs(bin_op, &ty, value)?;
                            if leave == LeaveValue::After {
                                self.code.emit(if ty.slot_size() == 2 {
                                    Instruction::Dup2_x1
                                } else {
                                    Instruction::Dup_x1
                                });
                            }
                            self.emit_field_set_from(host, owner, name, descriptor, false)?;
                        }
                        return Ok(ty);
                    }
                }
                ExprKind::FieldAccess { receiver, .. } => {
                    if let Some(Resolution::Field {
                        owner,
                        name,
                        is_static,
                        ty,
                        descriptor,
                        ..
                    }) = self.sema.get_resolution(target_id).cloned()
                    {
                        let host = self
                            .private_access
                            .protected_host(target_id)
                            .unwrap_or(owner);
                        if is_static {
                            if !matches!(
                                self.sema.get_resolution(*receiver),
                                Some(Resolution::Type(_))
                            ) {
                                let rt = self.emit_expr(*receiver)?;
                                self.code.emit_pop(&rt);
                            }
                            self.emit_field_get_from(host, owner, name, descriptor, true)?;
                            self.maybe_checkcast(&Type::from_descriptor(&descriptor), &ty)?;
                            if leave == LeaveValue::Before {
                                self.code.emit_dup(&ty);
                            }
                            self.emit_compound_rhs(bin_op, &ty, value)?;
                            if leave == LeaveValue::After {
                                self.code.emit_dup(&ty);
                            }
                            self.emit_field_set_from(host, owner, name, descriptor, true)?;
                        } else {
                            let recv_actual = self.emit_expr(*receiver)?;
                            self.maybe_checkcast(&recv_actual.erasure(), &Type::class_sym(host))?;
                            self.code.emit(Instruction::Dup);
                            self.emit_field_get_from(host, owner, name, descriptor, false)?;
                            self.maybe_checkcast(&Type::from_descriptor(&descriptor), &ty)?;
                            if leave == LeaveValue::Before {
                                self.code.emit(if ty.slot_size() == 2 {
                                    Instruction::Dup2_x1
                                } else {
                                    Instruction::Dup_x1
                                });
                            }
                            self.emit_compound_rhs(bin_op, &ty, value)?;
                            if leave == LeaveValue::After {
                                self.code.emit(if ty.slot_size() == 2 {
                                    Instruction::Dup2_x1
                                } else {
                                    Instruction::Dup_x1
                                });
                            }
                            self.emit_field_set_from(host, owner, name, descriptor, false)?;
                        }
                        return Ok(ty);
                    }
                }
                ExprKind::ArrayAccess { array, index } => {
                    let arr_ty = self.emit_expr(*array)?;
                    self.emit_expr_converted(*index, &Type::Primitive(PrimitiveKind::Int))?;
                    let elem_ty = match arr_ty {
                        Type::Array(e) => e.as_ref().clone(),
                        _ => lhs_ty.clone(),
                    };
                    self.code.emit(Instruction::Dup2);
                    emit_array_load(&mut self.code, &elem_ty);
                    self.maybe_checkcast(&elem_ty.erasure(), &lhs_ty)?;
                    if leave == LeaveValue::Before {
                        self.code.emit(if lhs_ty.slot_size() == 2 {
                            Instruction::Dup2_x2
                        } else {
                            Instruction::Dup_x2
                        });
                    }
                    self.emit_compound_rhs(bin_op, &lhs_ty, value)?;
                    if leave == LeaveValue::After {
                        self.code.emit(if lhs_ty.slot_size() == 2 {
                            Instruction::Dup2_x2
                        } else {
                            Instruction::Dup_x2
                        });
                    }
                    emit_array_store(&mut self.code, &elem_ty);
                    return Ok(lhs_ty);
                }
                _ => {}
            }
        }

        // Plain `=` assignment
        let leave_value = leave != LeaveValue::None;
        match &target.kind {
            ExprKind::Ident(_) => {
                if let Some(lv) = self.resolved_local(target_id).cloned() {
                    self.emit_assign_rhs_converted(value, &lv.ty)?;
                    if leave_value {
                        self.code.emit_dup(&lv.ty);
                    }
                    self.code.emit_store(&lv.ty, lv.slot);
                    return Ok(lv.ty);
                }
                if let Some(Resolution::Field {
                    owner,
                    name,
                    is_static,
                    ty,
                    descriptor,
                    ..
                }) = self.sema.get_resolution(target_id).cloned()
                {
                    let host = self
                        .private_access
                        .protected_host(target_id)
                        .unwrap_or(owner);
                    if is_static {
                        self.emit_assign_rhs_converted(value, &ty)?;
                        if leave_value {
                            self.code.emit_dup(&ty);
                        }
                        self.emit_field_set_from(host, owner, name, descriptor, true)?;
                    } else {
                        self.emit_instance_for_owner(&host)?;
                        self.emit_assign_rhs_converted(value, &ty)?;
                        if leave_value {
                            self.code.emit(if ty.slot_size() == 2 {
                                Instruction::Dup2_x1
                            } else {
                                Instruction::Dup_x1
                            });
                        }
                        self.emit_field_set_from(host, owner, name, descriptor, false)?;
                    }
                    return Ok(ty);
                }
            }
            ExprKind::FieldAccess { receiver, .. } => {
                if let Some(Resolution::Field {
                    owner,
                    name,
                    is_static,
                    ty,
                    descriptor,
                    ..
                }) = self.sema.get_resolution(target_id).cloned()
                {
                    let host = self
                        .private_access
                        .protected_host(target_id)
                        .unwrap_or(owner);
                    if is_static {
                        if !matches!(
                            self.sema.get_resolution(*receiver),
                            Some(Resolution::Type(_))
                        ) {
                            let rt = self.emit_expr(*receiver)?;
                            self.code.emit_pop(&rt);
                        }
                        self.emit_assign_rhs_converted(value, &ty)?;
                        if leave_value {
                            self.code.emit_dup(&ty);
                        }
                        self.emit_field_set_from(host, owner, name, descriptor, true)?;
                    } else {
                        let recv_actual = self.emit_expr(*receiver)?;
                        self.maybe_checkcast(&recv_actual.erasure(), &Type::class_sym(host))?;
                        self.emit_assign_rhs_converted(value, &ty)?;
                        if leave_value {
                            self.code.emit(if ty.slot_size() == 2 {
                                Instruction::Dup2_x1
                            } else {
                                Instruction::Dup_x1
                            });
                        }
                        self.emit_field_set_from(host, owner, name, descriptor, false)?;
                    }
                    return Ok(ty);
                }
            }
            ExprKind::ArrayAccess { array, index } => {
                self.emit_expr(*array)?;
                self.emit_expr_converted(*index, &Type::Primitive(PrimitiveKind::Int))?;
                self.emit_assign_rhs_converted(value, &lhs_ty)?;
                if leave_value {
                    self.code.emit(if lhs_ty.slot_size() == 2 {
                        Instruction::Dup2_x2
                    } else {
                        Instruction::Dup_x2
                    });
                }
                emit_array_store(&mut self.code, &lhs_ty);
                return Ok(lhs_ty);
            }
            _ => {}
        }
        Ok(lhs_ty)
    }

    /// Given LHS already on stack with type `lhs_ty`, combine with `value` using `bin_op` and convert back to `lhs_ty`.
    #[expect(
        clippy::too_many_lines,
        reason = "Emits Java 9+ StringConcatFactory, Java 8 StringBuilder, and numeric compound assignments"
    )]
    fn emit_compound_rhs(
        &mut self,
        bin_op: BinaryOp,
        lhs_ty: &Type,
        value: AssignRhs,
    ) -> Result<()> {
        let rhs_raw = match value {
            AssignRhs::Expr(expr_id) => self.sema.get_type(expr_id).clone(),
            AssignRhs::IntOne => Type::Primitive(PrimitiveKind::Int),
        };
        if bin_op == BinaryOp::Add && (lhs_ty.is_string() || rhs_raw.is_string()) {
            // `s += rhs` (including `Object o = "a"; o += "b";`)
            if self.target.uses_indy_string_concat() {
                let lhs_passed = if lhs_ty == &Type::Null {
                    Type::object()
                } else if lhs_ty.is_reference() && !lhs_ty.is_string() && lhs_ty.unboxed().is_none()
                {
                    let val_of = self.cp.method_ref(
                        "java/lang/String",
                        "valueOf",
                        "(Ljava/lang/Object;)Ljava/lang/String;",
                    )?;
                    self.code.emit(Instruction::Invokestatic(val_of));
                    Type::string()
                } else {
                    lhs_ty.erasure()
                };
                let mut recipe = vec![1u16];
                let mut bsm_consts = Vec::new();
                let mut arg_types = vec![lhs_passed];
                let mut baked_rhs = false;
                if let AssignRhs::Expr(rhs_id) = value
                    && let Some(cv) = self.sema.get_const(rhs_id)
                {
                    let s = cv.string_units();
                    let s_bytes = mutf8_byte_len(&s);
                    let has_tag = s.contains(&1) || s.contains(&2);
                    if !has_tag && s_bytes <= 60_000 {
                        recipe.extend(s);
                        baked_rhs = true;
                    } else if has_tag && s_bytes <= 65_535 {
                        let cidx = self.cp.literal_string(&s)?;
                        recipe.push(2);
                        bsm_consts.push(cidx);
                        baked_rhs = true;
                    }
                }
                if !baked_rhs {
                    let rt = match value {
                        AssignRhs::Expr(expr_id) => self.emit_expr(expr_id)?,
                        AssignRhs::IntOne => {
                            self.code.emit(Instruction::Iconst_1);
                            Type::Primitive(PrimitiveKind::Int)
                        }
                    };
                    let rhs_passed = if rt == Type::Null {
                        Type::object()
                    } else {
                        rt.erasure()
                    };
                    recipe.push(1);
                    arg_types.push(rhs_passed);
                }
                self.emit_indy_string_concat(&recipe, &bsm_consts, &arg_types)?;
                return Ok(());
            }

            let sb_wm = self.code.save_slot_watermark();
            let builder = self.concat_builder();
            let sb_cls = self.cp.class(builder)?;
            let sb_init = self.cp.method_ref(builder, "<init>", "()V")?;
            let tmp = self.code.alloc_local(1);
            self.code.emit_store(lhs_ty, tmp);
            self.code.emit(Instruction::New(sb_cls));
            self.code.emit(Instruction::Dup);
            self.code.emit(Instruction::Invokespecial(sb_init));
            self.code.emit_load(lhs_ty, tmp);
            let app_s = self.append_method(lhs_ty)?;
            self.code.emit(Instruction::Invokevirtual(app_s));
            let rt = match value {
                AssignRhs::Expr(expr_id) => self.emit_expr(expr_id)?,
                AssignRhs::IntOne => {
                    self.code.emit(Instruction::Iconst_1);
                    Type::Primitive(PrimitiveKind::Int)
                }
            };
            let app_r = self.append_method(&rt)?;
            self.code.emit(Instruction::Invokevirtual(app_r));
            let to_s = self
                .cp
                .method_ref(builder, "toString", "()Ljava/lang/String;")?;
            self.code.emit(Instruction::Invokevirtual(to_s));
            self.code.restore_slot_watermark(sb_wm);
            return Ok(());
        }

        let lhs_prim = match lhs_ty {
            Type::Primitive(p) => *p,
            other => other.unboxed().unwrap_or(PrimitiveKind::Int),
        };
        let rhs_prim = match &rhs_raw {
            Type::Primitive(p) => *p,
            other => other.unboxed().unwrap_or(PrimitiveKind::Int),
        };
        let op_ty = if matches!(bin_op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr) {
            Type::Primitive(unary_numeric_promotion(lhs_prim))
        } else {
            Type::Primitive(binary_numeric_promotion(lhs_prim, rhs_prim))
        };
        self.emit_conversion(lhs_ty, &op_ty)?;
        if matches!(bin_op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Ushr) {
            self.emit_assign_rhs_converted(value, &Type::Primitive(PrimitiveKind::Int))?;
        } else {
            self.emit_assign_rhs_converted(value, &op_ty)?;
        }
        emit_binary_op_instr(&mut self.code, bin_op, &op_ty);
        if let Some(u) = lhs_ty.unboxed() {
            self.emit_conversion(&op_ty, &Type::Primitive(u))?;
            self.emit_conversion(&Type::Primitive(u), lhs_ty)
        } else {
            self.emit_cast_conversion(&op_ty, lhs_ty)
        }
    }

    fn early_outer(&self) -> Option<LocalSlot> {
        if self.is_static {
            // A nested closure in an early constructor lambda reuses its capture.
            return self.lookup_local(EARLY_OUTER).cloned();
        }
        if !self.in_early_ctor {
            return None;
        }
        if let Some(outer) = self
            .captured_local_fields
            .iter()
            .find(|f| f.local.name == EARLY_OUTER)
            && let Some(param) = self.hidden_parameter(&outer.field_name)
        {
            return Some(LocalSlot {
                name: EARLY_OUTER.to_owned(),
                declaration: Some(crate::Span::SYNTHETIC),
                slot: param.slot,
                ty: outer.local.ty.clone(),
                start_label: Label(u32::MAX),
            });
        }
        let cls = self.table.get_source_class(self.class_name)?;
        if !cls.needs_outer_this() {
            return None;
        }
        Some(LocalSlot {
            name: EARLY_OUTER.to_owned(),
            declaration: Some(crate::Span::SYNTHETIC),
            slot: 1,
            ty: Type::class_sym(cls.enclosing_class?),
            start_label: Label(u32::MAX),
        })
    }

    fn lambda_helper_name(&mut self, prefix: &str) -> String {
        let class = self.table.get_source_class(self.class_name);
        loop {
            let name = format!("lambda${prefix}{}", self.lambda_counter);
            *self.lambda_counter += 1;
            if !class.is_some_and(|cls| {
                let symbol = Symbol::intern(&name);
                cls.method_indices_by_name(symbol).map_or_else(
                    || cls.methods.iter().any(|m| m.name == symbol),
                    |indices| !indices.is_empty(),
                )
            }) {
                return name;
            }
        }
    }

    fn emit_lambda(
        &mut self,
        expr_id: ExprId,
        params: &LambdaParams,
        body: &LambdaBody,
    ) -> Result<Type> {
        let Some(ft) = self.sema.lambda_targets.get(&expr_id).cloned() else {
            self.code.emit(Instruction::Aconst_null);
            return Ok(self.sema.get_type(expr_id).clone());
        };

        let param_ids: Vec<_> = match params {
            LambdaParams::SingleInferred(id) => vec![id],
            LambdaParams::Inferred(ids) => ids.iter().collect(),
            LambdaParams::Typed(ps) => ps.iter().map(|p| &p.name).collect(),
        };
        let lambda_params = param_ids
            .iter()
            .zip(&ft.sam_param_types)
            .map(|(id, t)| (id.name.as_str().to_string(), t.clone(), Some(id.span)))
            .collect();

        // Discover captured outer locals and this usage inside the lambda.
        let outer_locals: Vec<_> = self.scopes.iter().flatten().collect();
        let mut captures_seen = AHashSet::new();
        let mut captures_order: Vec<LocalSlot> = Vec::new();
        let mut uses_this = false;
        let param_set: AHashSet<Symbol> = param_ids.iter().map(|id| id.name).collect();
        let cap_ctx = CaptureCtx {
            owner: Symbol::intern(self.class_name),
            arena: self.arena,
            sema: self.sema,
            table: self.table,
            captured_local_fields: &self.captured_local_fields,
            enclosing_captures: &self.enclosing_captures,
            local_class_captures: &self.local_class_captures,
            is_static_enclosing: self.is_static || self.in_early_ctor,
        };
        collect_lambda_captures_body(
            body,
            &param_set,
            &outer_locals,
            &cap_ctx,
            &mut captures_seen,
            &mut captures_order,
            &mut uses_this,
        );
        let is_static = self.is_static || self.in_early_ctor || !uses_this;
        if uses_this && let Some(outer) = self.early_outer() {
            captures_order.push(outer);
        }

        let synth_name =
            self.lambda_helper_name(&format!("{}$", self.method_name.replace(['<', '>'], "_")));

        let mut impl_param_types: Vec<Type> = captures_order.iter().map(|c| c.ty.clone()).collect();
        impl_param_types.extend(ft.sam_param_types.iter().cloned());
        let impl_desc = method_descriptor(&impl_param_types, &ft.sam_return_type);

        // Push captured values (`this` if non-static, then each captured local) onto operand stack
        let mut indy_params = Vec::new();
        if !is_static {
            self.code.emit(Instruction::Aload_0);
            indy_params.push(Type::class(self.class_name));
        }
        for cap in &captures_order {
            self.code.emit_load(&cap.ty, cap.slot);
            indy_params.push(cap.ty.clone());
        }

        let indy_desc = method_descriptor(&indy_params, &Type::class(ft.interface_name.clone()));
        let owner_is_iface = self
            .table
            .get_class(self.class_name)
            .is_some_and(|c| c.is_interface());
        let impl_mref = if owner_is_iface {
            self.cp
                .interface_method_ref(self.class_name, &synth_name, &impl_desc)?
        } else {
            self.cp
                .method_ref(self.class_name, &synth_name, &impl_desc)?
        };
        let impl_kind = if is_static {
            ReferenceKind::InvokeStatic
        } else {
            ReferenceKind::InvokeSpecial
        };
        let impl_handle = self.cp.method_handle(impl_kind, impl_mref)?;
        self.emit_lambda_metafactory(&ft, impl_handle, &indy_desc, &indy_params, expr_id)?;

        if let Some((name, desc)) = self.enclosing_method {
            self.cp
                .lambda_enclosing_methods
                .insert(synth_name.clone(), (name.to_owned(), desc.to_owned()));
        }
        self.pending_lambdas.push(PendingLambdaMethod {
            name: synth_name,
            is_static,
            captures: captures_order,
            params: lambda_params,
            return_type: ft.sam_return_type.clone(),
            descriptor: impl_desc,
            body: ImplementationBody::Lambda(body.clone()),
            local_class_captures: self.local_class_captures.clone(),
        });

        Ok(Type::class(ft.interface_name))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Handles static, bound/unbound instance, super, constructor, and array constructor method references"
    )]
    fn emit_method_ref(&mut self, expr_id: ExprId, receiver: &MethodRefReceiver) -> Result<Type> {
        let Some(mut mrt) = self.sema.method_ref_targets.get(&expr_id).cloned() else {
            self.code.emit(Instruction::Aconst_null);
            return Ok(self.sema.get_type(expr_id).clone());
        };

        if let Some(host) = self.private_access.protected_host(expr_id) {
            mrt.owner = host.to_string();
        }
        let mut indy_params = Vec::new();
        if matches!(mrt.kind, MethodRefKind::Constructor)
            && let Some(cls) = self.table.get_class(&mrt.owner)
            && let Some(outer) = self.sema.constructor_outer(&cls)
        {
            self.emit_instance_for_owner(&outer)?;
            indy_params.push(Type::class_sym(outer));
            if count_method_desc_params(&mrt.method_descriptor) == mrt.implementation_params.len() {
                mrt.method_descriptor.insert_str(1, &format!("L{outer};"));
            }
        }
        if matches!(mrt.kind, MethodRefKind::Constructor) {
            let captures = self.emit_local_captures(Symbol::intern(&mrt.owner), false)?;
            if !captures.is_empty() {
                let offset = 1 + indy_params
                    .iter()
                    .map(|ty| ty.descriptor().len())
                    .sum::<usize>();
                let prefix: String = captures.iter().map(Type::descriptor).collect();
                mrt.method_descriptor.insert_str(offset, &prefix);
                indy_params.extend(captures);
            }
        }
        // For X::f with X extends A & B, the SAM may pass an erased A
        // while the selected method handle requires a B receiver.
        let adapt_receiver = matches!(mrt.kind, MethodRefKind::UnboundInstance)
            && mrt.functional.sam_param_types.first().is_some_and(|ty| {
                matches!(ty, Type::TypeVar(_) | Type::Intersection(_))
                    && !is_erased_subtype(
                        self.table,
                        ty.erasure().internal_symbol(),
                        Symbol::intern(&mrt.owner),
                    )
            });
        let handle = match &mrt.kind {
            MethodRefKind::Super => {
                if let Some((owner, name, descriptor)) =
                    self.sema.super_accessor_calls.get(&expr_id)
                {
                    self.emit_enclosing_instance(owner, true)?;
                    let receiver = Type::class(owner.as_str());
                    indy_params.push(receiver.clone());
                    // Keep the adapter for conversions and variable-arity argument packing.
                    mrt.kind = MethodRefKind::Static;
                    mrt.owner.clone_from(owner);
                    mrt.method_name.clone_from(name);
                    mrt.method_descriptor.clone_from(descriptor);
                    mrt.owner_is_interface = false;
                    mrt.is_private = false;
                    mrt.implementation_params.insert(0, receiver);
                } else {
                    self.code.emit(Instruction::Aload_0);
                    indy_params.push(Type::class(self.class_name));
                }
                self.method_ref_adapter(&mrt, &indy_params)?
            }
            _ if self.sema.indirect_method_refs.contains(&expr_id)
                || adapt_receiver
                || mrt.variable_arity
                || mrt.owner.starts_with('[') && mrt.method_name == "clone" =>
            {
                if matches!(mrt.kind, MethodRefKind::BoundInstance)
                    && let MethodRefReceiver::Expr(recv) = receiver
                {
                    let owner = if mrt.owner.starts_with('[') {
                        Type::from_descriptor(&mrt.owner)
                    } else {
                        Type::class(mrt.owner.as_str())
                    };
                    self.emit_expr_converted(*recv, &owner)?;
                    self.emit_stack_null_check()?;
                    indy_params.push(owner);
                }
                self.method_ref_adapter(&mrt, &indy_params)?
            }
            MethodRefKind::Static => {
                let mref = if let Some(acc) =
                    self.private_access.lookup_method_ref(self.class_name, &mrt)
                {
                    acc.method_ref(self.cp)?
                } else if mrt.owner_is_interface {
                    self.cp.interface_method_ref(
                        &mrt.owner,
                        &mrt.method_name,
                        &mrt.method_descriptor,
                    )?
                } else {
                    self.cp
                        .method_ref(&mrt.owner, &mrt.method_name, &mrt.method_descriptor)?
                };
                self.cp.method_handle(ReferenceKind::InvokeStatic, mref)?
            }
            MethodRefKind::BoundInstance => {
                if let MethodRefReceiver::Expr(recv_expr) = receiver {
                    let rt = self.emit_expr(*recv_expr)?;
                    let mut stripped = *recv_expr;
                    while let ExprKind::Paren(inner) = &self.arena.expr(stripped).kind {
                        stripped = *inner;
                    }
                    let provably_non_null = matches!(
                        self.arena.expr(stripped).kind,
                        ExprKind::This(_)
                            | ExprKind::NewClass(_)
                            | ExprKind::NewArray(_)
                            | ExprKind::ClassLiteral(_)
                            | ExprKind::Literal(Literal::String(_))
                    );
                    if !provably_non_null {
                        self.emit_stack_null_check()?;
                    }
                    let owner_ty = Type::class(mrt.owner.as_str());
                    let erased_rt = rt.erasure();
                    if rt == Type::Null {
                        indy_params.push(owner_ty);
                    } else if !is_erased_subtype(
                        self.table,
                        erased_rt.internal_symbol(),
                        Symbol::intern(&mrt.owner),
                    ) {
                        self.maybe_checkcast(&erased_rt, &owner_ty)?;
                        indy_params.push(owner_ty);
                    } else {
                        indy_params.push(erased_rt);
                    }
                }
                let (kind, mref) = if let Some(acc) =
                    self.private_access.lookup_method_ref(self.class_name, &mrt)
                {
                    let mref = acc.method_ref(self.cp)?;
                    (ReferenceKind::InvokeStatic, mref)
                } else if mrt.is_private
                    && self.target.feature() < 11
                    && mrt.owner == self.class_name
                {
                    let mref = if mrt.owner_is_interface {
                        self.cp.interface_method_ref(
                            &mrt.owner,
                            &mrt.method_name,
                            &mrt.method_descriptor,
                        )?
                    } else {
                        self.cp
                            .method_ref(&mrt.owner, &mrt.method_name, &mrt.method_descriptor)?
                    };
                    (ReferenceKind::InvokeSpecial, mref)
                } else if mrt.owner_is_interface {
                    (
                        ReferenceKind::InvokeInterface,
                        self.cp.interface_method_ref(
                            &mrt.owner,
                            &mrt.method_name,
                            &mrt.method_descriptor,
                        )?,
                    )
                } else {
                    (
                        ReferenceKind::InvokeVirtual,
                        self.cp
                            .method_ref(&mrt.owner, &mrt.method_name, &mrt.method_descriptor)?,
                    )
                };
                self.cp.method_handle(kind, mref)?
            }
            MethodRefKind::UnboundInstance => {
                let (kind, mref) = if let Some(acc) =
                    self.private_access.lookup_method_ref(self.class_name, &mrt)
                {
                    let mref = acc.method_ref(self.cp)?;
                    (ReferenceKind::InvokeStatic, mref)
                } else if mrt.is_private
                    && self.target.feature() < 11
                    && mrt.owner == self.class_name
                {
                    let mref = if mrt.owner_is_interface {
                        self.cp.interface_method_ref(
                            &mrt.owner,
                            &mrt.method_name,
                            &mrt.method_descriptor,
                        )?
                    } else {
                        self.cp
                            .method_ref(&mrt.owner, &mrt.method_name, &mrt.method_descriptor)?
                    };
                    (ReferenceKind::InvokeSpecial, mref)
                } else if mrt.owner_is_interface {
                    (
                        ReferenceKind::InvokeInterface,
                        self.cp.interface_method_ref(
                            &mrt.owner,
                            &mrt.method_name,
                            &mrt.method_descriptor,
                        )?,
                    )
                } else {
                    (
                        ReferenceKind::InvokeVirtual,
                        self.cp
                            .method_ref(&mrt.owner, &mrt.method_name, &mrt.method_descriptor)?,
                    )
                };
                self.cp.method_handle(kind, mref)?
            }
            MethodRefKind::Constructor => {
                if mrt.is_private
                    && let Some(acc) = self.private_access.lookup_ctor_factory(
                        self.class_name,
                        Symbol::intern(&mrt.owner),
                        &mrt.method_descriptor,
                    )
                {
                    let mref = self.cp.method_ref(
                        &acc.owner,
                        &acc.accessor_name,
                        &acc.accessor_descriptor,
                    )?;
                    self.cp.method_handle(ReferenceKind::InvokeStatic, mref)?
                } else {
                    let mref = self
                        .cp
                        .method_ref(&mrt.owner, "<init>", &mrt.method_descriptor)?;
                    self.cp
                        .method_handle(ReferenceKind::NewInvokeSpecial, mref)?
                }
            }
            MethodRefKind::ArrayConstructor(arr_ty) => {
                // Reuse an existing synthetic factory method for the same array type within this class.
                let desc = format!("(I){}", arr_ty.descriptor());
                let synth = if let Some(existing) = self
                    .pending_array_ctors
                    .iter()
                    .find(|ac| ac.array_type.descriptor() == arr_ty.descriptor())
                {
                    existing.name.clone()
                } else {
                    let name = self.lambda_helper_name(&format!(
                        "{}$",
                        self.method_name.replace(['<', '>'], "_")
                    ));
                    self.pending_array_ctors.push(PendingArrayCtor {
                        name: name.clone(),
                        array_type: arr_ty.clone(),
                    });
                    name
                };
                let mref = if self
                    .table
                    .get_class(self.class_name)
                    .is_some_and(|c| c.is_interface())
                {
                    self.cp
                        .interface_method_ref(self.class_name, &synth, &desc)?
                } else {
                    self.cp.method_ref(self.class_name, &synth, &desc)?
                };
                self.cp.method_handle(ReferenceKind::InvokeStatic, mref)?
            }
        };

        let indy_desc = method_descriptor(
            &indy_params,
            &Type::class(mrt.functional.interface_name.clone()),
        );
        self.emit_lambda_metafactory(&mrt.functional, handle, &indy_desc, &indy_params, expr_id)?;
        Ok(Type::class(mrt.functional.interface_name))
    }

    fn method_ref_adapter(&mut self, target: &MethodRefTarget, captures: &[Type]) -> Result<u16> {
        let name = self.lambda_helper_name("ref_");
        let ft = &target.functional;
        let params: Vec<_> = captures
            .iter()
            .chain(&ft.sam_param_types)
            .cloned()
            .collect();
        let descriptor = method_descriptor(&params, &ft.sam_return_type);
        let reference = if self
            .table
            .get_class(self.class_name)
            .is_some_and(|c| c.is_interface())
        {
            self.cp
                .interface_method_ref(self.class_name, &name, &descriptor)?
        } else {
            self.cp.method_ref(self.class_name, &name, &descriptor)?
        };
        self.pending_lambdas.push(PendingLambdaMethod {
            name,
            descriptor,
            is_static: true,
            captures: Vec::new(),
            params: params
                .into_iter()
                .enumerate()
                .map(|(i, t)| (format!("arg{i}"), t, None))
                .collect(),
            return_type: ft.sam_return_type.clone(),
            body: ImplementationBody::Adapter(Box::new(target.clone())),
            local_class_captures: AHashMap::new(),
        });
        self.cp
            .method_handle(ReferenceKind::InvokeStatic, reference)
    }

    /// Emit a static helper whose leading arguments are the captured receivers.
    pub(super) fn emit_method_ref_adapter(
        &mut self,
        target: &MethodRefTarget,
        params: &[(String, Type, Option<crate::Span>)],
    ) -> Result<()> {
        let constructor = matches!(target.kind, MethodRefKind::Constructor);
        let mut actuals = params.iter().map(|(_, ty, _)| ty);
        let mut slot = 0;
        let factory = if constructor && target.is_private {
            self.private_access.lookup_ctor_factory(
                self.class_name,
                Symbol::intern(&target.owner),
                &target.method_descriptor,
            )
        } else {
            None
        };
        if constructor && factory.is_none() {
            self.code
                .emit(Instruction::New(self.cp.class(&target.owner)?));
            self.code.emit(Instruction::Dup);
        }
        let leading = if constructor {
            params
                .len()
                .saturating_sub(target.functional.sam_param_types.len())
        } else {
            usize::from(!matches!(target.kind, MethodRefKind::Static))
        };
        for ty in actuals.by_ref().take(leading) {
            self.code.emit_load(ty, slot);
            if matches!(target.kind, MethodRefKind::UnboundInstance)
                && matches!(ty, Type::TypeVar(_) | Type::Intersection(_))
            {
                self.maybe_checkcast(&ty.erasure(), &Type::class(target.owner.as_str()))?;
            }
            slot += ty.slot_size();
        }
        let fixed = target
            .implementation_params
            .len()
            .saturating_sub(usize::from(target.variable_arity));
        for (formal, actual) in target
            .implementation_params
            .iter()
            .take(fixed)
            .zip(&mut actuals)
        {
            self.code.emit_load(actual, slot);
            slot += actual.slot_size();
            self.emit_conversion(actual, formal)?;
        }
        if target.variable_arity
            && let Some(Type::Array(elem)) = target.implementation_params.last()
        {
            self.code
                .emit_int_const(self.cp, i32::try_from(actuals.len()).unwrap_or(0))?;
            match elem.as_ref() {
                Type::Primitive(p) => self
                    .code
                    .emit(Instruction::Newarray(prim_to_array_type(*p))),
                other => self.code.emit(Instruction::Anewarray(
                    self.cp.class(&other.internal_name())?,
                )),
            }
            for (i, actual) in actuals.enumerate() {
                self.code.emit(Instruction::Dup);
                self.code
                    .emit_int_const(self.cp, i32::try_from(i).unwrap_or(0))?;
                self.code.emit_load(actual, slot);
                slot += actual.slot_size();
                self.emit_conversion(actual, elem)?;
                emit_array_store(&mut self.code, elem);
            }
        }
        if let Some(factory) = factory {
            self.code
                .emit(Instruction::Invokestatic(factory.method_ref(self.cp)?));
        } else {
            self.emit_adapter_invocation(target)?;
        }
        let required = &target.functional.sam_return_type;
        let result = &target.implementation_return;
        if *required == Type::Void {
            self.code.emit_pop(result);
        } else {
            if !constructor && let Some((_, desc)) = target.method_descriptor.rsplit_once(')') {
                self.maybe_checkcast(&Type::from_descriptor(desc), result)?;
            }
            self.emit_conversion(result, required)?;
        }
        self.code.emit_return(required);
        Ok(())
    }

    fn emit_adapter_invocation(&mut self, target: &MethodRefTarget) -> Result<()> {
        if let Some(acc) = self
            .private_access
            .lookup_method_ref(self.class_name, target)
        {
            let reference = acc.method_ref(self.cp)?;
            self.code.emit(Instruction::Invokestatic(reference));
        } else {
            let reference = if target.owner_is_interface {
                self.cp.interface_method_ref(
                    &target.owner,
                    &target.method_name,
                    &target.method_descriptor,
                )?
            } else {
                self.cp.method_ref(
                    &target.owner,
                    &target.method_name,
                    &target.method_descriptor,
                )?
            };
            self.code.emit(match target.kind {
                MethodRefKind::Super | MethodRefKind::Constructor => {
                    Instruction::Invokespecial(reference)
                }
                MethodRefKind::Static => Instruction::Invokestatic(reference),
                _ if target.is_private
                    && self.target.feature() < 11
                    && target.owner == self.class_name =>
                {
                    Instruction::Invokespecial(reference)
                }
                _ if target.owner_is_interface => {
                    let count = 1 + target
                        .implementation_params
                        .iter()
                        .map(Type::slot_size)
                        .sum::<u16>();
                    Instruction::Invokeinterface(reference, u8::try_from(count).unwrap_or(u8::MAX))
                }
                _ => Instruction::Invokevirtual(reference),
            });
        }
        Ok(())
    }

    fn emit_lambda_metafactory(
        &mut self,
        ft: &FunctionalTarget,
        impl_handle: u16,
        indy_desc: &str,
        captures: &[Type],
        expr: ExprId,
    ) -> Result<()> {
        let serializable = crate::types::hierarchy::is_subtype(
            self.table,
            self.sema.get_type(expr),
            &Type::class_sym(Symbol::SERIALIZABLE),
        );
        let mut markers = Vec::new();
        if let Type::Intersection(bounds) = self.sema.get_type(expr) {
            for bound in bounds.iter() {
                let sym = bound.internal_symbol();
                if sym != Symbol::SERIALIZABLE
                    && sym.as_str() != ft.interface_name
                    && sym != Symbol::OBJECT
                    && !markers.contains(&sym)
                {
                    markers.push(sym);
                }
            }
        }
        // LambdaMetafactory.FLAG_SERIALIZABLE, FLAG_MARKERS and FLAG_BRIDGES.
        let flags = i32::from(serializable)
            | if markers.is_empty() { 0 } else { 2 }
            | if ft.bridge_descriptors.is_empty() {
                0
            } else {
                4
            };
        let bsm_mref = if flags != 0 {
            self.cp.method_ref("java/lang/invoke/LambdaMetafactory","altMetafactory",
                "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;[Ljava/lang/Object;)Ljava/lang/invoke/CallSite;")?
        } else {
            self.cp.method_ref(
            "java/lang/invoke/LambdaMetafactory",
            "metafactory",
            "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodType;Ljava/lang/invoke/MethodHandle;Ljava/lang/invoke/MethodType;)Ljava/lang/invoke/CallSite;",
        )?
        };
        let bsm_handle = self
            .cp
            .method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
        let sam_mt = self.cp.method_type(&ft.sam_erased_descriptor)?;
        let inst_mt = self.cp.method_type(&ft.instantiated_descriptor)?;
        let mut arguments = vec![sam_mt, impl_handle, inst_mt];
        if flags != 0 {
            arguments.push(self.cp.integer(flags)?);
            if !markers.is_empty() {
                arguments.push(
                    self.cp
                        .integer(i32::try_from(markers.len()).unwrap_or(i32::MAX))?,
                );
                for marker in markers {
                    arguments.push(self.cp.class(&marker)?);
                }
            }
            if !ft.bridge_descriptors.is_empty() {
                arguments.push(
                    self.cp
                        .integer(i32::try_from(ft.bridge_descriptors.len()).unwrap_or(i32::MAX))?,
                );
                for descriptor in &ft.bridge_descriptors {
                    arguments.push(self.cp.method_type(descriptor)?);
                }
            }
        }
        let bsm_idx = self.cp.add_bootstrap_method(bsm_handle, arguments)?;
        let indy = self.cp.invoke_dynamic(bsm_idx, &ft.sam_name, indy_desc)?;
        if serializable
            && !self
                .cp
                .serializable_sites
                .iter()
                .any(|site| site.indy == indy)
        {
            self.cp
                .serializable_sites
                .push(crate::codegen::cp::SerializableSite {
                    indy,
                    implementation: impl_handle,
                    target: ft.clone(),
                    captures: captures.to_vec(),
                });
        }
        self.code.emit(Instruction::Invokedynamic(indy));
        Ok(())
    }

    fn emit_branch_if_false(&mut self, expr_id: ExprId, target: Label) -> Result<()> {
        crate::grow_stack(|| self.emit_branch_if_false_inner(expr_id, target))
    }

    fn emit_branch_if_false_inner(&mut self, expr_id: ExprId, target: Label) -> Result<()> {
        if let Some(ConstValue::Bool(val)) = self.sema.get_const(expr_id) {
            if !*val {
                self.code.branch(BranchKind::Goto, target);
            }
            return Ok(());
        }
        if let ExprKind::InstanceOf(io) = &self.arena.expr(expr_id).kind
            && let InstanceOfCheck::Pattern(pat) = &io.check
        {
            return self.emit_instanceof_pattern(io.expr, pat, target);
        }
        match &self.arena.expr(expr_id).kind {
            ExprKind::Paren(inner) => self.emit_branch_if_false(*inner, target),
            ExprKind::Switch(sw) if self.sema.get_type(expr_id).is_primitive() => {
                self.emit_switch(
                    sw,
                    Some(YieldTarget::Branch {
                        target,
                        when_true: false,
                    }),
                )?;
                Ok(())
            }
            ExprKind::Unary {
                op: UnaryOp::LogNot,
                expr: inner,
            } => self.emit_branch_if_true(*inner, target),
            ExprKind::Binary {
                op: BinaryOp::LogAnd,
                left,
                right,
            } => {
                self.emit_branch_if_false(*left, target)?;
                self.emit_branch_if_false(*right, target)
            }
            ExprKind::Binary {
                op: BinaryOp::LogOr,
                left,
                right,
            } => {
                let fall = self.code.new_label();
                self.emit_branch_if_true(*left, fall)?;
                self.emit_branch_if_false(*right, target)?;
                self.code.bind(fall);
                Ok(())
            }
            ExprKind::Binary {
                op:
                    op @ (BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge),
                left,
                right,
            } => self.emit_comparison_branch(*op, *left, *right, target, true),
            // A reference conditional must produce its boxed value before unboxing.
            // A null arm on its own cannot feed an integer branch.
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } if self.sema.get_type(expr_id).is_primitive() => {
                if let Some(ConstValue::Bool(val)) = self.sema.get_const(*cond) {
                    if *val {
                        self.emit_branch_if_false(*then_expr, target)?;
                        self.collect_dead_branch_classes_expr(*else_expr);
                    } else {
                        self.collect_dead_branch_classes_expr(*then_expr);
                        self.emit_branch_if_false(*else_expr, target)?;
                    }
                    return Ok(());
                }
                let wm = self.push_scope();
                let else_lbl = self.code.new_label();
                let fall_lbl = self.code.new_label();
                self.emit_branch_if_false(*cond, else_lbl)?;
                self.emit_branch_if_false(*then_expr, target)?;
                self.code.branch(BranchKind::Goto, fall_lbl);
                self.code.bind(else_lbl);
                self.emit_branch_if_false(*else_expr, target)?;
                self.code.bind(fall_lbl);
                self.pop_scope(wm);
                Ok(())
            }
            _ => {
                self.emit_expr_converted(expr_id, &Type::Primitive(PrimitiveKind::Boolean))?;
                self.code.branch(BranchKind::Ifeq, target);
                Ok(())
            }
        }
    }

    fn emit_branch_if_true(&mut self, expr_id: ExprId, target: Label) -> Result<()> {
        crate::grow_stack(|| self.emit_branch_if_true_inner(expr_id, target))
    }

    fn emit_branch_if_true_inner(&mut self, expr_id: ExprId, target: Label) -> Result<()> {
        if let Some(ConstValue::Bool(val)) = self.sema.get_const(expr_id) {
            if *val {
                self.code.branch(BranchKind::Goto, target);
            }
            return Ok(());
        }
        if let ExprKind::InstanceOf(io) = &self.arena.expr(expr_id).kind
            && let InstanceOfCheck::Pattern(pat) = &io.check
        {
            let fall = self.code.new_label();
            self.emit_instanceof_pattern(io.expr, pat, fall)?;
            self.code.branch(BranchKind::Goto, target);
            self.code.bind(fall);
            return Ok(());
        }
        match &self.arena.expr(expr_id).kind {
            ExprKind::Paren(inner) => self.emit_branch_if_true(*inner, target),
            ExprKind::Switch(sw) if self.sema.get_type(expr_id).is_primitive() => {
                self.emit_switch(
                    sw,
                    Some(YieldTarget::Branch {
                        target,
                        when_true: true,
                    }),
                )?;
                Ok(())
            }
            ExprKind::Unary {
                op: UnaryOp::LogNot,
                expr: inner,
            } => self.emit_branch_if_false(*inner, target),
            ExprKind::Binary {
                op: BinaryOp::LogOr,
                left,
                right,
            } => {
                self.emit_branch_if_true(*left, target)?;
                self.emit_branch_if_true(*right, target)
            }
            ExprKind::Binary {
                op: BinaryOp::LogAnd,
                left,
                right,
            } => {
                let fall = self.code.new_label();
                self.emit_branch_if_false(*left, fall)?;
                self.emit_branch_if_true(*right, target)?;
                self.code.bind(fall);
                Ok(())
            }
            ExprKind::Binary {
                op:
                    op @ (BinaryOp::Eq
                    | BinaryOp::Ne
                    | BinaryOp::Lt
                    | BinaryOp::Le
                    | BinaryOp::Gt
                    | BinaryOp::Ge),
                left,
                right,
            } => self.emit_comparison_branch(*op, *left, *right, target, false),
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } if self.sema.get_type(expr_id).is_primitive() => {
                if let Some(ConstValue::Bool(val)) = self.sema.get_const(*cond) {
                    if *val {
                        self.emit_branch_if_true(*then_expr, target)?;
                        self.collect_dead_branch_classes_expr(*else_expr);
                    } else {
                        self.collect_dead_branch_classes_expr(*then_expr);
                        self.emit_branch_if_true(*else_expr, target)?;
                    }
                    return Ok(());
                }
                let wm = self.push_scope();
                let else_lbl = self.code.new_label();
                let fall_lbl = self.code.new_label();
                self.emit_branch_if_false(*cond, else_lbl)?;
                self.emit_branch_if_true(*then_expr, target)?;
                self.code.branch(BranchKind::Goto, fall_lbl);
                self.code.bind(else_lbl);
                self.emit_branch_if_true(*else_expr, target)?;
                self.code.bind(fall_lbl);
                self.pop_scope(wm);
                Ok(())
            }
            _ => {
                self.emit_expr_converted(expr_id, &Type::Primitive(PrimitiveKind::Boolean))?;
                self.code.branch(BranchKind::Ifne, target);
                Ok(())
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Emits reference, boolean, int, long, float, and double conditional branch sequences"
    )]
    fn emit_comparison_branch(
        &mut self,
        op: BinaryOp,
        left: ExprId,
        right: ExprId,
        target: Label,
        invert: bool,
    ) -> Result<()> {
        let lt = self.sema.get_type(left).clone();
        let rt = self.sema.get_type(right).clone();
        let eff_op = if invert { invert_cmp(op) } else { op };

        // Reference equality (`==` / `!=`) including `null` fast paths (`ifnull`/`ifnonnull`)
        let left_is_null = matches!(self.arena.expr(left).kind, ExprKind::Literal(Literal::Null));
        let right_is_null = matches!(
            self.arena.expr(right).kind,
            ExprKind::Literal(Literal::Null)
        );
        if matches!(op, BinaryOp::Eq | BinaryOp::Ne)
            && ((lt.is_reference() && rt.is_reference()) || left_is_null || right_is_null)
        {
            if right_is_null {
                self.emit_value(left, true)?;
                self.code.branch(
                    if eff_op == BinaryOp::Eq {
                        BranchKind::Ifnull
                    } else {
                        BranchKind::Ifnonnull
                    },
                    target,
                );
                return Ok(());
            }
            if left_is_null {
                self.emit_value(right, true)?;
                self.code.branch(
                    if eff_op == BinaryOp::Eq {
                        BranchKind::Ifnull
                    } else {
                        BranchKind::Ifnonnull
                    },
                    target,
                );
                return Ok(());
            }
            self.emit_value(left, true)?;
            self.emit_value(right, true)?;
            self.code.branch(
                if eff_op == BinaryOp::Eq {
                    BranchKind::IfAcmpeq
                } else {
                    BranchKind::IfAcmpne
                },
                target,
            );
            return Ok(());
        }

        let lp = match &lt {
            Type::Primitive(p) => *p,
            other => other.unboxed().unwrap_or(PrimitiveKind::Int),
        };
        let rp = match &rt {
            Type::Primitive(p) => *p,
            other => other.unboxed().unwrap_or(PrimitiveKind::Int),
        };

        if lp == PrimitiveKind::Boolean && rp == PrimitiveKind::Boolean {
            self.emit_expr_converted(left, &Type::Primitive(PrimitiveKind::Boolean))?;
            self.emit_expr_converted(right, &Type::Primitive(PrimitiveKind::Boolean))?;
            self.code.branch(
                if eff_op == BinaryOp::Eq {
                    BranchKind::IfIcmpeq
                } else {
                    BranchKind::IfIcmpne
                },
                target,
            );
            return Ok(());
        }

        let promoted = binary_numeric_promotion(lp, rp);
        let pty = Type::Primitive(promoted);

        // `0 <op> x` for `int`-promoted comparisons -> emit only `x` and single-operand `if<flip(op)>`!
        if promoted == PrimitiveKind::Int
            && self.sema.get_const(left).and_then(ConstValue::as_i32) == Some(0)
            && !matches!(
                self.arena.expr(left).kind,
                ExprKind::Assign { .. }
                    | ExprKind::Unary {
                        op: UnaryOp::PreInc | UnaryOp::PreDec | UnaryOp::PostInc | UnaryOp::PostDec,
                        ..
                    }
            )
        {
            self.emit_expr_converted(right, &pty)?;
            let flipped = match eff_op {
                BinaryOp::Lt => BinaryOp::Gt,
                BinaryOp::Le => BinaryOp::Ge,
                BinaryOp::Gt => BinaryOp::Lt,
                BinaryOp::Ge => BinaryOp::Le,
                other => other,
            };
            self.code.branch(zero_branch(flipped), target);
            return Ok(());
        }

        self.emit_expr_converted(left, &pty)?;
        self.emit_expr_converted(right, &pty)?;

        match promoted {
            PrimitiveKind::Long => {
                self.code.emit(Instruction::Lcmp);
                self.code.branch(zero_branch(eff_op), target);
            }
            PrimitiveKind::Float => {
                // NaN semantics: `fcmpg` for `<`/`<=`, `fcmpl` for `>`/`>=`.
                let use_g = matches!(op, BinaryOp::Lt | BinaryOp::Le);
                self.code.emit(if use_g {
                    Instruction::Fcmpg
                } else {
                    Instruction::Fcmpl
                });
                self.code.branch(zero_branch(eff_op), target);
            }
            PrimitiveKind::Double => {
                let use_g = matches!(op, BinaryOp::Lt | BinaryOp::Le);
                self.code.emit(if use_g {
                    Instruction::Dcmpg
                } else {
                    Instruction::Dcmpl
                });
                self.code.branch(zero_branch(eff_op), target);
            }
            _ => {
                let bk = match eff_op {
                    BinaryOp::Ne => BranchKind::IfIcmpne,
                    BinaryOp::Lt => BranchKind::IfIcmplt,
                    BinaryOp::Le => BranchKind::IfIcmple,
                    BinaryOp::Gt => BranchKind::IfIcmpgt,
                    BinaryOp::Ge => BranchKind::IfIcmpge,
                    _ => BranchKind::IfIcmpeq,
                };
                self.code.branch(bk, target);
            }
        }
        Ok(())
    }

    /// Emit implicit conversion (widening, boxing, unboxing, narrowing constant) from `from` to `to`.
    ///
    /// # Errors
    /// Returns an error if constant pool or bytecode emission fails.
    pub fn emit_conversion(&mut self, from: &Type, to: &Type) -> Result<()> {
        if from == to
            || from.is_error()
            || to.is_error()
            || matches!(from, Type::Null)
            || *to == Type::Void
        {
            return Ok(());
        }
        // Primitive -> Primitive
        if let (Type::Primitive(f), Type::Primitive(t)) = (from, to) {
            emit_primitive_conversion(&mut self.code, *f, *t);
            return Ok(());
        }
        // Boxing: Primitive -> Reference
        if let Type::Primitive(f) = from
            && to.is_reference()
        {
            let primitive = to.unboxed().unwrap_or(*f);
            emit_primitive_conversion(&mut self.code, *f, primitive);
            let wrapper = crate::types::boxed_internal_name(primitive);
            let desc = format!("({})L{wrapper};", Type::Primitive(primitive).descriptor());
            let mref = self.cp.method_ref(wrapper, "valueOf", &desc)?;
            self.code.emit(Instruction::Invokestatic(mref));
            return Ok(());
        }
        // Unboxing: Reference -> Primitive
        if let Type::Primitive(t) = to
            && from.is_reference()
        {
            let (wrapper, unboxed_prim) = if let Some(u) = from.unboxed() {
                (crate::types::boxed_internal_name(u), u)
            } else {
                let w = crate::types::boxed_internal_name(*t);
                let cidx = self.cp.class(w)?;
                self.code.emit(Instruction::Checkcast(cidx));
                (w, *t)
            };
            let (method, desc) = unbox_method(unboxed_prim);
            let mref = self.cp.method_ref(wrapper, method, desc)?;
            self.code.emit(Instruction::Invokevirtual(mref));
            emit_primitive_conversion(&mut self.code, unboxed_prim, *t);
            return Ok(());
        }
        // Generic / erased reference checkcast when `from` is not an erased subtype of `to`
        self.maybe_checkcast(from, to)
    }

    /// Class constants cannot be loaded by ldc before class-file version 49.
    pub(super) fn emit_reference_class_literal(&mut self, internal: &str) -> Result<()> {
        if self.target.supports_ldc_class() {
            let cidx = self.cp.class(internal)?;
            self.code.emit_ldc(cidx);
            return Ok(());
        }
        let start = self.code.new_label();
        let end = self.code.new_label();
        let handler = self.code.new_label();
        let done = self.code.new_label();
        let lookup = self.cp.method_ref(
            "java/lang/Class",
            "forName",
            "(Ljava/lang/String;)Ljava/lang/Class;",
        )?;
        let missing = self.cp.class("java/lang/ClassNotFoundException")?;
        self.code.bind(start);
        self.code
            .emit_ldc(self.cp.string(&internal.replace('/', "."))?);
        if self.target.feature() >= 2 {
            // Loading an array of the enclosing type obtains its defining loader
            // without initializing either the enclosing type or the literal's class.
            self.code.emit(Instruction::Iconst_0);
            let array_name = format!("[L{};", self.class_name.replace('/', "."));
            self.code.emit_ldc(self.cp.string(&array_name)?);
            self.code.emit(Instruction::Invokestatic(lookup));
            let loader = self.cp.method_ref(
                "java/lang/Class",
                "getClassLoader",
                "()Ljava/lang/ClassLoader;",
            )?;
            self.code.emit(Instruction::Invokevirtual(loader));
            let resolve = self.cp.method_ref(
                "java/lang/Class",
                "forName",
                "(Ljava/lang/String;ZLjava/lang/ClassLoader;)Ljava/lang/Class;",
            )?;
            self.code.emit(Instruction::Invokestatic(resolve));
        } else {
            self.code.emit(Instruction::Invokestatic(lookup));
        }
        self.code.bind(end);
        self.code.branch(BranchKind::Goto, done);
        self.code.add_exception(start, end, handler, missing);
        self.code.bind(handler);
        self.code.emit(Instruction::Pop);
        let error = self.cp.class("java/lang/NoClassDefFoundError")?;
        let init = self.cp.method_ref(
            "java/lang/NoClassDefFoundError",
            "<init>",
            "(Ljava/lang/String;)V",
        )?;
        self.code.emit(Instruction::New(error));
        self.code.emit(Instruction::Dup);
        self.code.emit_ldc(self.cp.string(internal)?);
        self.code.emit(Instruction::Invokespecial(init));
        self.code.emit(Instruction::Athrow);
        self.code.bind(done);
        Ok(())
    }

    fn concat_builder(&self) -> &'static str {
        if self.target.feature() < 5 {
            "java/lang/StringBuffer"
        } else {
            "java/lang/StringBuilder"
        }
    }

    fn append_method(&mut self, ty: &Type) -> Result<u16> {
        let builder = self.concat_builder();
        let param = match ty {
            Type::Primitive(PrimitiveKind::Boolean) => "Z",
            Type::Primitive(PrimitiveKind::Char) => "C",
            Type::Primitive(PrimitiveKind::Byte | PrimitiveKind::Short | PrimitiveKind::Int) => "I",
            Type::Primitive(PrimitiveKind::Long) => "J",
            Type::Primitive(PrimitiveKind::Float) => "F",
            Type::Primitive(PrimitiveKind::Double) => "D",
            t if t.is_string() => "Ljava/lang/String;",
            _ => "Ljava/lang/Object;",
        };
        self.cp
            .method_ref(builder, "append", &format!("({param})L{builder};"))
    }

    fn emit_large_string_const(&mut self, s: &[u16]) -> Result<()> {
        let builder = self.concat_builder();
        let sb_cls = self.cp.class(builder)?;
        let init_mr = self.cp.method_ref(builder, "<init>", "(I)V")?;
        let append_mr = self.append_method(&Type::string())?;
        let to_str_mr = self
            .cp
            .method_ref(builder, "toString", "()Ljava/lang/String;")?;
        self.code.emit(Instruction::New(sb_cls));
        self.code.emit(Instruction::Dup);
        let cap = i32::try_from(s.len()).unwrap_or(i32::MAX);
        self.code.emit_int_const(self.cp, cap)?;
        self.code.emit(Instruction::Invokespecial(init_mr));

        let mut chunk_start = 0usize;
        let mut chunk_bytes = 0usize;
        for (byte_idx, &ch) in s.iter().enumerate() {
            let ch_bytes = mutf8_char_len(ch);
            if chunk_bytes + ch_bytes > 65_535 {
                if let Some(chunk) = s.get(chunk_start..byte_idx) {
                    let idx = self.cp.literal_string(chunk)?;
                    self.code.emit_ldc(idx);
                    self.code.emit(Instruction::Invokevirtual(append_mr));
                }
                chunk_start = byte_idx;
                chunk_bytes = 0;
            }
            chunk_bytes += ch_bytes;
        }
        if let Some(tail) = s.get(chunk_start..)
            && !tail.is_empty()
        {
            let idx = self.cp.literal_string(tail)?;
            self.code.emit_ldc(idx);
            self.code.emit(Instruction::Invokevirtual(append_mr));
        }
        self.code.emit(Instruction::Invokevirtual(to_str_mr));
        // A constant expression must have the same identity as an ldc string
        // even when its modified UTF-8 representation needs several entries.
        let intern = self
            .cp
            .method_ref("java/lang/String", "intern", "()Ljava/lang/String;")?;
        self.code.emit(Instruction::Invokevirtual(intern));
        Ok(())
    }

    fn emit_cast_conversion(&mut self, from: &Type, to: &Type) -> Result<()> {
        if let Type::Intersection(bounds) = to {
            if from == &Type::Null {
                return Ok(());
            }
            let mut from_ref = if from.is_primitive() {
                let boxed = from.boxed();
                self.emit_conversion(from, &boxed)?;
                boxed
            } else {
                from.erasure()
            };
            // Leave the first (erased) bound on the verifier stack.
            for bound in bounds.iter().rev() {
                let b_erased = bound.erasure();
                if !b_erased.is_object()
                    && !crate::types::hierarchy::is_subtype(self.table, &from_ref, &b_erased)
                {
                    let index = self.cp.class(&b_erased.internal_name())?;
                    self.code.emit(Instruction::Checkcast(index));
                    from_ref = b_erased;
                }
            }
            return Ok(());
        }
        if from == to || from.is_error() || to.is_error() {
            return Ok(());
        }
        // JLS §5.5 narrowing reference + unboxing cast (`(long) obj`, `(int) constantDesc`):
        // emit `checkcast <target.boxed()>` first, then unbox to `to`!
        if to.is_primitive() && from.is_reference() && from.unboxed().is_none() {
            let boxed = to.boxed();
            let cidx = self.cp.class(&boxed.internal_name())?;
            self.code.emit(Instruction::Checkcast(cidx));
            return self.emit_conversion(&boxed, to);
        }
        if from.is_primitive() || to.is_primitive() {
            return self.emit_conversion(from, to);
        }
        if from == &Type::Null || to.is_object() {
            return Ok(());
        }
        let from_erased = from.erasure();
        let to_erased = to.erasure();
        if from_erased.internal_symbol() != to_erased.internal_symbol()
            && !crate::types::hierarchy::is_subtype(self.table, &from_erased, &to_erased)
        {
            let cidx = self.cp.class(&to_erased.internal_symbol())?;
            self.code.emit(Instruction::Checkcast(cidx));
        }
        Ok(())
    }

    /// Push the receiver instance for an unqualified member declared in `target_owner`:
    /// `aload_0` if `this` is already a subtype of `target_owner`, otherwise walk the synthetic
    /// `this$0` chain outwards until an enclosing class subtype of `target_owner` is reached!
    ///
    /// Inside `<init>` of a non-static inner/anonymous class, slot 1 already holds the initialized
    /// `this$0` parameter — using `aload_1` avoids illegal `getfield` on `uninitializedThis` before `super(...)`!
    ///
    /// # Errors
    /// Returns an error if constant pool emission fails while resolving `this$0` fields.
    pub fn emit_instance_for_owner(&mut self, target_owner: &str) -> Result<()> {
        self.emit_enclosing_instance(target_owner, false)
    }

    fn emit_enclosing_instance(&mut self, target_owner: &str, exact: bool) -> Result<()> {
        self.emit_owner_instance(target_owner, exact, true)
    }

    // Even a subclass of the required outer type must pass an initialized
    // enclosing instance to super(), never its uninitialized slot zero.
    pub(super) fn emit_super_outer(&mut self, owner: &str) -> Result<()> {
        self.emit_owner_instance(owner, false, false)
    }

    fn emit_owner_instance(
        &mut self,
        target_owner: &str,
        exact: bool,
        include_this: bool,
    ) -> Result<()> {
        let target_sym = Symbol::intern(target_owner);
        let matches_owner = |owner| {
            owner == target_sym || (!exact && is_erased_subtype(self.table, owner, target_sym))
        };
        let class_sym = Symbol::intern(self.class_name);
        if include_this && matches_owner(class_sym) {
            self.code.emit(Instruction::Aload_0);
            return Ok(());
        }
        let mut cur = class_sym;
        if self.is_static
            && let Some(outer) = self.lookup_local(EARLY_OUTER)
        {
            cur = outer.ty.internal_symbol();
            self.code.emit_load(&Type::class_sym(cur), outer.slot);
            if matches_owner(cur) {
                return Ok(());
            }
        } else if self.method_name == "<init>"
            && let Some(outer) = self
                .captured_local_fields
                .iter()
                .find(|f| f.local.name == EARLY_OUTER)
            && let Some(param) = self.hidden_parameter(&outer.field_name)
        {
            cur = outer.local.ty.internal_symbol();
            self.code.emit_load(&Type::class_sym(cur), param.slot);
            if matches_owner(cur) {
                return Ok(());
            }
        } else if self.method_name == "<init>"
            && let Some(cls) = self.table.get_class_sym(cur)
            && cls.needs_outer_this()
            && let Some(enc) = cls.enclosing_class
        {
            self.code.emit(Instruction::Aload_1);
            if matches_owner(enc) {
                return Ok(());
            }
            cur = enc;
        } else {
            self.code.emit(Instruction::Aload_0);
        }
        while let Some(cls) = self.table.get_class_sym(cur) {
            let (enc, field) = if let Some(outer) = self
                .private_access
                .capture_fields
                .get(&cur)
                .and_then(|fields| fields.iter().find(|f| f.local.name == EARLY_OUTER))
            {
                (
                    outer.local.ty.internal_symbol(),
                    Cow::Borrowed(outer.field_name.as_str()),
                )
            } else if let Some(enc) = cls.enclosing_class {
                (enc, super::synthetic_field_name(&cls, "this$0"))
            } else {
                break;
            };
            let fref = self.cp.field_ref(&cur, &field, &format!("L{enc};"))?;
            self.code.emit(Instruction::Getfield(fref));
            if matches_owner(enc) {
                return Ok(());
            }
            cur = enc;
        }
        Ok(())
    }

    fn resolve_local_or_type_erased(&self, ty: &TypeRef) -> Type {
        match ty {
            TypeRef::Array { element, .. } => {
                Type::Array(Arc::new(self.resolve_local_or_type_erased(element)))
            }
            // Lambda and nested class bodies can be emitted outside the declaring block.
            TypeRef::Named { span, .. }
                if let Some(&name) = self.sema.local_type_uses.get(span) =>
            {
                Type::class_sym(name)
            }
            _ => resolve_ast_type_erased(ty, self.class_name, self.file.id, self.table),
        }
    }

    fn emit_default_value(&mut self, ty: &Type) {
        match ty {
            Type::Primitive(PrimitiveKind::Long) => self.code.emit(Instruction::Lconst_0),
            Type::Primitive(PrimitiveKind::Float) => self.code.emit(Instruction::Fconst_0),
            Type::Primitive(PrimitiveKind::Double) => self.code.emit(Instruction::Dconst_0),
            Type::Primitive(_) => self.code.emit(Instruction::Iconst_0),
            _ => self.code.emit(Instruction::Aconst_null),
        }
    }

    /// Collect all outer local variables (or already-captured outer `val$` locals) referenced inside
    /// an anonymous class body so they can be captured as synthetic `final val$<name>` fields!
    fn collect_anon_captures(&self, owner: Symbol, members: &[MemberDecl]) -> Vec<LocalSlot> {
        let outer: Vec<_> = self
            .scopes
            .iter()
            .flatten()
            .filter(|lv| lv.name != "this")
            .chain(self.captured_local_fields.iter().map(|f| &f.local))
            .collect();
        let mut seen = AHashSet::new();
        let mut order = Vec::new();
        let mut uses_this = false;
        let empty_params = AHashSet::new();
        let cap_ctx = CaptureCtx {
            owner,
            arena: self.arena,
            sema: self.sema,
            table: self.table,
            captured_local_fields: &self.captured_local_fields,
            enclosing_captures: &self.enclosing_captures,
            local_class_captures: &self.local_class_captures,
            is_static_enclosing: self.is_static || self.in_early_ctor,
        };
        collect_lambda_captures_members(
            members,
            &empty_params,
            &outer,
            &cap_ctx,
            &mut seen,
            &mut order,
            &mut uses_this,
        );
        if uses_this && let Some(outer) = self.early_outer() {
            order.push(outer);
        }
        order
    }

    fn maybe_checkcast(&mut self, erased_actual: &Type, expected: &Type) -> Result<()> {
        if !erased_actual.is_reference()
            || !expected.is_reference()
            || expected.is_object()
            || matches!(erased_actual, Type::Null)
            || expected.is_error()
        {
            return Ok(());
        }
        let act_sym = erased_actual.internal_symbol();
        let exp_sym = expected.internal_symbol();
        if act_sym != exp_sym && !is_erased_subtype(self.table, act_sym, exp_sym) {
            let cidx = self.cp.class(&exp_sym)?;
            self.code.emit(Instruction::Checkcast(cidx));
        }
        Ok(())
    }

    fn emit_capture_field(
        &mut self,
        name: &str,
        declaration: Option<crate::Span>,
    ) -> Result<Option<Type>> {
        let matches = |f: &CaptureField| {
            f.local.name == name && declaration.is_none_or(|span| f.local.declaration == Some(span))
        };
        let (owner, field) =
            if let Some(field) = self.captured_local_fields.iter().find(|f| matches(f)) {
                self.code.emit(Instruction::Aload_0);
                (Symbol::intern(self.class_name), field)
            } else if let Some((owner, field)) = self
                .enclosing_captures
                .iter()
                .copied()
                .find(|(_, f)| matches(f))
            {
                self.emit_enclosing_instance(&owner, true)?;
                (owner, field)
            } else {
                return Ok(None);
            };
        let index = self
            .cp
            .field_ref(&owner, &field.field_name, &field.local.ty.descriptor())?;
        self.code.emit(Instruction::Getfield(index));
        Ok(Some(field.local.ty.clone()))
    }

    fn emit_capture_argument(&mut self, lv: &LocalSlot, forwarding: bool) -> Result<()> {
        // A slot number is local to one frame. Locate the original declaration
        // in this frame or in a field forwarded by the enclosing class.
        if !self.is_static && lv.name == EARLY_OUTER {
            self.emit_enclosing_instance(&lv.ty.internal_name(), true)?;
        } else if let Some(local) = self
            .scopes
            .iter()
            .rev()
            .flatten()
            .find(|local| local.same_declaration(lv))
        {
            self.code.emit_load(&lv.ty, local.slot);
        } else if (forwarding || self.in_early_ctor)
            && let Some(field) = self
                .captured_local_fields
                .iter()
                .find(|f| f.local.same_declaration(lv))
        {
            // Own fields cannot be read on uninitializedThis. A member class
            // can still read captures through its initialized enclosing argument.
            let param = self.hidden_parameter(&field.field_name).ok_or_else(|| {
                crate::Error::Internal(format!("missing constructor capture for {}", lv.name))
            })?;
            self.code.emit_load(&lv.ty, param.slot);
        } else if self.emit_capture_field(&lv.name, lv.declaration)?.is_none() {
            return Err(crate::Error::Internal(format!(
                "missing capture for {}",
                lv.name
            )));
        }
        Ok(())
    }

    // Keep argument order identical for new, constructor references and super calls.
    pub(super) fn emit_local_captures(
        &mut self,
        owner: Symbol,
        forwarding: bool,
    ) -> Result<Vec<Type>> {
        let Some(slots) = self.local_class_captures.get(&owner).cloned() else {
            return Ok(Vec::new());
        };
        let mut types = Vec::with_capacity(slots.len());
        for lv in slots {
            self.emit_capture_argument(&lv, forwarding)?;
            types.push(lv.ty);
        }
        Ok(types)
    }

    fn include_super_captures(&self, parent: Symbol, captured_slots: &mut Vec<LocalSlot>) {
        // A local superclass's hidden parameters are needed even if no member
        // of the anonymous or named subclass reads those locals directly.
        if let Some(inherited) = self.local_class_captures.get(&parent) {
            for slot in inherited {
                if !captured_slots.iter().any(|own| own.same_declaration(slot)) {
                    captured_slots.push(slot.clone());
                }
            }
        }
    }

    fn register_local_class(&mut self, decl: &crate::ast::TypeDecl) {
        if let Some(&internal_name) = self
            .table
            .local_class_names
            .get(&(self.file.id, decl.span()))
        {
            let members: &[MemberDecl] = match decl {
                crate::ast::TypeDecl::Class(d) => &d.members,
                crate::ast::TypeDecl::Interface(d) => &d.members,
                crate::ast::TypeDecl::Enum(d) => &d.members,
                crate::ast::TypeDecl::Annotation(d) => &d.members,
                crate::ast::TypeDecl::Record(d) => &d.members,
                crate::ast::TypeDecl::Error(_) => &[],
            };
            let has_outer_this = self
                .table
                .get_class_sym(internal_name)
                .and_then(|c| self.sema.constructor_outer(&c))
                .is_some();
            let mut captured_slots = self.collect_anon_captures(internal_name, members);
            if let Some(parent) = self
                .table
                .get_class_sym(internal_name)
                .and_then(|cls| cls.super_class.as_ref().map(Type::internal_symbol))
            {
                self.include_super_captures(parent, &mut captured_slots);
                if !has_outer_this
                    && !captured_slots.iter().any(|lv| lv.name == EARLY_OUTER)
                    && self
                        .table
                        .get_class_sym(parent)
                        .is_some_and(|sc| self.sema.constructor_outer(&sc).is_some())
                    && let Some(outer) = self.early_outer()
                {
                    captured_slots.push(outer);
                }
            }
            let captures = capture_fields(
                &captured_slots,
                self.table
                    .get_source_class_sym(internal_name)
                    .map(Arc::as_ref),
            );
            if !captured_slots.is_empty() {
                self.private_access.bind_constructor_captures(
                    internal_name,
                    self.table,
                    &captured_slots,
                );
                self.local_class_captures
                    .insert(internal_name, captured_slots);
            }
            self.pending_locals.push(PendingLocalClass {
                internal_name,
                local_class_captures: self.local_class_captures.clone(),
                decl: decl.clone(),
                has_outer_this,
                captures,
                enclosing_class: self.class_name.to_string(),
                enclosing_method: self
                    .enclosing_method
                    .map(|(n, d)| (n.to_string(), d.to_string())),
            });
        }
    }

    #[expect(
        clippy::type_complexity,
        reason = "Internal tuple returning registered anonymous class metadata"
    )]
    fn register_anon_class(
        &mut self,
        expr_id: ExprId,
        qualifier: Option<ExprId>,
        body: &[MemberDecl],
    ) -> Option<(String, bool, Vec<LocalSlot>, Option<Symbol>, String)> {
        let anon_name = self.sema.anonymous_classes.get(&expr_id).cloned()?;
        let expr_ty = self.sema.get_type(expr_id).clone();
        let (ctor_desc, param_tys) = match self.sema.get_resolution(expr_id) {
            Some(Resolution::Method(m)) => (m.descriptor.as_str(), m.param_types.clone()),
            _ => ("()V", Vec::new()),
        };
        let (super_cls, ifaces) =
            if let Some((sc, ifs)) = self.sema.anon_super_overrides.get(&anon_name) {
                (sc.clone(), ifs.clone())
            } else if let Some(acls) = self.table.get_class(&anon_name) {
                let sc = acls
                    .super_class
                    .as_ref()
                    .map_or_else(|| "java/lang/Object".to_string(), Type::internal_name);
                let ifs = acls.interfaces.iter().map(Type::internal_name).collect();
                (sc, ifs)
            } else {
                let target_internal = expr_ty.internal_name();
                let is_iface = self
                    .table
                    .get_class(&target_internal)
                    .is_some_and(|c| c.is_interface());
                if is_iface {
                    ("java/lang/Object".to_string(), vec![target_internal])
                } else {
                    (target_internal, Vec::new())
                }
            };
        let is_iface = !ifaces.is_empty() && super_cls == "java/lang/Object";
        let has_outer_this = !self.is_static && !self.in_early_ctor;
        let mut captured_slots = self.collect_anon_captures(Symbol::intern(&anon_name), body);
        self.include_super_captures(Symbol::intern(&super_cls), &mut captured_slots);
        let captures = capture_fields(
            &captured_slots,
            self.table.get_source_class(&anon_name).map(Arc::as_ref),
        );

        // Build anonymous class `<init>` descriptor: `(this$0?, val$..., super_outer?, super_ctor_params...)V`
        let mut anon_ctor_params: Vec<_> = has_outer_this
            .then(|| Type::class(self.class_name))
            .into_iter()
            .chain(captured_slots.iter().map(|lv| lv.ty.clone()))
            .collect();
        let mut super_erased_params: Vec<Type> = param_tys.iter().map(Type::erasure).collect();
        let super_enc_opt = if is_iface {
            None
        } else {
            self.table
                .get_class(&super_cls)
                .and_then(|sc| self.sema.constructor_outer(&sc))
        };
        // A prologue anonymous class has no this$0. Forward the superclass's
        // enclosing instance explicitly even when its body captures nothing.
        let super_outer = super_enc_opt.filter(|_| qualifier.is_some() || !has_outer_this);
        let super_ctor_desc_full = if let Some(sc_enc) = super_enc_opt {
            if count_method_desc_params(ctor_desc) == param_tys.len() {
                format!(
                    "(L{sc_enc};{}",
                    ctor_desc.strip_prefix('(').unwrap_or(ctor_desc)
                )
            } else {
                ctor_desc.to_string()
            }
        } else {
            ctor_desc.to_string()
        };
        if let Some(sc_enc) = super_outer {
            super_erased_params.insert(0, Type::class_sym(sc_enc));
        }
        anon_ctor_params.extend(super_erased_params.iter().cloned());
        let anon_ctor_desc = method_descriptor(&anon_ctor_params, &Type::Void);

        self.pending_anons.push(PendingAnonClass {
            internal_name: anon_name.clone(),
            local_class_captures: self.local_class_captures.clone(),
            super_class: super_cls,
            interfaces: ifaces,
            enclosing_class: self.class_name.to_string(),
            has_outer_this,
            captures,
            super_ctor_desc: super_ctor_desc_full,
            super_ctor_params: super_erased_params,
            enclosing_method: self
                .enclosing_method
                .map(|(n, d)| (n.to_string(), d.to_string())),
            super_outer: super_outer.map(|s| s.as_str().to_string()),
            members: body.to_vec(),
        });

        Some((
            anon_name,
            has_outer_this,
            captured_slots,
            super_outer,
            anon_ctor_desc,
        ))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Walks all AST statement variants to discover anonymous/local classes in dead branches"
    )]
    fn collect_dead_branch_classes_stmt(&mut self, stmt_id: StmtId) {
        let stmt = self.arena.stmt(stmt_id);
        match stmt {
            Stmt::LocalType(decl) => self.register_local_class(decl),
            Stmt::Block(b) => {
                self.scopes.push(Vec::new());
                for &s in self.arena.stmt_list(b.stmts) {
                    self.collect_dead_branch_classes_stmt(s);
                }
                let _ = self.scopes.pop();
            }
            Stmt::LocalVar(id, _) => {
                let decl = self.arena.local_var(*id);
                for d in &decl.declarators {
                    if let Some(init) = d.init {
                        self.collect_dead_branch_classes_expr(init);
                    }
                    let ty = self
                        .sema
                        .get_local_decl_type(d.name.span)
                        .cloned()
                        .unwrap_or_else(|| {
                            resolve_ast_type_erased(
                                &decl.ty,
                                self.class_name,
                                self.file.id,
                                self.table,
                            )
                        });
                    let dummy_lbl = self.code.new_label();
                    if let Some(top) = self.scopes.last_mut() {
                        top.push(LocalSlot {
                            declaration: Some(d.name.span),
                            name: d.name.name.as_str().to_string(),
                            slot: 0,
                            ty,
                            start_label: dummy_lbl,
                        });
                    }
                }
            }
            Stmt::Expr(e, _)
            | Stmt::Throw { value: e, .. }
            | Stmt::Yield { value: e, .. }
            | Stmt::Return { value: Some(e), .. } => {
                self.collect_dead_branch_classes_expr(*e);
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                self.collect_dead_branch_classes_expr(*cond);
                self.collect_dead_branch_classes_stmt(*then_branch);
                if let Some(eb) = else_branch {
                    self.collect_dead_branch_classes_stmt(*eb);
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { body, cond, .. } => {
                self.collect_dead_branch_classes_expr(*cond);
                self.collect_dead_branch_classes_stmt(*body);
            }
            Stmt::For(f) => {
                self.scopes.push(Vec::new());
                if let Some(init) = &f.init {
                    match init {
                        ForInit::LocalVar(v) => {
                            for d in &v.declarators {
                                if let Some(e) = d.init {
                                    self.collect_dead_branch_classes_expr(e);
                                }
                            }
                        }
                        ForInit::Exprs(es) => {
                            for &e in self.arena.expr_list(*es) {
                                self.collect_dead_branch_classes_expr(e);
                            }
                        }
                    }
                }
                if let Some(c) = f.cond {
                    self.collect_dead_branch_classes_expr(c);
                }
                for &u in self.arena.expr_list(f.update) {
                    self.collect_dead_branch_classes_expr(u);
                }
                self.collect_dead_branch_classes_stmt(f.body);
                let _ = self.scopes.pop();
            }
            Stmt::EnhancedFor(ef) => {
                self.collect_dead_branch_classes_expr(ef.iterable);
                self.collect_dead_branch_classes_stmt(ef.body);
            }
            Stmt::Synchronized(s) => {
                self.collect_dead_branch_classes_expr(s.expr);
                for &st in self.arena.stmt_list(s.body.stmts) {
                    self.collect_dead_branch_classes_stmt(st);
                }
            }
            Stmt::Try(t) => {
                for r in &t.resources {
                    match r {
                        TryResource::VarDecl { init, .. } | TryResource::Expr(init) => {
                            self.collect_dead_branch_classes_expr(*init);
                        }
                    }
                }
                for &s in self.arena.stmt_list(t.body.stmts) {
                    self.collect_dead_branch_classes_stmt(s);
                }
                for c in &t.catches {
                    for &s in self.arena.stmt_list(c.body.stmts) {
                        self.collect_dead_branch_classes_stmt(s);
                    }
                }
                if let Some(f) = &t.finally {
                    for &s in self.arena.stmt_list(f.stmts) {
                        self.collect_dead_branch_classes_stmt(s);
                    }
                }
            }
            Stmt::Switch(sw) => {
                self.collect_dead_branch_classes_expr(sw.selector);
                for arm in &sw.arms {
                    if let Some(g) = arm.guard {
                        self.collect_dead_branch_classes_expr(g);
                    }
                    match &arm.body {
                        SwitchArmBody::Block(b) => {
                            for &s in self.arena.stmt_list(b.stmts) {
                                self.collect_dead_branch_classes_stmt(s);
                            }
                        }
                        SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                            self.collect_dead_branch_classes_expr(*e);
                        }
                        SwitchArmBody::Stmts(ss) => {
                            for &s in self.arena.stmt_list(*ss) {
                                self.collect_dead_branch_classes_stmt(s);
                            }
                        }
                    }
                }
            }
            Stmt::Labeled { stmt: inner, .. } => {
                self.collect_dead_branch_classes_stmt(*inner);
            }
            Stmt::Assert { cond, message, .. } => {
                self.collect_dead_branch_classes_expr(*cond);
                if let Some(m) = message {
                    self.collect_dead_branch_classes_expr(*m);
                }
            }
            _ => {}
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Walks all AST expression variants to discover anonymous/local classes in dead branches"
    )]
    fn collect_dead_branch_classes_expr(&mut self, expr_id: ExprId) {
        match &self.arena.expr(expr_id).kind {
            ExprKind::NewClass(nc) => {
                if let Some(q) = nc.qualifier {
                    self.collect_dead_branch_classes_expr(q);
                }
                for &a in self.arena.expr_list(nc.args) {
                    self.collect_dead_branch_classes_expr(a);
                }
                if let Some(body) = &nc.anonymous_body {
                    let _ = self.register_anon_class(expr_id, nc.qualifier, body);
                }
            }
            ExprKind::MethodCall(id) => {
                let mc = self.arena.method_call(*id);
                if let Some(r) = mc.receiver {
                    self.collect_dead_branch_classes_expr(r);
                }
                for &a in self.arena.expr_list(mc.args) {
                    self.collect_dead_branch_classes_expr(a);
                }
            }
            ExprKind::Binary { left, right, .. }
            | ExprKind::Assign {
                target: left,
                value: right,
                ..
            }
            | ExprKind::ArrayAccess {
                array: left,
                index: right,
            } => {
                self.collect_dead_branch_classes_expr(*left);
                self.collect_dead_branch_classes_expr(*right);
            }
            ExprKind::Unary { expr: e, .. }
            | ExprKind::Paren(e)
            | ExprKind::Cast { expr: e, .. }
            | ExprKind::FieldAccess { receiver: e, .. } => {
                self.collect_dead_branch_classes_expr(*e);
            }
            ExprKind::InstanceOf(io) => {
                self.collect_dead_branch_classes_expr(io.expr);
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                self.collect_dead_branch_classes_expr(*cond);
                self.collect_dead_branch_classes_expr(*then_expr);
                self.collect_dead_branch_classes_expr(*else_expr);
            }
            ExprKind::NewArray(na) => {
                for d in na.dims.iter().flatten() {
                    self.collect_dead_branch_classes_expr(*d);
                }
                if let Some(init) = &na.initializer {
                    for &e in self.arena.expr_list(init.elements) {
                        self.collect_dead_branch_classes_expr(e);
                    }
                }
            }
            ExprKind::ArrayInit(init) => {
                for &e in self.arena.expr_list(init.elements) {
                    self.collect_dead_branch_classes_expr(e);
                }
            }
            ExprKind::Switch(sw) => {
                self.collect_dead_branch_classes_expr(sw.selector);
                for arm in &sw.arms {
                    if let Some(g) = arm.guard {
                        self.collect_dead_branch_classes_expr(g);
                    }
                    match &arm.body {
                        SwitchArmBody::Block(b) => {
                            for &s in self.arena.stmt_list(b.stmts) {
                                self.collect_dead_branch_classes_stmt(s);
                            }
                        }
                        SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                            self.collect_dead_branch_classes_expr(*e);
                        }
                        SwitchArmBody::Stmts(ss) => {
                            for &s in self.arena.stmt_list(*ss) {
                                self.collect_dead_branch_classes_stmt(s);
                            }
                        }
                    }
                }
            }
            ExprKind::Lambda(lam) => match &lam.body {
                LambdaBody::Expr(e) => self.collect_dead_branch_classes_expr(*e),
                LambdaBody::Block(b) => {
                    for &s in self.arena.stmt_list(b.stmts) {
                        self.collect_dead_branch_classes_stmt(s);
                    }
                }
            },
            ExprKind::MethodRef(mr) => {
                if let MethodRefReceiver::Expr(e) = &mr.receiver {
                    self.collect_dead_branch_classes_expr(*e);
                }
            }
            _ => {}
        }
    }
}

fn emit_primitive_conversion(code: &mut CodeBuilder, from: PrimitiveKind, to: PrimitiveKind) {
    use PrimitiveKind::{Byte, Char, Double, Float, Int, Long, Short};
    if from == to {
        return;
    }
    match (from, to) {
        (Byte | Short | Char | Int, Long) => code.emit(Instruction::I2l),
        (Byte | Short | Char | Int, Float) => code.emit(Instruction::I2f),
        (Byte | Short | Char | Int, Double) => code.emit(Instruction::I2d),
        (Short | Char | Int, Byte) => code.emit(Instruction::I2b),
        (Byte | Short | Int, Char) => code.emit(Instruction::I2c),
        (Char | Int, Short) => code.emit(Instruction::I2s),
        (Long, Int) => code.emit(Instruction::L2i),
        (Long, Byte) => {
            code.emit(Instruction::L2i);
            code.emit(Instruction::I2b);
        }
        (Long, Short) => {
            code.emit(Instruction::L2i);
            code.emit(Instruction::I2s);
        }
        (Long, Char) => {
            code.emit(Instruction::L2i);
            code.emit(Instruction::I2c);
        }
        (Long, Float) => code.emit(Instruction::L2f),
        (Long, Double) => code.emit(Instruction::L2d),
        (Float, Int) => code.emit(Instruction::F2i),
        (Float, Byte) => {
            code.emit(Instruction::F2i);
            code.emit(Instruction::I2b);
        }
        (Float, Short) => {
            code.emit(Instruction::F2i);
            code.emit(Instruction::I2s);
        }
        (Float, Char) => {
            code.emit(Instruction::F2i);
            code.emit(Instruction::I2c);
        }
        (Float, Long) => code.emit(Instruction::F2l),
        (Float, Double) => code.emit(Instruction::F2d),
        (Double, Int) => code.emit(Instruction::D2i),
        (Double, Byte) => {
            code.emit(Instruction::D2i);
            code.emit(Instruction::I2b);
        }
        (Double, Short) => {
            code.emit(Instruction::D2i);
            code.emit(Instruction::I2s);
        }
        (Double, Char) => {
            code.emit(Instruction::D2i);
            code.emit(Instruction::I2c);
        }
        (Double, Long) => code.emit(Instruction::D2l),
        (Double, Float) => code.emit(Instruction::D2f),
        _ => {}
    }
}

pub(super) const fn unbox_method(kind: PrimitiveKind) -> (&'static str, &'static str) {
    match kind {
        PrimitiveKind::Boolean => ("booleanValue", "()Z"),
        PrimitiveKind::Byte => ("byteValue", "()B"),
        PrimitiveKind::Short => ("shortValue", "()S"),
        PrimitiveKind::Char => ("charValue", "()C"),
        PrimitiveKind::Int => ("intValue", "()I"),
        PrimitiveKind::Long => ("longValue", "()J"),
        PrimitiveKind::Float => ("floatValue", "()F"),
        PrimitiveKind::Double => ("doubleValue", "()D"),
    }
}

const fn prim_to_array_type(kind: PrimitiveKind) -> ArrayType {
    match kind {
        PrimitiveKind::Boolean => ArrayType::Boolean,
        PrimitiveKind::Char => ArrayType::Char,
        PrimitiveKind::Float => ArrayType::Float,
        PrimitiveKind::Double => ArrayType::Double,
        PrimitiveKind::Byte => ArrayType::Byte,
        PrimitiveKind::Short => ArrayType::Short,
        PrimitiveKind::Int => ArrayType::Int,
        PrimitiveKind::Long => ArrayType::Long,
    }
}

fn emit_array_load(code: &mut CodeBuilder, elem: &Type) {
    match elem {
        Type::Primitive(PrimitiveKind::Boolean | PrimitiveKind::Byte) => {
            code.emit(Instruction::Baload);
        }
        Type::Primitive(PrimitiveKind::Char) => code.emit(Instruction::Caload),
        Type::Primitive(PrimitiveKind::Short) => code.emit(Instruction::Saload),
        Type::Primitive(PrimitiveKind::Int) => code.emit(Instruction::Iaload),
        Type::Primitive(PrimitiveKind::Long) => code.emit(Instruction::Laload),
        Type::Primitive(PrimitiveKind::Float) => code.emit(Instruction::Faload),
        Type::Primitive(PrimitiveKind::Double) => code.emit(Instruction::Daload),
        _ => code.emit(Instruction::Aaload),
    }
}

fn emit_array_store(code: &mut CodeBuilder, elem: &Type) {
    match elem {
        Type::Primitive(PrimitiveKind::Boolean | PrimitiveKind::Byte) => {
            code.emit(Instruction::Bastore);
        }
        Type::Primitive(PrimitiveKind::Char) => code.emit(Instruction::Castore),
        Type::Primitive(PrimitiveKind::Short) => code.emit(Instruction::Sastore),
        Type::Primitive(PrimitiveKind::Int) => code.emit(Instruction::Iastore),
        Type::Primitive(PrimitiveKind::Long) => code.emit(Instruction::Lastore),
        Type::Primitive(PrimitiveKind::Float) => code.emit(Instruction::Fastore),
        Type::Primitive(PrimitiveKind::Double) => code.emit(Instruction::Dastore),
        _ => code.emit(Instruction::Aastore),
    }
}

fn emit_binary_op_instr(code: &mut CodeBuilder, op: BinaryOp, ty: &Type) {
    use PrimitiveKind::{Double, Float, Long};
    match (op, ty) {
        (BinaryOp::Add, Type::Primitive(Long)) => code.emit(Instruction::Ladd),
        (BinaryOp::Add, Type::Primitive(Float)) => code.emit(Instruction::Fadd),
        (BinaryOp::Add, Type::Primitive(Double)) => code.emit(Instruction::Dadd),
        (BinaryOp::Add, _) => code.emit(Instruction::Iadd),

        (BinaryOp::Sub, Type::Primitive(Long)) => code.emit(Instruction::Lsub),
        (BinaryOp::Sub, Type::Primitive(Float)) => code.emit(Instruction::Fsub),
        (BinaryOp::Sub, Type::Primitive(Double)) => code.emit(Instruction::Dsub),
        (BinaryOp::Sub, _) => code.emit(Instruction::Isub),

        (BinaryOp::Mul, Type::Primitive(Long)) => code.emit(Instruction::Lmul),
        (BinaryOp::Mul, Type::Primitive(Float)) => code.emit(Instruction::Fmul),
        (BinaryOp::Mul, Type::Primitive(Double)) => code.emit(Instruction::Dmul),
        (BinaryOp::Mul, _) => code.emit(Instruction::Imul),

        (BinaryOp::Div, Type::Primitive(Long)) => code.emit(Instruction::Ldiv),
        (BinaryOp::Div, Type::Primitive(Float)) => code.emit(Instruction::Fdiv),
        (BinaryOp::Div, Type::Primitive(Double)) => code.emit(Instruction::Ddiv),
        (BinaryOp::Div, _) => code.emit(Instruction::Idiv),

        (BinaryOp::Rem, Type::Primitive(Long)) => code.emit(Instruction::Lrem),
        (BinaryOp::Rem, Type::Primitive(Float)) => code.emit(Instruction::Frem),
        (BinaryOp::Rem, Type::Primitive(Double)) => code.emit(Instruction::Drem),
        (BinaryOp::Rem, _) => code.emit(Instruction::Irem),

        (BinaryOp::BitAnd, Type::Primitive(Long)) => code.emit(Instruction::Land),
        (BinaryOp::BitAnd, _) => code.emit(Instruction::Iand),

        (BinaryOp::BitOr, Type::Primitive(Long)) => code.emit(Instruction::Lor),
        (BinaryOp::BitOr, _) => code.emit(Instruction::Ior),

        (BinaryOp::BitXor, Type::Primitive(Long)) => code.emit(Instruction::Lxor),
        (BinaryOp::BitXor, _) => code.emit(Instruction::Ixor),

        (BinaryOp::Shl, Type::Primitive(Long)) => code.emit(Instruction::Lshl),
        (BinaryOp::Shl, _) => code.emit(Instruction::Ishl),

        (BinaryOp::Shr, Type::Primitive(Long)) => code.emit(Instruction::Lshr),
        (BinaryOp::Shr, _) => code.emit(Instruction::Ishr),

        (BinaryOp::Ushr, Type::Primitive(Long)) => code.emit(Instruction::Lushr),
        (BinaryOp::Ushr, _) => code.emit(Instruction::Iushr),
        _ => {}
    }
}

const fn invert_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Eq => BinaryOp::Ne,
        BinaryOp::Ne => BinaryOp::Eq,
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Le => BinaryOp::Gt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Ge => BinaryOp::Lt,
        other => other,
    }
}

const fn zero_branch(op: BinaryOp) -> BranchKind {
    match op {
        BinaryOp::Ne => BranchKind::Ifne,
        BinaryOp::Lt => BranchKind::Iflt,
        BinaryOp::Le => BranchKind::Ifle,
        BinaryOp::Gt => BranchKind::Ifgt,
        BinaryOp::Ge => BranchKind::Ifge,
        _ => BranchKind::Ifeq,
    }
}

fn flatten_string_concat(
    expr_id: ExprId,
    arena: &AstArena,
    sema: &UnitSema,
    out: &mut Vec<ExprId>,
) {
    let mut stack = vec![expr_id];
    while let Some(id) = stack.pop() {
        if let ExprKind::Binary {
            op: BinaryOp::Add,
            left,
            right,
        } = &arena.expr(id).kind
            && sema.get_type(id).is_string()
            && sema.get_const(id).is_none()
        {
            stack.push(*right);
            stack.push(*left);
        } else {
            out.push(id);
        }
    }
}

fn resolve_ast_type_erased(
    ty: &TypeRef,
    enclosing: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> Type {
    let mut dummy = crate::diagnostic::DiagnosticBag::new();
    let tv_scope = table.get_class(enclosing).map_or_else(AHashMap::new, |c| {
        crate::sema::env::make_type_var_map(&c.type_params, c.internal_name)
    });
    crate::sema::enter::resolve_type_ref(ty, enclosing, file_id, &tv_scope, table, &mut dummy)
}

struct CaptureCtx<'a> {
    owner: Symbol,
    arena: &'a AstArena,
    sema: &'a UnitSema,
    table: &'a SymbolTable,
    captured_local_fields: &'a [CaptureField],
    enclosing_captures: &'a [(Symbol, &'a CaptureField)],
    local_class_captures: &'a AHashMap<Symbol, Vec<LocalSlot>>,
    is_static_enclosing: bool,
}

fn collect_lambda_captures_stmts(
    stmts: &[StmtId],
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    let mut local_params: Option<AHashSet<Symbol>> = None;
    for &stmt_id in stmts {
        let cur_params = local_params.as_ref().unwrap_or(params);
        collect_lambda_captures_stmt(stmt_id, cur_params, outer, ctx, seen, order, uses_this);
        if let Stmt::LocalVar(id, _) = ctx.arena.stmt(stmt_id) {
            let lp = local_params.get_or_insert_with(|| params.clone());
            for d in &ctx.arena.local_var(*id).declarators {
                lp.insert(d.name.name);
            }
        }
    }
}

fn collect_lambda_captures_body(
    body: &LambdaBody,
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    match body {
        LambdaBody::Expr(e) => {
            collect_lambda_captures_expr(*e, params, outer, ctx, seen, order, uses_this);
        }
        LambdaBody::Block(b) => {
            collect_lambda_captures_stmts(
                ctx.arena.stmt_list(b.stmts),
                params,
                outer,
                ctx,
                seen,
                order,
                uses_this,
            );
        }
    }
}

fn collect_lambda_captures_members(
    members: &[MemberDecl],
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    for m in members {
        match m {
            MemberDecl::Field(f) => {
                for d in &f.declarators {
                    if let Some(init) = d.init {
                        collect_lambda_captures_expr(
                            init, params, outer, ctx, seen, order, uses_this,
                        );
                    }
                }
            }
            MemberDecl::Initializer { block, .. } => {
                collect_lambda_captures_stmts(
                    ctx.arena.stmt_list(block.stmts),
                    params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
            MemberDecl::Method(md) => {
                if let Some(b) = md.body.as_ref() {
                    let mut m_params = params.clone();
                    for p in &md.params {
                        m_params.insert(p.name.name);
                    }
                    collect_lambda_captures_stmts(
                        ctx.arena.stmt_list(b.stmts),
                        &m_params,
                        outer,
                        ctx,
                        seen,
                        order,
                        uses_this,
                    );
                }
            }
            MemberDecl::Constructor(c) => {
                let mut c_params = params.clone();
                for p in &c.params {
                    c_params.insert(p.name.name);
                }
                collect_lambda_captures_stmts(
                    ctx.arena.stmt_list(c.body.stmts),
                    &c_params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
            MemberDecl::Type(td) => {
                collect_lambda_captures_type_decl(td, params, outer, ctx, seen, order, uses_this);
            }
            _ => {}
        }
    }
}

fn collect_lambda_captures_type_decl(
    decl: &crate::ast::TypeDecl,
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    // Member declarations are indexed by their owner, unlike block-local
    // declarations. Both can extend a local class that needs hidden arguments.
    let class = ctx
        .table
        .local_class_names
        .get(&(decl.span().file, decl.span()))
        .copied()
        .or_else(|| {
            let owner = ctx.table.get_source_class_sym(ctx.owner)?;
            owner.nested_classes.get(&decl.name()?.name).copied()
        });
    if let Some(class) = class
        && let Some(parent) = ctx
            .table
            .get_class_sym(class)
            .and_then(|c| c.super_class.as_ref().map(Type::internal_symbol))
    {
        if !ctx.local_class_captures.is_empty() {
            capture_constructor_locals(parent, outer, ctx, seen, order, uses_this);
        }
        if ctx.is_static_enclosing
            && ctx
                .table
                .get_class_sym(parent)
                .is_some_and(|sc| ctx.sema.constructor_outer(&sc).is_some())
        {
            *uses_this = true;
        }
    }
    let members: &[MemberDecl] = match decl {
        crate::ast::TypeDecl::Class(d) => &d.members,
        crate::ast::TypeDecl::Interface(d) => &d.members,
        crate::ast::TypeDecl::Enum(d) => &d.members,
        crate::ast::TypeDecl::Annotation(d) => &d.members,
        crate::ast::TypeDecl::Record(d) => &d.members,
        crate::ast::TypeDecl::Error(_) => &[],
    };
    let nested = CaptureCtx {
        owner: class.unwrap_or(ctx.owner),
        ..*ctx
    };
    collect_lambda_captures_members(members, params, outer, &nested, seen, order, uses_this);
}

fn collect_lambda_captures_switch(
    sw: &SwitchBlock,
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    collect_lambda_captures_expr(sw.selector, params, outer, ctx, seen, order, uses_this);
    for arm in &sw.arms {
        for lbl in &arm.labels {
            if let SwitchLabel::Expr(e) = lbl {
                collect_lambda_captures_expr(*e, params, outer, ctx, seen, order, uses_this);
            }
        }
        if let Some(g) = arm.guard {
            collect_lambda_captures_expr(g, params, outer, ctx, seen, order, uses_this);
        }
        match &arm.body {
            SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                collect_lambda_captures_expr(*e, params, outer, ctx, seen, order, uses_this);
            }
            SwitchArmBody::Block(b) => {
                collect_lambda_captures_stmts(
                    ctx.arena.stmt_list(b.stmts),
                    params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
            SwitchArmBody::Stmts(stmts) => {
                collect_lambda_captures_stmts(
                    ctx.arena.stmt_list(*stmts),
                    params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "walks all Java statement AST forms for lambda/anon capture discovery"
)]
fn collect_lambda_captures_stmt(
    stmt_id: StmtId,
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    match ctx.arena.stmt(stmt_id) {
        Stmt::Block(b) => {
            collect_lambda_captures_stmts(
                ctx.arena.stmt_list(b.stmts),
                params,
                outer,
                ctx,
                seen,
                order,
                uses_this,
            );
        }
        Stmt::LocalVar(id, _) => {
            for d in &ctx.arena.local_var(*id).declarators {
                if let Some(i) = d.init {
                    collect_lambda_captures_expr(i, params, outer, ctx, seen, order, uses_this);
                }
            }
        }
        Stmt::LocalType(decl) => {
            if !ctx.is_static_enclosing && matches!(decl.as_ref(), crate::ast::TypeDecl::Class(_)) {
                *uses_this = true;
            }
            collect_lambda_captures_type_decl(decl, params, outer, ctx, seen, order, uses_this);
        }
        Stmt::Expr(e, _)
        | Stmt::Throw { value: e, .. }
        | Stmt::Yield { value: e, .. }
        | Stmt::Return { value: Some(e), .. } => {
            collect_lambda_captures_expr(*e, params, outer, ctx, seen, order, uses_this);
        }
        Stmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            // Match emit_stmt's constant folding. A reference that generates no
            // bytecode must not make a serializable closure retain a value.
            let constant = ctx.sema.get_const(*cond);
            if !matches!(constant, Some(ConstValue::Bool(_))) {
                collect_lambda_captures_expr(*cond, params, outer, ctx, seen, order, uses_this);
            }
            if !matches!(constant, Some(ConstValue::Bool(false))) {
                collect_lambda_captures_stmt(
                    *then_branch,
                    params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
            if !matches!(constant, Some(ConstValue::Bool(true)))
                && let Some(eb) = else_branch
            {
                collect_lambda_captures_stmt(*eb, params, outer, ctx, seen, order, uses_this);
            }
        }
        Stmt::While { cond, body, .. } => {
            let constant = ctx.sema.get_const(*cond);
            if !matches!(constant, Some(ConstValue::Bool(_))) {
                collect_lambda_captures_expr(*cond, params, outer, ctx, seen, order, uses_this);
            }
            if !matches!(constant, Some(ConstValue::Bool(false))) {
                collect_lambda_captures_stmt(*body, params, outer, ctx, seen, order, uses_this);
            }
        }
        Stmt::DoWhile { body, cond, .. } => {
            collect_lambda_captures_stmt(*body, params, outer, ctx, seen, order, uses_this);
            if !matches!(ctx.sema.get_const(*cond), Some(ConstValue::Bool(_))) {
                collect_lambda_captures_expr(*cond, params, outer, ctx, seen, order, uses_this);
            }
        }
        Stmt::For(f) => {
            let mut f_params: Option<AHashSet<Symbol>> = None;
            if let Some(fi) = &f.init {
                match fi {
                    ForInit::LocalVar(v) => {
                        let fp = f_params.get_or_insert_with(|| params.clone());
                        for d in &v.declarators {
                            if let Some(i) = d.init {
                                collect_lambda_captures_expr(
                                    i, fp, outer, ctx, seen, order, uses_this,
                                );
                            }
                            fp.insert(d.name.name);
                        }
                    }
                    ForInit::Exprs(es) => {
                        for &e in ctx.arena.expr_list(*es) {
                            collect_lambda_captures_expr(
                                e, params, outer, ctx, seen, order, uses_this,
                            );
                        }
                    }
                }
            }
            let cur_p = f_params.as_ref().unwrap_or(params);
            let cond_const = f.cond.and_then(|c| ctx.sema.get_const(c));
            if let Some(c) = f.cond
                && !matches!(cond_const, Some(ConstValue::Bool(_)))
            {
                collect_lambda_captures_expr(c, cur_p, outer, ctx, seen, order, uses_this);
            }
            if !matches!(cond_const, Some(ConstValue::Bool(false))) {
                for &u in ctx.arena.expr_list(f.update) {
                    collect_lambda_captures_expr(u, cur_p, outer, ctx, seen, order, uses_this);
                }
                collect_lambda_captures_stmt(f.body, cur_p, outer, ctx, seen, order, uses_this);
            }
        }
        Stmt::EnhancedFor(ef) => {
            collect_lambda_captures_expr(ef.iterable, params, outer, ctx, seen, order, uses_this);
            let mut ef_params = params.clone();
            ef_params.insert(ef.name.name);
            collect_lambda_captures_stmt(ef.body, &ef_params, outer, ctx, seen, order, uses_this);
        }
        Stmt::Switch(sw) => {
            collect_lambda_captures_switch(sw, params, outer, ctx, seen, order, uses_this);
        }
        Stmt::Labeled { stmt: inner, .. } => {
            collect_lambda_captures_stmt(*inner, params, outer, ctx, seen, order, uses_this);
        }
        Stmt::Synchronized(s) => {
            collect_lambda_captures_expr(s.expr, params, outer, ctx, seen, order, uses_this);
            collect_lambda_captures_stmts(
                ctx.arena.stmt_list(s.body.stmts),
                params,
                outer,
                ctx,
                seen,
                order,
                uses_this,
            );
        }
        Stmt::Try(t) => {
            let mut t_params: Option<AHashSet<Symbol>> = None;
            for res in &t.resources {
                let cur_p = t_params.as_ref().unwrap_or(params);
                match res {
                    TryResource::VarDecl { name, init, .. } => {
                        collect_lambda_captures_expr(
                            *init, cur_p, outer, ctx, seen, order, uses_this,
                        );
                        t_params
                            .get_or_insert_with(|| params.clone())
                            .insert(name.name);
                    }
                    TryResource::Expr(init) => {
                        collect_lambda_captures_expr(
                            *init, cur_p, outer, ctx, seen, order, uses_this,
                        );
                    }
                }
            }
            let cur_p = t_params.as_ref().unwrap_or(params);
            collect_lambda_captures_stmts(
                ctx.arena.stmt_list(t.body.stmts),
                cur_p,
                outer,
                ctx,
                seen,
                order,
                uses_this,
            );
            for c in &t.catches {
                let mut c_params = params.clone();
                c_params.insert(c.name.name);
                collect_lambda_captures_stmts(
                    ctx.arena.stmt_list(c.body.stmts),
                    &c_params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
            if let Some(fin) = &t.finally {
                collect_lambda_captures_stmts(
                    ctx.arena.stmt_list(fin.stmts),
                    params,
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            }
        }
        Stmt::Assert { cond, message, .. } => {
            collect_lambda_captures_expr(*cond, params, outer, ctx, seen, order, uses_this);
            if let Some(m) = message {
                collect_lambda_captures_expr(*m, params, outer, ctx, seen, order, uses_this);
            }
        }
        Stmt::ExplicitConstructorCall(c) => {
            if let Some(q) = c.qualifier {
                collect_lambda_captures_expr(q, params, outer, ctx, seen, order, uses_this);
            }
            for &a in ctx.arena.expr_list(c.args) {
                collect_lambda_captures_expr(a, params, outer, ctx, seen, order, uses_this);
            }
        }
        _ => {}
    }
}

fn capture_constructor_locals(
    target_internal: Symbol,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    if let Some(local_caps) = ctx.local_class_captures.get(&target_internal) {
        for lv in local_caps {
            // The enclosing instance comes from the constructor parameter
            // or this$0, not a named variable in the enclosing scope.
            if lv.name == EARLY_OUTER {
                *uses_this = true;
            } else if let Some(olv) = outer.iter().copied().find(|slot| slot.same_declaration(lv)) {
                if seen.insert((lv.name.clone(), lv.declaration)) {
                    order.push(olv.clone());
                }
            } else if ctx
                .captured_local_fields
                .iter()
                .chain(ctx.enclosing_captures.iter().map(|(_, f)| *f))
                .any(|f| f.local.same_declaration(lv))
            {
                *uses_this = true;
            }
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "walks all Java expression AST forms for lambda/anon capture discovery"
)]
fn collect_lambda_captures_expr(
    expr_id: ExprId,
    params: &AHashSet<Symbol>,
    outer: &[&LocalSlot],
    ctx: &CaptureCtx<'_>,
    seen: &mut AHashSet<(String, Option<crate::Span>)>,
    order: &mut Vec<LocalSlot>,
    uses_this: &mut bool,
) {
    match &ctx.arena.expr(expr_id).kind {
        ExprKind::This(_) | ExprKind::Super(_) => *uses_this = true,
        ExprKind::Ident(id) => {
            if !params.contains(&id.name) {
                if let Some(Resolution::Local { decl_span, .. }) = ctx.sema.get_resolution(expr_id)
                    && let Some(lv) = outer.iter().copied().find(|lv| {
                        lv.name == id.name && lv.declaration.is_none_or(|s| s == *decl_span)
                    })
                {
                    if seen.insert((lv.name.clone(), lv.declaration)) {
                        order.push(lv.clone());
                    }
                } else if matches!(
                    ctx.sema.get_resolution(expr_id),
                    Some(Resolution::Field {
                        is_static: false,
                        ..
                    })
                ) || ctx
                    .captured_local_fields
                    .iter()
                    .chain(ctx.enclosing_captures.iter().map(|(_, f)| *f))
                    .any(|f| f.local.name == id.name)
                {
                    *uses_this = true;
                }
            }
        }
        ExprKind::FieldAccess { receiver, .. } => {
            collect_lambda_captures_expr(*receiver, params, outer, ctx, seen, order, uses_this);
        }
        ExprKind::MethodCall(id) => {
            let mc = ctx.arena.method_call(*id);
            if let Some(r) = mc.receiver {
                collect_lambda_captures_expr(r, params, outer, ctx, seen, order, uses_this);
            } else if matches!(
                ctx.sema.get_resolution(expr_id),
                Some(Resolution::Method(m)) if !m.is_static
            ) {
                *uses_this = true;
            }
            for &a in ctx.arena.expr_list(mc.args) {
                collect_lambda_captures_expr(a, params, outer, ctx, seen, order, uses_this);
            }
        }
        ExprKind::Binary { left, right, .. } => {
            collect_lambda_captures_expr(*left, params, outer, ctx, seen, order, uses_this);
            collect_lambda_captures_expr(*right, params, outer, ctx, seen, order, uses_this);
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Paren(inner)
        | ExprKind::Cast { expr: inner, .. } => {
            collect_lambda_captures_expr(*inner, params, outer, ctx, seen, order, uses_this);
        }
        ExprKind::InstanceOf(io) => {
            collect_lambda_captures_expr(io.expr, params, outer, ctx, seen, order, uses_this);
        }
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            let constant = ctx.sema.get_const(*cond);
            if !matches!(constant, Some(ConstValue::Bool(_))) {
                collect_lambda_captures_expr(*cond, params, outer, ctx, seen, order, uses_this);
            }
            if !matches!(constant, Some(ConstValue::Bool(false))) {
                collect_lambda_captures_expr(
                    *then_expr, params, outer, ctx, seen, order, uses_this,
                );
            }
            if !matches!(constant, Some(ConstValue::Bool(true))) {
                collect_lambda_captures_expr(
                    *else_expr, params, outer, ctx, seen, order, uses_this,
                );
            }
        }
        ExprKind::NewClass(nc) => {
            if let Some(q) = nc.qualifier {
                collect_lambda_captures_expr(q, params, outer, ctx, seen, order, uses_this);
            } else {
                let target_internal = ctx.sema.get_type(expr_id).internal_symbol();
                if (nc.anonymous_body.is_some() && !ctx.is_static_enclosing)
                    || ctx
                        .table
                        .get_class_sym(target_internal)
                        .is_some_and(|c| ctx.sema.constructor_outer(&c).is_some())
                {
                    *uses_this = true;
                }
                capture_constructor_locals(target_internal, outer, ctx, seen, order, uses_this);
            }
            for &a in ctx.arena.expr_list(nc.args) {
                collect_lambda_captures_expr(a, params, outer, ctx, seen, order, uses_this);
            }
            if let Some(body) = &nc.anonymous_body {
                // The anonymous class itself has no local declaration. Its
                // superclass constructor can still require hidden arguments.
                if !ctx.local_class_captures.is_empty()
                    && let Some(Resolution::Method(ctor)) = ctx.sema.get_resolution(expr_id)
                {
                    capture_constructor_locals(ctor.owner, outer, ctx, seen, order, uses_this);
                }
                let nested = CaptureCtx {
                    owner: ctx
                        .sema
                        .anonymous_classes
                        .get(&expr_id)
                        .map_or(ctx.owner, |name| Symbol::intern(name)),
                    ..*ctx
                };
                collect_lambda_captures_members(
                    body, params, outer, &nested, seen, order, uses_this,
                );
            }
        }
        ExprKind::NewArray(na) => {
            for &d in na.dims.iter().flatten() {
                collect_lambda_captures_expr(d, params, outer, ctx, seen, order, uses_this);
            }
            if let Some(init) = &na.initializer {
                for &item in ctx.arena.expr_list(init.elements) {
                    collect_lambda_captures_expr(item, params, outer, ctx, seen, order, uses_this);
                }
            }
        }
        ExprKind::ArrayInit(init) => {
            for &item in ctx.arena.expr_list(init.elements) {
                collect_lambda_captures_expr(item, params, outer, ctx, seen, order, uses_this);
            }
        }
        ExprKind::ArrayAccess { array, index } => {
            collect_lambda_captures_expr(*array, params, outer, ctx, seen, order, uses_this);
            collect_lambda_captures_expr(*index, params, outer, ctx, seen, order, uses_this);
        }
        ExprKind::Assign { target, value, .. } => {
            collect_lambda_captures_expr(*target, params, outer, ctx, seen, order, uses_this);
            collect_lambda_captures_expr(*value, params, outer, ctx, seen, order, uses_this);
        }
        ExprKind::Lambda(lam) => {
            let mut nested_params = params.clone();
            match &lam.params {
                LambdaParams::SingleInferred(id) => {
                    nested_params.insert(id.name);
                }
                LambdaParams::Inferred(ids) => {
                    for id in ids {
                        nested_params.insert(id.name);
                    }
                }
                LambdaParams::Typed(ps) => {
                    for p in ps {
                        nested_params.insert(p.name.name);
                    }
                }
            }
            collect_lambda_captures_body(
                &lam.body,
                &nested_params,
                outer,
                ctx,
                seen,
                order,
                uses_this,
            );
        }
        ExprKind::MethodRef(mr) => {
            if let Some(mrt) = ctx.sema.method_ref_targets.get(&expr_id)
                && matches!(mrt.kind, MethodRefKind::Constructor)
            {
                if ctx
                    .table
                    .get_class(&mrt.owner)
                    .is_some_and(|c| ctx.sema.constructor_outer(&c).is_some())
                {
                    *uses_this = true;
                }
                capture_constructor_locals(
                    Symbol::intern(&mrt.owner),
                    outer,
                    ctx,
                    seen,
                    order,
                    uses_this,
                );
            } else {
                match &mr.receiver {
                    MethodRefReceiver::Expr(r) => {
                        collect_lambda_captures_expr(
                            *r, params, outer, ctx, seen, order, uses_this,
                        );
                    }
                    MethodRefReceiver::Super(_, _) => *uses_this = true,
                    MethodRefReceiver::Type(_) => {}
                }
            }
        }
        ExprKind::Switch(sw) => {
            collect_lambda_captures_switch(sw, params, outer, ctx, seen, order, uses_this);
        }
        _ => {}
    }
}

/// Count the number of JVM parameter types encoded in a method descriptor `(P1P2...)R`.
fn count_method_desc_params(desc: &str) -> usize {
    let bytes = desc.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'('));
    let mut count = 0usize;
    while let Some(&b) = bytes.get(i) {
        if b == b')' {
            break;
        }
        while bytes.get(i) == Some(&b'[') {
            i += 1;
        }
        let Some(&elem) = bytes.get(i) else {
            break;
        };
        if elem == b'L' {
            while let Some(&c) = bytes.get(i) {
                i += 1;
                if c == b';' {
                    break;
                }
            }
        } else {
            i += 1;
        }
        count += 1;
    }
    count
}

/// Modified UTF-8 encodes each UTF-16 code unit independently.
const fn mutf8_char_len(ch: u16) -> usize {
    match ch {
        1..=0x7f => 1,
        0 | 0x80..=0x7ff => 2,
        _ => 3,
    }
}

fn mutf8_byte_len(s: &[u16]) -> usize {
    s.iter().copied().map(mutf8_char_len).sum()
}

/// Return `true` if `cv` fits in a JVM `ConstantValue` attribute (i.e. non-String or MUTF-8 <= 65,535 bytes).
pub(crate) fn fits_constant_value_attr(cv: &ConstValue) -> bool {
    match cv {
        ConstValue::String(s) => s.len() <= 21_845 || mutf8_byte_len(s) <= 65_535,
        _ => true,
    }
}

/// Collect pattern variable names introduced by `expr_id` when `expr_id` evaluates to `when_true`
/// (JLS §6.3.1.1 – §6.3.1.5).
fn collect_cond_pattern_names(
    expr_id: ExprId,
    arena: &AstArena,
    when_true: bool,
    out: &mut Vec<String>,
) {
    match &arena.expr(expr_id).kind {
        ExprKind::Paren(inner) => collect_cond_pattern_names(*inner, arena, when_true, out),
        ExprKind::Unary {
            op: UnaryOp::LogNot,
            expr: inner,
        } => collect_cond_pattern_names(*inner, arena, !when_true, out),
        ExprKind::Binary {
            op: BinaryOp::LogAnd,
            left,
            right,
        } if when_true => {
            collect_cond_pattern_names(*left, arena, true, out);
            collect_cond_pattern_names(*right, arena, true, out);
        }
        ExprKind::Binary {
            op: BinaryOp::LogOr,
            left,
            right,
        } if !when_true => {
            collect_cond_pattern_names(*left, arena, false, out);
            collect_cond_pattern_names(*right, arena, false, out);
        }
        ExprKind::InstanceOf(io) if when_true => {
            if let InstanceOfCheck::Pattern(pat) = &io.check {
                collect_pat_var_names(pat, out);
            }
        }
        _ => {}
    }
}

fn collect_pat_var_names(pat: &Pattern, out: &mut Vec<String>) {
    match pat {
        Pattern::Unnamed(_) => {}
        Pattern::Type { name, .. } => {
            if let Some(id) = name {
                out.push(id.name.as_str().to_string());
            }
        }
        Pattern::Record { components, .. } => {
            for c in components {
                collect_pat_var_names(c, out);
            }
        }
    }
}

/// Exact Java `String.hashCode()` over UTF-16 code units.
fn java_utf16_hash(units: &[u16]) -> i32 {
    let mut h: i32 = 0;
    for &u in units {
        h = h.wrapping_mul(31).wrapping_add(i32::from(u));
    }
    h
}

/// Pick a collision-free synthetic holder class name for Java 8–20 enum `$SwitchMap$` tables.
pub(super) fn enum_switch_map_class_name(owner: &str, table: &SymbolTable) -> String {
    let mut candidate = format!("{owner}$SwitchMap");
    let mut suffix = 0u32;
    while table.get_class(&candidate).is_some() {
        candidate = format!("{owner}$SwitchMap${suffix}");
        suffix += 1;
    }
    candidate
}
