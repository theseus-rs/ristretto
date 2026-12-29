//! Synthetic accessors for private and protected members.
//!
//! Nestmates can access private members on Java 11 and later. Inner classes
//! still need an accessor for cross-package protected access via an enclosing subclass.

use crate::ast::{
    AstArena, Block, CompilationUnit, CompilationUnitKind, EnumConstant, ExprId, ExprKind, ForInit,
    LambdaBody, MemberDecl, MethodRefReceiver, PrimitiveKind, Stmt, StmtId, SwitchArmBody,
    TryResource, TypeDecl,
};
use crate::codegen::cp::ConstantPoolBuilder;
use crate::codegen::emit_class::EmittedClass;
use crate::error::Result;
use crate::intern::Symbol;
use crate::options::CompilerOptions;
use crate::sema::env::{
    ClassKind, MethodRefKind, MethodRefTarget, Resolution, SymbolTable, UnitSema,
};
use crate::span::SourceFile;
use crate::types::Type;
use ahash::AHashMap;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassAccessFlags, ClassFile, Method, MethodAccessFlags};

/// Unique key identifying a required synthetic accessor on an owning class.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum PrivateAccessKey {
    FieldGet {
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    },
    FieldSet {
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    },
    Method {
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
        owner_is_interface: bool,
    },
    CtorBridge {
        full_descriptor: Symbol,
    },
    CtorFactory {
        full_descriptor: Symbol,
    },
}

/// Planned synthetic accessor method to emit on `owner`.
#[derive(Clone, Debug)]
pub struct PlannedAccessor {
    pub owner: Symbol,
    pub key: PrivateAccessKey,
    pub accessor_name: String,
    pub accessor_descriptor: String,
    pub owner_is_interface: bool,
    declaring_class: Symbol,
}

impl PlannedAccessor {
    pub(super) fn method_ref(&self, cp: &mut ConstantPoolBuilder) -> Result<u16> {
        if self.owner_is_interface {
            cp.interface_method_ref(&self.owner, &self.accessor_name, &self.accessor_descriptor)
        } else {
            cp.method_ref(&self.owner, &self.accessor_name, &self.accessor_descriptor)
        }
    }
}

#[derive(Clone, Copy)]
struct MemberSite<'a> {
    caller: Symbol,
    expr: ExprId,
    arena: &'a AstArena,
    sema: &'a UnitSema,
}

impl MemberSite<'_> {
    fn receiver(&self) -> Option<ExprId> {
        match &self.arena.expr(self.expr).kind {
            ExprKind::FieldAccess { receiver, .. } => Some(*receiver),
            ExprKind::MethodCall(id) => self.arena.method_call(*id).receiver,
            _ => None,
        }
    }

    /// An instance access must qualify through the subclass granting access.
    /// The caller and its enclosing class may both inherit the same member.
    fn protected_host(
        &self,
        table: &SymbolTable,
        owner: Symbol,
        is_static: bool,
    ) -> Option<Symbol> {
        use crate::types::hierarchy::is_erased_subtype;
        let class = table.get_source_class_sym(self.caller)?;
        if class.enclosing_class.is_none() || class.package == table.get_class_sym(owner)?.package {
            return None;
        }
        // Outer.super.f uses the exact enclosing instance. Another subclass
        // on the lexical path cannot grant protected access to that receiver.
        if let Some(receiver) = self.receiver()
            && let ExprKind::Super(Some(qn)) = &self.arena.expr(receiver).kind
        {
            let parts: Vec<_> = qn.parts.iter().map(|p| p.name.as_str()).collect();
            let host =
                crate::sema::enter::resolve_type_name(&parts, &self.caller, class.file_id, table)?;
            return (host != self.caller.as_str()).then(|| Symbol::intern(&host));
        }
        let receiver = if is_static {
            None
        } else {
            match &self.arena.expr(self.expr).kind {
                ExprKind::FieldAccess { receiver, .. }
                    if !matches!(self.arena.expr(*receiver).kind, ExprKind::Super(_)) =>
                {
                    Some(self.sema.get_type(*receiver))
                }
                ExprKind::MethodCall(id) => self
                    .arena
                    .method_call(*id)
                    .receiver
                    .filter(|&r| !matches!(self.arena.expr(r).kind, ExprKind::Super(_)))
                    .map(|r| self.sema.get_type(r)),
                ExprKind::MethodRef(mr) => match &mr.receiver {
                    MethodRefReceiver::Expr(receiver)
                        if !matches!(self.arena.expr(*receiver).kind, ExprKind::Super(_)) =>
                    {
                        Some(self.sema.get_type(*receiver))
                    }
                    MethodRefReceiver::Type(_) => self
                        .sema
                        .method_ref_targets
                        .get(&self.expr)?
                        .functional
                        .sam_param_types
                        .first(),
                    _ => None,
                },
                _ => None,
            }
        };
        let mut current = Some(self.caller);
        while let Some(host) = current {
            if is_erased_subtype(table, host, owner)
                && receiver
                    .is_none_or(|ty| is_erased_subtype(table, ty.erasure().internal_symbol(), host))
            {
                return (host != self.caller).then_some(host);
            }
            current = table.get_source_class_sym(host)?.enclosing_class;
        }
        None
    }
}

#[derive(Clone, Debug, Default)]
struct OwnerAccessors {
    planned: Vec<PlannedAccessor>,
    // Capture types become known when the enclosing method registers the local class.
    with_captures: std::sync::OnceLock<Vec<PlannedAccessor>>,
}

/// Precomputed table of synthetic accessors for one compilation unit.
#[derive(Clone, Debug, Default)]
pub struct PrivateAccessTable {
    /// Local and anonymous classes materialize their captures before their
    /// member classes are emitted. Keep their actual (collision-free) names.
    pub(super) capture_fields: AHashMap<Symbol, Vec<super::emit_body::CaptureField>>,
    legacy_private: bool,
    // Resolution records the declaring class. For protected access through an
    // enclosing subclass, generate and invoke the accessor on that subclass.
    protected_hosts: AHashMap<ExprId, Symbol>,
    // A protected superclass field and a hiding field can share a host and descriptor.
    lookup: AHashMap<(Symbol, Symbol, PrivateAccessKey), PlannedAccessor>,
    by_owner: AHashMap<Symbol, OwnerAccessors>,
    counters: AHashMap<Symbol, u32>,
    /// Nest host -> synthetic tag class internal name (for private `<init>` bridges).
    tag_classes: AHashMap<Symbol, String>,
    /// Ordered list of synthetic tag classes to emit at the end of `emit_unit`.
    tag_class_order: Vec<String>,
}

impl PrivateAccessTable {
    /// Plan the accessors before any class in this compilation unit is emitted.
    #[must_use]
    pub fn collect(
        unit: &CompilationUnit,
        file: &SourceFile,
        table: &SymbolTable,
        sema: &UnitSema,
        options: &CompilerOptions,
    ) -> Self {
        if options.target_version.uses_nestmates() && table.nest_members.is_empty() {
            return Self::default();
        }
        let mut plan = Self {
            legacy_private: !options.target_version.uses_nestmates(),
            ..Self::default()
        };
        let pkg = unit
            .package
            .as_ref()
            .map_or_else(String::new, |p| p.name.to_internal());

        match &unit.kind {
            CompilationUnitKind::Modular(_) => {}
            CompilationUnitKind::Ordinary(types) => {
                for decl in types {
                    plan.walk_type_decl(decl, &unit.arena, &pkg, None, table, sema);
                }
            }
            CompilationUnitKind::CompactSourceFile(members) => {
                let cname = crate::sema::enter::compact_class_name(file);
                let csym = Symbol::intern(&cname);
                plan.walk_members(csym, members, &[], &unit.arena, "", table, sema);
            }
        }
        plan
    }

    #[must_use]
    pub fn accessors_for(&self, owner: Symbol) -> &[PlannedAccessor] {
        self.by_owner.get(&owner).map_or(&[], |accessors| {
            accessors.with_captures.get().unwrap_or(&accessors.planned)
        })
    }

    pub(super) fn bind_constructor_captures(
        &self,
        owner: Symbol,
        table: &SymbolTable,
        slots: &[super::emit_body::LocalSlot],
    ) {
        if !self.legacy_private {
            return;
        }
        let Some(accessors) = self.by_owner.get(&owner) else {
            return;
        };
        accessors.with_captures.get_or_init(|| {
            let offset = table
                .get_source_class_sym(owner)
                .filter(|cls| cls.needs_outer_this())
                .and_then(|cls| cls.enclosing_class)
                .map_or(1, |outer| outer.len() + 3);
            let captures: String = slots.iter().map(|slot| slot.ty.descriptor()).collect();
            let mut resolved = accessors.planned.clone();
            for acc in &mut resolved {
                if let PrivateAccessKey::CtorBridge { full_descriptor }
                | PrivateAccessKey::CtorFactory { full_descriptor } = &mut acc.key
                {
                    // Both descriptors begin with the same optional enclosing instance.
                    let mut desc = full_descriptor.to_string();
                    desc.insert_str(offset, &captures);
                    *full_descriptor = Symbol::intern(&desc);
                    acc.accessor_descriptor.insert_str(offset, &captures);
                }
            }
            resolved
        });
    }

    fn lookup_constructor(&self, owner: Symbol, key: PrivateAccessKey) -> Option<&PlannedAccessor> {
        if let Some(resolved) = self.by_owner.get(&owner)?.with_captures.get() {
            return resolved.iter().find(|acc| acc.key == key);
        }
        self.lookup.get(&(owner, owner, key))
    }

    #[must_use]
    pub fn tag_classes(&self) -> &[String] {
        &self.tag_class_order
    }

    pub(super) fn protected_host(&self, expr: ExprId) -> Option<Symbol> {
        self.protected_hosts.get(&expr).copied()
    }

    pub(super) fn lookup_member(
        &self,
        caller: &str,
        host: Symbol,
        owner: Symbol,
        key: PrivateAccessKey,
    ) -> Option<&PlannedAccessor> {
        if self.lookup.is_empty() || host.as_str() == caller {
            return None;
        }
        self.lookup.get(&(host, owner, key))
    }

    #[must_use]
    pub fn lookup_field_get(
        &self,
        caller: &str,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    ) -> Option<&PlannedAccessor> {
        self.lookup_member(
            caller,
            owner,
            owner,
            PrivateAccessKey::FieldGet {
                name,
                descriptor,
                is_static,
            },
        )
    }

    #[must_use]
    pub fn lookup_field_set(
        &self,
        caller: &str,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
    ) -> Option<&PlannedAccessor> {
        self.lookup_member(
            caller,
            owner,
            owner,
            PrivateAccessKey::FieldSet {
                name,
                descriptor,
                is_static,
            },
        )
    }

    #[must_use]
    pub fn lookup_method(
        &self,
        caller: &str,
        owner: Symbol,
        name: Symbol,
        descriptor: Symbol,
        is_static: bool,
        owner_is_interface: bool,
    ) -> Option<&PlannedAccessor> {
        if self.lookup.is_empty() || owner.as_str() == caller {
            return None;
        }
        self.lookup.get(&(
            owner,
            owner,
            PrivateAccessKey::Method {
                name,
                descriptor,
                is_static,
                owner_is_interface,
            },
        ))
    }

    pub(super) fn lookup_method_ref(
        &self,
        caller: &str,
        target: &MethodRefTarget,
    ) -> Option<&PlannedAccessor> {
        if self.lookup.is_empty() {
            return None;
        }
        self.lookup_method(
            caller,
            Symbol::intern(&target.owner),
            Symbol::intern(&target.method_name),
            Symbol::intern(&target.method_descriptor),
            matches!(target.kind, MethodRefKind::Static),
            target.owner_is_interface,
        )
    }

    #[must_use]
    pub fn lookup_ctor_bridge(
        &self,
        caller: &str,
        owner: Symbol,
        full_descriptor: &str,
    ) -> Option<&PlannedAccessor> {
        if !self.legacy_private || owner.as_str() == caller {
            return None;
        }
        self.lookup_constructor(
            owner,
            PrivateAccessKey::CtorBridge {
                full_descriptor: Symbol::intern(full_descriptor),
            },
        )
    }

    #[must_use]
    pub fn lookup_ctor_factory(
        &self,
        caller: &str,
        owner: Symbol,
        full_descriptor: &str,
    ) -> Option<&PlannedAccessor> {
        if !self.legacy_private || owner.as_str() == caller {
            return None;
        }
        self.lookup_constructor(
            owner,
            PrivateAccessKey::CtorFactory {
                full_descriptor: Symbol::intern(full_descriptor),
            },
        )
    }

    fn register_member(
        &mut self,
        site: MemberSite<'_>,
        owner: Symbol,
        key: PrivateAccessKey,
        table: &SymbolTable,
    ) {
        if owner == site.caller || (!self.legacy_private && !site.caller.contains('$')) {
            return;
        }
        let Some(class) = table.get_class_sym(owner) else {
            return;
        };
        let (private, protected, is_static) = match &key {
            PrivateAccessKey::FieldGet {
                name, is_static, ..
            }
            | PrivateAccessKey::FieldSet {
                name, is_static, ..
            } => {
                let Some(field) = class.find_field(*name) else {
                    return;
                };
                (field.is_private(), field.is_protected(), *is_static)
            }
            PrivateAccessKey::Method {
                name,
                descriptor,
                is_static,
                ..
            } => {
                let method = if let Some(indices) = class.method_indices_by_name(*name) {
                    indices
                        .iter()
                        .filter_map(|&index| class.methods.get(index as usize))
                        .find(|m| m.descriptor == *descriptor)
                } else {
                    class
                        .methods
                        .iter()
                        .find(|m| m.name == *name && m.descriptor == *descriptor)
                };
                let Some(method) = method else {
                    return;
                };
                (method.is_private(), method.is_protected(), *is_static)
            }
            _ => return,
        };
        if private {
            self.register(owner, key, table);
        } else if protected
            && !(matches!(key, PrivateAccessKey::Method { .. })
                && !is_static
                && site.sema.super_accessor_calls.contains_key(&site.expr))
            && let Some(host) = site.protected_host(table, owner, is_static)
        {
            self.protected_hosts.insert(site.expr, host);
            // Ordinary protected method references use the granting host.
            // A qualified super call must bypass a method hidden on that host.
            let target = if is_static
                && matches!(key, PrivateAccessKey::Method { .. })
                && !site
                    .receiver()
                    .is_some_and(|r| matches!(site.arena.expr(r).kind, ExprKind::Super(_)))
            {
                host
            } else {
                owner
            };
            self.plan_accessor(host, key, table, target);
        }
    }

    fn owner_is_interface(table: &SymbolTable, owner: Symbol) -> bool {
        table.get_class_sym(owner).is_some_and(|c| c.is_interface())
    }

    fn tag_class_for(&mut self, owner: Symbol, table: &SymbolTable) -> String {
        let host = table.nest_host(owner);
        if let Some(existing) = self.tag_classes.get(&host) {
            return existing.clone();
        }
        let mut candidate = format!("{host}$$AccessTag");
        let mut suffix = 1u32;
        while table.class_exists(&candidate) || self.tag_class_order.contains(&candidate) {
            candidate = format!("{host}$$AccessTag{suffix}");
            suffix += 1;
        }
        self.tag_classes.insert(host, candidate.clone());
        self.tag_class_order.push(candidate.clone());
        candidate
    }

    fn next_accessor_name(&mut self, owner: Symbol, table: &SymbolTable) -> String {
        let idx = self.counters.entry(owner).or_insert(0);
        let class = table.get_source_class_sym(owner);
        loop {
            let name = format!("access${idx:03}");
            *idx += 1;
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

    fn register(&mut self, owner: Symbol, key: PrivateAccessKey, table: &SymbolTable) {
        if self.legacy_private {
            self.plan_accessor(owner, key, table, owner);
        }
    }

    fn plan_accessor(
        &mut self,
        owner: Symbol,
        key: PrivateAccessKey,
        table: &SymbolTable,
        declaring_class: Symbol,
    ) {
        // Virtual methods dispatch through the host. A field or static
        // method may be hidden there and must retain its declaring class.
        let target = match key {
            PrivateAccessKey::FieldGet { .. }
            | PrivateAccessKey::FieldSet { .. }
            | PrivateAccessKey::Method {
                is_static: true, ..
            } => declaring_class,
            _ => owner,
        };
        if self.lookup.contains_key(&(owner, target, key.clone())) {
            return;
        }
        let owner_is_interface = Self::owner_is_interface(table, owner);
        let (accessor_name, accessor_descriptor) = match &key {
            PrivateAccessKey::FieldGet {
                descriptor,
                is_static,
                ..
            } => {
                let name = self.next_accessor_name(owner, table);
                let desc = if *is_static {
                    format!("(){descriptor}")
                } else {
                    format!("(L{owner};){descriptor}")
                };
                (name, desc)
            }
            PrivateAccessKey::FieldSet {
                descriptor,
                is_static,
                ..
            } => {
                let name = self.next_accessor_name(owner, table);
                let desc = if *is_static {
                    format!("({descriptor})V")
                } else {
                    format!("(L{owner};{descriptor})V")
                };
                (name, desc)
            }
            PrivateAccessKey::Method {
                descriptor,
                is_static,
                ..
            } => {
                let name = self.next_accessor_name(owner, table);
                let desc = if *is_static {
                    descriptor.as_str().to_string()
                } else {
                    let tail = descriptor.strip_prefix('(').unwrap_or(descriptor.as_str());
                    format!("(L{owner};{tail}")
                };
                (name, desc)
            }
            PrivateAccessKey::CtorBridge { full_descriptor } => {
                let tag = self.tag_class_for(owner, table);
                let params = full_descriptor
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(")V"))
                    .unwrap_or("");
                ("<init>".to_string(), format!("({params}L{tag};)V"))
            }
            PrivateAccessKey::CtorFactory { full_descriptor } => {
                let name = self.next_accessor_name(owner, table);
                let params = full_descriptor
                    .strip_prefix('(')
                    .and_then(|s| s.strip_suffix(")V"))
                    .unwrap_or("");
                (name, format!("({params})L{owner};"))
            }
        };

        let planned = PlannedAccessor {
            declaring_class,
            owner,
            key: key.clone(),
            accessor_name,
            accessor_descriptor,
            owner_is_interface,
        };
        self.lookup.insert((owner, target, key), planned.clone());
        self.by_owner
            .entry(owner)
            .or_default()
            .planned
            .push(planned);
    }

    fn walk_type_decl(
        &mut self,
        decl: &TypeDecl,
        arena: &AstArena,
        pkg: &str,
        enclosing: Option<&str>,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        let Some(name_ident) = decl.name() else {
            return;
        };
        let internal_name = if let Some(enc) = enclosing {
            format!("{enc}${}", name_ident.name)
        } else if pkg.is_empty() {
            name_ident.name.as_str().to_string()
        } else {
            format!("{pkg}/{}", name_ident.name)
        };
        if !self.legacy_private
            && enclosing.is_none()
            && !internal_name.contains('$')
            && !table.nest_members.contains_key(&internal_name)
        {
            return;
        }
        let csym = Symbol::intern(&internal_name);
        let (members, enum_constants): (&[MemberDecl], &[EnumConstant]) = match decl {
            TypeDecl::Class(d) => (&d.members, &[]),
            TypeDecl::Interface(d) => (&d.members, &[]),
            TypeDecl::Enum(d) => (&d.members, &d.constants),
            TypeDecl::Annotation(d) => (&d.members, &[]),
            TypeDecl::Record(d) => (&d.members, &[]),
            TypeDecl::Error(_) => return,
        };
        self.walk_members(csym, members, enum_constants, arena, pkg, table, sema);
    }

    #[expect(clippy::too_many_arguments, reason = "AST walker for class members")]
    fn walk_members(
        &mut self,
        current_class: Symbol,
        members: &[MemberDecl],
        enum_constants: &[EnumConstant],
        arena: &AstArena,
        pkg: &str,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        // Check implicit super() calls recorded for this class (default ctor or explicit ctors)
        if let Some(cls) = table.get_class_sym(current_class) {
            self.check_implicit_super_at(current_class, cls.name_span, table, sema);
        }

        for ec in enum_constants {
            for &arg in &ec.args {
                self.walk_expr(current_class, arg, arena, table, sema);
            }
            if let Some(body) = &ec.body {
                let anon_sym = table
                    .local_class_names
                    .get(&(ec.span.file, ec.span))
                    .copied()
                    .unwrap_or_else(|| Symbol::intern(&format!("{current_class}$enumbody")));
                self.walk_members(anon_sym, body, &[], arena, pkg, table, sema);
            }
        }

        for m in members {
            match m {
                MemberDecl::Field(f) => {
                    for d in &f.declarators {
                        if let Some(init) = d.init {
                            self.walk_expr(current_class, init, arena, table, sema);
                        }
                    }
                }
                MemberDecl::Initializer { block, .. } => {
                    self.walk_block(current_class, block, arena, table, sema);
                }
                MemberDecl::Method(m) => {
                    if let Some(body) = &m.body {
                        self.walk_block(current_class, body, arena, table, sema);
                    }
                }
                MemberDecl::Constructor(c) => {
                    self.check_implicit_super_at(current_class, c.name.span, table, sema);
                    self.walk_block(current_class, &c.body, arena, table, sema);
                }
                MemberDecl::CompactConstructor(cc) => {
                    self.check_implicit_super_at(current_class, cc.name.span, table, sema);
                    self.walk_block(current_class, &cc.body, arena, table, sema);
                }
                MemberDecl::Type(nested) => {
                    self.walk_type_decl(
                        nested,
                        arena,
                        pkg,
                        Some(current_class.as_str()),
                        table,
                        sema,
                    );
                }
                MemberDecl::Empty(_) | MemberDecl::Error(_) => {}
            }
        }
    }

    fn check_implicit_super_at(
        &mut self,
        current_class: Symbol,
        ctor_span: crate::span::Span,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        if let Some(Resolution::Method(m)) = sema
            .implicit_super_resolutions
            .get(&(current_class, ctor_span))
            && m.is_private
            && m.owner != current_class
            && table
                .get_class_sym(m.owner)
                .is_some_and(|c| c.kind != ClassKind::Enum)
        {
            let full_desc =
                full_ctor_descriptor(m.owner, m.descriptor.as_str(), m.param_types.len(), table);
            self.register(
                m.owner,
                PrivateAccessKey::CtorBridge {
                    full_descriptor: Symbol::intern(&full_desc),
                },
                table,
            );
        }
    }

    fn walk_block(
        &mut self,
        current_class: Symbol,
        block: &Block,
        arena: &AstArena,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        for &sid in arena.stmt_list(block.stmts) {
            self.walk_stmt(current_class, sid, arena, table, sema);
        }
    }

    fn walk_stmt(
        &mut self,
        current_class: Symbol,
        sid: StmtId,
        arena: &AstArena,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        crate::grow_stack(|| self.walk_stmt_inner(current_class, sid, arena, table, sema));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "AST statement walker for synthetic member access discovery"
    )]
    fn walk_stmt_inner(
        &mut self,
        current_class: Symbol,
        sid: StmtId,
        arena: &AstArena,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        match arena.stmt(sid) {
            Stmt::Block(b) => self.walk_block(current_class, b, arena, table, sema),
            Stmt::LocalVar(id, _) => {
                for d in &arena.local_var(*id).declarators {
                    if let Some(init) = d.init {
                        self.walk_expr(current_class, init, arena, table, sema);
                    }
                }
            }
            Stmt::LocalType(td) => {
                let lsym = table
                    .local_class_names
                    .get(&(sema.file_id, td.span()))
                    .copied()
                    .unwrap_or(current_class);
                let (members, ecs): (&[MemberDecl], &[EnumConstant]) = match &**td {
                    TypeDecl::Class(d) => (&d.members, &[]),
                    TypeDecl::Interface(d) => (&d.members, &[]),
                    TypeDecl::Enum(d) => (&d.members, &d.constants),
                    TypeDecl::Annotation(d) => (&d.members, &[]),
                    TypeDecl::Record(d) => (&d.members, &[]),
                    TypeDecl::Error(_) => return,
                };
                self.walk_members(lsym, members, ecs, arena, "", table, sema);
            }
            Stmt::Expr(e, _) | Stmt::Throw { value: e, .. } | Stmt::Yield { value: e, .. } => {
                self.walk_expr(current_class, *e, arena, table, sema);
            }
            Stmt::Return { value, .. } => {
                if let Some(e) = value {
                    self.walk_expr(current_class, *e, arena, table, sema);
                }
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                self.walk_expr(current_class, *cond, arena, table, sema);
                self.walk_stmt(current_class, *then_branch, arena, table, sema);
                if let Some(eb) = else_branch {
                    self.walk_stmt(current_class, *eb, arena, table, sema);
                }
            }
            Stmt::While { cond, body, .. } | Stmt::DoWhile { body, cond, .. } => {
                self.walk_expr(current_class, *cond, arena, table, sema);
                self.walk_stmt(current_class, *body, arena, table, sema);
            }
            Stmt::For(f) => {
                if let Some(fi) = &f.init {
                    match fi {
                        ForInit::LocalVar(decl) => {
                            for d in &decl.declarators {
                                if let Some(e) = d.init {
                                    self.walk_expr(current_class, e, arena, table, sema);
                                }
                            }
                        }
                        ForInit::Exprs(es) => {
                            for &e in arena.expr_list(*es) {
                                self.walk_expr(current_class, e, arena, table, sema);
                            }
                        }
                    }
                }
                if let Some(c) = f.cond {
                    self.walk_expr(current_class, c, arena, table, sema);
                }
                for &u in arena.expr_list(f.update) {
                    self.walk_expr(current_class, u, arena, table, sema);
                }
                self.walk_stmt(current_class, f.body, arena, table, sema);
            }
            Stmt::EnhancedFor(ef) => {
                self.walk_expr(current_class, ef.iterable, arena, table, sema);
                self.walk_stmt(current_class, ef.body, arena, table, sema);
            }
            Stmt::Switch(sw) => {
                self.walk_switch(current_class, sw, arena, table, sema);
            }
            Stmt::Labeled { stmt, .. } => {
                self.walk_stmt(current_class, *stmt, arena, table, sema);
            }
            Stmt::Synchronized(s) => {
                self.walk_expr(current_class, s.expr, arena, table, sema);
                self.walk_block(current_class, &s.body, arena, table, sema);
            }
            Stmt::Try(t) => {
                for r in &t.resources {
                    match r {
                        TryResource::VarDecl { init, .. } => {
                            self.walk_expr(current_class, *init, arena, table, sema);
                        }
                        TryResource::Expr(e) => {
                            self.walk_expr(current_class, *e, arena, table, sema);
                        }
                    }
                }
                self.walk_block(current_class, &t.body, arena, table, sema);
                for c in &t.catches {
                    self.walk_block(current_class, &c.body, arena, table, sema);
                }
                if let Some(f) = &t.finally {
                    self.walk_block(current_class, f, arena, table, sema);
                }
            }
            Stmt::Assert { cond, message, .. } => {
                self.walk_expr(current_class, *cond, arena, table, sema);
                if let Some(m) = message {
                    self.walk_expr(current_class, *m, arena, table, sema);
                }
            }
            Stmt::ExplicitConstructorCall(c) => {
                if let Some(q) = c.qualifier {
                    self.walk_expr(current_class, q, arena, table, sema);
                }
                for &a in arena.expr_list(c.args) {
                    self.walk_expr(current_class, a, arena, table, sema);
                }
                if c.is_super
                    && let Some(Resolution::Method(m)) = sema.ctor_call_resolutions.get(&c.span)
                    && m.is_private
                    && m.owner != current_class
                    && table
                        .get_class_sym(m.owner)
                        .is_some_and(|cls| cls.kind != ClassKind::Enum)
                {
                    let full_desc = full_ctor_descriptor(
                        m.owner,
                        m.descriptor.as_str(),
                        m.param_types.len(),
                        table,
                    );
                    self.register(
                        m.owner,
                        PrivateAccessKey::CtorBridge {
                            full_descriptor: Symbol::intern(&full_desc),
                        },
                        table,
                    );
                }
            }
            Stmt::Empty(_) | Stmt::Break { .. } | Stmt::Continue { .. } | Stmt::Error(_) => {}
        }
    }

    fn walk_switch(
        &mut self,
        current_class: Symbol,
        sw: &crate::ast::SwitchBlock,
        arena: &AstArena,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        self.walk_expr(current_class, sw.selector, arena, table, sema);
        for arm in &sw.arms {
            for lbl in &arm.labels {
                if let crate::ast::SwitchLabel::Expr(e) = lbl {
                    self.walk_expr(current_class, *e, arena, table, sema);
                }
            }
            if let Some(g) = arm.guard {
                self.walk_expr(current_class, g, arena, table, sema);
            }
            match &arm.body {
                SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                    self.walk_expr(current_class, *e, arena, table, sema);
                }
                SwitchArmBody::Block(b) => self.walk_block(current_class, b, arena, table, sema),
                SwitchArmBody::Stmts(ss) => {
                    for &s in arena.stmt_list(*ss) {
                        self.walk_stmt(current_class, s, arena, table, sema);
                    }
                }
            }
        }
    }

    fn record_field_access(
        &mut self,
        site: MemberSite<'_>,
        need_get: bool,
        need_set: bool,
        table: &SymbolTable,
    ) {
        let MemberSite {
            caller: current_class,
            expr: expr_id,
            sema,
            ..
        } = site;
        if let Some(Resolution::Field {
            owner,
            name,
            is_static,
            descriptor,
            ..
        }) = sema.get_resolution(expr_id)
            && *owner != current_class
        {
            // Folded compile-time constants don't emit getstatic/getfield on reads.
            let is_folded_const = sema.get_const(expr_id).is_some()
                || *is_static
                    && table.get_class_sym(*owner).is_some_and(|c| {
                        c.find_field(*name)
                            .and_then(|f| f.const_value.as_ref())
                            .is_some()
                    });
            if need_get && !is_folded_const {
                self.register_member(
                    site,
                    *owner,
                    PrivateAccessKey::FieldGet {
                        name: *name,
                        descriptor: *descriptor,
                        is_static: *is_static,
                    },
                    table,
                );
            }
            if need_set {
                self.register_member(
                    site,
                    *owner,
                    PrivateAccessKey::FieldSet {
                        name: *name,
                        descriptor: *descriptor,
                        is_static: *is_static,
                    },
                    table,
                );
            }
        }
    }

    fn walk_expr(
        &mut self,
        current_class: Symbol,
        expr_id: ExprId,
        arena: &AstArena,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        crate::grow_stack(|| self.walk_expr_inner(current_class, expr_id, arena, table, sema));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "handles all expression forms for synthetic accessors"
    )]
    fn walk_expr_inner(
        &mut self,
        current_class: Symbol,
        expr_id: ExprId,
        arena: &AstArena,
        table: &SymbolTable,
        sema: &UnitSema,
    ) {
        let site = |expr| MemberSite {
            caller: current_class,
            expr,
            arena,
            sema,
        };
        match &arena.expr(expr_id).kind {
            ExprKind::Ident(_) => {
                self.record_field_access(site(expr_id), true, false, table);
            }
            ExprKind::FieldAccess { receiver, .. } => {
                self.walk_expr(current_class, *receiver, arena, table, sema);
                self.record_field_access(site(expr_id), true, false, table);
            }
            ExprKind::Assign { op, target, value } => {
                let mut t = *target;
                while let ExprKind::Paren(inner) = &arena.expr(t).kind {
                    t = *inner;
                }
                let is_compound = op.binary_op().is_some();
                match &arena.expr(t).kind {
                    ExprKind::Ident(_) => {
                        self.record_field_access(site(t), is_compound, true, table);
                    }
                    ExprKind::FieldAccess { receiver, .. } => {
                        self.walk_expr(current_class, *receiver, arena, table, sema);
                        self.record_field_access(site(t), is_compound, true, table);
                    }
                    _ => self.walk_expr(current_class, t, arena, table, sema),
                }
                self.walk_expr(current_class, *value, arena, table, sema);
            }
            ExprKind::Unary { op, expr: inner } => {
                if matches!(
                    op,
                    crate::ast::UnaryOp::PreInc
                        | crate::ast::UnaryOp::PreDec
                        | crate::ast::UnaryOp::PostInc
                        | crate::ast::UnaryOp::PostDec
                ) {
                    let mut t = *inner;
                    while let ExprKind::Paren(p) = &arena.expr(t).kind {
                        t = *p;
                    }
                    match &arena.expr(t).kind {
                        ExprKind::Ident(_) => {
                            self.record_field_access(site(t), true, true, table);
                        }
                        ExprKind::FieldAccess { receiver, .. } => {
                            self.walk_expr(current_class, *receiver, arena, table, sema);
                            self.record_field_access(site(t), true, true, table);
                        }
                        _ => self.walk_expr(current_class, t, arena, table, sema),
                    }
                } else {
                    self.walk_expr(current_class, *inner, arena, table, sema);
                }
            }
            ExprKind::MethodCall(id) => {
                let mc = arena.method_call(*id);
                if let Some(r) = mc.receiver {
                    self.walk_expr(current_class, r, arena, table, sema);
                }
                for &a in arena.expr_list(mc.args) {
                    self.walk_expr(current_class, a, arena, table, sema);
                }
                if let Some(Resolution::Method(m)) = sema.get_resolution(expr_id)
                    && m.owner != current_class
                {
                    self.register_member(
                        site(expr_id),
                        m.owner,
                        PrivateAccessKey::Method {
                            name: m.name,
                            descriptor: m.descriptor,
                            is_static: m.is_static,
                            owner_is_interface: m.owner_is_interface,
                        },
                        table,
                    );
                }
            }
            ExprKind::NewClass(nc) => {
                if let Some(q) = nc.qualifier {
                    self.walk_expr(current_class, q, arena, table, sema);
                }
                for &a in arena.expr_list(nc.args) {
                    self.walk_expr(current_class, a, arena, table, sema);
                }
                let caller_for_ctor = if nc.anonymous_body.is_some() {
                    sema.anonymous_classes
                        .get(&expr_id)
                        .map_or(current_class, |s| Symbol::intern(s))
                } else {
                    current_class
                };
                if let Some(Resolution::Method(m)) = sema.get_resolution(expr_id)
                    && m.is_private
                    && m.owner != caller_for_ctor
                    && table
                        .get_class_sym(m.owner)
                        .is_some_and(|c| c.kind != ClassKind::Enum)
                {
                    let full_desc = full_ctor_descriptor(
                        m.owner,
                        m.descriptor.as_str(),
                        m.param_types.len(),
                        table,
                    );
                    self.register(
                        m.owner,
                        PrivateAccessKey::CtorBridge {
                            full_descriptor: Symbol::intern(&full_desc),
                        },
                        table,
                    );
                }
                if let Some(body) = &nc.anonymous_body {
                    let anon_sym = sema
                        .anonymous_classes
                        .get(&expr_id)
                        .map_or(current_class, |s| Symbol::intern(s));
                    self.walk_members(anon_sym, body, &[], arena, "", table, sema);
                }
            }
            ExprKind::MethodRef(mr) => {
                if let MethodRefReceiver::Expr(r) = &mr.receiver {
                    self.walk_expr(current_class, *r, arena, table, sema);
                }
                if let Some(mrt) = sema.method_ref_targets.get(&expr_id)
                    && mrt.owner != current_class.as_str()
                {
                    let owner_sym = Symbol::intern(&mrt.owner);
                    match mrt.kind {
                        MethodRefKind::Static => {
                            self.register_member(
                                site(expr_id),
                                owner_sym,
                                PrivateAccessKey::Method {
                                    name: Symbol::intern(&mrt.method_name),
                                    descriptor: Symbol::intern(&mrt.method_descriptor),
                                    is_static: true,
                                    owner_is_interface: mrt.owner_is_interface,
                                },
                                table,
                            );
                        }
                        MethodRefKind::BoundInstance | MethodRefKind::UnboundInstance => {
                            self.register_member(
                                site(expr_id),
                                owner_sym,
                                PrivateAccessKey::Method {
                                    name: Symbol::intern(&mrt.method_name),
                                    descriptor: Symbol::intern(&mrt.method_descriptor),
                                    is_static: false,
                                    owner_is_interface: mrt.owner_is_interface,
                                },
                                table,
                            );
                        }
                        MethodRefKind::Constructor if mrt.is_private => {
                            let descriptor = full_ctor_descriptor(
                                owner_sym,
                                &mrt.method_descriptor,
                                mrt.implementation_params.len(),
                                table,
                            );
                            self.register(
                                owner_sym,
                                PrivateAccessKey::CtorFactory {
                                    full_descriptor: Symbol::intern(&descriptor),
                                },
                                table,
                            );
                        }
                        MethodRefKind::Constructor
                        | MethodRefKind::Super
                        | MethodRefKind::ArrayConstructor(_) => {}
                    }
                }
            }
            ExprKind::Lambda(lam) => match &lam.body {
                LambdaBody::Expr(e) => self.walk_expr(current_class, *e, arena, table, sema),
                LambdaBody::Block(b) => self.walk_block(current_class, b, arena, table, sema),
            },
            ExprKind::Paren(inner) | ExprKind::Cast { expr: inner, .. } => {
                self.walk_expr(current_class, *inner, arena, table, sema);
            }
            ExprKind::InstanceOf(io) => {
                self.walk_expr(current_class, io.expr, arena, table, sema);
            }
            ExprKind::Binary { left, right, .. } => {
                self.walk_expr(current_class, *left, arena, table, sema);
                self.walk_expr(current_class, *right, arena, table, sema);
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => {
                self.walk_expr(current_class, *cond, arena, table, sema);
                self.walk_expr(current_class, *then_expr, arena, table, sema);
                self.walk_expr(current_class, *else_expr, arena, table, sema);
            }
            ExprKind::ArrayAccess { array, index } => {
                self.walk_expr(current_class, *array, arena, table, sema);
                self.walk_expr(current_class, *index, arena, table, sema);
            }
            ExprKind::NewArray(na) => {
                for d in na.dims.iter().flatten() {
                    self.walk_expr(current_class, *d, arena, table, sema);
                }
                if let Some(arr_init) = &na.initializer {
                    for &e in arena.expr_list(arr_init.elements) {
                        self.walk_expr(current_class, e, arena, table, sema);
                    }
                }
            }
            ExprKind::ArrayInit(arr_init) => {
                for &e in arena.expr_list(arr_init.elements) {
                    self.walk_expr(current_class, e, arena, table, sema);
                }
            }
            ExprKind::Switch(sw) => self.walk_switch(current_class, sw, arena, table, sema),
            ExprKind::Literal(_)
            | ExprKind::This(_)
            | ExprKind::Super(_)
            | ExprKind::ClassLiteral(_)
            | ExprKind::Error => {}
        }
    }
}

/// Compute the full JVM constructor bytecode descriptor including any enclosing `this$0` prefix.
#[must_use]
pub fn full_ctor_descriptor(
    owner: Symbol,
    descriptor: &str,
    source_param_count: usize,
    table: &SymbolTable,
) -> String {
    let outer_enc = table
        .get_class_sym(owner)
        .filter(|c| c.needs_outer_this())
        .and_then(|c| c.enclosing_class);
    if let Some(enc) = outer_enc
        && count_descriptor_params(descriptor) == source_param_count
    {
        let tail = descriptor.strip_prefix('(').unwrap_or(descriptor);
        format!("(L{enc};{tail}")
    } else {
        descriptor.to_string()
    }
}

/// Emit a single synthetic accessor method on its owning class.
///
/// # Errors
/// Returns an error if constant pool generation fails.
#[expect(
    clippy::too_many_lines,
    reason = "Emits field get/set, method, and constructor bridge synthetic accessors"
)]
pub fn emit_private_accessor(
    cp: &mut ConstantPoolBuilder,
    acc: &PlannedAccessor,
) -> Result<Method> {
    let mut flags = MethodAccessFlags::SYNTHETIC;
    let is_ctor_bridge = matches!(acc.key, PrivateAccessKey::CtorBridge { .. });
    if !is_ctor_bridge {
        flags |= MethodAccessFlags::STATIC;
        if acc.owner_is_interface {
            flags |= MethodAccessFlags::PUBLIC;
        }
    }

    let name_index = cp.utf8(&acc.accessor_name)?;
    let descriptor_index = cp.utf8(&acc.accessor_descriptor)?;
    let mut code = Vec::new();
    let max_stack: u16;
    let max_locals: u16;

    match &acc.key {
        PrivateAccessKey::FieldGet {
            name,
            descriptor,
            is_static,
        } => {
            let ty = Type::from_descriptor(descriptor);
            let fref = cp.field_ref(&acc.declaring_class, name, descriptor)?;
            if *is_static {
                code.push(Instruction::Getstatic(fref));
                max_locals = 0;
            } else {
                code.push(Instruction::Aload_0);
                code.push(Instruction::Getfield(fref));
                max_locals = 1;
            }
            emit_typed_return(&mut code, &ty);
            max_stack = ty.slot_size().max(1);
        }
        PrivateAccessKey::FieldSet {
            name,
            descriptor,
            is_static,
        } => {
            let ty = Type::from_descriptor(descriptor);
            let fref = cp.field_ref(&acc.declaring_class, name, descriptor)?;
            if *is_static {
                emit_typed_load(&mut code, &ty, 0);
                code.push(Instruction::Putstatic(fref));
                max_locals = ty.slot_size().max(1);
                max_stack = ty.slot_size().max(1);
            } else {
                code.push(Instruction::Aload_0);
                emit_typed_load(&mut code, &ty, 1);
                code.push(Instruction::Putfield(fref));
                max_locals = 1 + ty.slot_size().max(1);
                max_stack = 1 + ty.slot_size().max(1);
            }
            code.push(Instruction::Return);
        }
        PrivateAccessKey::Method {
            name,
            descriptor,
            is_static,
            owner_is_interface,
        } => {
            let (param_tys, ret_ty) = parse_descriptor_types(descriptor);
            let mut slot = if *is_static {
                0u16
            } else {
                code.push(Instruction::Aload_0);
                1u16
            };
            for pty in &param_tys {
                emit_typed_load(&mut code, pty, slot);
                slot += pty.slot_size().max(1);
            }
            let owner = if *is_static {
                acc.declaring_class
            } else {
                acc.owner
            };
            let mref = if *owner_is_interface {
                cp.interface_method_ref(&owner, name, descriptor)?
            } else {
                cp.method_ref(&owner, name, descriptor)?
            };
            if *is_static {
                code.push(Instruction::Invokestatic(mref));
            } else if acc.declaring_class != acc.owner {
                code.push(Instruction::Invokevirtual(mref));
            } else {
                code.push(Instruction::Invokespecial(mref));
            }
            emit_typed_return(&mut code, &ret_ty);
            max_locals = slot;
            max_stack = slot.max(ret_ty.slot_size());
        }
        PrivateAccessKey::CtorBridge { full_descriptor } => {
            let (param_tys, _) = parse_descriptor_types(full_descriptor);
            code.push(Instruction::Aload_0);
            let mut slot = 1u16;
            for pty in &param_tys {
                emit_typed_load(&mut code, pty, slot);
                slot += pty.slot_size().max(1);
            }
            let mref = cp.method_ref(&acc.owner, "<init>", full_descriptor)?;
            code.push(Instruction::Invokespecial(mref));
            code.push(Instruction::Return);
            // +1 slot for the trailing synthetic tag class parameter
            max_locals = slot + 1;
            max_stack = slot;
        }
        PrivateAccessKey::CtorFactory { full_descriptor } => {
            let (param_tys, _) = parse_descriptor_types(full_descriptor);
            let cls_idx = cp.class(&acc.owner)?;
            code.push(Instruction::New(cls_idx));
            code.push(Instruction::Dup);
            let mut slot = 0u16;
            for pty in &param_tys {
                emit_typed_load(&mut code, pty, slot);
                slot += pty.slot_size().max(1);
            }
            let mref = cp.method_ref(&acc.owner, "<init>", full_descriptor)?;
            code.push(Instruction::Invokespecial(mref));
            code.push(Instruction::Areturn);
            max_locals = slot;
            max_stack = 2 + slot;
        }
    }

    let code_name = cp.utf8("Code")?;
    let code_attr = Attribute::Code {
        name_index: code_name,
        max_stack,
        max_locals,
        code,
        exception_table: Vec::new(),
        attributes: Vec::new(),
    };
    Ok(Method {
        access_flags: flags,
        name_index,
        descriptor_index,
        attributes: vec![code_attr],
    })
}

/// Emit an empty synthetic tag class used to disambiguate private constructor bridge overloads.
///
/// # Errors
/// Returns an error if constant pool or class serialization fails.
pub fn emit_access_tag_class(
    internal_name: &str,
    file: &SourceFile,
    options: &CompilerOptions,
) -> Result<EmittedClass> {
    let mut cp = ConstantPoolBuilder::new();
    let this_class = cp.class(internal_name)?;
    let super_class = cp.class("java/lang/Object")?;
    let mut attributes = Vec::new();
    if options.debug_info.source {
        let name_index = cp.utf8("SourceFile")?;
        let source_file_index = cp.utf8(file.file_name())?;
        attributes.push(Attribute::SourceFile {
            name_index,
            source_file_index,
        });
    }
    let (constant_pool, _) = cp.into_parts();
    let class_file = ClassFile {
        version: options.target_version.class_file_version(),
        constant_pool,
        access_flags: ClassAccessFlags::SYNTHETIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes,
        code_source_url: None,
    };
    let mut bytes = Vec::with_capacity(256);
    class_file.to_bytes(&mut bytes)?;
    Ok(EmittedClass {
        binary_name: internal_name.replace('/', "."),
        internal_name: internal_name.to_string(),
        file_id: file.id,
        bytes,
    })
}

fn emit_typed_load(code: &mut Vec<Instruction>, ty: &Type, slot: u16) {
    let instr = match ty {
        Type::Primitive(
            PrimitiveKind::Boolean
            | PrimitiveKind::Byte
            | PrimitiveKind::Short
            | PrimitiveKind::Char
            | PrimitiveKind::Int,
        ) => match slot {
            0 => Instruction::Iload_0,
            1 => Instruction::Iload_1,
            2 => Instruction::Iload_2,
            3 => Instruction::Iload_3,
            n => u8::try_from(n).map_or(Instruction::Iload_w(n), Instruction::Iload),
        },
        Type::Primitive(PrimitiveKind::Long) => match slot {
            0 => Instruction::Lload_0,
            1 => Instruction::Lload_1,
            2 => Instruction::Lload_2,
            3 => Instruction::Lload_3,
            n => u8::try_from(n).map_or(Instruction::Lload_w(n), Instruction::Lload),
        },
        Type::Primitive(PrimitiveKind::Float) => match slot {
            0 => Instruction::Fload_0,
            1 => Instruction::Fload_1,
            2 => Instruction::Fload_2,
            3 => Instruction::Fload_3,
            n => u8::try_from(n).map_or(Instruction::Fload_w(n), Instruction::Fload),
        },
        Type::Primitive(PrimitiveKind::Double) => match slot {
            0 => Instruction::Dload_0,
            1 => Instruction::Dload_1,
            2 => Instruction::Dload_2,
            3 => Instruction::Dload_3,
            n => u8::try_from(n).map_or(Instruction::Dload_w(n), Instruction::Dload),
        },
        _ => match slot {
            0 => Instruction::Aload_0,
            1 => Instruction::Aload_1,
            2 => Instruction::Aload_2,
            3 => Instruction::Aload_3,
            n => u8::try_from(n).map_or(Instruction::Aload_w(n), Instruction::Aload),
        },
    };
    code.push(instr);
}

fn emit_typed_return(code: &mut Vec<Instruction>, ty: &Type) {
    let instr = match ty {
        Type::Void => Instruction::Return,
        Type::Primitive(
            PrimitiveKind::Boolean
            | PrimitiveKind::Byte
            | PrimitiveKind::Short
            | PrimitiveKind::Char
            | PrimitiveKind::Int,
        ) => Instruction::Ireturn,
        Type::Primitive(PrimitiveKind::Long) => Instruction::Lreturn,
        Type::Primitive(PrimitiveKind::Float) => Instruction::Freturn,
        Type::Primitive(PrimitiveKind::Double) => Instruction::Dreturn,
        _ => Instruction::Areturn,
    };
    code.push(instr);
}

fn count_descriptor_params(desc: &str) -> usize {
    parse_descriptor_types(desc).0.len()
}

pub(super) fn parse_descriptor_types(desc: &str) -> (Vec<Type>, Type) {
    let bytes = desc.as_bytes();
    let mut i = usize::from(bytes.first() == Some(&b'('));
    let mut params = Vec::new();
    while let Some(&b) = bytes.get(i) {
        if b == b')' {
            break;
        }
        let start = i;
        while bytes.get(i) == Some(&b'[') {
            i += 1;
        }
        if bytes.get(i) == Some(&b'L') {
            while let Some(&c) = bytes.get(i) {
                i += 1;
                if c == b';' {
                    break;
                }
            }
        } else if i < bytes.len() {
            i += 1;
        }
        if let Some(slice) = desc.get(start..i) {
            params.push(Type::from_descriptor(slice));
        }
    }
    if bytes.get(i) == Some(&b')') {
        i += 1;
    }
    let ret = desc
        .get(i..)
        .filter(|s| !s.is_empty())
        .map_or(Type::Void, Type::from_descriptor);
    (params, ret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_access_lookup_field_wrappers() {
        let plan = PrivateAccessTable::default();
        let owner = Symbol::intern("Outer");
        let name = Symbol::intern("x");
        let desc = Symbol::intern("I");
        assert!(
            plan.lookup_field_get("Outer$Inner", owner, name, desc, false)
                .is_none()
        );
        assert!(
            plan.lookup_field_set("Outer$Inner", owner, name, desc, true)
                .is_none()
        );
    }
}
