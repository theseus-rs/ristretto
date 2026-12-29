//! Compiler symbol table, import scopes, resolution side-tables, and `VerificationContext` bridge.

use crate::ast::{ExprId, ModifierFlags};
use crate::classpath::{BinaryClassInfo, BinaryConstValue, ClassPathIndex};
use crate::diagnostic::{Diagnostic, DiagnosticCode, Label};
use crate::intern::Symbol;
use crate::sema::const_eval::ConstValue;
use crate::span::{FileId, Span};
use crate::types::hierarchy::{TypeHierarchy, common_superclass, is_erased_subtype};
use crate::types::{ClassType, Type, TypeArena, TypeArg, TypeId, TypeVar, method_descriptor};
use ahash::{AHashMap, RandomState};
use dashmap::DashMap;
use ristretto_classfile::verifiers::context::{MemberAccess, VerificationContext};
use ristretto_classfile::verifiers::error::Result as VerifyResult;
use ristretto_classfile::{JavaStr, JavaString};
use smallvec::SmallVec;
use std::sync::Arc;

/// Dense identifier for a class stored in [`SymbolTable`]'s flat class arena.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ClassId(pub u32);

impl ClassId {
    /// Return the arena index.
    #[must_use]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Kind of Java type declaration.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ClassKind {
    /// Ordinary class (or JEP 512 implicit class).
    Class,
    /// Interface.
    Interface,
    /// Enum class.
    Enum,
    /// Annotation interface (`@interface`).
    Annotation,
    /// Record class (Java 16+).
    Record,
}

/// Resolved type parameter metadata.
#[derive(Clone, Debug)]
pub struct TypeParamSymbol {
    /// Interned name (`T`, `E`).
    pub name: Symbol,
    /// Upper bounds (defaults to `[java/lang/Object]`).
    pub bounds: Vec<Type>,
    /// Source span (synthetic for binary classes).
    pub span: Span,
}

impl TypeParamSymbol {
    /// Return the combined upper bound type (single type or `Type::Intersection`).
    #[must_use]
    pub fn upper_bound(&self) -> Type {
        match self.bounds.as_slice() {
            [] => Type::object(),
            [single] => single.clone(),
            many => Type::Intersection(Arc::from(many)),
        }
    }
}

/// Resolved field symbol (source or binary).
#[derive(Clone, Debug)]
pub struct FieldSymbol {
    /// Interned owning class internal name.
    pub owner: Symbol,
    /// Interned field name.
    pub name: Symbol,
    /// Resolved generic field type.
    pub ty: Type,
    /// JVM access flags.
    pub access_flags: u16,
    /// Optional compile-time constant value (`static final` primitive/String).
    pub const_value: Option<ConstValue>,
    /// Whether this field is deprecated.
    pub deprecated: bool,
    /// Whether this field has an explicit initializer in its declaration (always `true` for binary/synthetic fields).
    pub has_initializer: bool,
    /// Whether this field carries `@java.lang.annotation.Native` (triggers JNI `-h` header emission).
    pub has_native_annotation: bool,
    /// Source span (synthetic for binary fields).
    pub span: Span,
}

impl FieldSymbol {
    /// Return `true` if `ACC_STATIC` is set.
    #[must_use]
    pub const fn is_static(&self) -> bool {
        (self.access_flags & 0x0008) != 0
    }

    /// Return `true` if `ACC_FINAL` is set.
    #[must_use]
    pub const fn is_final(&self) -> bool {
        (self.access_flags & 0x0010) != 0
    }

    /// Return `true` if `ACC_PUBLIC` is set.
    #[must_use]
    pub const fn is_public(&self) -> bool {
        (self.access_flags & 0x0001) != 0
    }

    /// Return `true` if `ACC_PRIVATE` is set.
    #[must_use]
    pub const fn is_private(&self) -> bool {
        (self.access_flags & 0x0002) != 0
    }

    /// Return `true` if `ACC_PROTECTED` is set.
    #[must_use]
    pub const fn is_protected(&self) -> bool {
        (self.access_flags & 0x0004) != 0
    }
}

/// Resolved method or constructor symbol (source or binary).
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "MethodSymbol stores independent JVM/annotation metadata flags"
)]
pub struct MethodSymbol {
    /// Interned owning class internal name.
    pub owner: Symbol,
    /// Interned method name (`"<init>"` for constructors).
    pub name: Symbol,
    /// Generic method type parameters.
    pub type_params: Vec<TypeParamSymbol>,
    /// Formal parameter types.
    pub params: Vec<Type>,
    /// Formal parameter names (for LSP hover/signatures and `-parameters`).
    pub param_names: Vec<String>,
    /// Return type (`Type::Void` for `void` and `<init>`).
    pub return_type: Type,
    /// Declared checked `throws` types.
    pub throws: Vec<Type>,
    /// JVM method access flags (`ACC_VARARGS = 0x0080`, `ACC_BRIDGE = 0x0040`, etc.).
    pub access_flags: u16,
    /// Interned erased JVM descriptor (cached for fast lookup & emission).
    pub descriptor: Symbol,
    /// Whether this is an annotation element with a `default` value.
    pub has_default_value: bool,
    /// Source span of the resolved `java.lang.Override` annotation, if present.
    pub override_span: Option<Span>,
    /// Whether this method is deprecated.
    pub deprecated: bool,
    /// Whether this method carries `@java.lang.SafeVarargs`.
    pub safe_varargs: bool,
    /// Whether this method carries `@java.lang.invoke.MethodHandle.PolymorphicSignature`.
    pub is_polymorphic_signature: bool,
    /// Source span (synthetic for binary methods).
    pub span: Span,
}

impl MethodSymbol {
    /// Return `true` if `ACC_STATIC` is set.
    #[must_use]
    pub const fn is_static(&self) -> bool {
        (self.access_flags & 0x0008) != 0
    }

    /// Return `true` if `ACC_ABSTRACT` is set.
    #[must_use]
    pub const fn is_abstract(&self) -> bool {
        (self.access_flags & 0x0400) != 0
    }

    /// Return `true` if `ACC_FINAL` is set.
    #[must_use]
    pub const fn is_final(&self) -> bool {
        (self.access_flags & 0x0010) != 0
    }

    /// Return `true` if `ACC_VARARGS` is set.
    #[must_use]
    pub const fn is_varargs(&self) -> bool {
        (self.access_flags & 0x0080) != 0
    }

    /// Return `true` if `ACC_PUBLIC` is set.
    #[must_use]
    pub const fn is_public(&self) -> bool {
        (self.access_flags & 0x0001) != 0
    }

    /// Return `true` if `ACC_PRIVATE` is set.
    #[must_use]
    pub const fn is_private(&self) -> bool {
        (self.access_flags & 0x0002) != 0
    }

    /// Return `true` if `ACC_PROTECTED` is set.
    #[must_use]
    pub const fn is_protected(&self) -> bool {
        (self.access_flags & 0x0004) != 0
    }

    /// Return `true` if `ACC_BRIDGE` or `ACC_SYNTHETIC` is set.
    #[must_use]
    pub const fn is_bridge_or_synthetic(&self) -> bool {
        (self.access_flags & 0x1040) != 0
    }

    /// Return `true` if this method is a constructor (`<init>`).
    #[must_use]
    pub const fn is_constructor(&self) -> bool {
        self.name.0 == Symbol::INIT.0
    }

    /// Lightweight clone for overload resolution candidates that skips unused `params`,
    /// `param_names`, and `throws` vectors (callers inspect `CandidateMethod::subst_params`).
    #[must_use]
    pub fn clone_for_candidate(&self) -> Self {
        Self {
            owner: self.owner,
            name: self.name,
            type_params: self.type_params.clone(),
            params: Vec::new(),
            param_names: Vec::new(),
            return_type: self.return_type.clone(),
            throws: Vec::new(),
            access_flags: self.access_flags,
            descriptor: self.descriptor,
            override_span: self.override_span,
            has_default_value: self.has_default_value,
            deprecated: self.deprecated,
            safe_varargs: self.safe_varargs,
            is_polymorphic_signature: self.is_polymorphic_signature,
            span: self.span,
        }
    }
}

/// Record component symbol.
#[derive(Clone, Debug)]
pub struct RecordCompSymbol {
    /// Declaration annotations on this source component.
    pub annotations: Vec<crate::ast::Annotation>,
    /// Component name.
    pub name: String,
    /// Component type.
    pub ty: Type,
    /// Source span.
    pub span: Span,
}

/// Complete resolved class/interface/enum/record/annotation symbol (source or binary).
#[derive(Clone, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "ClassSymbol stores independent JVM/source metadata flags"
)]
pub struct ClassSymbol {
    /// Interned JVM internal name (e.g. `"com/example/Outer$Inner"`).
    pub internal_name: Symbol,
    /// Interned simple source name (e.g. `"Inner"`).
    pub simple_name: Symbol,
    /// Interned slash-separated package name (e.g. `"com/example"`, `""` for unnamed package).
    pub package: Symbol,
    /// Interned enclosing class internal name for nested/local/anonymous classes.
    pub enclosing_class: Option<Symbol>,
    /// Internal name of the top-level declaration that owns this nest.
    pub nest_host: Symbol,
    /// Class kind.
    pub kind: ClassKind,
    /// JVM class access flags (`ACC_PUBLIC`, `ACC_FINAL`, `ACC_SUPER`, `ACC_INTERFACE`, `ACC_ABSTRACT`, `ACC_ENUM`, `ACC_ANNOTATION`).
    pub access_flags: u16,
    /// Declared source modifiers (preserves `PROTECTED`, `PRIVATE`, `STATIC`, `SEALED`, `NON_SEALED` for nested/sealed checks).
    pub source_modifiers: ModifierFlags,
    /// Whether this class is declared in source (vs loaded from classpath/JDK).
    pub is_source: bool,
    /// Source file containing this declaration (if `is_source`).
    pub file_id: FileId,
    /// Declaration span (for LSP go-to-definition / hover).
    pub span: Span,
    /// Name identifier span.
    pub name_span: Span,
    /// Generic type parameters.
    pub type_params: Vec<TypeParamSymbol>,
    /// Direct superclass generic type (`None` for `java/lang/Object`).
    pub super_class: Option<Type>,
    /// Direct superinterfaces (generic types).
    pub interfaces: Vec<Type>,
    /// Permitted direct subtypes (`sealed` classes, internal names).
    pub permitted_subclasses: Vec<String>,
    /// Declared fields.
    pub fields: Vec<FieldSymbol>,
    /// Declared methods and constructors.
    pub methods: Vec<MethodSymbol>,
    /// Record components (for `ClassKind::Record`).
    pub record_components: Vec<RecordCompSymbol>,
    /// Nested member classes (`simple_name -> internal_name`).
    pub nested_classes: AHashMap<Symbol, Symbol>,
    /// Enum constant names (in declaration order, for `ClassKind::Enum`).
    pub enum_constants: Vec<String>,
    /// `true` if this `enum` has at least one constant without a class body (so abstract methods cannot be deferred solely to constant bodies).
    pub enum_has_bodyless_constant: bool,
    /// Whether this class is a JEP 512 compact source file implicit class.
    pub is_compact_source: bool,
    /// Whether this anonymous/local class was declared inside a static context (no enclosing `this$0`).
    pub is_in_static_context: bool,
    /// Whether this is an anonymous class instantiated with diamond `<>` (type arguments inferred in Phase 4).
    pub is_diamond_anon: bool,
    /// Whether `@Deprecated` is present.
    pub deprecated: bool,
    /// Whether `@FunctionalInterface` is present.
    pub has_functional_interface_annotation: bool,
    /// Whether `@java.lang.annotation.Documented` is present.
    pub documented: bool,
    /// Whether `@java.lang.annotation.Inherited` is present.
    pub inherited: bool,
    /// Retention policy (`"SOURCE"`, `"CLASS"`, `"RUNTIME"`) if this is an `@interface` with `@Retention`.
    pub retention: Option<String>,
    /// Binary name of the container declared by @Repeatable.
    pub repeatable_container: Option<String>,
    /// Declaration targets specified by @Target, or unrestricted if absent.
    pub annotation_targets: Option<Vec<String>>,
    /// Owning module name, if known.
    pub module_name: Option<String>,
    /// Name-indexed lookup table into [`Self::methods`] (populated for classes with `> 6` methods).
    pub method_index: AHashMap<Symbol, SmallVec<u32, 2>>,
    /// Name-indexed lookup table into [`Self::fields`] (populated for classes with `> 6` fields).
    pub field_index: AHashMap<Symbol, u32>,
    /// Whether [`Self::method_index`] and [`Self::field_index`] are up to date.
    pub members_indexed: bool,
}

/// Minimum member count before allocating a per-class hash index (smaller classes use cache-hot linear scan).
const MEMBER_INDEX_THRESHOLD: usize = 6;

impl ClassSymbol {
    pub(crate) fn set_diamond_super(&mut self, inferred: Type) {
        if self.interfaces.is_empty() {
            self.super_class = Some(inferred);
        } else {
            self.interfaces = vec![inferred];
        }
    }

    /// Build `O(1)` name-indexed field and method lookup tables for large classes.
    pub fn rebuild_member_indices(&mut self) {
        self.members_indexed = true;
        if self.methods.len() > MEMBER_INDEX_THRESHOLD {
            let mut idx_map: AHashMap<Symbol, SmallVec<u32, 2>> =
                AHashMap::with_capacity(self.methods.len());
            for (i, m) in self.methods.iter().enumerate() {
                if let Ok(idx) = u32::try_from(i) {
                    idx_map.entry(m.name).or_default().push(idx);
                }
            }
            self.method_index = idx_map;
        } else {
            self.method_index.clear();
        }
        if self.fields.len() > MEMBER_INDEX_THRESHOLD {
            let mut idx_map: AHashMap<Symbol, u32> = AHashMap::with_capacity(self.fields.len());
            for (i, f) in self.fields.iter().enumerate() {
                if let Ok(idx) = u32::try_from(i) {
                    idx_map.entry(f.name).or_insert(idx);
                }
            }
            self.field_index = idx_map;
        } else {
            self.field_index.clear();
        }
    }

    /// Look up a declared field by interned [`Symbol`] (`O(1)` via [`Self::field_index`] when indexed).
    #[inline]
    #[must_use]
    pub fn find_field(&self, name: Symbol) -> Option<&FieldSymbol> {
        if self.members_indexed && self.fields.len() > MEMBER_INDEX_THRESHOLD {
            let &idx = self.field_index.get(&name)?;
            self.fields.get(idx as usize)
        } else {
            self.fields.iter().find(|f| f.name == name)
        }
    }

    /// Return the indexed slice of method indices for `name` if this class has a method hash index.
    ///
    /// Returns `Some(&[])` when indexed and no method with `name` exists (enabling `O(1)` miss skipping),
    /// or `None` for small/unindexed classes where linear scanning [`Self::methods`] is faster.
    #[inline]
    #[must_use]
    pub fn method_indices_by_name(&self, name: Symbol) -> Option<&[u32]> {
        (self.members_indexed && self.methods.len() > MEMBER_INDEX_THRESHOLD).then(|| {
            self.method_index
                .get(&name)
                .map_or(&[][..], SmallVec::as_slice)
        })
    }
    /// Return `true` if `kind` is `Interface` or `Annotation`.
    #[must_use]
    pub const fn is_interface(&self) -> bool {
        matches!(self.kind, ClassKind::Interface | ClassKind::Annotation)
    }

    /// Return `true` if `ACC_PUBLIC` is set.
    #[must_use]
    pub const fn is_public(&self) -> bool {
        (self.access_flags & 0x0001) != 0
    }

    /// Return `true` if `ACC_FINAL` is set.
    #[must_use]
    pub const fn is_final(&self) -> bool {
        (self.access_flags & 0x0010) != 0
    }

    /// Return `true` if `ACC_ABSTRACT` is set.
    #[must_use]
    pub const fn is_abstract(&self) -> bool {
        (self.access_flags & 0x0400) != 0
    }

    /// Return `true` if this is a non-static inner class (captures enclosing `this$0`).
    #[must_use]
    pub const fn is_inner_class(&self) -> bool {
        self.enclosing_class.is_some()
            && !self.is_interface()
            && !matches!(self.kind, ClassKind::Enum | ClassKind::Record)
            && !self.source_modifiers.contains(ModifierFlags::STATIC)
            && !self.is_in_static_context
    }

    /// Return `true` if this class has an enclosing instance (`this$0`) passed to its constructors
    /// (JLS §8.1.3: non-static member class or anonymous/local class in an instance context,
    /// excluding enum constant anonymous bodies).
    #[must_use]
    pub fn needs_outer_this(&self) -> bool {
        // Enum constant bodies are already entered in a static context. Ordinary
        // anonymous subclasses can extend their enclosing class in an instance context.
        self.is_inner_class()
    }

    /// Return the top-level nest host internal name for this class.
    #[must_use]
    pub fn nest_host_name(&self) -> &'static str {
        self.nest_host.as_str()
    }

    /// Convert a parsed [`BinaryClassInfo`] from the classpath/JDK into a [`ClassSymbol`].
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Converts all binary classfile sections (generics, fields, methods, records, annotations) in one pass"
    )]
    pub fn from_binary(info: &BinaryClassInfo) -> Self {
        let internal_sym = Symbol::intern(&info.internal_name);
        let package = Symbol::intern(info.internal_name.rsplit_once('/').map_or("", |(p, _)| p));
        let simple_name = Symbol::intern(
            info.inner_classes
                .iter()
                .find(|ic| ic.inner_class == info.internal_name)
                .and_then(|ic| ic.simple_name.as_deref())
                .unwrap_or_else(|| {
                    info.internal_name
                        .rsplit('/')
                        .next()
                        .unwrap_or(&info.internal_name)
                }),
        );
        let enclosing_class = info
            .inner_classes
            .iter()
            .find(|ic| ic.inner_class == info.internal_name)
            .and_then(|ic| ic.outer_class.as_deref())
            .map(Symbol::intern);
        // Pre-Java 11 class files have no NestHost. Their InnerClasses
        // entries link nested declarations to their real lexical owners.
        let nest_host = info.nest_host.as_deref().map_or_else(
            || {
                let mut host = info.internal_name.as_str();
                for _ in 0..info.inner_classes.len() {
                    let Some(outer) = info
                        .inner_classes
                        .iter()
                        .find(|ic| ic.inner_class == host)
                        .and_then(|ic| ic.outer_class.as_deref())
                    else {
                        break;
                    };
                    host = outer;
                }
                Symbol::intern(host)
            },
            Symbol::intern,
        );
        let declared_inner_flags = info
            .inner_classes
            .iter()
            .find(|ic| ic.inner_class == info.internal_name)
            .map_or(info.access_flags, |ic| ic.access_flags);

        let kind = if info.is_annotation() {
            ClassKind::Annotation
        } else if info.is_interface() {
            ClassKind::Interface
        } else if info.is_enum() {
            ClassKind::Enum
        } else if info.is_record() {
            ClassKind::Record
        } else {
            ClassKind::Class
        };

        let mut tv_bounds: AHashMap<Symbol, Type> = AHashMap::new();
        let mut type_params = Vec::new();
        let mut super_class = info.super_name.as_deref().map(Type::class);
        let mut interfaces: Vec<Type> = info.interfaces.iter().map(Type::class).collect();

        if let Some(sig_str) = info.signature.as_ref()
            && let Some((tps, bounds_map, sig_super, sig_ifaces)) =
                Type::parse_class_sig_direct(sig_str, info.super_name.is_some())
        {
            type_params = tps;
            tv_bounds = bounds_map;
            if info.super_name.is_some() {
                super_class = sig_super;
            }
            if !sig_ifaces.is_empty() {
                interfaces = sig_ifaces;
            }
        }

        let mut fields = Vec::with_capacity(info.fields.len());
        let mut enum_constants = Vec::new();
        for f in &info.fields {
            let ty = Type::binary_field_type(&f.descriptor, f.signature.as_deref(), &tv_bounds);
            let const_value = f.constant_value.as_ref().map(|cv| match cv {
                BinaryConstValue::Int(v) => match ty {
                    Type::Primitive(crate::ast::PrimitiveKind::Boolean) => {
                        ConstValue::Bool(*v != 0)
                    }
                    Type::Primitive(crate::ast::PrimitiveKind::Byte) =>
                    {
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "JVM ConstantValue stores byte as int"
                        )]
                        ConstValue::Byte(*v as i8)
                    }
                    Type::Primitive(crate::ast::PrimitiveKind::Short) =>
                    {
                        #[expect(
                            clippy::cast_possible_truncation,
                            reason = "JVM ConstantValue stores short as int"
                        )]
                        ConstValue::Short(*v as i16)
                    }
                    Type::Primitive(crate::ast::PrimitiveKind::Char) =>
                    {
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "JVM ConstantValue stores char as int"
                        )]
                        ConstValue::Char(*v as u16)
                    }
                    _ => ConstValue::Int(*v),
                },
                BinaryConstValue::Long(v) => ConstValue::Long(*v),
                BinaryConstValue::Float(v) => ConstValue::Float(*v),
                BinaryConstValue::Double(v) => ConstValue::Double(*v),
                BinaryConstValue::String(s) => ConstValue::String(s.clone()),
            });
            if (f.access_flags & 0x4000) != 0 {
                enum_constants.push(f.name.clone());
            }
            fields.push(FieldSymbol {
                owner: internal_sym,
                name: Symbol::intern(&f.name),
                ty,
                access_flags: f.access_flags,
                const_value,
                deprecated: f.deprecated
                    || f.annotations
                        .iter()
                        .any(|a| a.type_name == "java/lang/Deprecated"),
                has_initializer: true,
                has_native_annotation: f
                    .annotations
                    .iter()
                    .any(|a| a.type_name == "java/lang/annotation/Native"),
                span: Span::SYNTHETIC,
            });
        }

        let binary_needs_outer_this = enclosing_class.is_some()
            && (declared_inner_flags & 0x0008) == 0
            && kind == ClassKind::Class;
        let mut methods = Vec::with_capacity(info.methods.len());
        for m in &info.methods {
            if m.name == "<clinit>" {
                continue;
            }
            let (m_type_params, params, return_type, throws) = if let Some(sig_str) =
                m.signature.as_ref()
                && let Some((tps, ps, rt, th)) = Type::parse_method_sig_direct(
                    sig_str,
                    &m.descriptor,
                    m.name == "<init>" && binary_needs_outer_this,
                    &tv_bounds,
                ) {
                let throws = if th.is_empty() {
                    m.exceptions.iter().map(Type::class).collect()
                } else {
                    th
                };
                (tps, ps, rt, throws)
            } else if let Some((mut ps, rt)) = Type::parse_method_descriptor_direct(&m.descriptor) {
                if m.name == "<init>"
                    && binary_needs_outer_this
                    && ps.first().is_some_and(|p| {
                        matches!(p, Type::Class(ct) if Some(ct.internal_name) == enclosing_class)
                    })
                {
                    ps.remove(0);
                }
                let th = m.exceptions.iter().map(Type::class).collect();
                (Vec::new(), ps, rt, th)
            } else {
                (Vec::new(), Vec::new(), Type::Void, Vec::new())
            };

            methods.push(MethodSymbol {
                owner: internal_sym,
                name: Symbol::intern(&m.name),
                type_params: m_type_params,
                params,
                param_names: m.param_names.clone(),
                return_type,
                throws,
                access_flags: m.access_flags,
                descriptor: Symbol::intern(&m.descriptor),
                override_span: None,
                has_default_value: m.has_default_value,
                deprecated: m.deprecated
                    || m.annotations
                        .iter()
                        .any(|a| a.type_name == "java/lang/Deprecated"),
                safe_varargs: m
                    .annotations
                    .iter()
                    .any(|a| a.type_name == "java/lang/SafeVarargs"),
                is_polymorphic_signature: m
                    .annotations
                    .iter()
                    .any(|a| a.type_name == "java/lang/invoke/MethodHandle$PolymorphicSignature")
                    || crate::classpath::class_reader::is_jvms_polymorphic_signature(
                        &info.internal_name,
                        m.access_flags,
                        &m.descriptor,
                    ),
                span: Span::SYNTHETIC,
            });
        }

        let mut nested_classes = AHashMap::new();
        for ic in &info.inner_classes {
            if ic.outer_class.as_deref() == Some(&info.internal_name)
                && let Some(sn) = ic.simple_name.as_ref()
            {
                nested_classes.insert(Symbol::intern(sn), Symbol::intern(&ic.inner_class));
            }
        }

        let record_components = info
            .record_components
            .iter()
            .map(|rc| {
                let ty =
                    Type::binary_field_type(&rc.descriptor, rc.signature.as_deref(), &tv_bounds);
                RecordCompSymbol {
                    annotations: Vec::new(),
                    name: rc.name.clone(),
                    ty,
                    span: Span::SYNTHETIC,
                }
            })
            .collect();

        let mut source_modifiers = ModifierFlags::EMPTY;
        if (declared_inner_flags & 0x0001) != 0 {
            source_modifiers.insert(ModifierFlags::PUBLIC);
        }
        if (declared_inner_flags & 0x0002) != 0 {
            source_modifiers.insert(ModifierFlags::PRIVATE);
        }
        if (declared_inner_flags & 0x0004) != 0 {
            source_modifiers.insert(ModifierFlags::PROTECTED);
        }
        if (declared_inner_flags & 0x0008) != 0 {
            source_modifiers.insert(ModifierFlags::STATIC);
        }
        if (declared_inner_flags & 0x0010) != 0 {
            source_modifiers.insert(ModifierFlags::FINAL);
        }
        if (declared_inner_flags & 0x0400) != 0 {
            source_modifiers.insert(ModifierFlags::ABSTRACT);
        }
        if !info.permitted_subclasses.is_empty() {
            source_modifiers.insert(ModifierFlags::SEALED);
        }

        let mut cls =
            Self {
                internal_name: internal_sym,
                simple_name,
                package,
                enclosing_class,
                nest_host,
                kind,
                access_flags: info.access_flags,
                source_modifiers,
                is_source: false,
                file_id: FileId::SYNTHETIC,
                span: Span::SYNTHETIC,
                name_span: Span::SYNTHETIC,
                type_params,
                super_class,
                interfaces,
                permitted_subclasses: info.permitted_subclasses.clone(),
                fields,
                methods,
                record_components,
                nested_classes,
                enum_constants,
                enum_has_bodyless_constant: false,
                is_compact_source: false,
                is_in_static_context: (declared_inner_flags & 0x0008) != 0,
                is_diamond_anon: false,
                deprecated: info.deprecated
                    || info
                        .annotations
                        .iter()
                        .any(|a| a.type_name == "java/lang/Deprecated"),
                has_functional_interface_annotation: info
                    .annotations
                    .iter()
                    .any(|a| a.type_name == "java/lang/FunctionalInterface"),
                documented: info
                    .annotations
                    .iter()
                    .any(|a| a.type_name == "java/lang/annotation/Documented"),
                inherited: info
                    .annotations
                    .iter()
                    .any(|a| a.type_name == "java/lang/annotation/Inherited"),
                repeatable_container: info.annotations.iter().find_map(|a| {
                    if a.type_name == "java/lang/annotation/Repeatable"
                        && let Some(crate::classpath::class_reader::BinaryAnnotationValue::Class(
                            desc,
                        )) = a.values.get("value")
                    {
                        return Some(Type::from_descriptor(desc).internal_name());
                    }
                    None
                }),
                annotation_targets: info.annotations.iter().find_map(|a| {
                    use crate::classpath::class_reader::BinaryAnnotationValue;
                    if a.type_name == "java/lang/annotation/Target"
                        && let Some(BinaryAnnotationValue::Array(values)) = a.values.get("value")
                    {
                        return Some(
                            values
                                .iter()
                                .filter_map(|v| {
                                    if let BinaryAnnotationValue::Enum(_, name) = v {
                                        Some(name.clone())
                                    } else {
                                        None
                                    }
                                })
                                .collect(),
                        );
                    }
                    None
                }),
                retention: info.annotations.iter().find_map(|a| {
                    if a.type_name == "java/lang/annotation/Retention"
                        && let Some(crate::classpath::class_reader::BinaryAnnotationValue::Enum(
                            _,
                            val,
                        )) = a.values.get("value")
                    {
                        return Some(val.clone());
                    }
                    None
                }),
                module_name: info.module_name.clone(),
                method_index: AHashMap::new(),
                field_index: AHashMap::new(),
                members_indexed: false,
            };
        cls.rebuild_member_indices();
        cls
    }
}

/// Per-file resolved import scope.
#[derive(Clone, Debug, Default)]
pub struct ImportScope {
    /// Package internal name (`""` for unnamed package).
    pub package: String,
    /// Explicit single-type imports: `simple_name -> internal_name`.
    pub single_types: AHashMap<String, String>,
    /// On-demand package prefixes (`"java/util"`, `"java/lang"`).
    pub on_demand_packages: Vec<String>,
    /// Module-imported package prefixes (`import module M;` and JEP 512 implicit `java.base`),
    /// searched at lower precedence than explicit on-demand and `java.lang.*` (JLS §6.5.5.1 / JEP 511).
    pub module_on_demand_packages: Vec<String>,
    /// On-demand enclosing classes (`import pkg.Outer.*;` -> `"pkg/Outer"`).
    pub on_demand_classes: Vec<String>,
    /// Explicit single static imports: `member_name -> (owner_internal, member_name)`.
    pub single_statics: AHashMap<String, Vec<(String, String)>>,
    /// Static on-demand imports: list of owner internal names (`import static java.lang.Math.*;`).
    pub static_on_demand: Vec<String>,
    /// Whether this compilation unit is a JEP 512 compact source file (implicitly imports `module java.base`).
    pub is_compact_source: bool,
    /// Byte offset and whether a leading newline is required when inserting a new `import` statement.
    pub import_insert_pos: (u32, bool),
    /// Simple names from single-type imports known to be unresolvable (reported at the `import`
    /// declaration) so downstream references to the same simple name do not cascade `cannot find symbol`.
    pub poisoned_imports: ahash::AHashSet<String>,
}

/// Detailed reason a class is not accessible across JPMS module boundaries.
#[derive(Clone, Debug)]
pub(crate) enum ModuleAccessError {
    /// Named module cannot access a type in the unnamed module.
    UnnamedModule { requester: String },
    /// Requester module does not read the owner module.
    ModuleNotRead {
        requester: String,
        owner_module: String,
        package: String,
        requester_module_span: Option<Span>,
        requester_insert_offset: Option<u32>,
    },
    /// Owner module does not export the package to the requester.
    PackageNotExported {
        requester: Option<String>,
        owner_module: String,
        package: String,
        owner_module_span: Option<Span>,
        owner_insert_offset: Option<u32>,
    },
}

/// Source-declared JPMS module metadata collected in Phase 1.
#[derive(Clone, Debug)]
pub struct SourceModuleInfo {
    /// Module name (dot-separated, e.g. `"com.example.demo"`).
    pub name: String,
    /// File ID of the `module-info.java`.
    pub file_id: FileId,
    /// Span of the module name.
    pub span: Span,
    /// Byte offset immediately before the closing `}` of the `module { ... }` block, for inserting
    /// `requires`/`exports` directives via quick-fix suggestions.
    pub body_close_offset: Option<u32>,
    /// Direct `requires` targets declared by this module.
    pub requires: Vec<String>,
    /// Dependencies re-exported to modules reading this module.
    pub transitive: Vec<String>,
    /// Exported packages with an empty or qualified list of recipients.
    pub exports: AHashMap<String, Vec<String>>,
    /// Packages containing source declarations or additional source-path entries.
    pub packages: ahash::AHashSet<String>,
}

/// Resolved method or constructor invocation payload (shared via `Arc` inside [`Resolution::Method`]
/// so [`Resolution`] stays compact at 64 bytes and codegen clones without copying `param_types`).
#[derive(Clone, Debug)]
pub struct MethodResolution {
    /// Interned target owner internal name.
    pub owner: Symbol,
    /// Interned method name (`"<init>"` for constructor).
    pub name: Symbol,
    /// Interned erased JVM descriptor.
    pub descriptor: Symbol,
    /// Whether `owner` is an interface (`invokeinterface` / interface `invokestatic`).
    pub owner_is_interface: bool,
    /// Whether the method is `static`.
    pub is_static: bool,
    /// Whether the method is `private`.
    pub is_private: bool,
    /// Whether the call is varargs and needs array packing at `varargs_index`.
    pub varargs_elem_type: Option<Type>,
    /// Substituted parameter types (for boxing/widening during codegen).
    pub param_types: Vec<Type>,
    /// Substituted return type.
    pub return_type: Type,
    /// Erased JVM return type (if different from substituted return type, codegen emits `checkcast`!).
    pub erased_return_type: Type,
    /// Declaration span.
    pub decl_span: Span,
}

/// Resolved target of an identifier, field access, method call, or constructor call.
#[derive(Clone, Debug)]
pub enum Resolution {
    /// Local variable or parameter (`name`, `ty`, `decl_span`).
    Local {
        /// Interned local variable name.
        name: Symbol,
        /// Variable type.
        ty: Type,
        /// Declaration span (for LSP go-to-definition / references).
        decl_span: Span,
    },
    /// Interned reference to a class/interface type (e.g. `System` in `System.out`).
    Type(Symbol),
    /// Interned reference to a package prefix (e.g. `java/util`).
    Package(Symbol),
    /// Field access (`owner_internal`, `name`, `is_static`, `field_type`, `erased_descriptor`).
    Field {
        /// Interned declaring or qualifying class internal name.
        owner: Symbol,
        /// Interned field name.
        name: Symbol,
        /// Whether the field is `static`.
        is_static: bool,
        /// Resolved field type (substituted for receiver's type args).
        ty: Type,
        /// Interned erased JVM descriptor of the field in `owner`.
        descriptor: Symbol,
        /// Declaration span.
        decl_span: Span,
    },
    /// Array `.length` pseudo-field.
    ArrayLength,
    /// Method or constructor invocation.
    Method(Arc<MethodResolution>),
}

/// Resolved functional interface SAM target for a lambda or method reference.
#[derive(Clone, Debug)]
pub struct FunctionalTarget {
    /// Functional interface internal name (e.g. `"java/util/function/Function"`).
    pub interface_name: String,
    /// SAM method name (e.g. `"apply"`).
    pub sam_name: String,
    /// Erased SAM method descriptor (e.g. `"(Ljava/lang/Object;)Ljava/lang/Object;"`).
    pub sam_erased_descriptor: String,
    /// Additional JVM signatures inherited from unrelated superinterfaces.
    pub bridge_descriptors: Vec<Symbol>,
    /// Instantiated SAM parameter types (e.g. `[String]`).
    pub sam_param_types: Vec<Type>,
    /// Instantiated SAM return type (e.g. `Integer`).
    pub sam_return_type: Type,
    /// Instantiated SAM method descriptor (`(Ljava/lang/String;)Ljava/lang/Integer;`).
    pub instantiated_descriptor: String,
    /// Instantiated SAM `throws` types (for checked exception checking of lambdas & method refs).
    pub sam_throws: Vec<Type>,
    /// `true` if the SAM method itself declares type parameters (lambdas cannot target generic SAMs per JLS §15.27.3).
    pub sam_is_generic: bool,
}

struct AbstractSam {
    method: MethodSymbol,
    params: Vec<Type>,
    result: Type,
    throws: Vec<Type>,
    bridges: Vec<Symbol>,
}

impl AbstractSam {
    fn merge(
        &mut self,
        table: &SymbolTable,
        method: &MethodSymbol,
        params: Vec<Type>,
        result: Type,
        throws: Vec<Type>,
    ) {
        if self.method.owner != method.owner
            && is_erased_subtype(table, self.method.owner, method.owner)
        {
            if method.descriptor != self.method.descriptor
                && !self.bridges.contains(&method.descriptor)
            {
                self.bridges.push(method.descriptor);
            }
            return;
        }
        // JLS 9.9. Intersect the throws clauses of unrelated declarations and
        // select the most specific compatible return type independently of order.
        let overrides = self.method.owner != method.owner
            && is_erased_subtype(table, method.owner, self.method.owner);
        self.throws = if overrides {
            throws
        } else {
            intersect_throws(table, &self.throws, &throws)
        };
        let mut extra = method.descriptor;
        if overrides
            || (result != self.result
                && crate::types::hierarchy::is_subtype(table, &result, &self.result))
        {
            extra = self.method.descriptor;
            self.method = method.clone();
            self.params = params;
            self.result = result;
            self.bridges.retain(|d| *d != method.descriptor);
        }
        if extra != self.method.descriptor && !self.bridges.contains(&extra) {
            self.bridges.push(extra);
        }
    }
}

/// Kind of method reference dispatch for `LambdaMetafactory`.
#[derive(Clone, Debug)]
pub enum MethodRefKind {
    /// `Class::staticMethod` -> `REF_invokeStatic`
    Static,
    /// `expr::instanceMethod` -> `REF_invokeVirtual` or `REF_invokeInterface` (captures receiver)
    BoundInstance,
    /// `Class::instanceMethod` -> first SAM arg becomes receiver
    UnboundInstance,
    /// `super::method` -> `REF_invokeSpecial` (captures `this`)
    Super,
    /// `Class::new` -> `REF_newInvokeSpecial`
    Constructor,
    /// `T[]::new` -> synthetic factory method calling `newarray`/`anewarray`
    ArrayConstructor(Type),
}

/// Resolved target of a method/constructor reference expression.
#[derive(Clone, Debug)]
pub struct MethodRefTarget {
    /// Referenced return type used for inference before SAM adaptation.
    pub implementation_return: Type,
    /// Parameters after method type inference and before variable-arity expansion.
    pub implementation_params: Vec<Type>,
    /// The selected overload requires packing trailing SAM arguments into an array.
    pub variable_arity: bool,
    /// Target functional interface SAM info.
    pub functional: FunctionalTarget,
    /// Dispatch kind.
    pub kind: MethodRefKind,
    /// Target class internal name.
    pub owner: String,
    /// Target method name (`"<init>"` for constructor).
    pub method_name: String,
    /// Target JVM method descriptor.
    pub method_descriptor: String,
    /// Whether `owner` is an interface.
    pub owner_is_interface: bool,
    /// Whether target method is `private`.
    pub is_private: bool,
    /// Substituted `throws` types of the referenced method/constructor.
    pub target_throws: Vec<Type>,
}

/// Synthetic bridge method required for covariant / generic override compatibility.
#[derive(Clone, Debug)]
pub struct BridgeMethod {
    /// Method name.
    pub name: String,
    /// Supertype erased descriptor (the bridge method's own descriptor).
    pub bridge_descriptor: String,
    /// Target concrete method descriptor on this class.
    pub target_descriptor: String,
    /// Bridge parameter types (erased).
    pub bridge_params: Vec<Type>,
    /// Target parameter types (erased; codegen emits `checkcast` when narrower).
    pub target_params: Vec<Type>,
    /// Target return type.
    pub target_return: Type,
    /// Whether this bridge belongs to an interface.
    pub is_interface: bool,
    /// Preserved visibility & `ACC_VARARGS` access flags (`PUBLIC`/`PROTECTED`/`VARARGS`).
    pub access_flags: u16,
    /// When `Some(super_internal)`, delegates via `invokespecial super_internal.name`
    /// for an inherited implementation or a public visibility bridge (JLS 13.1).
    pub target_owner: Option<Symbol>,
}

/// Synthetic static accessor synthesized on an enclosing class `Outer` so an inner/anonymous class
/// can invoke `Outer.super.method(args)` via `invokestatic` -> `invokespecial` (JVMS §4.9.2).
#[derive(Clone, Debug)]
pub struct SuperAccessor {
    /// Synthetic static method name on the enclosing class.
    pub accessor_name: String,
    /// Synthetic static method JVM descriptor (`(LOuter;Args...)Ret`).
    pub accessor_descriptor: String,
    /// Target superclass/superinterface internal name for `invokespecial`.
    pub target_owner: String,
    /// Target method name.
    pub target_name: String,
    /// Target method JVM descriptor.
    pub target_descriptor: String,
    /// Whether `target_owner` is an interface.
    pub target_is_interface: bool,
    /// Erased parameter types (excluding the leading `Outer` receiver).
    pub param_types: Vec<Type>,
    /// Erased return type.
    pub return_type: Type,
}

/// Semantic analysis results for a single compilation unit (indexed by [`ExprId`]).
#[derive(Clone, Debug, Default)]
pub struct UnitSema {
    /// Resolved names for module service and provider directives.
    pub module_types: AHashMap<Span, Symbol>,
    /// Source file ID.
    pub file_id: FileId,
    /// Per-unit deduplicated type arena backing [`Self::expr_types`].
    pub type_arena: TypeArena,
    /// Resolved [`TypeId`] for every expression (`index == ExprId.0`, 4 bytes per expression).
    pub expr_types: Vec<TypeId>,
    /// Dense index into [`Self::resolutions`] (`u32::MAX` = none) for every expression.
    expr_resolution_indices: Vec<u32>,
    /// Flat contiguous storage for expression [`Resolution`] records.
    resolutions: Vec<Resolution>,
    /// Actual declarations when a field reference uses a different JVM linkage owner.
    field_declarations: AHashMap<ExprId, Symbol>,
    /// Supertypes and declared exceptions needed even if no expression resolves to them.
    pub(crate) signature_dependencies: Vec<Symbol>,
    /// Potential overloads influence selection without necessarily being required for linkage.
    overload_dependencies: ahash::AHashSet<Symbol>,
    /// Dense index into [`Self::consts`] (`u32::MAX` = none) for every expression.
    expr_const_indices: Vec<u32>,
    /// Flat contiguous storage for compile-time [`ConstValue`] records.
    consts: Vec<Option<ConstValue>>,
    /// Target functional interface for lambda expressions.
    pub lambda_targets: AHashMap<ExprId, FunctionalTarget>,
    /// Resolved method reference targets.
    pub method_ref_targets: AHashMap<ExprId, MethodRefTarget>,
    /// References that must cross an inaccessible declaring class through
    /// an ordinary call in an adapter.
    pub(crate) indirect_method_refs: ahash::AHashSet<ExprId>,
    /// Condition outcome whose pattern bindings remain in scope after an if or loop.
    pub(crate) exiting_patterns: AHashMap<ExprId, bool>,
    /// Local classes declared before a constructor invocation cannot capture
    /// the instance under construction. Their lexical owner is still in scope.
    pub(crate) prologue_locals: ahash::AHashSet<Symbol>,
    /// Binary names of type references rooted in block scope, including local member types.
    pub(crate) local_type_uses: AHashMap<Span, Symbol>,
    /// Assigned synthetic class internal names for anonymous classes (`NewClass` with body).
    pub anonymous_classes: AHashMap<ExprId, String>,
    /// Resolved target type for implicit cast/boxing on expressions (optional).
    pub expr_expected_types: AHashMap<ExprId, Type>,
    /// Resolved `this(...)`/`super(...)` explicit constructor calls keyed by statement span.
    pub ctor_call_resolutions: AHashMap<Span, Resolution>,
    /// Resolved implicit `super()` calls keyed by `(class_internal_name, ctor_span)`.
    pub implicit_super_resolutions: AHashMap<(Symbol, Span), Resolution>,
    /// Resolved local/catch/for-each/try-resource variable declaration types keyed by identifier span.
    pub local_decl_types: AHashMap<Span, TypeId>,
    /// Record component types after selector-driven inference, keyed by subpattern.
    pub pattern_component_types: AHashMap<Span, TypeId>,
    /// Synthetic `Outer.super.m(...)` static accessors to emit on enclosing classes (`owner -> accessors`).
    pub super_accessors: AHashMap<String, Vec<SuperAccessor>>,
    /// Call-site mapping from `Outer.super.m(...)` `ExprId` to `(enclosing_owner, accessor_name, accessor_desc)`.
    pub super_accessor_calls: AHashMap<ExprId, (String, String, String)>,
    /// True `(super_class, interfaces)` for qualified anonymous classes (`qual.new Inner() { ... }`)
    /// resolved once `qual`'s type is known in Phase 4.
    pub anon_super_overrides: AHashMap<String, (String, Vec<String>)>,
    /// Direct supertypes and bridges for diamond and qualified anonymous classes.
    pub(crate) inferred_diamonds: AHashMap<Symbol, (Type, Vec<BridgeMethod>)>,
    /// Substituted checked `throws` types for resolved method calls and `new` expressions (empty entries omitted).
    pub call_throws: AHashMap<ExprId, Vec<Type>>,
    /// Substituted checked `throws` types for `this(...)`/`super(...)` calls keyed by statement span.
    pub ctor_call_throws: AHashMap<Span, Vec<Type>>,
    /// Substituted checked `throws` types for implicit `super()` calls keyed by `(class_internal_name, ctor_span)`.
    pub implicit_super_throws: AHashMap<(Symbol, Span), Vec<Type>>,
    /// Individual exception types caught by each `catch` clause (1 for single catch, N for multi-catch) keyed by `catch.span`.
    pub catch_alt_types: AHashMap<Span, Vec<Type>>,
    /// Catch parameters with no writes anywhere in their scope, keyed by declaration.
    pub(crate) precise_rethrow_params: ahash::AHashSet<Span>,
    /// Resolved `throws` clause types for source methods and constructors keyed by declaration span.
    pub member_throws: AHashMap<Span, Vec<Type>>,
    /// Spans of switch-case patterns proven unconditional for their selector type (used by flow DA/reachability).
    pub unconditional_patterns: ahash::AHashSet<Span>,
    /// Spans of enhanced switch statements proven exhaustive (for JLS §14.22 / §16.2.9 DA/DU).
    pub exhaustive_switches: ahash::AHashSet<Span>,
    /// Source type uses `(use_span, decl_span)` recorded in method/field bodies when LSP tracking is enabled.
    pub(crate) type_uses: Vec<(Span, Span)>,
}

impl UnitSema {
    pub(crate) fn constructor_outer(&self, cls: &ClassSymbol) -> Option<Symbol> {
        cls.enclosing_class.filter(|_| {
            cls.needs_outer_this() && !self.prologue_locals.contains(&cls.internal_name)
        })
    }

    fn record_signature_type(ty: &Type, names: &mut ahash::AHashSet<Symbol>) {
        match ty {
            Type::Array(element) => Self::record_signature_type(element, names),
            Type::Class(class) => {
                let mut current = Some(class);
                while let Some(c) = current {
                    names.insert(c.internal_name);
                    for arg in &c.args {
                        match arg {
                            TypeArg::Exact(t) => Self::record_signature_type(t, names),
                            TypeArg::Wildcard { upper, lower } => {
                                for bound in upper.iter().chain(lower) {
                                    Self::record_signature_type(bound, names);
                                }
                            }
                        }
                    }
                    current = c.owner.as_deref();
                }
            }
            Type::Intersection(bounds) => {
                for t in bounds.iter() {
                    Self::record_signature_type(t, names);
                }
            }
            _ => {}
        }
    }

    // Retain the parameter types used to decide applicability, even if the
    // candidate loses or its functional interface is not yet available.
    pub(crate) fn record_overload(&mut self, candidate: &CandidateMethod, arity: usize) {
        let count = candidate.subst_params.len();
        if !candidate.symbol.span.file.is_synthetic()
            || (arity != count
                && !(candidate.symbol.is_varargs() && arity >= count.saturating_sub(1)))
        {
            return;
        }
        for ty in &candidate.subst_params {
            Self::record_signature_type(ty, &mut self.overload_dependencies);
        }
    }

    /// Consider only signatures actually used by this compilation. Scanning every
    /// member of a loaded binary would pull in unrelated, possibly broken sources.
    pub(crate) fn binary_signature_types(
        &self,
        table: &SymbolTable,
        names: &mut ahash::AHashSet<Symbol>,
    ) {
        names.extend(self.overload_dependencies.iter().copied());
        names.extend(self.signature_dependencies.iter().copied());
        for resolution in self
            .resolutions
            .iter()
            .chain(self.ctor_call_resolutions.values())
            .chain(self.implicit_super_resolutions.values())
        {
            match resolution {
                Resolution::Local { ty, .. } => Self::record_signature_type(ty, names),
                Resolution::Method(m) if m.decl_span.file.is_synthetic() => {
                    // Array clone has a descriptor as its owner (JVMS 4.4.1).
                    if !m.owner.starts_with('[') {
                        names.insert(m.owner);
                    }
                    Self::record_signature_type(&m.return_type, names);
                    Self::record_signature_type(&m.erased_return_type, names);
                    for param in &m.param_types {
                        Self::record_signature_type(param, names);
                    }
                }
                Resolution::Field {
                    owner,
                    ty,
                    decl_span,
                    ..
                } if decl_span.file.is_synthetic() => {
                    names.insert(*owner);
                    Self::record_signature_type(ty, names);
                }
                Resolution::Type(name) => {
                    names.insert(*name);
                }
                _ => {}
            }
        }
        // A used binary can inherit members from a source that the caller never names.
        let mut pending: Vec<_> = names.iter().copied().collect();
        let mut parents = ahash::AHashSet::new();
        while let Some(name) = pending.pop() {
            if table.contains_source_class_sym(name) || !table.classpath.has_user_class(name) {
                continue;
            }
            if let Some(cls) = table.get_class_sym(name) {
                for ty in cls.super_class.iter().chain(&cls.interfaces) {
                    Self::record_signature_type(ty, &mut parents);
                }
                for parent in parents.drain() {
                    if names.insert(parent) {
                        pending.push(parent);
                    }
                }
            }
        }
    }

    pub(crate) fn requires_binary_type(&self, table: &SymbolTable, name: Symbol) -> bool {
        // Complete the actual superclass/interface chains, not every generic
        // argument encountered while searching for implicit source files.
        let mut pending = self.signature_dependencies.clone();
        pending.extend(self.resolutions.iter().filter_map(|r| match r {
            Resolution::Method(m) if m.decl_span.file.is_synthetic() && m.name != Symbol::INIT => {
                Some(m.owner)
            }
            Resolution::Field {
                owner, decl_span, ..
            } if decl_span.file.is_synthetic() => Some(*owner),
            _ => None,
        }));
        let mut visited = ahash::AHashSet::new();
        while let Some(parent) = pending.pop() {
            if parent == name {
                return true;
            }
            if visited.insert(parent)
                && table.classpath.has_user_class(parent)
                && let Some(cls) = table.get_class_sym(parent)
            {
                pending.extend(
                    cls.super_class
                        .iter()
                        .chain(&cls.interfaces)
                        .map(Type::internal_symbol),
                );
            }
        }
        let required = |mut ty: &Type| {
            while let Type::Array(element) = ty {
                ty = element;
            }
            matches!(ty, Type::Class(c) if c.internal_name == name)
        };
        self.resolutions
            .iter()
            .chain(self.ctor_call_resolutions.values())
            .chain(self.implicit_super_resolutions.values())
            .any(|r| match r {
                Resolution::Method(m) if m.decl_span.file.is_synthetic() => {
                    required(&m.erased_return_type)
                        || required(&m.return_type)
                        || m.param_types.iter().any(required)
                }
                Resolution::Field { ty, decl_span, .. } if decl_span.file.is_synthetic() => {
                    required(ty)
                }
                _ => false,
            })
    }

    /// Allocate semantic tables sized for `expr_count` expressions.
    #[must_use]
    pub fn new(file_id: FileId, expr_count: u32) -> Self {
        let len = expr_count as usize;
        Self {
            file_id,
            type_arena: TypeArena::new(),
            expr_types: vec![TypeId::ERROR; len],
            expr_resolution_indices: vec![u32::MAX; len],
            resolutions: Vec::new(),
            field_declarations: AHashMap::new(),
            signature_dependencies: Vec::new(),
            overload_dependencies: ahash::AHashSet::new(),
            expr_const_indices: vec![u32::MAX; len],
            consts: Vec::new(),
            lambda_targets: AHashMap::new(),
            method_ref_targets: AHashMap::new(),
            indirect_method_refs: ahash::AHashSet::new(),
            exiting_patterns: AHashMap::new(),
            prologue_locals: ahash::AHashSet::new(),
            local_type_uses: AHashMap::new(),
            anonymous_classes: AHashMap::new(),
            expr_expected_types: AHashMap::new(),
            ctor_call_resolutions: AHashMap::new(),
            module_types: AHashMap::new(),
            implicit_super_resolutions: AHashMap::new(),
            local_decl_types: AHashMap::new(),
            pattern_component_types: AHashMap::new(),
            super_accessors: AHashMap::new(),
            super_accessor_calls: AHashMap::new(),
            anon_super_overrides: AHashMap::new(),
            inferred_diamonds: AHashMap::new(),
            call_throws: AHashMap::new(),
            ctor_call_throws: AHashMap::new(),
            implicit_super_throws: AHashMap::new(),
            catch_alt_types: AHashMap::new(),
            precise_rethrow_params: ahash::AHashSet::new(),
            member_throws: AHashMap::new(),
            unconditional_patterns: ahash::AHashSet::new(),
            exhaustive_switches: ahash::AHashSet::new(),
            type_uses: Vec::new(),
        }
    }

    /// Record the resolved type of `id` (interned into [`Self::type_arena`]).
    pub fn set_type(&mut self, id: ExprId, ty: Type) {
        let tid = self.type_arena.intern(ty);
        if let Some(slot) = self.expr_types.get_mut(id.index()) {
            *slot = tid;
        }
    }

    /// Fetch the resolved [`TypeId`] of `id` in `O(1)`.
    #[must_use]
    pub fn get_type_id(&self, id: ExprId) -> TypeId {
        self.expr_types
            .get(id.index())
            .copied()
            .unwrap_or(TypeId::ERROR)
    }

    /// Fetch the resolved type of `id`.
    #[must_use]
    pub fn get_type(&self, id: ExprId) -> &Type {
        let tid = self.get_type_id(id);
        self.type_arena.get(tid)
    }

    /// Record the resolved declaration type of a local/catch/for-each/try-resource variable.
    pub fn set_local_decl_type(&mut self, span: Span, ty: Type) {
        let tid = self.type_arena.intern(ty);
        self.local_decl_types.insert(span, tid);
    }

    /// Fetch the resolved declaration type of a local variable by its identifier span.
    #[must_use]
    pub fn get_local_decl_type(&self, span: Span) -> Option<&Type> {
        self.local_decl_types
            .get(&span)
            .map(|&tid| self.type_arena.get(tid))
    }

    /// Record the resolved symbol of `id`.
    pub fn set_resolution(&mut self, id: ExprId, res: Resolution) {
        let Some(slot) = self.expr_resolution_indices.get_mut(id.index()) else {
            return;
        };
        if *slot == u32::MAX {
            let idx = u32::try_from(self.resolutions.len()).unwrap_or(u32::MAX);
            if idx != u32::MAX {
                self.resolutions.push(res);
                *slot = idx;
            }
        } else if let Some(entry) = self.resolutions.get_mut(*slot as usize) {
            // Speculative overload resolution may reattribute the same expression.
            if matches!(entry, Resolution::Field { .. }) {
                self.field_declarations.remove(&id);
            }
            *entry = res;
        }
    }

    pub(super) fn set_field_resolution(&mut self, id: ExprId, declaring: Symbol, res: Resolution) {
        let qualified = matches!(&res, Resolution::Field { owner, .. } if *owner != declaring);
        self.set_resolution(id, res);
        if qualified {
            self.field_declarations.insert(id, declaring);
        }
    }

    pub(super) fn field_declaration_owner(&self, id: ExprId, owner: Symbol) -> Symbol {
        self.field_declarations.get(&id).copied().unwrap_or(owner)
    }

    /// Fetch the resolved symbol of `id`.
    #[must_use]
    pub fn get_resolution(&self, id: ExprId) -> Option<&Resolution> {
        let idx = self.expr_resolution_indices.get(id.index()).copied()?;
        if idx == u32::MAX {
            None
        } else {
            self.resolutions.get(idx as usize)
        }
    }

    /// Slice of all recorded expression [`Resolution`]s in this unit.
    #[must_use]
    pub(crate) fn resolutions_slice(&self) -> &[Resolution] {
        &self.resolutions
    }

    /// Record a compile-time constant value for `id`.
    pub fn set_const(&mut self, id: ExprId, val: ConstValue) {
        let Some(slot) = self.expr_const_indices.get_mut(id.index()) else {
            return;
        };
        if *slot == u32::MAX {
            let idx = u32::try_from(self.consts.len()).unwrap_or(u32::MAX);
            if idx != u32::MAX {
                self.consts.push(Some(val));
                *slot = idx;
            }
        } else if let Some(entry) = self.consts.get_mut(*slot as usize) {
            *entry = Some(val);
        }
    }

    /// Fetch a compile-time constant value for `id`.
    #[must_use]
    pub fn get_const(&self, id: ExprId) -> Option<&ConstValue> {
        let idx = self.expr_const_indices.get(id.index()).copied()?;
        if idx == u32::MAX {
            None
        } else {
            self.consts.get(idx as usize).and_then(Option::as_ref)
        }
    }

    /// Remove and return the compile-time constant value for `id` (used to fold string
    /// concatenation chains in `O(N)` time and memory without retaining intermediate copies).
    pub fn take_const(&mut self, id: ExprId) -> Option<ConstValue> {
        let slot = self.expr_const_indices.get_mut(id.index())?;
        let idx = *slot;
        if idx == u32::MAX {
            None
        } else {
            *slot = u32::MAX;
            self.consts.get_mut(idx as usize).and_then(Option::take)
        }
    }
}

/// Shared immutable set of strict non-`Object` erased ancestor symbols.
type AncestorSet = Arc<ahash::AHashSet<Symbol>>;

/// Exported dependency class symbol paired with its optional precomputed ancestor set.
type ExportedClassEntry = (Arc<ClassSymbol>, Option<AncestorSet>);

/// Result of probing completed dependency modules for a class's precomputed ancestors.
enum DependencyAncestors<'a> {
    Found(Option<&'a ahash::AHashSet<Symbol>>),
    NotDependency,
}

/// Shared cache of strict non-`Object` erased ancestor sets for binary JDK/classpath classes
/// (`None` represents classes whose only supertype is `java/lang/Object`, avoiding allocation).
type BinaryAncestorCache = DashMap<Symbol, Option<AncestorSet>, RandomState>;

/// Immutable precomputed view of a completed source module's exported classes and packages,
/// shared via `Arc` across all downstream modules that read it.
#[derive(Debug, Default)]
pub(crate) struct ExportedModuleView {
    /// Exported classes and their precomputed strict non-`Object` erased ancestors, keyed by interned JVM internal name.
    pub(crate) classes: AHashMap<Symbol, ExportedClassEntry>,
    /// Non-exported ancestors needed for member lookup, never for package or import lookup.
    inherited: AHashMap<Symbol, ExportedClassEntry>,
    /// Exported packages -> interned class names in that package.
    pub(crate) packages: AHashMap<Symbol, Vec<Symbol>>,
    /// Precomputed package prefixes for exported packages (`"java"`, `"java/lang"`, ...).
    pub(crate) package_prefixes: ahash::AHashSet<String>,
}

/// Global thread-safe symbol table combining source-declared classes and lazy binary classpath symbols.
#[derive(Debug)]
pub struct SymbolTable {
    /// Source type uses keyed by their identifier span and pointing to the declaration (allocated only when `track_type_uses` is enabled).
    pub(crate) type_uses: Option<DashMap<Span, Span, RandomState>>,
    /// Whether to record source type-use spans (enabled for LSP [`crate::Workspace`], off in batch CLI).
    pub(crate) track_type_uses: bool,
    /// Contiguous flat arena storing all source-declared classes indexed by [`ClassId`].
    pub class_arena: Vec<Arc<ClassSymbol>>,
    /// Maps interned JVM internal class name -> dense [`ClassId`] into [`Self::class_arena`].
    pub source_class_ids: AHashMap<Symbol, ClassId>,
    /// Package -> list of source-declared class internal names.
    pub source_packages: AHashMap<Symbol, Vec<Symbol>>,
    /// Precomputed package prefixes for `O(1)` `is_package_prefix` checks (e.g. `"com"`, `"com/sun"`).
    pub source_package_prefixes: ahash::AHashSet<String>,
    /// Precomputed nest host -> list of nested/local/anonymous member class internal names for `O(1)` `NestMembers`.
    pub nest_members: AHashMap<String, Vec<String>>,
    /// Per-file import scopes.
    pub import_scopes: AHashMap<FileId, ImportScope>,
    /// Computed bridge methods per source class internal name.
    pub bridge_methods: AHashMap<Symbol, Vec<BridgeMethod>>,
    /// Assigned JVM internal names for anonymous classes keyed by `(FileId, NewClass ExprId)`.
    pub anon_class_names: AHashMap<(FileId, ExprId), Symbol>,
    /// Assigned JVM internal names for local classes and enum constant bodies by declaration span.
    pub local_class_names: AHashMap<(FileId, Span), Symbol>,
    /// Source-declared JPMS modules keyed by dot-separated module name.
    pub source_modules: Arc<AHashMap<String, SourceModuleInfo>>,
    pub(crate) file_modules: Arc<AHashMap<FileId, String>>,
    // Multi-module compilations keep JVM names unchanged inside each module's table.
    pub(crate) module_scopes: AHashMap<String, Self>,
    /// Exported view of this module's types, built once when its analysis finishes.
    pub(crate) exported_view: Option<Arc<ExportedModuleView>>,
    /// Shared read-only views of completed dependency modules read by this module (sorted largest-first).
    dep_views: Vec<Arc<ExportedModuleView>>,
    /// Extra dependency classes exposed solely via `--add-exports` overrides (plus precomputed ancestors).
    dependency_classes: AHashMap<Symbol, ExportedClassEntry>,
    /// Precomputed transitive `reads` closure per source module (built at the end of Phase 1).
    module_reads_closure: Arc<AHashMap<String, ahash::AHashSet<String>>>,
    /// Lazily loaded binary classes from JDK/classpath (positive hits only — never caches misses).
    binary_cache: Arc<DashMap<Symbol, Arc<ClassSymbol>, RandomState>>,
    /// Precomputed strict non-`Object` erased ancestor sets for source classes (indexed by [`ClassId`];
    /// `None` represents classes whose only supertype is `java/lang/Object`).
    source_ancestors: Vec<Option<Arc<ahash::AHashSet<Symbol>>>>,
    /// Whether [`Self::source_ancestors`] has been finalized after Phase 2.
    ancestors_ready: bool,
    /// Lazily cached strict non-`Object` erased ancestor sets for binary JDK/classpath classes
    /// (`None` represents classes whose only supertype is `java/lang/Object`, avoiding allocation).
    binary_ancestors: Arc<BinaryAncestorCache>,
    /// Underlying classpath/JDK index.
    pub classpath: Arc<ClassPathIndex>,
}

impl SymbolTable {
    pub(crate) fn loaded_binary_names(&self) -> Vec<&'static str> {
        let mut names: Vec<_> = self.binary_cache.iter().map(|e| e.key().as_str()).collect();
        names.sort_unstable();
        names
    }

    /// Create a new symbol table backed by `classpath`.
    #[must_use]
    pub fn new(classpath: Arc<ClassPathIndex>) -> Self {
        Self {
            type_uses: None,
            track_type_uses: false,
            class_arena: Vec::new(),
            source_class_ids: AHashMap::new(),
            source_packages: AHashMap::new(),
            source_package_prefixes: ahash::AHashSet::new(),
            nest_members: AHashMap::new(),
            import_scopes: AHashMap::new(),
            bridge_methods: AHashMap::new(),
            anon_class_names: AHashMap::new(),
            local_class_names: AHashMap::new(),
            source_modules: Arc::new(AHashMap::new()),
            file_modules: Arc::new(AHashMap::new()),
            module_scopes: AHashMap::new(),
            exported_view: None,
            dep_views: Vec::new(),
            dependency_classes: AHashMap::new(),
            module_reads_closure: Arc::new(AHashMap::new()),
            binary_cache: Arc::new(DashMap::with_hasher(RandomState::new())),
            source_ancestors: Vec::new(),
            ancestors_ready: false,
            binary_ancestors: Arc::new(DashMap::with_hasher(RandomState::new())),
            classpath,
        }
    }

    /// Enable source type-use tracking (used by LSP [`crate::Workspace`]).
    pub(crate) fn enable_type_use_tracking(&mut self) {
        self.track_type_uses = true;
        if self.type_uses.is_none() {
            self.type_uses = Some(DashMap::with_hasher(RandomState::new()));
        }
    }

    /// Select the symbol table for the module containing this compilation unit.
    #[must_use]
    pub fn for_file(&self, file: FileId) -> &Self {
        self.file_modules
            .get(&file)
            .and_then(|name| self.module_scopes.get(name))
            .unwrap_or(self)
    }

    /// Build a shared immutable view of the classes exported by `owner`.
    pub(crate) fn build_exported_view(&self, owner: &str) -> Arc<ExportedModuleView> {
        let mut classes = AHashMap::new();
        let mut packages: AHashMap<Symbol, Vec<Symbol>> = AHashMap::new();
        let mut package_prefixes = ahash::AHashSet::new();
        if let Some(m) = self.source_modules.get(owner) {
            for (idx, cls) in self.class_arena.iter().enumerate() {
                if m.exports.contains_key(cls.package.as_str()) {
                    let anc = self
                        .source_ancestors
                        .get(idx)
                        .and_then(|opt| opt.as_ref().map(Arc::clone));
                    classes.insert(cls.internal_name, (Arc::clone(cls), anc));
                    packages
                        .entry(cls.package)
                        .or_default()
                        .push(cls.internal_name);
                }
            }
            for pkg in packages.keys() {
                if pkg.is_empty() {
                    continue;
                }
                package_prefixes.insert(pkg.as_str().to_string());
                let mut slice = pkg.as_str();
                while let Some((prefix, _)) = slice.rsplit_once('/') {
                    if !package_prefixes.insert(prefix.to_string()) {
                        break;
                    }
                    slice = prefix;
                }
            }
        }
        let mut inherited = AHashMap::new();
        for (_, ancestors) in classes.values() {
            for &name in ancestors.iter().flat_map(|set| set.iter()) {
                if !classes.contains_key(&name)
                    && let Some(parent) = self.get_source_class_sym(name)
                {
                    let anc = if let Some(&id) = self.source_class_ids.get(&name) {
                        self.source_ancestors
                            .get(id.index())
                            .and_then(|opt| opt.as_ref().map(Arc::clone))
                    } else {
                        self.lookup_dependency_ancestors_arc(name)
                    };
                    inherited
                        .entry(name)
                        .or_insert_with(|| (Arc::clone(parent), anc));
                }
            }
        }
        Arc::new(ExportedModuleView {
            classes,
            inherited,
            packages,
            package_prefixes,
        })
    }

    /// Create a fresh namespace with read-only access to already resolved source dependencies.
    pub(crate) fn module_scope(&self, name: &str) -> Self {
        let mut scope = Self {
            type_uses: self
                .track_type_uses
                .then(|| DashMap::with_hasher(RandomState::new())),
            track_type_uses: self.track_type_uses,
            class_arena: Vec::new(),
            source_class_ids: AHashMap::new(),
            source_packages: AHashMap::new(),
            source_package_prefixes: ahash::AHashSet::new(),
            nest_members: AHashMap::new(),
            import_scopes: AHashMap::new(),
            bridge_methods: AHashMap::new(),
            anon_class_names: AHashMap::new(),
            local_class_names: AHashMap::new(),
            source_modules: Arc::clone(&self.source_modules),
            file_modules: Arc::clone(&self.file_modules),
            module_scopes: AHashMap::new(),
            exported_view: None,
            dep_views: Vec::new(),
            dependency_classes: AHashMap::new(),
            module_reads_closure: Arc::clone(&self.module_reads_closure),
            binary_cache: Arc::clone(&self.binary_cache),
            source_ancestors: Vec::new(),
            ancestors_ready: false,
            binary_ancestors: Arc::clone(&self.binary_ancestors),
            classpath: self.classpath.clone(),
        };
        if let Some(reads) = self.module_reads_closure.get(name) {
            scope.classpath = self.classpath.for_reader(reads);
            if !Arc::ptr_eq(&scope.classpath, &self.classpath) {
                scope.binary_cache = Arc::new(DashMap::with_hasher(RandomState::new()));
                scope.binary_ancestors = Arc::new(DashMap::with_hasher(RandomState::new()));
            }
        }
        let mut views: Vec<(&str, Arc<ExportedModuleView>)> = Vec::new();
        for (owner, dep) in &self.module_scopes {
            if !self.reads_module(Some(name), owner) {
                continue;
            }
            if let Some(view) = dep.exported_view.as_ref()
                && !view.classes.is_empty()
            {
                views.push((owner.as_str(), Arc::clone(view)));
            }
            if self.classpath.has_export_override_for(owner, Some(name)) {
                let owner_exports = self.source_modules.get(owner);
                for (idx, cls) in dep.class_arena.iter().enumerate() {
                    let already_exported =
                        owner_exports.is_some_and(|m| m.exports.contains_key(cls.package.as_str()));
                    if !already_exported
                        && self
                            .classpath
                            .export_override(owner, cls.package.as_str(), Some(name))
                    {
                        let anc = dep
                            .source_ancestors
                            .get(idx)
                            .and_then(|opt| opt.as_ref().map(Arc::clone));
                        scope
                            .dependency_classes
                            .insert(cls.internal_name, (Arc::clone(cls), anc));
                        scope
                            .source_packages
                            .entry(cls.package)
                            .or_default()
                            .push(cls.internal_name);
                    }
                }
            }
        }
        // Probe largest dependency modules (e.g. `java.base`) first in deterministic order.
        views.sort_by(|(a_name, a_view), (b_name, b_view)| {
            b_view
                .classes
                .len()
                .cmp(&a_view.classes.len())
                .then_with(|| a_name.cmp(b_name))
        });
        scope.dep_views = views.into_iter().map(|(_, v)| v).collect();
        scope
    }

    /// Finalize Phase 2 by building per-class `O(1)` member lookup indices and precomputing
    /// flattened erased ancestor sets for all source-declared classes in parallel.
    pub fn finalize_phase2(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        {
            use rayon::prelude::*;
            if self.class_arena.len() >= 16 {
                crate::driver::run_parallel(|| {
                    self.class_arena.par_iter_mut().for_each(|arc_cls| {
                        Arc::make_mut(arc_cls).rebuild_member_indices();
                    });
                });
                let ancestors: Vec<Option<Arc<ahash::AHashSet<Symbol>>>> =
                    crate::driver::run_parallel(|| {
                        self.class_arena
                            .par_iter()
                            .map(|cls| {
                                let set = self.compute_strict_ancestors_for_cls(cls);
                                (!set.is_empty()).then(|| Arc::new(set))
                            })
                            .collect()
                    });
                self.source_ancestors = ancestors;
                self.ancestors_ready = true;
                return;
            }
        }
        for arc_cls in &mut self.class_arena {
            Arc::make_mut(arc_cls).rebuild_member_indices();
        }
        let ancestors: Vec<Option<Arc<ahash::AHashSet<Symbol>>>> = self
            .class_arena
            .iter()
            .map(|cls| {
                let set = self.compute_strict_ancestors_for_cls(cls);
                (!set.is_empty()).then(|| Arc::new(set))
            })
            .collect();
        self.source_ancestors = ancestors;
        self.ancestors_ready = true;
    }

    /// Refresh the cached ancestor set for a single source class whose supertype was updated
    /// (used for qualified anonymous classes after Phase 4).
    pub fn refresh_source_ancestors(&mut self, sym: Symbol) {
        if !self.ancestors_ready {
            return;
        }
        let Some(&id) = self.source_class_ids.get(&sym) else {
            return;
        };
        let Some(cls) = self.class_arena.get(id.index()).cloned() else {
            return;
        };
        let updated = self.compute_strict_ancestors_for_cls(&cls);
        if let Some(slot) = self.source_ancestors.get_mut(id.index()) {
            *slot = (!updated.is_empty()).then(|| Arc::new(updated));
        }
    }

    fn compute_strict_ancestors_for_cls(&self, cls: &ClassSymbol) -> ahash::AHashSet<Symbol> {
        let mut stack: SmallVec<Symbol, 16> = SmallVec::new();
        if let Some(sc) = cls.super_class.as_ref() {
            let sc_sym = sc.internal_symbol();
            if sc_sym != Symbol::OBJECT && sc_sym != cls.internal_name {
                stack.push(sc_sym);
            }
        }
        for iface in &cls.interfaces {
            let i_sym = iface.internal_symbol();
            if i_sym != Symbol::OBJECT && i_sym != cls.internal_name {
                stack.push(i_sym);
            }
        }
        if stack.is_empty() {
            return ahash::AHashSet::new();
        }
        let mut ancestors: ahash::AHashSet<Symbol> =
            ahash::AHashSet::with_capacity(stack.len() * 2);
        while let Some(cur) = stack.pop() {
            if cur == Symbol::OBJECT || cur == cls.internal_name || !ancestors.insert(cur) {
                continue;
            }
            // Fast path: reuse precomputed strict ancestor closure from completed dependency modules.
            if let DependencyAncestors::Found(dep_anc) = self.lookup_dependency_ancestors(cur) {
                if let Some(set) = dep_anc {
                    for &a in set {
                        if a != cls.internal_name {
                            ancestors.insert(a);
                        }
                    }
                }
                continue;
            }
            self.with_class_sym(cur, |parent| {
                if let Some(sc) = parent.super_class.as_ref() {
                    let sc_sym = sc.internal_symbol();
                    if sc_sym != Symbol::OBJECT {
                        stack.push(sc_sym);
                    }
                }
                for iface in &parent.interfaces {
                    let i_sym = iface.internal_symbol();
                    if i_sym != Symbol::OBJECT {
                        stack.push(i_sym);
                    }
                }
            });
        }
        ancestors
    }

    #[inline]
    fn lookup_dependency_ancestors(&self, internal_name: Symbol) -> DependencyAncestors<'_> {
        if let Some((_, anc)) = self.dependency_classes.get(&internal_name) {
            return DependencyAncestors::Found(anc.as_deref());
        }
        for view in &self.dep_views {
            if let Some((_, anc)) = view.classes.get(&internal_name) {
                return DependencyAncestors::Found(anc.as_deref());
            }
            if let Some((_, anc)) = view.inherited.get(&internal_name) {
                return DependencyAncestors::Found(anc.as_deref());
            }
        }
        DependencyAncestors::NotDependency
    }

    fn lookup_dependency_ancestors_arc(&self, internal_name: Symbol) -> Option<AncestorSet> {
        if let Some((_, anc)) = self.dependency_classes.get(&internal_name) {
            return anc.as_ref().map(Arc::clone);
        }
        for view in &self.dep_views {
            if let Some((_, anc)) = view.classes.get(&internal_name) {
                return anc.as_ref().map(Arc::clone);
            }
            if let Some((_, anc)) = view.inherited.get(&internal_name) {
                return anc.as_ref().map(Arc::clone);
            }
        }
        None
    }

    /// Insert or replace a source-declared class in the flat [`Self::class_arena`], returning its [`ClassId`].
    pub fn insert_source_class(&mut self, name: Symbol, cls: Arc<ClassSymbol>) -> ClassId {
        if let Some(&id) = self.source_class_ids.get(&name) {
            if let Some(slot) = self.class_arena.get_mut(id.index()) {
                *slot = cls;
            }
            return id;
        }
        let id = ClassId(u32::try_from(self.class_arena.len()).unwrap_or(u32::MAX));
        self.class_arena.push(cls);
        self.source_class_ids.insert(name, id);
        id
    }

    /// Borrow a source-declared class by interned [`Symbol`] without cloning the `Arc`.
    #[inline]
    #[must_use]
    pub fn get_source_class_sym(&self, internal_name: Symbol) -> Option<&Arc<ClassSymbol>> {
        if let Some(id) = self.source_class_ids.get(&internal_name) {
            return self.class_arena.get(id.index());
        }
        if let Some((cls, _)) = self.dependency_classes.get(&internal_name) {
            return Some(cls);
        }
        for view in &self.dep_views {
            if let Some((cls, _)) = view.classes.get(&internal_name) {
                return Some(cls);
            }
        }
        self.dep_views
            .iter()
            .find_map(|view| view.inherited.get(&internal_name).map(|(cls, _)| cls))
    }

    /// Borrow a source-declared class by internal name without cloning the `Arc`.
    #[inline]
    #[must_use]
    pub fn get_source_class(&self, internal_name: &str) -> Option<&Arc<ClassSymbol>> {
        let sym = Symbol::lookup(internal_name)?;
        self.get_source_class_sym(sym)
    }

    /// Mutably borrow a source-declared class by interned [`Symbol`].
    #[inline]
    pub fn get_source_class_mut_sym(
        &mut self,
        internal_name: Symbol,
    ) -> Option<&mut Arc<ClassSymbol>> {
        let &id = self.source_class_ids.get(&internal_name)?;
        self.class_arena.get_mut(id.index())
    }

    /// Mutably borrow a source-declared class by internal name.
    #[inline]
    pub fn get_source_class_mut(&mut self, internal_name: &str) -> Option<&mut Arc<ClassSymbol>> {
        let sym = Symbol::lookup(internal_name)?;
        self.get_source_class_mut_sym(sym)
    }

    /// Return the [`ClassId`] of a source-declared class by [`Symbol`], if present.
    #[inline]
    #[must_use]
    pub fn get_source_class_id_sym(&self, internal_name: Symbol) -> Option<ClassId> {
        self.source_class_ids.get(&internal_name).copied()
    }

    /// Return the [`ClassId`] of a source-declared class, if present.
    #[inline]
    #[must_use]
    pub fn get_source_class_id(&self, internal_name: &str) -> Option<ClassId> {
        let sym = Symbol::lookup(internal_name)?;
        self.get_source_class_id_sym(sym)
    }

    /// Borrow a source-declared class by dense [`ClassId`] in `O(1)`.
    #[inline]
    #[must_use]
    pub fn class_by_id(&self, id: ClassId) -> Option<&Arc<ClassSymbol>> {
        self.class_arena.get(id.index())
    }

    /// Return `true` if `internal_name` is a source-declared class.
    #[inline]
    #[must_use]
    pub fn contains_source_class_sym(&self, internal_name: Symbol) -> bool {
        self.source_class_ids.contains_key(&internal_name)
            || self.dependency_classes.contains_key(&internal_name)
            || self
                .dep_views
                .iter()
                .any(|v| v.classes.contains_key(&internal_name))
    }

    /// Return `true` if `internal_name` is a source-declared class.
    #[inline]
    #[must_use]
    pub fn contains_source_class(&self, internal_name: &str) -> bool {
        Symbol::lookup(internal_name).is_some_and(|s| self.contains_source_class_sym(s))
    }

    /// Iterate over all source-declared classes in contiguous arena order.
    #[inline]
    pub fn source_classes_iter(&self) -> std::slice::Iter<'_, Arc<ClassSymbol>> {
        self.class_arena.iter()
    }

    /// Borrow a class by interned [`Symbol`] without cloning its `Arc` on source/cached hits.
    ///
    /// Note: `f` must not call methods on `self` that insert into `binary_cache`.
    #[inline]
    pub(crate) fn with_class_sym<R>(
        &self,
        internal_name: Symbol,
        f: impl FnOnce(&ClassSymbol) -> R,
    ) -> Option<R> {
        if let Some(cls) = self.get_source_class_sym(internal_name) {
            return Some(f(cls));
        }
        if let Some(entry) = self.binary_cache.get(&internal_name) {
            return Some(f(entry.value()));
        }
        let loaded = self.classpath.load_class_symbol(internal_name)?;
        let res = f(&loaded);
        self.binary_cache.insert(internal_name, loaded);
        Some(res)
    }

    /// JLS §6.6 + §6.6.2 accessibility check enforcing receiver-subtype restrictions on cross-package
    /// `protected` instance members.
    pub(crate) fn is_member_accessible_for_owner(
        &self,
        current_class: &str,
        member_owner: &str,
        access_flags: u16,
        allow_protected: bool,
        is_static: bool,
        qualifier_owner: Symbol,
    ) -> bool {
        const ACC_PUBLIC: u16 = 0x0001;
        if (access_flags & ACC_PUBLIC) != 0 {
            return true;
        }
        if current_class == member_owner {
            return true;
        }
        self.is_member_accessible_for_owner_sym(
            Symbol::intern(current_class),
            Symbol::intern(member_owner),
            access_flags,
            allow_protected,
            is_static,
            qualifier_owner,
        )
    }

    /// Interned-symbol JLS §6.6 + §6.6.2 accessibility check (zero string interning on hot paths).
    pub(crate) fn is_member_accessible_for_owner_sym(
        &self,
        current_class: Symbol,
        member_owner: Symbol,
        access_flags: u16,
        allow_protected: bool,
        is_static: bool,
        qualifier_owner: Symbol,
    ) -> bool {
        const ACC_PUBLIC: u16 = 0x0001;
        const ACC_PRIVATE: u16 = 0x0002;
        const ACC_PROTECTED: u16 = 0x0004;

        if (access_flags & ACC_PUBLIC) != 0 {
            return true;
        }
        if current_class == member_owner {
            return true;
        }
        // Same nest (top-level enclosing class) grants access to all private/package/protected members.
        if self.nest_host(current_class) == self.nest_host(member_owner) {
            return true;
        }
        if (access_flags & ACC_PRIVATE) != 0 {
            return false;
        }
        let pkg_cur = current_class
            .as_str()
            .rsplit_once('/')
            .map_or("", |(p, _)| p);
        let pkg_own = member_owner
            .as_str()
            .rsplit_once('/')
            .map_or("", |(p, _)| p);
        if pkg_cur == pkg_own {
            return true;
        }
        if (access_flags & ACC_PROTECTED) != 0 {
            if allow_protected {
                return true;
            }
            // Check if current class or any enclosing class is a subtype of `member_owner`, and
            // for cross-package `protected` instance members also require `qualifier_owner <: C` (JLS §6.6.2).
            let mut cur_name: Option<Symbol> = Some(current_class);
            while let Some(c) = cur_name {
                if is_erased_subtype(self, c, member_owner)
                    && (is_static || is_erased_subtype(self, qualifier_owner, c))
                {
                    return true;
                }
                cur_name = self.get_class_sym(c).and_then(|sym| sym.enclosing_class);
            }
        }
        false
    }

    /// Resolve a nest using declaration metadata, including binary `NestHost` attributes.
    #[must_use]
    pub(crate) fn nest_host(&self, name: Symbol) -> Symbol {
        self.with_class_sym(name, |cls| cls.nest_host)
            .unwrap_or(name)
    }

    /// Look up any class by interned [`Symbol`] (source-defined first, then lazily from classpath/JDK).
    #[must_use]
    pub fn get_class_sym(&self, internal_name: Symbol) -> Option<Arc<ClassSymbol>> {
        if let Some(cls) = self.get_source_class_sym(internal_name) {
            return Some(cls.clone());
        }
        if let Some(entry) = self.binary_cache.get(&internal_name) {
            return Some(entry.clone());
        }
        let loaded = self.classpath.load_class_symbol(internal_name)?;
        self.binary_cache.insert(internal_name, loaded.clone());
        Some(loaded)
    }

    /// Look up any class (source-defined first, then lazily from classpath/JDK).
    #[must_use]
    pub fn get_class(&self, internal_name: &str) -> Option<Arc<ClassSymbol>> {
        if let Some(sym) = Symbol::lookup(internal_name) {
            if let Some(cls) = self.get_source_class_sym(sym) {
                return Some(cls.clone());
            }
            if let Some(entry) = self.binary_cache.get(&sym) {
                return Some(entry.clone());
            }
        }
        let loaded = self.classpath.load_class_symbol_str(internal_name)?;
        let sym = loaded.internal_name;
        self.binary_cache.insert(sym, loaded.clone());
        Some(loaded)
    }

    /// Return `true` if a class with `internal_name` exists in sources or classpath/JDK without
    /// parsing binary classfiles or allocating negative cache entries.
    #[must_use]
    pub fn class_exists(&self, internal_name: &str) -> bool {
        if Symbol::lookup(internal_name).is_some_and(|sym| self.contains_source_class_sym(sym)) {
            return true;
        }
        self.classpath.has_class(internal_name)
    }

    /// JLS §6.6.1. Imports have no enclosing class, even in the same compilation unit.
    pub(crate) fn visible_type(&self, file: FileId, name: &str, from: &str) -> bool {
        if !self.class_exists(name) || !self.module_accessible(file, name) {
            return false;
        }
        let pkg = self
            .import_scopes
            .get(&file)
            .map_or("", |s| s.package.as_str());
        let Some(first) = self.get_class(name) else {
            return false;
        };
        let mut current = Some(first);
        while let Some(cls) = current {
            let mods = cls.source_modifiers;
            if mods.contains(ModifierFlags::PRIVATE) {
                if from.is_empty()
                    || self.nest_host(Symbol::intern(from)) != self.nest_host(cls.internal_name)
                {
                    return false;
                }
            } else if !mods.contains(ModifierFlags::PUBLIC)
                && cls.package.as_str() != pkg
                && (!mods.contains(ModifierFlags::PROTECTED)
                    || !cls.enclosing_class.is_some_and(|owner| {
                        let mut caller = Some(from);
                        while let Some(n) = caller {
                            if !n.is_empty() && is_erased_subtype(self, Symbol::intern(n), owner) {
                                return true;
                            }
                            caller = self
                                .get_class(n)
                                .and_then(|c| c.enclosing_class)
                                .map(Symbol::as_str);
                        }
                        false
                    }))
            {
                return false;
            }
            current = cls
                .enclosing_class
                .and_then(|outer| self.get_class_sym(outer));
        }
        true
    }

    pub(crate) fn module_has_package(&self, owner: &str, package: &str) -> bool {
        self.source_modules
            .get(owner)
            .is_some_and(|module| module.packages.contains(package))
            || self.classpath.module_has_package(owner, package)
    }

    /// Record a type-use span -> declaration span mapping when LSP tracking is enabled.
    #[inline]
    pub(crate) fn record_type_use(&self, use_span: Span, decl_span: Span) {
        if let Some(uses) = self.type_uses.as_ref() {
            uses.insert(use_span, decl_span);
        }
    }

    /// Precompute transitive `reads` closures for all source-declared modules once after Phase 1.
    pub(crate) fn finalize_module_reads(&mut self, diagnostics: &mut crate::DiagnosticBag) {
        if self.source_modules.is_empty() {
            return;
        }
        let mut closures = AHashMap::with_capacity(self.source_modules.len());
        for (mod_name, module) in self.source_modules.iter() {
            let mut seen = ahash::AHashSet::new();
            seen.insert("java.base".to_string());
            seen.insert(mod_name.clone());
            let mut pending = module.requires.clone();
            while let Some(dep) = pending.pop() {
                if !seen.insert(dep.clone()) {
                    continue;
                }
                if let Some(info) = self.source_modules.get(&dep) {
                    pending.extend(info.transitive.iter().cloned());
                } else if let Some(info) = self.classpath.load_module_info(&dep) {
                    for required in info.requires.iter().filter(|r| r.flags & 0x20 != 0) {
                        if self.module_exists(&required.module) {
                            pending.push(required.module.clone());
                        } else if required.flags & 0x40 == 0 {
                            diagnostics.push(Diagnostic::error(
                                DiagnosticCode::UNRESOLVED,
                                module.span,
                                format!("module not found: {}", required.module),
                            ));
                        }
                    }
                } else {
                    // Resolving an automatic module makes its automatic peers readable.
                    seen.extend(self.classpath.automatic_peers(&dep).cloned());
                }
            }
            if self.source_modules.len() == 1 {
                self.classpath = self.classpath.for_reader(&seen);
            }
            closures.insert(mod_name.clone(), seen);
        }
        self.module_reads_closure = Arc::new(closures);
    }

    pub(crate) fn module_accessible(&self, file: FileId, name: &str) -> bool {
        self.check_module_access(file, name).is_ok()
    }

    pub(crate) fn check_module_access(
        &self,
        file: FileId,
        name: &str,
    ) -> Result<(), ModuleAccessError> {
        let requester = if self.file_modules.is_empty() {
            None
        } else {
            self.file_modules.get(&file).map(String::as_str)
        };
        if let Some(source) = self.get_source_class(name) {
            if self.file_modules.is_empty() {
                return Ok(());
            }
            let Some(owner) = self.file_modules.get(&source.file_id) else {
                return if let Some(req) = requester {
                    Err(ModuleAccessError::UnnamedModule {
                        requester: req.to_string(),
                    })
                } else {
                    Ok(())
                };
            };
            if requester == Some(owner.as_str()) {
                return Ok(());
            }
            let pkg = name.rsplit_once('/').map_or("", |(p, _)| p);
            if !self.reads_module(requester, owner) {
                let req_str = requester.unwrap_or("").to_string();
                let req_mod = self.source_modules.get(&req_str);
                return Err(ModuleAccessError::ModuleNotRead {
                    requester: req_str,
                    owner_module: owner.clone(),
                    package: pkg.to_string(),
                    requester_module_span: req_mod.map(|m| m.span),
                    requester_insert_offset: req_mod.and_then(|m| m.body_close_offset),
                });
            }
            let exported = (!self.source_modules.contains_key(owner)
                && self.classpath.exported_to(owner, pkg, requester))
                || self.classpath.export_override(owner, pkg, requester)
                || self
                    .source_modules
                    .get(owner)
                    .and_then(|module| module.exports.get(pkg))
                    .is_some_and(|to| {
                        to.is_empty() || requester.is_some_and(|r| to.iter().any(|m| m == r))
                    });
            if !exported {
                let owner_mod = self.source_modules.get(owner);
                return Err(ModuleAccessError::PackageNotExported {
                    requester: requester.map(ToString::to_string),
                    owner_module: owner.clone(),
                    package: pkg.to_string(),
                    owner_module_span: owner_mod.map(|m| m.span),
                    owner_insert_offset: owner_mod.and_then(|m| m.body_close_offset),
                });
            }
            return Ok(());
        }
        let owner = match self.classpath.module_of_class(name) {
            crate::classpath::ClassModule::NotFound => return Ok(()),
            crate::classpath::ClassModule::Unnamed => {
                return if let Some(req) = requester {
                    Err(ModuleAccessError::UnnamedModule {
                        requester: req.to_string(),
                    })
                } else {
                    Ok(())
                };
            }
            crate::classpath::ClassModule::Named(owner) => owner,
        };
        let pkg = name.rsplit_once('/').map_or("", |(p, _)| p);
        if !self.reads_module(requester, &owner) {
            let req_str = requester.unwrap_or("").to_string();
            let req_mod = self.source_modules.get(&req_str);
            return Err(ModuleAccessError::ModuleNotRead {
                requester: req_str,
                owner_module: owner,
                package: pkg.to_string(),
                requester_module_span: req_mod.map(|m| m.span),
                requester_insert_offset: req_mod.and_then(|m| m.body_close_offset),
            });
        }
        if !self.classpath.exported_to(&owner, pkg, requester) {
            return Err(ModuleAccessError::PackageNotExported {
                requester: requester.map(ToString::to_string),
                owner_module: owner,
                package: pkg.to_string(),
                owner_module_span: None,
                owner_insert_offset: None,
            });
        }
        Ok(())
    }

    /// Check module accessibility of an on-demand binary package import (`import pkg.*;`)
    /// without enumerating classes in `package`.
    pub(crate) fn check_package_module_access(
        &self,
        file: FileId,
        package: &str,
    ) -> Result<(), ModuleAccessError> {
        let requester = if self.file_modules.is_empty() {
            None
        } else {
            self.file_modules.get(&file).map(String::as_str)
        };
        if let Some(req) = requester
            && self
                .source_modules
                .get(req)
                .is_some_and(|module| module.packages.contains(package))
        {
            return Ok(());
        }
        let owner = match self.classpath.package_module(package) {
            crate::classpath::ClassModule::NotFound => return Ok(()),
            crate::classpath::ClassModule::Unnamed => {
                return if let Some(req) = requester {
                    Err(ModuleAccessError::UnnamedModule {
                        requester: req.to_string(),
                    })
                } else {
                    Ok(())
                };
            }
            crate::classpath::ClassModule::Named(owner) => owner,
        };
        if requester == Some(owner.as_str()) {
            return Ok(());
        }
        if !self.reads_module(requester, &owner) {
            let req_str = requester.unwrap_or("").to_string();
            let req_mod = self.source_modules.get(&req_str);
            return Err(ModuleAccessError::ModuleNotRead {
                requester: req_str,
                owner_module: owner,
                package: package.to_string(),
                requester_module_span: req_mod.map(|m| m.span),
                requester_insert_offset: req_mod.and_then(|m| m.body_close_offset),
            });
        }
        let exported = (!self.source_modules.contains_key(&owner)
            && self.classpath.exported_to(&owner, package, requester))
            || self.classpath.export_override(&owner, package, requester)
            || self
                .source_modules
                .get(&owner)
                .and_then(|module| module.exports.get(package))
                .is_some_and(|to| {
                    to.is_empty() || requester.is_some_and(|r| to.iter().any(|m| m == r))
                });
        if !exported {
            let owner_mod = self.source_modules.get(&owner);
            return Err(ModuleAccessError::PackageNotExported {
                requester: requester.map(ToString::to_string),
                owner_module: owner,
                package: package.to_string(),
                owner_module_span: owner_mod.map(|m| m.span),
                owner_insert_offset: owner_mod.and_then(|m| m.body_close_offset),
            });
        }
        Ok(())
    }

    /// Check whether `package` (internal slash form) belongs to another source module that is not
    /// read by `file`'s module or does not export `package` to it, returning a rich JPMS diagnostic.
    pub(crate) fn package_invisibility_diagnostic(
        &self,
        file: FileId,
        package: &str,
        display_name: &str,
        span: Span,
    ) -> Option<Diagnostic> {
        if self.source_modules.is_empty() {
            return None;
        }
        let requester = self.file_modules.get(&file).map(String::as_str);
        let owner_mod = self
            .source_modules
            .values()
            .find(|m| m.packages.contains(package) && requester != Some(m.name.as_str()))?;
        let pkg_dot = package.replace('/', ".");
        if !self.reads_module(requester, &owner_mod.name) {
            let req = requester.unwrap_or("");
            let mut diag = Diagnostic::error(
                DiagnosticCode::MODULE_ACCESS,
                span,
                format!("{display_name} is not visible"),
            )
            .with_detail(format!(
                "package {pkg_dot} is declared in module {}, but module {req} does not read it",
                owner_mod.name
            ))
            .with_help(format!(
                "add `requires {};` to `{req}`'s `module-info.java`",
                owner_mod.name
            ));
            if let Some(req_mod) = self.source_modules.get(req)
                && !req_mod.span.file.is_synthetic()
            {
                diag = diag.with_label(Label::secondary(
                    req_mod.span,
                    format!("module `{req}` declared here"),
                ));
                if let Some(insert_off) = req_mod.body_close_offset {
                    diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                        Span::new(
                            req_mod.span.file,
                            crate::span::TextRange::new(insert_off, insert_off),
                        ),
                        format!("    requires {};\n", owner_mod.name),
                        format!(
                            "add `requires {};` to `{req}`'s `module-info.java`",
                            owner_mod.name
                        ),
                        crate::diagnostic::Applicability::MachineApplicable,
                    ));
                }
            }
            return Some(diag);
        }
        let exported = self
            .classpath
            .export_override(&owner_mod.name, package, requester)
            || owner_mod.exports.get(package).is_some_and(|to| {
                to.is_empty() || requester.is_some_and(|r| to.iter().any(|m| m == r))
            });
        if !exported {
            let target = requester.unwrap_or("ALL-UNNAMED");
            let to_clause = requester.map_or_else(String::new, |r| format!(" to module {r}"));
            let mut diag = Diagnostic::error(
                DiagnosticCode::MODULE_ACCESS,
                span,
                format!("{display_name} is not visible"),
            )
            .with_detail(format!(
                "package {pkg_dot} is declared in module {}, which does not export it{to_clause}",
                owner_mod.name
            ))
            .with_help(format!(
                "add `exports {pkg_dot};` to `{}`'s `module-info.java`, or compile with `--add-exports {}/{pkg_dot}={target}`",
                owner_mod.name, owner_mod.name
            ));
            if !owner_mod.span.file.is_synthetic() {
                diag = diag.with_label(Label::secondary(
                    owner_mod.span,
                    format!("module `{}` declared here", owner_mod.name),
                ));
                if let Some(insert_off) = owner_mod.body_close_offset {
                    diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                        Span::new(
                            owner_mod.span.file,
                            crate::span::TextRange::new(insert_off, insert_off),
                        ),
                        format!("    exports {pkg_dot};\n"),
                        format!(
                            "add `exports {pkg_dot};` to `{}`'s `module-info.java`",
                            owner_mod.name
                        ),
                        crate::diagnostic::Applicability::MachineApplicable,
                    ));
                }
            }
            return Some(diag);
        }
        None
    }

    /// Build a rich [`Diagnostic`] from a [`ModuleAccessError`].
    pub(crate) fn format_module_access_error(
        err: ModuleAccessError,
        display_name: &str,
        span: Span,
    ) -> Diagnostic {
        let invisible = Diagnostic::error(
            DiagnosticCode::MODULE_ACCESS,
            span,
            format!("{display_name} is not visible"),
        );
        match err {
            ModuleAccessError::ModuleNotRead {
                requester,
                owner_module,
                package,
                requester_module_span,
                requester_insert_offset,
            } => {
                let pkg_dot = package.replace('/', ".");
                let mut diag = invisible
                .with_detail(format!(
                    "package {pkg_dot} is declared in module {owner_module}, but module {requester} does not read it"
                ))
                .with_help(format!(
                    "add `requires {owner_module};` to `{requester}`'s `module-info.java`"
                ));
                if let Some(ms) = requester_module_span
                    && !ms.file.is_synthetic()
                {
                    diag = diag.with_label(Label::secondary(
                        ms,
                        format!("module `{requester}` declared here"),
                    ));
                    if let Some(insert_off) = requester_insert_offset {
                        diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                            Span::new(
                                ms.file,
                                crate::span::TextRange::new(insert_off, insert_off),
                            ),
                            format!("    requires {owner_module};\n"),
                            format!("add `requires {owner_module};` to `{requester}`'s `module-info.java`"),
                            crate::diagnostic::Applicability::MachineApplicable,
                        ));
                    }
                }
                diag
            }
            ModuleAccessError::PackageNotExported {
                requester,
                owner_module,
                package,
                owner_module_span,
                owner_insert_offset,
            } => {
                let pkg_dot = package.replace('/', ".");
                let target = requester.as_deref().unwrap_or("ALL-UNNAMED");
                let to_clause = requester
                    .as_deref()
                    .map_or_else(String::new, |r| format!(" to module {r}"));
                let mut diag = invisible
                .with_detail(format!(
                    "package {pkg_dot} is declared in module {owner_module}, which does not export it{to_clause}"
                ))
                .with_help(format!(
                    "add `exports {pkg_dot};` to `{owner_module}`'s `module-info.java`, or compile with `--add-exports {owner_module}/{pkg_dot}={target}`"
                ));
                if let Some(ms) = owner_module_span
                    && !ms.file.is_synthetic()
                {
                    diag = diag.with_label(Label::secondary(
                        ms,
                        format!("module `{owner_module}` declared here"),
                    ));
                    if let Some(insert_off) = owner_insert_offset {
                        diag = diag.with_suggestion(crate::diagnostic::Suggestion::new(
                            Span::new(
                                ms.file,
                                crate::span::TextRange::new(insert_off, insert_off),
                            ),
                            format!("    exports {pkg_dot};\n"),
                            format!("add `exports {pkg_dot};` to `{owner_module}`'s `module-info.java`"),
                            crate::diagnostic::Applicability::MachineApplicable,
                        ));
                    }
                }
                diag
            }
            ModuleAccessError::UnnamedModule { requester } => invisible
                .with_detail(format!(
                    "type is in the unnamed module, which named module {requester} cannot read"
                ))
                .with_help("move the type into a named module and add a `requires` directive in `module-info.java`"),
        }
    }

    /// Build a rich [`Diagnostic`] explaining why type `name` is not visible from `file`/`from`.
    pub(crate) fn type_invisibility_diagnostic(
        &self,
        file: FileId,
        name: &str,
        display_name: &str,
        span: Span,
    ) -> Diagnostic {
        if let Err(err) = self.check_module_access(file, name) {
            return Self::format_module_access_error(err, display_name, span);
        }
        let mut diag = Diagnostic::error(
            DiagnosticCode::ACCESS,
            span,
            format!("{display_name} is not visible"),
        );
        if let Some(cls) = self.inaccessible_enclosing_type(name) {
            let vis = if cls.source_modifiers.contains(ModifierFlags::PRIVATE) {
                "private"
            } else if cls.source_modifiers.contains(ModifierFlags::PROTECTED) {
                "protected"
            } else {
                "package-private"
            };
            let cls_dot = cls.internal_name.replace(['/', '$'], ".");
            diag = diag.with_help(format!(
                "`{cls_dot}` is `{vis}`; make it `public` or access it from the same package/enclosing class"
            ));
            if !cls.name_span.file.is_synthetic() && cls.name_span != span {
                diag = diag.with_label(Label::secondary(
                    cls.name_span,
                    format!("`{}` declared `{vis}` here", cls.simple_name),
                ));
            }
        } else {
            diag = diag.with_help(
                "check the type and enclosing types are accessible and the package is exported",
            );
        }
        diag
    }

    fn inaccessible_enclosing_type(&self, name: &str) -> Option<Arc<ClassSymbol>> {
        let mut cls = self.get_class(name)?;
        loop {
            let mods = cls.source_modifiers;
            if mods.contains(ModifierFlags::PRIVATE) || !mods.contains(ModifierFlags::PUBLIC) {
                return Some(cls);
            }
            cls = self.get_class_sym(cls.enclosing_class?)?;
        }
    }

    pub(crate) fn reads_module(&self, requester: Option<&str>, owner: &str) -> bool {
        let Some(req) = requester else {
            return true;
        };
        if owner == "java.base" || owner == req {
            return true;
        }
        if let Some(closure) = self.module_reads_closure.get(req) {
            return closure.contains(owner);
        }
        // A patch changes a module's contents but retains the original
        // descriptor's readability graph. Automatic modules read all modules.
        let mut pending = if let Some(module) = self.source_modules.get(req) {
            module.requires.clone()
        } else if let Some(module) = self.classpath.load_module_info(req) {
            module.requires.iter().map(|r| r.module.clone()).collect()
        } else {
            return true;
        };
        let mut seen = ahash::AHashSet::new();
        while let Some(dep) = pending.pop() {
            if dep == owner {
                return true;
            }
            if !seen.insert(dep.clone()) {
                continue;
            }
            if let Some(info) = self.source_modules.get(&dep) {
                pending.extend(info.transitive.iter().cloned());
            } else if let Some(info) = self.classpath.load_module_info(&dep) {
                pending.extend(
                    info.requires
                        .iter()
                        .filter(|r| r.flags & 0x20 != 0)
                        .map(|r| r.module.clone()),
                );
            }
        }
        false
    }

    /// Return `true` if `pkg_sym` is present in this module's or its dependencies' source packages.
    #[inline]
    #[must_use]
    pub(crate) fn has_source_package(&self, pkg_sym: Symbol) -> bool {
        self.source_packages.contains_key(&pkg_sym)
            || self
                .dep_views
                .iter()
                .any(|v| v.packages.contains_key(&pkg_sym))
    }

    /// Return `true` if `package_internal` exists in sources or classpath/JDK.
    #[must_use]
    pub fn package_exists(&self, package_internal: &str) -> bool {
        if let Some(sym) = Symbol::lookup(package_internal)
            && self.has_source_package(sym)
        {
            return true;
        }
        self.classpath.has_package(package_internal)
    }

    /// Resolve the single abstract method (SAM) of a functional interface type, if it is one.
    /// Also unwraps intersection types such as `(Comparator<T> & Serializable)`.
    #[must_use]
    pub fn resolve_functional_interface(&self, ty: &Type) -> Option<FunctionalTarget> {
        // JLS 9.8, 9.9: the notional interface inherits the methods of
        // every bound. A marker interface contributes no abstract methods.
        let bounds = match ty {
            Type::Intersection(bounds) => bounds.as_ref(),
            _ => std::slice::from_ref(ty),
        };
        let mut roots = std::collections::VecDeque::with_capacity(bounds.len());
        for (idx, bound) in bounds.iter().enumerate() {
            let Type::Class(ct) = bound else { return None };
            if idx == 0 && bounds.len() > 1 && ct.internal_name == Symbol::OBJECT {
                continue;
            }
            let cls = self.get_class_sym(ct.internal_name)?;
            if !cls.is_interface()
                || cls.kind == ClassKind::Annotation
                || cls.source_modifiers.contains(ModifierFlags::SEALED)
            {
                return None;
            }
            roots.push_back(ct.clone());
        }
        if roots.is_empty() {
            return None;
        }
        let abstract_methods = self.collect_interface_abstract_methods(roots);
        if abstract_methods.len() != 1 {
            return None;
        }
        let AbstractSam {
            method: sam_erased,
            params: subst_params,
            result: subst_ret,
            throws: sam_throws,
            bridges,
        } = abstract_methods.into_iter().next()?;
        let sam_is_generic = !sam_erased.type_params.is_empty();
        let instantiated_descriptor = method_descriptor(&subst_params, &subst_ret);
        let interface = bounds.iter().map(Type::internal_symbol).find(|&name| {
            name != Symbol::OBJECT
                && (bounds.len() == 1 || is_erased_subtype(self, name, sam_erased.owner))
        })?;
        Some(FunctionalTarget {
            interface_name: interface.as_str().to_string(),
            sam_name: sam_erased.name.as_str().to_string(),
            sam_erased_descriptor: sam_erased.descriptor.as_str().to_string(),
            bridge_descriptors: bridges,
            sam_param_types: subst_params,
            sam_return_type: subst_ret,
            instantiated_descriptor,
            sam_throws,
            sam_is_generic,
        })
    }

    fn collect_interface_abstract_methods(
        &self,
        mut queue: std::collections::VecDeque<ClassType>,
    ) -> Vec<AbstractSam> {
        type SigKey = (Symbol, Vec<String>);
        let intersection = queue.len() > 1;
        let mut by_sig: AHashMap<SigKey, AbstractSam> = AHashMap::new();
        let mut implemented: AHashMap<SigKey, Symbol> = AHashMap::new();
        let mut visited: ahash::AHashSet<Symbol> = ahash::AHashSet::new();

        while let Some(cur) = queue.pop_front() {
            if !visited.insert(cur.internal_name) {
                continue;
            }
            let Some(cls) = self.get_class_sym(cur.internal_name) else {
                continue;
            };
            let subst = build_functional_type_param_subst(self, &cur);
            let instantiate = |ty: &Type| {
                if cur.is_raw {
                    ty.erasure()
                } else {
                    ty.substitute(&subst)
                }
            };
            for m in &cls.methods {
                if m.is_static()
                    || m.is_private()
                    || m.is_constructor()
                    || m.is_bridge_or_synthetic()
                {
                    continue;
                }
                let sp: Vec<Type> = m.params.iter().map(instantiate).collect();
                let sr = instantiate(&m.return_type);
                // JLS §9.8: public methods of `java.lang.Object` (`equals`, `hashCode`, `toString`)
                // do not count as SAM only when their instantiated (non-generic) signature matches!
                if m.type_params.is_empty()
                    && is_object_public_method_sig(m.name.as_str(), &sp, &sr)
                {
                    continue;
                }
                let st = m.throws.iter().map(instantiate).collect();
                let key = (
                    m.name,
                    sp.iter().map(|p| p.erasure().descriptor()).collect(),
                );
                if !m.is_abstract() {
                    // JLS §9.4.1: a superinterface default method does not hide a subinterface
                    // re-abstracted method (e.g. `Sink.OfInt.accept(int)` over `Sink.default accept(int)`).
                    let overridden_by_sub_abstract = by_sig.get(&key).is_some_and(|existing| {
                        is_erased_subtype(self, existing.method.owner, m.owner)
                    });
                    if !overridden_by_sub_abstract {
                        implemented.insert(key.clone(), m.owner);
                        by_sig.remove(&key);
                    }
                } else if implemented
                    .get(&key)
                    .is_none_or(|&impl_owner| is_erased_subtype(self, m.owner, impl_owner))
                {
                    if let Some(&impl_owner) = implemented.get(&key)
                        && is_erased_subtype(self, m.owner, impl_owner)
                    {
                        implemented.remove(&key);
                    }
                    if let Some(existing) = by_sig.get_mut(&key) {
                        if intersection
                            && existing.result != sr
                            && !(existing.result.is_reference()
                                && sr.is_reference()
                                && (crate::types::hierarchy::is_subtype(
                                    self,
                                    &sr,
                                    &existing.result,
                                ) || crate::types::hierarchy::is_subtype(
                                    self,
                                    &existing.result,
                                    &sr,
                                )))
                        {
                            return Vec::new();
                        }
                        existing.merge(self, m, sp, sr, st);
                    } else {
                        by_sig.insert(
                            key,
                            AbstractSam {
                                method: m.clone(),
                                params: sp,
                                result: sr,
                                throws: st,
                                bridges: Vec::new(),
                            },
                        );
                    }
                }
            }
            for iface in &cls.interfaces {
                let instantiated = instantiate(iface);
                if let Type::Class(ic) = instantiated {
                    queue.push_back(ic);
                }
            }
        }
        by_sig.into_values().collect()
    }

    /// Return `true` if `prefix` is a valid package or intermediate package prefix in source or classpath.
    #[must_use]
    pub fn package_prefix_exists(&self, prefix: &str) -> bool {
        if prefix.is_empty() {
            return false;
        }
        self.source_package_prefixes.contains(prefix)
            || self
                .dep_views
                .iter()
                .any(|v| v.package_prefixes.contains(prefix))
            || self.classpath.has_package_prefix(prefix)
    }

    /// Return `true` if JPMS module `name` exists in the source batch, `--module-path`, `ct.sym`, or JDK image.
    #[must_use]
    pub fn module_exists(&self, name: &str) -> bool {
        self.source_modules.contains_key(name) || self.classpath.has_module(name)
    }

    /// Return all internal package names exported by `exporter` to `reader` (unqualified or qualified).
    pub(crate) fn module_exports_to(&self, exporter: &str, reader: &str) -> Vec<String> {
        if let Some(src) = self.source_modules.get(exporter) {
            return src
                .exports
                .iter()
                .filter(|(_, to)| to.is_empty() || to.iter().any(|t| t == reader))
                .map(|(pkg, _)| pkg.clone())
                .collect();
        }
        self.classpath.direct_exports(exporter, Some(reader))
    }

    pub(crate) fn imported_packages(&self, file: FileId, name: &str) -> Vec<String> {
        let reader = self.file_modules.get(&file).map_or("", String::as_str);
        let mut packages = std::collections::BTreeSet::new();
        let mut seen = ahash::AHashSet::new();
        let mut pending = vec![name.to_owned()];
        while let Some(module) = pending.pop() {
            if !seen.insert(module.clone()) {
                continue;
            }
            packages.extend(self.module_exports_to(&module, reader));
            if let Some(src) = self.source_modules.get(&module) {
                pending.extend(src.transitive.iter().cloned());
            } else if let Some(info) = self.classpath.load_module_info(&module) {
                pending.extend(
                    info.requires
                        .iter()
                        .filter(|r| r.flags & 0x20 != 0)
                        .map(|r| r.module.clone()),
                );
            } else {
                pending.extend(self.classpath.automatic_peers(&module).cloned());
            }
        }
        packages.into_iter().collect()
    }

    /// Return the transitive `reads` set for source module `name` (excluding `name` itself).
    pub(crate) fn module_read_set(&self, name: &str) -> Vec<String> {
        if let Some(closure) = self.module_reads_closure.get(name) {
            let mut mods: Vec<String> = closure
                .iter()
                .filter(|m| m.as_str() != name)
                .cloned()
                .collect();
            mods.sort();
            return mods;
        }
        let mut seen = ahash::AHashSet::new();
        seen.insert(name.to_string());
        let mut pending = self.module_requires(name);
        if name != "java.base" {
            pending.push("java.base".to_string());
        }
        let mut out = Vec::new();
        while let Some(dep) = pending.pop() {
            if !seen.insert(dep.clone()) {
                continue;
            }
            if let Some(info) = self.source_modules.get(&dep) {
                pending.extend(info.transitive.iter().cloned());
            } else if let Some(info) = self.classpath.load_module_info(&dep) {
                pending.extend(
                    info.requires
                        .iter()
                        .filter(|r| r.flags & 0x20 != 0)
                        .map(|r| r.module.clone()),
                );
            } else {
                pending.extend(self.classpath.automatic_peers(&dep).cloned());
            }
            out.push(dep);
        }
        out.sort();
        out
    }

    /// Return direct `requires` dependencies of JPMS module `name` (source or binary).
    #[must_use]
    pub fn module_requires(&self, name: &str) -> Vec<String> {
        if let Some(src) = self.source_modules.get(name) {
            return src.requires.clone();
        }
        if let Some(bin) = self.classpath.load_module_info(name) {
            return bin.requires.iter().map(|r| r.module.clone()).collect();
        }
        Vec::new()
    }

    /// Resolve a field by name starting at `owner` and walking superinterfaces and superclasses (JLS §8.3).
    #[must_use]
    pub fn lookup_field(&self, owner: &ClassType, name: &str) -> Option<(FieldSymbol, Type)> {
        self.lookup_field_inner(owner, Symbol::intern(name), None, false)
            .ok()
            .flatten()
    }

    /// Resolve a field by name starting at `owner`, skipping inherited fields that are inaccessible
    /// to `owner` (private fields of supertypes or package-private fields from another package; JLS §8.3/§6.6.1).
    #[must_use]
    pub fn lookup_field_accessible(
        &self,
        owner: &ClassType,
        name: &str,
        from_class: &str,
    ) -> Option<(FieldSymbol, Type)> {
        self.lookup_field_accessible_ex(owner, name, from_class, false)
    }

    /// Resolve a field by name starting at `owner` with full JLS §6.6.1 / §6.6.2 accessibility checking
    /// (`is_super_access` is `true` for `super.f` and `Outer.super.f`).
    #[must_use]
    pub fn lookup_field_accessible_ex(
        &self,
        owner: &ClassType,
        name: &str,
        from_class: &str,
        is_super_access: bool,
    ) -> Option<(FieldSymbol, Type)> {
        self.lookup_field_inner(
            owner,
            Symbol::intern(name),
            Some(from_class),
            is_super_access,
        )
        .ok()
        .flatten()
    }

    // JLS 8.2. A package member lost by an intermediate subclass cannot
    // reappear when a later subclass returns to the declaring package.
    pub(super) fn inherits_package_member(&self, mut owner: Symbol, declaring: Symbol) -> bool {
        let package = declaring.rsplit_once('/').map_or("", |(p, _)| p);
        let mut seen = SmallSymbolSet::new();
        while owner != declaring {
            if owner.rsplit_once('/').map_or("", |(p, _)| p) != package || !seen.insert(owner) {
                return false;
            }
            let Some(parent) = self
                .get_class_sym(owner)
                .and_then(|c| c.super_class.as_ref().map(Type::internal_symbol))
            else {
                return false;
            };
            owner = parent;
        }
        true
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Zero-alloc owner fast path plus LIFO superinterface-before-superclass hierarchy walk"
    )]
    pub(super) fn lookup_field_inner(
        &self,
        owner: &ClassType,
        name: Symbol,
        from_class: Option<&str>,
        is_super_access: bool,
    ) -> Result<Option<(FieldSymbol, Type)>, ()> {
        let from_pkg = from_class.map(|fc| fc.rsplit_once('/').map_or("", |(p, _)| p));
        let is_field_accessible = |field: &FieldSymbol| -> bool {
            if let Some(fc) = from_class {
                let is_pub = (field.access_flags & 0x0001) != 0;
                let is_priv = (field.access_flags & 0x0002) != 0;
                let is_prot = (field.access_flags & 0x0004) != 0;
                let field_pkg = field.owner.rsplit_once('/').map_or("", |(p, _)| p);
                if is_pub {
                    true
                } else if is_priv {
                    let same_nest =
                        self.nest_host(field.owner) == self.nest_host(Symbol::intern(fc));
                    field.owner == owner.internal_name && same_nest
                } else if is_prot {
                    if field_pkg == from_pkg.unwrap_or("") {
                        return true;
                    }
                    // JLS §6.6.2: outside the declaring package, an enclosing class `S` of `fc`
                    // must be a subtype of `field.owner`; for non-static, non-super accesses,
                    // the qualifying type `owner` must also be a subtype of `S`.
                    let mut cur_opt = Some(Symbol::intern(fc));
                    while let Some(cur_sym) = cur_opt {
                        if is_erased_subtype(self, cur_sym, field.owner)
                            && (field.is_static()
                                || is_super_access
                                || is_erased_subtype(self, owner.internal_name, cur_sym))
                        {
                            return true;
                        }
                        cur_opt = self.get_class_sym(cur_sym).and_then(|c| c.enclosing_class);
                    }
                    false
                } else {
                    field_pkg == from_pkg.unwrap_or("")
                        && self.inherits_package_member(owner.internal_name, field.owner)
                }
            } else {
                true
            }
        };

        // Zero-alloc fast path: check `owner` directly before allocating BFS queue or visited set!
        let Some(owner_cls) = self.get_class_sym(owner.internal_name) else {
            return Ok(None);
        };
        let owner_is_raw = is_class_type_raw(self, &owner_cls, owner);
        let owner_subst = if owner_is_raw {
            None
        } else {
            build_class_subst(self, &owner_cls, owner)
        };
        if let Some(field) = owner_cls.find_field(name) {
            if !is_field_accessible(field) {
                return Ok(None);
            }
            let ty = if owner_is_raw {
                field.ty.erasure()
            } else if let Some(subst) = owner_subst.as_ref() {
                subst.apply(&field.ty)
            } else {
                field.ty.clone()
            };
            return Ok(Some((field.clone(), ty)));
        }

        // Only walk supertypes if `owner` actually has a superclass or interfaces.
        if owner_cls.super_class.is_none() && owner_cls.interfaces.is_empty() {
            return Ok(None);
        }

        let mut queue: SmallVec<ClassType, 8> = SmallVec::new();
        // Push superclass first so interfaces are checked before superclass (LIFO stack).
        if let Some(sc) = owner_cls.super_class.as_ref() {
            let inst = if owner_is_raw {
                sc.erasure()
            } else if let Some(subst) = owner_subst.as_ref() {
                subst.apply(sc)
            } else {
                sc.clone()
            };
            if let Type::Class(sc_ct) = inst {
                queue.push(sc_ct);
            }
        }
        for iface in &owner_cls.interfaces {
            let inst = if owner_is_raw {
                iface.erasure()
            } else if let Some(subst) = owner_subst.as_ref() {
                subst.apply(iface)
            } else {
                iface.clone()
            };
            if let Type::Class(ic) = inst {
                queue.push(ic);
            }
        }

        let mut visited = SmallSymbolSet::new();
        visited.insert(owner.internal_name);
        let mut found = None;
        while let Some(cur) = queue.pop() {
            if !visited.insert(cur.internal_name) {
                continue;
            }
            let Some(cls) = self.get_class_sym(cur.internal_name) else {
                continue;
            };
            let cur_is_raw = is_class_type_raw(self, &cls, &cur);
            let subst = if cur_is_raw {
                None
            } else {
                build_class_subst(self, &cls, &cur)
            };
            if let Some(field) = cls.find_field(name) {
                // A declaration hides farther declarations along this path.
                // Distinct paths may still yield two different inherited fields.
                if !is_field_accessible(field) {
                    continue;
                }
                if found.is_some() {
                    return Err(());
                }
                let ty = if cur_is_raw {
                    field.ty.erasure()
                } else if let Some(map) = subst.as_ref() {
                    map.apply(&field.ty)
                } else {
                    field.ty.clone()
                };
                found = Some((field.clone(), ty));
                continue;
            }
            if let Some(sc) = cls.super_class.as_ref() {
                let inst = if cur_is_raw {
                    sc.erasure()
                } else if let Some(map) = subst.as_ref() {
                    map.apply(sc)
                } else {
                    sc.clone()
                };
                if let Type::Class(sc_ct) = inst {
                    queue.push(sc_ct);
                }
            }
            for iface in &cls.interfaces {
                let inst = if cur_is_raw {
                    iface.erasure()
                } else if let Some(map) = subst.as_ref() {
                    map.apply(iface)
                } else {
                    iface.clone()
                };
                if let Type::Class(ic) = inst {
                    queue.push(ic);
                }
            }
        }
        Ok(found)
    }

    /// Collect all accessible candidate methods named `name` on `owner` and its supertypes (with substituted types).
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "BFS hierarchy walk handles raw erasure, method type-var tagging, lazy dedup, and covariant override precedence"
    )]
    pub fn collect_methods(&self, owner: &ClassType, name: &str) -> Vec<CandidateMethod> {
        let name_sym = Symbol::intern(name);
        let Some(owner_cls) = self.get_class_sym(owner.internal_name) else {
            return Vec::new();
        };
        let owner_is_iface = owner_cls.is_interface();
        let owner_cls_ref = Arc::clone(&owner_cls);
        let mut results: Vec<CandidateMethod> = Vec::new();
        // Lazily initialized only when >= 2 candidates with `name_sym` exist across the hierarchy,
        // avoiding `AHashMap` + `String` key allocations on the 90%+ single-candidate fast path.
        let mut seen_erased: Option<AHashMap<String, SmallVec<usize, 2>>> = None;

        // Helper closure to record a single candidate method with lazy override deduplication.
        let mut push_candidate = |cand: CandidateMethod| {
            if results.is_empty() {
                results.push(cand);
                return;
            }
            let map = seen_erased.get_or_insert_with(|| {
                let mut m: AHashMap<String, SmallVec<usize, 2>> = AHashMap::with_capacity(4);
                if let Some(first) = results.first() {
                    m.insert(
                        erased_params_key(&first.subst_params),
                        SmallVec::from([0usize]),
                    );
                }
                m
            });
            let param_key = erased_params_key(&cand.subst_params);
            let matched_idx = map.get(&param_key).and_then(|indices| {
                indices.iter().copied().find(|&idx| {
                    results.get(idx).is_some_and(|old| {
                        methods_override_equivalent_in_decl(
                            self,
                            &owner_cls_ref,
                            &old.symbol,
                            &cand.symbol,
                        )
                    })
                })
            });
            if let Some(existing_idx) = matched_idx {
                let from_iface = cand.owner_is_interface;
                let existing_from_iface = results
                    .get(existing_idx)
                    .is_some_and(|old| old.owner_is_interface);
                let old_strictly_narrower_return = results.get(existing_idx).is_some_and(|old| {
                    old.subst_return != cand.subst_return
                        && crate::types::hierarchy::is_subtype(
                            self,
                            &old.subst_return,
                            &cand.subst_return,
                        )
                        && !crate::types::hierarchy::is_subtype(
                            self,
                            &cand.subst_return,
                            &old.subst_return,
                        )
                });
                let should_replace = (existing_from_iface
                    && !from_iface
                    && !old_strictly_narrower_return
                    && (cand.symbol.owner != Symbol::OBJECT
                        || (!owner_is_iface && cand.symbol.is_public())))
                    || results.get(existing_idx).is_some_and(|old| {
                        (old.symbol.owner == Symbol::OBJECT
                            && !old.symbol.is_public()
                            && from_iface)
                            || (existing_from_iface
                                && from_iface
                                && cand.symbol.owner != old.symbol.owner
                                && is_erased_subtype(self, cand.symbol.owner, old.symbol.owner))
                            || (old.subst_return != cand.subst_return
                                && crate::types::hierarchy::is_subtype(
                                    self,
                                    &cand.subst_return,
                                    &old.subst_return,
                                )
                                && !crate::types::hierarchy::is_subtype(
                                    self,
                                    &old.subst_return,
                                    &cand.subst_return,
                                ))
                    });
                if should_replace && let Some(slot) = results.get_mut(existing_idx) {
                    // The slot can already include constraints from unrelated
                    // interfaces even when the new declaration overrides its owner.
                    let merged_throws = if existing_from_iface && from_iface {
                        intersect_throws(self, &slot.subst_throws, &cand.subst_throws)
                    } else {
                        cand.subst_throws
                    };
                    *slot = CandidateMethod {
                        subst_throws: merged_throws,
                        ..cand
                    };
                } else if existing_from_iface
                    && from_iface
                    && let Some(slot) = results.get_mut(existing_idx)
                    && !is_erased_subtype(self, slot.symbol.owner, cand.symbol.owner)
                    && !is_erased_subtype(self, cand.symbol.owner, slot.symbol.owner)
                {
                    slot.subst_throws =
                        intersect_throws(self, &slot.subst_throws, &cand.subst_throws);
                }
            } else {
                let idx = results.len();
                map.entry(param_key).or_default().push(idx);
                results.push(cand);
            }
        };

        // Fast path for constructors (`<init>`): constructors are never inherited!
        if name_sym == Symbol::INIT {
            let owner_is_raw = is_class_type_raw(self, &owner_cls, owner);
            let subst = if owner_is_raw {
                None
            } else {
                build_class_subst(self, &owner_cls, owner)
            };
            if let Some(indices) = owner_cls.method_indices_by_name(Symbol::INIT) {
                for &idx in indices {
                    if let Some(m) = owner_cls.methods.get(idx as usize)
                        && !m.is_bridge_or_synthetic()
                    {
                        push_candidate(instantiate_candidate_method(
                            m,
                            owner_is_iface,
                            owner_is_raw,
                            subst.as_ref(),
                        ));
                    }
                }
            } else {
                for m in &owner_cls.methods {
                    if m.name == Symbol::INIT && !m.is_bridge_or_synthetic() {
                        push_candidate(instantiate_candidate_method(
                            m,
                            owner_is_iface,
                            owner_is_raw,
                            subst.as_ref(),
                        ));
                    }
                }
            }
            return results;
        }

        let mut queue: SmallVec<ClassType, 8> = SmallVec::new();
        queue.push(owner.clone());
        let mut head = 0usize;
        let mut visited = SmallSymbolSet::new();
        let mut first_cls = Some(owner_cls);

        while let Some(cur) = queue.get(head).cloned() {
            head += 1;
            if !visited.insert(cur.internal_name) {
                continue;
            }
            let Some(cls) = first_cls
                .take()
                .or_else(|| self.get_class_sym(cur.internal_name))
            else {
                continue;
            };
            let cur_is_raw = is_class_type_raw(self, &cls, &cur);
            let has_supers = cls.super_class.is_some() || !cls.interfaces.is_empty();
            let indexed_slice = cls.method_indices_by_name(name_sym);
            let has_potential_methods = indexed_slice.is_none_or(|s| !s.is_empty());
            let subst = if !cur_is_raw && (has_potential_methods || has_supers) {
                build_class_subst(self, &cls, &cur)
            } else {
                None
            };
            let inherited = |m: &MethodSymbol| {
                cur.internal_name == owner.internal_name
                    || (!(m.is_private() || m.is_static() && cls.is_interface())
                        && (m.is_public()
                            || m.is_protected()
                            || self.inherits_package_member(owner.internal_name, m.owner)))
            };
            if let Some(indices) = indexed_slice {
                for &idx in indices {
                    let Some(m) = cls.methods.get(idx as usize) else {
                        continue;
                    };
                    if m.is_bridge_or_synthetic() {
                        continue;
                    }
                    if !inherited(m) {
                        continue;
                    }
                    // JLS §9.2: interfaces implicitly inherit only `public` methods of `java.lang.Object`.
                    if owner_is_iface && cur.internal_name == Symbol::OBJECT && !m.is_public() {
                        continue;
                    }
                    push_candidate(instantiate_candidate_method(
                        m,
                        cls.is_interface(),
                        cur_is_raw,
                        subst.as_ref(),
                    ));
                }
            } else {
                for m in &cls.methods {
                    if m.name != name_sym || m.is_bridge_or_synthetic() {
                        continue;
                    }
                    if !inherited(m) {
                        continue;
                    }
                    if owner_is_iface && cur.internal_name == Symbol::OBJECT && !m.is_public() {
                        continue;
                    }
                    push_candidate(instantiate_candidate_method(
                        m,
                        cls.is_interface(),
                        cur_is_raw,
                        subst.as_ref(),
                    ));
                }
            }
            if let Some(sc) = cls.super_class.as_ref() {
                let inst = if cur_is_raw {
                    sc.erasure()
                } else if let Some(map) = subst.as_ref() {
                    map.apply(sc)
                } else {
                    sc.clone()
                };
                if let Type::Class(mut sc_ct) = inst {
                    if cur_is_raw {
                        sc_ct.is_raw = true;
                    }
                    queue.push(sc_ct);
                }
            }
            for iface in &cls.interfaces {
                let inst = if cur_is_raw {
                    iface.erasure()
                } else if let Some(map) = subst.as_ref() {
                    map.apply(iface)
                } else {
                    iface.clone()
                };
                if let Type::Class(mut ic) = inst {
                    if cur_is_raw {
                        ic.is_raw = true;
                    }
                    queue.push(ic);
                }
            }
            // Interfaces implicitly inherit public methods of `java.lang.Object`.
            if cls.is_interface() && !visited.contains(Symbol::OBJECT) {
                queue.push(ClassType::simple_sym(Symbol::OBJECT));
            }
        }
        results
    }
}

/// Zero-heap-allocation visited-symbol set for shallow class hierarchy walks (`<= 8` classes),
/// transparently spilling to an [`ahash::AHashSet`] on deeper hierarchies.
struct SmallSymbolSet {
    inline: SmallVec<Symbol, 8>,
    overflow: Option<ahash::AHashSet<Symbol>>,
}

impl SmallSymbolSet {
    #[inline]
    fn new() -> Self {
        Self {
            inline: SmallVec::new(),
            overflow: None,
        }
    }

    #[inline]
    fn insert(&mut self, sym: Symbol) -> bool {
        if let Some(set) = &mut self.overflow {
            return set.insert(sym);
        }
        if self.inline.contains(&sym) {
            return false;
        }
        if self.inline.len() < 8 {
            self.inline.push(sym);
            return true;
        }
        let mut set = ahash::AHashSet::with_capacity(16);
        set.extend(self.inline.iter().copied());
        set.insert(sym);
        self.overflow = Some(set);
        true
    }

    #[inline]
    fn contains(&self, sym: Symbol) -> bool {
        if let Some(set) = &self.overflow {
            set.contains(&sym)
        } else {
            self.inline.contains(&sym)
        }
    }
}

fn erased_params_key(params: &[Type]) -> String {
    let mut out = String::with_capacity(params.len() * 16);
    for p in params {
        p.append_descriptor(&mut out);
    }
    out
}

/// Return `true` if `a` and `b` are override-equivalent (rather than two distinct overloads whose
/// instantiated parameter types only happen to collide after substituting `owner_cls`'s type args).
fn methods_override_equivalent_in_decl(
    table: &SymbolTable,
    owner_cls: &ClassSymbol,
    a: &MethodSymbol,
    b: &MethodSymbol,
) -> bool {
    if a.owner == b.owner {
        return a.descriptor == b.descriptor;
    }
    if a.is_static() != b.is_static() {
        return false;
    }
    let a_erased = erased_params_key(&a.params);
    let b_erased = erased_params_key(&b.params);
    if a_erased == b_erased {
        return true;
    }
    let project_params = |from_cls: &ClassSymbol, method: &MethodSymbol| -> String {
        let from_ct = default_class_type_with_owner(table, from_cls);
        let Some(proj) = crate::types::hierarchy::project_supertype(table, &from_ct, method.owner)
        else {
            return erased_params_key(&method.params);
        };
        if proj.is_raw {
            return erased_params_key(&method.params);
        }
        let subst = crate::types::hierarchy::build_type_param_subst(table, &proj);
        if subst.is_empty() {
            return erased_params_key(&method.params);
        }
        let adapted: SmallVec<Type, 4> =
            method.params.iter().map(|p| p.substitute(&subst)).collect();
        erased_params_key(&adapted)
    };
    if is_erased_subtype(table, a.owner, b.owner)
        && let Some(a_cls) = table.get_class_sym(a.owner)
    {
        return a_erased == project_params(&a_cls, b);
    }
    if is_erased_subtype(table, b.owner, a.owner)
        && let Some(b_cls) = table.get_class_sym(b.owner)
    {
        return b_erased == project_params(&b_cls, a);
    }
    project_params(owner_cls, a) == project_params(owner_cls, b)
}

/// Return `true` if `internal_name` denotes a local or anonymous class (`...$1...`).
fn is_local_or_anon_internal_name(internal_name: Symbol) -> bool {
    internal_name
        .as_str()
        .rsplit_once('$')
        .is_some_and(|(_, tail)| tail.as_bytes().first().is_some_and(u8::is_ascii_digit))
}

/// Return `true` if `class_ty` is raw per JLS §4.8, including a non-static member class of a
/// generic enclosing type whose enclosing type arguments were omitted (e.g. `ClassSpecializer.Factory`).
/// Local and anonymous classes cannot be written with an enclosing type qualification and are never
/// made raw by an enclosing generic class.
fn is_class_type_raw(table: &SymbolTable, cls: &ClassSymbol, class_ty: &ClassType) -> bool {
    if class_ty.is_raw || (!cls.type_params.is_empty() && class_ty.args.is_empty()) {
        return true;
    }
    if let Some(owner) = class_ty.owner.as_deref() {
        if let Some(ocls) = table.get_class_sym(owner.internal_name) {
            return is_class_type_raw(table, &ocls, owner);
        }
        return owner.is_raw;
    }
    if cls.is_inner_class() && !is_local_or_anon_internal_name(cls.internal_name) {
        let mut enc_opt = cls.enclosing_class;
        while let Some(enc) = enc_opt {
            if is_local_or_anon_internal_name(enc) {
                break;
            }
            let Some(ec) = table.get_class_sym(enc) else {
                break;
            };
            if !ec.type_params.is_empty() {
                return true;
            }
            if !ec.is_inner_class() {
                break;
            }
            enc_opt = ec.enclosing_class;
        }
    }
    false
}

enum ClassSubst {
    Flat(AHashMap<Symbol, Type>),
    Scoped {
        scoped: AHashMap<(Symbol, Symbol), Type>,
        fallback: AHashMap<Symbol, Type>,
    },
}

impl ClassSubst {
    fn apply(&self, ty: &Type) -> Type {
        match self {
            Self::Flat(map) => ty.substitute(map),
            Self::Scoped { scoped, fallback } => {
                ty.substitute_scoped(scoped, fallback, Some(METHOD_TYPE_VAR_TAG))
            }
        }
    }

    fn without_method_params(&self, tps: &[TypeParamSymbol]) -> Option<Self> {
        match self {
            Self::Flat(map) => {
                let mut m = map.clone();
                for tp in tps {
                    m.remove(&tp.name);
                }
                (!m.is_empty()).then_some(Self::Flat(m))
            }
            Self::Scoped { scoped, fallback } => {
                let mut fb = fallback.clone();
                for tp in tps {
                    fb.remove(&tp.name);
                }
                Some(Self::Scoped {
                    scoped: scoped.clone(),
                    fallback: fb,
                })
            }
        }
    }
}

fn collect_scoped_owner_subst(
    table: &SymbolTable,
    class_ty: &ClassType,
    out: &mut AHashMap<(Symbol, Symbol), Type>,
) {
    if let Some(owner) = class_ty.owner.as_deref() {
        collect_scoped_owner_subst(table, owner, out);
    }
    let Some(cls) = table.get_class_sym(class_ty.internal_name) else {
        return;
    };
    if cls.type_params.is_empty() {
        return;
    }
    if class_ty.is_raw || class_ty.args.is_empty() {
        for tp in &cls.type_params {
            out.insert((cls.internal_name, tp.name), tp.upper_bound().erasure());
        }
        return;
    }
    let captured = crate::types::hierarchy::capture_conversion(table, class_ty);
    for (tp, arg) in cls.type_params.iter().zip(captured.args.iter()) {
        let subst_ty = match arg {
            TypeArg::Exact(t) => t.clone(),
            TypeArg::Wildcard { upper, lower } => Type::TypeVar(TypeVar {
                name: tp.name,
                owner: cls.internal_name,
                upper_bound: upper.clone().unwrap_or_else(|| Arc::new(tp.upper_bound())),
                lower_bound: Some(Arc::new(lower.as_deref().cloned().unwrap_or(Type::Null))),
                capture_id: TypeVar::next_capture_id(),
            }),
        };
        out.insert((cls.internal_name, tp.name), subst_ty);
    }
}

fn build_class_subst(
    table: &SymbolTable,
    cls: &ClassSymbol,
    class_ty: &ClassType,
) -> Option<ClassSubst> {
    if cls.type_params.is_empty() && class_ty.owner.is_none() {
        return None;
    }
    let mut map = if let Some(owner) = &class_ty.owner {
        crate::types::hierarchy::build_type_param_subst(table, owner)
    } else {
        AHashMap::with_capacity(cls.type_params.len())
    };
    if cls.type_params.is_empty() {
        return (!map.is_empty()).then_some(ClassSubst::Flat(map));
    }
    let has_shadow =
        class_ty.owner.is_some() && cls.type_params.iter().any(|tp| map.contains_key(&tp.name));
    if class_ty.is_raw || class_ty.args.is_empty() {
        for tp in &cls.type_params {
            map.insert(tp.name, tp.upper_bound().erasure());
        }
    } else {
        let captured = crate::types::hierarchy::capture_conversion(table, class_ty);
        for (tp, arg) in cls.type_params.iter().zip(captured.args.iter()) {
            let subst_ty = match arg {
                TypeArg::Exact(t) => t.clone(),
                TypeArg::Wildcard { upper, lower } => Type::TypeVar(TypeVar {
                    name: tp.name,
                    owner: cls.internal_name,
                    upper_bound: upper.clone().unwrap_or_else(|| Arc::new(tp.upper_bound())),
                    lower_bound: Some(Arc::new(lower.as_deref().cloned().unwrap_or(Type::Null))),
                    capture_id: TypeVar::next_capture_id(),
                }),
            };
            map.insert(tp.name, subst_ty);
        }
    }
    if has_shadow {
        let mut scoped = AHashMap::with_capacity(map.len() + cls.type_params.len());
        collect_scoped_owner_subst(table, class_ty, &mut scoped);
        Some(ClassSubst::Scoped {
            scoped,
            fallback: map,
        })
    } else {
        Some(ClassSubst::Flat(map))
    }
}

fn instantiate_candidate_method(
    m: &MethodSymbol,
    owner_is_interface: bool,
    cur_is_raw: bool,
    subst: Option<&ClassSubst>,
) -> CandidateMethod {
    let m_names: SmallVec<Symbol, 4> = m.type_params.iter().map(|tp| tp.name).collect();
    let m_owner = m
        .type_params
        .first()
        .filter(|tp| !tp.span.file.is_synthetic())
        .map(|tp| crate::sema::enter::method_variable_owner(&m.owner, tp.span));
    let tag_m = |ty: &Type| ty.tag_type_vars_scoped(&m_names, m_owner, METHOD_TYPE_VAR_TAG);
    let m_subst = if !m.is_static() && !cur_is_raw && !m_names.is_empty() {
        subst.and_then(|s| s.without_method_params(&m.type_params))
    } else {
        None
    };

    let (params, ret) = if m.is_static() {
        // Static methods never depend on class type parameters and are never erased by raw qualifiers.
        if m_names.is_empty() {
            (m.params.clone(), m.return_type.clone())
        } else {
            (m.params.iter().map(&tag_m).collect(), tag_m(&m.return_type))
        }
    } else if cur_is_raw {
        (
            m.params.iter().map(Type::erasure).collect(),
            m.return_type.erasure(),
        )
    } else if m_names.is_empty() {
        if let Some(map) = subst {
            (
                m.params.iter().map(|p| map.apply(p)).collect(),
                map.apply(&m.return_type),
            )
        } else {
            (m.params.clone(), m.return_type.clone())
        }
    } else {
        // Method type parameters shadow class type parameters of the same name and are tagged
        // with `METHOD_TYPE_VAR_TAG` BEFORE receiver substitution so caller type variables of the
        // same name are never captured!
        if let Some(ms) = m_subst.as_ref() {
            (
                m.params.iter().map(|p| ms.apply(&tag_m(p))).collect(),
                ms.apply(&tag_m(&m.return_type)),
            )
        } else {
            (m.params.iter().map(&tag_m).collect(), tag_m(&m.return_type))
        }
    };
    let throws: Vec<Type> = if m.throws.is_empty() {
        Vec::new()
    } else if m.is_static() {
        if m_names.is_empty() {
            m.throws.clone()
        } else {
            m.throws.iter().map(&tag_m).collect()
        }
    } else if cur_is_raw {
        m.throws.iter().map(Type::erasure).collect()
    } else if m_names.is_empty() {
        if let Some(map) = subst {
            m.throws.iter().map(|t| map.apply(t)).collect()
        } else {
            m.throws.clone()
        }
    } else if let Some(ms) = m_subst.as_ref() {
        m.throws.iter().map(|t| ms.apply(&tag_m(t))).collect()
    } else {
        m.throws.iter().map(&tag_m).collect()
    };
    let mut symbol = m.clone_for_candidate();
    if !symbol.type_params.is_empty() {
        if !m.is_static() && cur_is_raw {
            for tp in &mut symbol.type_params {
                tp.bounds = tp.bounds.iter().map(Type::erasure).collect();
            }
        } else if let Some(ms) = m_subst.as_ref() {
            for tp in &mut symbol.type_params {
                tp.bounds = tp.bounds.iter().map(|b| ms.apply(&tag_m(b))).collect();
            }
        } else {
            for tp in &mut symbol.type_params {
                tp.bounds = tp.bounds.iter().map(&tag_m).collect();
            }
        }
    }
    CandidateMethod {
        symbol,
        owner_is_interface,
        subst_params: params,
        subst_return: ret,
        subst_throws: throws,
    }
}

/// JLS §9.4.1.3 / §9.9: intersect two `throws` clauses from incomparable superinterfaces.
/// Keeps every exception from `a` that is a subtype of some exception in `b`, and vice versa.
pub(super) fn intersect_throws(table: &SymbolTable, a: &[Type], b: &[Type]) -> Vec<Type> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for ta in a {
        if b.iter()
            .any(|tb| crate::types::hierarchy::is_subtype(table, ta, tb))
            && !out.contains(ta)
        {
            out.push(ta.clone());
        }
    }
    for tb in b {
        if a.iter()
            .any(|ta| crate::types::hierarchy::is_subtype(table, tb, ta))
            && !out.contains(tb)
        {
            out.push(tb.clone());
        }
    }
    out
}

/// Return `true` if `ty` is a Java checked exception type (a subtype of `java.lang.Throwable`
/// that is NOT a subtype of `java.lang.RuntimeException` or `java.lang.Error`, JLS §11.1.1).
#[must_use]
pub fn is_checked_exception(table: &SymbolTable, ty: &Type) -> bool {
    if ty.is_error() || matches!(ty, Type::Null | Type::Void | Type::Primitive(_)) {
        return false;
    }
    if !crate::types::hierarchy::is_subtype(table, ty, &Type::throwable()) {
        return false;
    }
    !crate::types::hierarchy::is_subtype(table, ty, &Type::class("java/lang/RuntimeException"))
        && !crate::types::hierarchy::is_subtype(table, ty, &Type::class("java/lang/Error"))
}

/// Return `true` if `thrown` is caught or declared by at least one type in `allowed`.
#[must_use]
pub fn is_exception_covered(table: &SymbolTable, thrown: &Type, allowed: &[Type]) -> bool {
    allowed
        .iter()
        .any(|a| a.is_error() || crate::types::hierarchy::is_subtype(table, thrown, a))
}

/// Owner tag attached to callee method type variables in [`CandidateMethod`] so method type
/// substitution never captures caller type variables that happen to share the same name.
pub const METHOD_TYPE_VAR_TAG: Symbol = Symbol::METHOD_TYPE_VAR_TAG;

/// A method candidate collected during overload resolution with receiver type substitutions applied.
#[derive(Clone, Debug)]
pub struct CandidateMethod {
    /// Original declaring method symbol.
    pub symbol: MethodSymbol,
    /// Whether the declaring owner is an interface.
    pub owner_is_interface: bool,
    /// Parameter types substituted with the receiver's class type arguments.
    pub subst_params: Vec<Type>,
    /// Return type substituted with the receiver's class type arguments.
    pub subst_return: Type,
    /// `throws` types substituted with the receiver's class type arguments (method type vars tagged).
    pub subst_throws: Vec<Type>,
}

fn is_object_public_method_sig(name: &str, params: &[Type], ret: &Type) -> bool {
    match name {
        "toString" => params.is_empty() && ret.is_string(),
        "equals" => {
            matches!(params, [p] if p.is_object())
                && *ret == Type::Primitive(crate::ast::PrimitiveKind::Boolean)
        }
        "hashCode" => params.is_empty() && *ret == Type::Primitive(crate::ast::PrimitiveKind::Int),
        _ => false,
    }
}

impl TypeHierarchy for SymbolTable {
    fn super_class_name(&self, internal_name: Symbol) -> Option<Symbol> {
        self.with_class_sym(internal_name, |cls| {
            cls.super_class.as_ref().map(Type::internal_symbol)
        })
        .flatten()
    }

    fn interface_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        self.with_class_sym(internal_name, |cls| {
            cls.interfaces.iter().map(Type::internal_symbol).collect()
        })
        .unwrap_or_default()
    }

    fn type_param_names(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        self.with_class_sym(internal_name, |cls| {
            cls.type_params.iter().map(|tp| tp.name).collect()
        })
        .unwrap_or_default()
    }

    fn has_type_params(&self, internal_name: Symbol) -> bool {
        self.with_class_sym(internal_name, |cls| !cls.type_params.is_empty())
            .unwrap_or(false)
    }

    fn type_param_bounds(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
        self.with_class_sym(internal_name, |cls| {
            cls.type_params
                .iter()
                .map(TypeParamSymbol::upper_bound)
                .collect()
        })
        .unwrap_or_default()
    }

    fn super_class_type(&self, internal_name: Symbol) -> Option<Type> {
        self.with_class_sym(internal_name, |cls| cls.super_class.clone())
            .flatten()
    }

    fn interface_types(&self, internal_name: Symbol) -> SmallVec<Type, 4> {
        self.with_class_sym(internal_name, |cls| {
            cls.interfaces.iter().cloned().collect()
        })
        .unwrap_or_default()
    }

    fn is_interface(&self, internal_name: Symbol) -> bool {
        self.with_class_sym(internal_name, ClassSymbol::is_interface)
            .unwrap_or(false)
    }

    fn is_final(&self, internal_name: Symbol) -> bool {
        self.with_class_sym(internal_name, ClassSymbol::is_final)
            .unwrap_or(false)
    }

    fn permitted_subclasses(&self, internal_name: Symbol) -> SmallVec<Symbol, 4> {
        self.with_class_sym(internal_name, |cls| {
            cls.permitted_subclasses
                .iter()
                .map(|s| Symbol::intern(s))
                .collect()
        })
        .unwrap_or_default()
    }

    fn cached_is_erased_subtype(&self, sub: Symbol, sup: Symbol) -> Option<bool> {
        if !self.ancestors_ready {
            return None;
        }
        if let Some(&id) = self.source_class_ids.get(&sub) {
            return self
                .source_ancestors
                .get(id.index())
                .map(|opt| opt.as_ref().is_some_and(|set| set.contains(&sup)));
        }
        if let DependencyAncestors::Found(dep_anc) = self.lookup_dependency_ancestors(sub) {
            return Some(dep_anc.is_some_and(|set| set.contains(&sup)));
        }
        if let Some(entry) = self.binary_ancestors.get(&sub) {
            return Some(entry.as_ref().is_some_and(|set| set.contains(&sup)));
        }
        let Some(cls) = self.get_class_sym(sub) else {
            return Some(false);
        };
        let set = self.compute_strict_ancestors_for_cls(&cls);
        let hit = set.contains(&sup);
        if !cls.is_source {
            let stored = (!set.is_empty()).then(|| Arc::new(set));
            self.binary_ancestors.insert(sub, stored);
        }
        Some(hit)
    }
}

fn java_str_to_symbol(s: &JavaStr) -> Symbol {
    if let Ok(rust_str) = std::str::from_utf8(s.as_bytes()) {
        Symbol::intern(rust_str)
    } else {
        Symbol::intern(&s.to_rust_string())
    }
}

/// Bridge [`SymbolTable`] directly into `ristretto_classfile`'s `compute_stack_maps` verifier context!
impl VerificationContext for SymbolTable {
    fn verify_member_access(&self, _access: &MemberAccess<'_>) -> VerifyResult<()> {
        Ok(())
    }

    fn checks_member_access(&self) -> bool {
        false
    }

    fn is_subclass(&self, subclass: &JavaStr, superclass: &JavaStr) -> VerifyResult<bool> {
        if subclass == superclass || superclass.as_bytes() == b"java/lang/Object" {
            return Ok(true);
        }
        Ok(is_erased_subtype(
            self,
            java_str_to_symbol(subclass),
            java_str_to_symbol(superclass),
        ))
    }

    fn is_assignable(&self, target: &JavaStr, source: &JavaStr) -> VerifyResult<bool> {
        if target == source || target.as_bytes() == b"java/lang/Object" {
            return Ok(true);
        }
        let target_sym = java_str_to_symbol(target);
        let source_sym = java_str_to_symbol(source);
        // JVMS §4.10.1.2: bytecode verifier treats interface targets as assignable from any reference type.
        if !target.as_bytes().starts_with(b"[")
            && self
                .with_class_sym(target_sym, ClassSymbol::is_interface)
                .unwrap_or(false)
        {
            return Ok(true);
        }
        Ok(is_erased_subtype(self, source_sym, target_sym))
    }

    fn common_superclass(&self, class1: &JavaStr, class2: &JavaStr) -> VerifyResult<JavaString> {
        if class1 == class2 {
            return Ok(class1.to_owned());
        }
        if class1.as_bytes() == b"java/lang/Object" || class2.as_bytes() == b"java/lang/Object" {
            return Ok(JavaString::from("java/lang/Object"));
        }
        let common =
            common_superclass(self, java_str_to_symbol(class1), java_str_to_symbol(class2));
        Ok(JavaString::from(common.as_str()))
    }
}

/// Convert [`ModifierFlags`] + declaration context into JVM class access flags (`u16`).
#[must_use]
pub const fn class_access_flags(mods: ModifierFlags, kind: ClassKind) -> u16 {
    let mut flags = 0u16;
    if mods.contains(ModifierFlags::PUBLIC) {
        flags |= 0x0001;
    }
    if mods.contains(ModifierFlags::FINAL) || matches!(kind, ClassKind::Record) {
        flags |= 0x0010;
    }
    match kind {
        ClassKind::Interface => {
            flags |= 0x0200 | 0x0400; // ACC_INTERFACE | ACC_ABSTRACT
        }
        ClassKind::Annotation => {
            flags |= 0x0200 | 0x0400 | 0x2000; // ACC_INTERFACE | ACC_ABSTRACT | ACC_ANNOTATION
        }
        ClassKind::Enum => {
            flags |= 0x0020 | 0x4000; // ACC_SUPER | ACC_ENUM
            if mods.contains(ModifierFlags::ABSTRACT) {
                flags |= 0x0400;
            }
        }
        ClassKind::Class | ClassKind::Record => {
            flags |= 0x0020; // ACC_SUPER
            if mods.contains(ModifierFlags::ABSTRACT) {
                flags |= 0x0400;
            }
        }
    }
    flags
}

/// Convert [`ModifierFlags`] into JVM field access flags (`u16`).
#[must_use]
pub const fn field_access_flags(mods: ModifierFlags, in_interface: bool) -> u16 {
    let mut flags = 0u16;
    if in_interface {
        // Interface fields are implicitly `public static final` (JLS §9.3).
        flags |= 0x0001 | 0x0008 | 0x0010;
    }
    if mods.contains(ModifierFlags::PUBLIC) {
        flags |= 0x0001;
    }
    if mods.contains(ModifierFlags::PRIVATE) {
        flags |= 0x0002;
    }
    if mods.contains(ModifierFlags::PROTECTED) {
        flags |= 0x0004;
    }
    if mods.contains(ModifierFlags::STATIC) {
        flags |= 0x0008;
    }
    if mods.contains(ModifierFlags::FINAL) {
        flags |= 0x0010;
    }
    if mods.contains(ModifierFlags::VOLATILE) {
        flags |= 0x0040;
    }
    if mods.contains(ModifierFlags::TRANSIENT) {
        flags |= 0x0080;
    }
    flags
}

/// Convert [`ModifierFlags`] into JVM method access flags (`u16`).
#[must_use]
pub const fn method_access_flags(
    mods: ModifierFlags,
    in_interface: bool,
    has_body: bool,
    is_varargs: bool,
) -> u16 {
    let mut flags = 0u16;
    if mods.contains(ModifierFlags::PUBLIC) {
        flags |= 0x0001;
    }
    if mods.contains(ModifierFlags::PRIVATE) {
        flags |= 0x0002;
    }
    if mods.contains(ModifierFlags::PROTECTED) {
        flags |= 0x0004;
    }
    if in_interface && !mods.contains(ModifierFlags::PRIVATE) {
        flags |= 0x0001; // Interface non-private methods are implicitly `public`.
    }
    if mods.contains(ModifierFlags::STATIC) {
        flags |= 0x0008;
    }
    if mods.contains(ModifierFlags::FINAL) {
        flags |= 0x0010;
    }
    if mods.contains(ModifierFlags::SYNCHRONIZED) {
        flags |= 0x0020;
    }
    if is_varargs {
        flags |= 0x0080;
    }
    if mods.contains(ModifierFlags::NATIVE) {
        flags |= 0x0100;
    }
    if mods.contains(ModifierFlags::ABSTRACT)
        || (in_interface
            && !has_body
            && !mods.contains(ModifierFlags::STATIC)
            && !mods.contains(ModifierFlags::PRIVATE))
    {
        flags |= 0x0400;
    }
    if mods.contains(ModifierFlags::STRICTFP) {
        flags |= 0x0800;
    }
    flags
}

/// Format a type argument list for internal display/lookup.
#[must_use]
pub fn make_type_var_map(params: &[TypeParamSymbol], owner: Symbol) -> AHashMap<Symbol, Type> {
    let mut map = AHashMap::with_capacity(params.len());
    for tp in params {
        map.insert(
            tp.name,
            Type::TypeVar(TypeVar {
                name: tp.name,
                owner,
                lower_bound: None,
                upper_bound: Arc::new(tp.upper_bound()),
                capture_id: 0,
            }),
        );
    }
    map
}

/// Build the ground-target type parameter substitution map for a functional interface (JLS §9.9),
/// mapping `? super L` to `L` and `? extends U` to `U`.
fn build_functional_type_param_subst(
    table: &SymbolTable,
    class_ty: &ClassType,
) -> AHashMap<Symbol, Type> {
    let mut map = if let Some(owner) = &class_ty.owner {
        crate::types::hierarchy::build_type_param_subst(table, owner)
    } else {
        AHashMap::new()
    };
    let Some(cls) = table.get_class_sym(class_ty.internal_name) else {
        return map;
    };
    if class_ty.is_raw || class_ty.args.is_empty() {
        for tp in &cls.type_params {
            map.insert(tp.name, tp.upper_bound().erasure());
        }
        return map;
    }
    for (tp, arg) in cls.type_params.iter().zip(class_ty.args.iter()) {
        let ground = match arg {
            TypeArg::Exact(t) => t.clone(),
            TypeArg::Wildcard { lower: Some(l), .. } => l.as_ref().clone(),
            TypeArg::Wildcard { upper: Some(u), .. } => u.as_ref().clone(),
            TypeArg::Wildcard {
                upper: None,
                lower: None,
            } => tp.upper_bound(),
        };
        map.insert(tp.name, ground);
    }
    map
}

/// Convert a type argument into a `TypeArg` bound for raw vs generic class usage.
#[must_use]
pub fn default_class_type(cls: &ClassSymbol) -> Type {
    if cls.type_params.is_empty() {
        Type::class_sym(cls.internal_name)
    } else {
        let args: Vec<TypeArg> = cls
            .type_params
            .iter()
            .map(|tp| {
                TypeArg::Exact(Type::TypeVar(TypeVar {
                    name: tp.name,
                    owner: cls.internal_name,
                    lower_bound: None,
                    upper_bound: Arc::new(tp.upper_bound()),
                    capture_id: 0,
                }))
            })
            .collect();
        Type::Class(ClassType::parameterized(cls.internal_name, args))
    }
}

/// Build the default parameterized [`ClassType`] for `cls`, chaining enclosing outer class type
/// parameters via `owner` when `cls` is a non-static inner class.
#[must_use]
pub fn default_class_type_with_owner(table: &SymbolTable, cls: &ClassSymbol) -> ClassType {
    let mut ct = match default_class_type(cls) {
        Type::Class(c) => c,
        _ => ClassType::simple_sym(cls.internal_name),
    };
    if cls.is_inner_class()
        && let Some(enc_name) = cls.enclosing_class
        && let Some(enc_cls) = table.get_class_sym(enc_name)
    {
        let owner_ct = default_class_type_with_owner(table, &enc_cls);
        if !owner_ct.args.is_empty() || owner_ct.owner.is_some() {
            ct.owner = Some(Arc::new(owner_ct));
        }
    }
    ct
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classpath::class_reader::{
        BinaryAnnotation, BinaryAnnotationValue, BinaryConstValue, BinaryFieldInfo,
        BinaryInnerClass, BinaryMethodInfo, BinaryRecordComponent,
    };
    use std::collections::BTreeMap;

    fn bare_binary(internal_name: &str, access_flags: u16) -> BinaryClassInfo {
        BinaryClassInfo {
            internal_name: internal_name.to_string(),
            module_name: Some("java.base".to_string()),
            super_name: Some("java/lang/Object".to_string()),
            interfaces: Vec::new(),
            access_flags,
            major_version: 52,
            signature: None,
            fields: Vec::new(),
            methods: Vec::new(),
            inner_classes: Vec::new(),
            record_components: Vec::new(),
            permitted_subclasses: Vec::new(),
            nest_host: None,
            nest_members: Vec::new(),
            module: None,
            deprecated: false,
            annotations: Vec::new(),
        }
    }

    #[test]
    fn test_class_symbol_from_binary_annotations_and_constants() {
        let mut info = bare_binary("pkg/MyAnn", 0x2601);
        info.annotations = vec![
            BinaryAnnotation {
                type_name: "java/lang/Deprecated".to_string(),
                values: BTreeMap::new(),
            },
            BinaryAnnotation {
                type_name: "java/lang/FunctionalInterface".to_string(),
                values: BTreeMap::new(),
            },
            BinaryAnnotation {
                type_name: "java/lang/annotation/Documented".to_string(),
                values: BTreeMap::new(),
            },
            BinaryAnnotation {
                type_name: "java/lang/annotation/Inherited".to_string(),
                values: BTreeMap::new(),
            },
            BinaryAnnotation {
                type_name: "java/lang/annotation/Repeatable".to_string(),
                values: BTreeMap::from([(
                    "value".to_string(),
                    BinaryAnnotationValue::Class("Lpkg/Container;".to_string()),
                )]),
            },
            BinaryAnnotation {
                type_name: "java/lang/annotation/Target".to_string(),
                values: BTreeMap::from([(
                    "value".to_string(),
                    BinaryAnnotationValue::Array(vec![
                        BinaryAnnotationValue::Enum(
                            "java/lang/annotation/ElementType".to_string(),
                            "TYPE".to_string(),
                        ),
                        BinaryAnnotationValue::Const(BinaryConstValue::Int(1)),
                    ]),
                )]),
            },
            BinaryAnnotation {
                type_name: "java/lang/annotation/Retention".to_string(),
                values: BTreeMap::from([(
                    "value".to_string(),
                    BinaryAnnotationValue::Enum(
                        "java/lang/annotation/RetentionPolicy".to_string(),
                        "RUNTIME".to_string(),
                    ),
                )]),
            },
        ];
        let mk_field = |name: &str, desc: &str, cv: BinaryConstValue| BinaryFieldInfo {
            name: name.to_string(),
            descriptor: desc.to_string(),
            signature: None,
            access_flags: 0x0019,
            constant_value: Some(cv),
            deprecated: false,
            annotations: vec![BinaryAnnotation {
                type_name: "java/lang/annotation/Native".to_string(),
                values: BTreeMap::new(),
            }],
        };
        info.fields = vec![
            mk_field("Z", "Z", BinaryConstValue::Int(1)),
            mk_field("B", "B", BinaryConstValue::Int(2)),
            mk_field("S", "S", BinaryConstValue::Int(3)),
            mk_field("C", "C", BinaryConstValue::Int(65)),
            mk_field("I", "I", BinaryConstValue::Int(4)),
            mk_field("J", "J", BinaryConstValue::Long(5)),
            mk_field("F", "F", BinaryConstValue::Float(1.5)),
            mk_field("D", "D", BinaryConstValue::Double(2.5)),
            mk_field(
                "STR",
                "Ljava/lang/String;",
                BinaryConstValue::String(vec![65]),
            ),
        ];
        let sym = ClassSymbol::from_binary(&info);
        assert_eq!(sym.kind, ClassKind::Annotation);
        assert!(sym.deprecated && sym.documented && sym.inherited);
        assert!(sym.has_functional_interface_annotation);
        assert_eq!(sym.repeatable_container.as_deref(), Some("pkg/Container"));
        assert_eq!(
            sym.annotation_targets.as_deref(),
            Some(&["TYPE".to_string()][..])
        );
        assert_eq!(sym.retention.as_deref(), Some("RUNTIME"));
        assert_eq!(sym.fields.len(), 9);
    }

    #[test]
    fn test_class_symbol_from_binary_kinds_nested_and_methods() {
        // Non-static inner class with pre-Java-11 InnerClasses chain and outer-this ctor stripping.
        let mut inner = bare_binary("pkg/Outer$Mid$Leaf", 0x0001);
        inner.signature =
            Some("<T:Ljava/lang/Object;>Ljava/lang/Object;Ljava/lang/Cloneable;".to_string());
        inner.permitted_subclasses = vec!["pkg/Sub".to_string()];
        inner.inner_classes = vec![
            BinaryInnerClass {
                inner_class: "pkg/Outer$Mid$Leaf".to_string(),
                outer_class: Some("pkg/Outer$Mid".to_string()),
                simple_name: Some("Leaf".to_string()),
                access_flags: 0x0417,
            },
            BinaryInnerClass {
                inner_class: "pkg/Outer$Mid".to_string(),
                outer_class: Some("pkg/Outer".to_string()),
                simple_name: Some("Mid".to_string()),
                access_flags: 0x0008,
            },
            BinaryInnerClass {
                inner_class: "pkg/Outer$Mid$Leaf$Sub".to_string(),
                outer_class: Some("pkg/Outer$Mid$Leaf".to_string()),
                simple_name: Some("Sub".to_string()),
                access_flags: 0x0008,
            },
        ];
        inner.methods = vec![
            BinaryMethodInfo {
                name: "<clinit>".to_string(),
                descriptor: "()V".to_string(),
                signature: None,
                access_flags: 0x0008,
                exceptions: Vec::new(),
                param_names: Vec::new(),
                has_default_value: false,
                deprecated: false,
                annotations: Vec::new(),
            },
            BinaryMethodInfo {
                name: "<init>".to_string(),
                descriptor: "(Lpkg/Outer$Mid;I)V".to_string(),
                signature: None,
                access_flags: 0x0001,
                exceptions: vec!["java/io/IOException".to_string()],
                param_names: vec!["x".to_string()],
                has_default_value: false,
                deprecated: false,
                annotations: Vec::new(),
            },
            BinaryMethodInfo {
                name: "gen".to_string(),
                descriptor: "(Ljava/lang/Object;)Ljava/lang/Object;".to_string(),
                signature: Some("<U:Ljava/lang/Object;>(TU;)TU;".to_string()),
                access_flags: 0x0081,
                exceptions: vec!["java/lang/Exception".to_string()],
                param_names: Vec::new(),
                has_default_value: false,
                deprecated: true,
                annotations: vec![
                    BinaryAnnotation {
                        type_name: "java/lang/SafeVarargs".to_string(),
                        values: BTreeMap::new(),
                    },
                    BinaryAnnotation {
                        type_name: "java/lang/invoke/MethodHandle$PolymorphicSignature".to_string(),
                        values: BTreeMap::new(),
                    },
                ],
            },
            BinaryMethodInfo {
                name: "bad".to_string(),
                descriptor: "invalid".to_string(),
                signature: None,
                access_flags: 0x0001,
                exceptions: Vec::new(),
                param_names: Vec::new(),
                has_default_value: false,
                deprecated: false,
                annotations: Vec::new(),
            },
        ];
        let inner_sym = ClassSymbol::from_binary(&inner);
        assert_eq!(inner_sym.nest_host.as_str(), "pkg/Outer");
        assert_eq!(inner_sym.methods.len(), 3);
        assert_eq!(inner_sym.methods[0].params.len(), 1);
        assert!(inner_sym.methods[1].safe_varargs && inner_sym.methods[1].is_polymorphic_signature);
        assert!(
            inner_sym
                .nested_classes
                .contains_key(&Symbol::intern("Sub"))
        );
        assert!(inner_sym.source_modifiers.contains(ModifierFlags::SEALED));
    }

    #[test]
    fn test_class_symbol_from_binary_iface_enum_and_record() {
        let mut iface = bare_binary("pkg/Iface", 0x0601);
        iface.inner_classes.push(BinaryInnerClass {
            inner_class: "pkg/Iface".to_string(),
            outer_class: None,
            simple_name: Some("Iface".to_string()),
            access_flags: 0x0009,
        });
        assert_eq!(ClassSymbol::from_binary(&iface).kind, ClassKind::Interface);

        let mut enm = bare_binary("pkg/Color", 0x4011);
        enm.fields.push(BinaryFieldInfo {
            name: "RED".to_string(),
            descriptor: "Lpkg/Color;".to_string(),
            signature: None,
            access_flags: 0x4019,
            constant_value: None,
            deprecated: false,
            annotations: Vec::new(),
        });
        let enm_sym = ClassSymbol::from_binary(&enm);
        assert_eq!(enm_sym.kind, ClassKind::Enum);
        assert_eq!(enm_sym.enum_constants, vec!["RED"]);

        let mut rec = bare_binary("pkg/Pt", 0x0011);
        rec.super_name = Some("java/lang/Record".to_string());
        rec.record_components.push(BinaryRecordComponent {
            name: "x".to_string(),
            descriptor: "I".to_string(),
            signature: None,
        });
        let rec_sym = ClassSymbol::from_binary(&rec);
        assert_eq!(rec_sym.kind, ClassKind::Record);
        assert_eq!(rec_sym.record_components.len(), 1);
    }

    #[test]
    fn test_symbol_table_module_reads_and_error_formatting() {
        let cp = Arc::new(
            ClassPathIndex::from_options(&crate::CompilerOptions {
                no_system: true,
                ..crate::CompilerOptions::default()
            })
            .expect("empty cp"),
        );
        let mut table = SymbolTable::new(cp);
        let mk_mod = |name: &str, requires: Vec<&str>, transitive: Vec<&str>| SourceModuleInfo {
            name: name.to_string(),
            file_id: FileId(0),
            span: Span::SYNTHETIC,
            body_close_offset: None,
            requires: requires.into_iter().map(str::to_string).collect(),
            transitive: transitive.into_iter().map(str::to_string).collect(),
            exports: AHashMap::new(),
            packages: ahash::AHashSet::new(),
        };
        let mods = Arc::make_mut(&mut table.source_modules);
        mods.insert(
            "mod.a".to_string(),
            mk_mod("mod.a", vec!["mod.b", "mod.b"], vec![]),
        );
        mods.insert(
            "mod.b".to_string(),
            mk_mod("mod.b", vec!["mod.c"], vec!["mod.c"]),
        );
        mods.insert("mod.c".to_string(), mk_mod("mod.c", vec![], vec![]));
        assert!(table.reads_module(Some("mod.a"), "mod.c"));
        assert!(!table.reads_module(Some("mod.a"), "mod.missing"));
        assert!(table.reads_module(Some("unknown"), "mod.c"));
        let reads = table.module_read_set("mod.a");
        assert!(reads.contains(&"mod.b".to_string()));
        assert!(reads.contains(&"mod.c".to_string()));
        assert!(reads.contains(&"java.base".to_string()));

        let non_synth = Span::new(FileId(0), crate::span::TextRange::new(0, 5));
        let d1 = SymbolTable::format_module_access_error(
            ModuleAccessError::ModuleNotRead {
                requester: "mod.a".to_string(),
                owner_module: "mod.x".to_string(),
                package: "p/q".to_string(),
                requester_module_span: Some(non_synth),
                requester_insert_offset: Some(4),
            },
            "p.q.Foo",
            non_synth,
        );
        assert_eq!(d1.labels.len(), 1);
        let d2 = SymbolTable::format_module_access_error(
            ModuleAccessError::PackageNotExported {
                requester: Some("mod.a".to_string()),
                owner_module: "mod.x".to_string(),
                package: "p/q".to_string(),
                owner_module_span: Some(non_synth),
                owner_insert_offset: Some(4),
            },
            "p.q.Foo",
            non_synth,
        );
        assert_eq!(d2.labels.len(), 1);
        let d3 = SymbolTable::format_module_access_error(
            ModuleAccessError::UnnamedModule {
                requester: "mod.a".to_string(),
            },
            "Foo",
            non_synth,
        );
        assert!(d3.help.is_some());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "exercises symbol table substitution and override helpers in one unit test"
    )]
    fn test_env_override_equiv_subst_and_verification_context() {
        let mut table = SymbolTable::new(Arc::new(ClassPathIndex::empty()));
        assert!(!table.package_prefix_exists(""));
        assert!(
            table
                .lookup_dependency_ancestors_arc(Symbol::OBJECT)
                .is_none()
        );
        table.refresh_source_ancestors(Symbol::OBJECT); // ancestors_ready == false early return

        // VerificationContext::verify_member_access & common_superclass(a, a)
        let cls_a = JavaString::from("A");
        let cls_b = JavaString::from("B");
        let m_name = JavaString::from("m");
        let m_desc = JavaString::from("()V");
        let instr = ristretto_classfile::attributes::Instruction::Return;
        let access = MemberAccess {
            current_class: &cls_a,
            owner: &cls_b,
            name: &m_name,
            descriptor: &m_desc,
            receiver: None,
            instruction: &instr,
        };
        assert!(table.verify_member_access(&access).is_ok());
        let j_str = JavaString::from("java/lang/String");
        assert_eq!(
            table.common_superclass(&j_str, &j_str).expect("same"),
            j_str
        );

        // is_object_public_method_sig
        assert!(is_object_public_method_sig(
            "toString",
            &[],
            &Type::string()
        ));
        assert!(is_object_public_method_sig(
            "hashCode",
            &[],
            &Type::Primitive(crate::ast::PrimitiveKind::Int)
        ));
        assert!(!is_object_public_method_sig("other", &[], &Type::Void));

        // Scoped substitution & raw/wildcard class subst helpers
        let t_sym = Symbol::intern("T");
        let base_sym = Symbol::intern("pkg/Base");
        let sub_sym = Symbol::intern("pkg/Sub");
        let mut base_cls = ClassSymbol::from_binary(&bare_binary("pkg/Base", 0x0001));
        base_cls.type_params.push(TypeParamSymbol {
            name: t_sym,
            bounds: vec![Type::object()],
            span: Span::SYNTHETIC,
        });
        let m_base = MethodSymbol {
            name: Symbol::intern("foo"),
            owner: base_sym,
            access_flags: 0x0001,
            type_params: Vec::new(),
            params: vec![Type::TypeVar(TypeVar {
                name: t_sym,
                owner: base_sym,
                upper_bound: Arc::new(Type::object()),
                lower_bound: None,
                capture_id: 0,
            })],
            return_type: Type::Void,
            throws: Vec::new(),
            descriptor: Symbol::intern("(Ljava/lang/Object;)V"),
            span: Span::SYNTHETIC,
            override_span: None,
            has_default_value: false,
            deprecated: false,
            safe_varargs: false,
            is_polymorphic_signature: false,
            param_names: Vec::new(),
        };
        base_cls.methods.push(m_base.clone());
        let base_cls_clone = base_cls.clone();
        let _ = table.insert_source_class(base_sym, Arc::new(base_cls));

        let mut sub_cls = ClassSymbol::from_binary(&bare_binary("pkg/Sub", 0x0001));
        sub_cls.super_class = Some(Type::Class(ClassType::parameterized(
            base_sym,
            vec![TypeArg::Exact(Type::string())],
        )));
        let m_sub = MethodSymbol {
            name: Symbol::intern("foo"),
            owner: sub_sym,
            descriptor: Symbol::intern("(Ljava/lang/String;)V"),
            params: vec![Type::string()],
            ..m_base.clone()
        };
        let m_static = MethodSymbol {
            owner: base_sym,
            access_flags: 0x0009,
            ..m_sub.clone()
        };
        sub_cls.methods.push(m_sub.clone());
        let sub_cls_clone = sub_cls.clone();
        let _ = table.insert_source_class(sub_sym, Arc::new(sub_cls));
        table.finalize_phase2();

        assert!(!methods_override_equivalent_in_decl(
            &table,
            &sub_cls_clone,
            &m_sub,
            &m_static
        ));
        assert!(methods_override_equivalent_in_decl(
            &table,
            &sub_cls_clone,
            &m_sub,
            &m_base
        ));
        assert!(methods_override_equivalent_in_decl(
            &table,
            &sub_cls_clone,
            &m_base,
            &m_sub
        ));

        // Raw & wildcard substitutions in collect_scoped_owner_subst & build_class_subst
        let raw_base = ClassType::raw(base_sym);
        let mut scoped_out = AHashMap::new();
        collect_scoped_owner_subst(&table, &raw_base, &mut scoped_out);
        assert_eq!(scoped_out.get(&(base_sym, t_sym)), Some(&Type::object()));
        let wild_base = ClassType::parameterized(base_sym, vec![TypeArg::unbounded()]);
        let mut scoped_wild = AHashMap::new();
        collect_scoped_owner_subst(&table, &wild_base, &mut scoped_wild);
        assert!(scoped_wild.contains_key(&(base_sym, t_sym)));
        let _ = build_class_subst(&table, &base_cls_clone, &raw_base);
        let _ = build_class_subst(&table, &base_cls_clone, &wild_base);

        // ClassSubst::without_method_params on Scoped
        let cs = ClassSubst::Scoped {
            scoped: scoped_out,
            fallback: AHashMap::from([(t_sym, Type::string())]),
        };
        let filtered = cs.without_method_params(&[TypeParamSymbol {
            name: t_sym,
            bounds: Vec::new(),
            span: Span::SYNTHETIC,
        }]);
        assert!(filtered.is_some());
    }
}
