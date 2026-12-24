//! Class, interface, enum, record, annotation, compact source file, anonymous class, bridge
//! method, and `module-info.class` emitter targeting `ristretto_classfile::ClassFile`.

use crate::ast::{
    Annotation, AnnotationValue, AssignOp, AstArena, BinaryOp, Block, CompilationUnit,
    CompilationUnitKind, EnumConstant, ExprId, ExprKind, ForInit, LambdaBody, Literal, MemberDecl,
    MethodRefReceiver, ModifierFlags, ModuleDecl, ModuleDirective, Stmt, StmtId, SwitchArmBody,
    SwitchBlock, SwitchLabel, TryResource, TypeDecl,
};
use crate::codegen::code::{BranchKind, CodeBuilder};
use crate::codegen::cp::{ConstantPoolBuilder, EnumSwitchMapTable, LdcConst};
use crate::codegen::emit_body::{
    BodyEmitter, CaptureField, ImplementationBody, PendingAnonClass, PendingArrayCtor,
    PendingLambdaMethod, PendingLocalClass,
};
use crate::codegen::private_access::{
    PrivateAccessTable, emit_access_tag_class, emit_private_accessor, full_ctor_descriptor,
};
use crate::error::Result;
use crate::intern::Symbol;
use crate::options::CompilerOptions;
use crate::sema::const_eval::ConstValue;
use crate::sema::enter::{compact_class_name, resolve_type_name};
use crate::sema::env::{
    BridgeMethod, ClassKind, ClassSymbol, FieldSymbol, MethodSymbol, SymbolTable, UnitSema,
};
use crate::span::SourceFile;
use crate::types::{Type, method_descriptor};
use ristretto_classfile::attributes::{
    Annotation as CfAnnotation, AnnotationElement, AnnotationValuePair, Attribute, Exports,
    ExportsFlags, InnerClass, Instruction, MethodParameter, MethodParameterAccessFlags,
    ModuleAccessFlags, ModuleAttribute, NestedClassAccessFlags, Opens, OpensFlags,
    ParameterAnnotation, Provides, Record, Requires, RequiresFlags, TargetPath, TargetType,
    TypeAnnotation,
};
use ristretto_classfile::verifiers::bytecode::compute_stack_maps_for_methods;
use ristretto_classfile::{
    ClassAccessFlags, ClassFile, Field, FieldAccessFlags, Method, MethodAccessFlags, ReferenceKind,
};

/// A compiled `.class` file with its JVM binary name (dot-separated, e.g. `com.example.Main`)
/// and raw bytecode bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EmittedClass {
    /// Dot-separated binary class name (e.g. `"com.example.Main"` or `"module-info"`).
    pub binary_name: String,
    /// Internal slash-separated name (e.g. `"com/example/Main"`).
    pub internal_name: String,
    /// Originating source file identifier (used for multi-module `--module-source-path` output).
    pub file_id: crate::span::FileId,
    /// Complete serialized `.class` file bytes.
    pub bytes: Vec<u8>,
}

/// Emit every `.class` file produced by a single [`CompilationUnit`].
///
/// # Errors
///
/// Returns an error if constant pool generation, stack map computation, verification, or serialization fails.
pub fn emit_unit(
    unit: &CompilationUnit,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    options: &CompilerOptions,
) -> Result<Vec<EmittedClass>> {
    let mut out = Vec::new();
    let table = table.for_file(file.id);
    let pkg = unit
        .package
        .as_ref()
        .map_or_else(String::new, |p| p.name.to_internal());
    let mut private_access = PrivateAccessTable::collect(unit, file, table, sema, options);

    match &unit.kind {
        CompilationUnitKind::Modular(module_decl) => {
            out.push(emit_module_info(
                module_decl,
                &unit.arena,
                file,
                table,
                options,
                sema,
            )?);
        }
        CompilationUnitKind::Ordinary(types) => {
            if let Some(pkg_decl) = &unit.package
                && !pkg_decl.annotations.is_empty()
                && let Some(pkg_info) =
                    emit_package_info(pkg_decl, &unit.arena, file, table, sema, options)?
            {
                out.push(pkg_info);
            }
            for decl in types {
                emit_type_decl(
                    decl,
                    &unit.arena,
                    &pkg,
                    None,
                    file,
                    table,
                    sema,
                    &mut private_access,
                    options,
                    None,
                    None,
                    &mut out,
                )?;
            }
        }
        CompilationUnitKind::CompactSourceFile(members) => {
            let cname = compact_class_name(file);
            let mut enum_switch_maps = EnumSwitchMapTable::new(
                crate::codegen::emit_body::enum_switch_map_class_name(&cname, table),
            );
            if let Some(cls) = table.get_class(&cname) {
                emit_class_with_members(
                    &cls,
                    None,
                    &[],
                    members,
                    &[],
                    &unit.arena,
                    file,
                    table,
                    sema,
                    &mut private_access,
                    options,
                    None,
                    None,
                    &mut enum_switch_maps,
                    &mut out,
                )?;
            }
            for m in members {
                if let MemberDecl::Type(nested) = m {
                    emit_type_decl(
                        nested,
                        &unit.arena,
                        "",
                        Some(&cname),
                        file,
                        table,
                        sema,
                        &mut private_access,
                        options,
                        None,
                        Some(&mut enum_switch_maps),
                        &mut out,
                    )?;
                }
            }
            for (name, map) in &enum_switch_maps.entries {
                emit_enum_switch_map_class(name, map, file, table, options, &mut out)?;
            }
        }
    }

    for tag_cls in private_access.tag_classes() {
        out.push(emit_access_tag_class(tag_cls, file, options)?);
    }

    Ok(out)
}

fn emit_package_info(
    pkg_decl: &crate::ast::PackageDecl,
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    options: &CompilerOptions,
) -> Result<Option<EmittedClass>> {
    let mut cp = ConstantPoolBuilder::new();
    let mut ann_attrs = Vec::new();
    emit_annotations_attrs(
        &mut cp,
        arena,
        &pkg_decl.annotations,
        "",
        file.id,
        table,
        sema,
        &mut ann_attrs,
    )?;
    // Match `javac` default (`-Xpkginfo:legacy`): emit `package-info.class` whenever the package
    // declaration carries any annotation (even SOURCE-retained like `@SuppressWarnings`),
    // serializing only CLASS/RUNTIME-retained annotations into bytecode attributes.
    if pkg_decl.annotations.is_empty() {
        return Ok(None);
    }

    let pkg = pkg_decl.name.to_internal();
    let internal_name = if pkg.is_empty() {
        "package-info".to_string()
    } else {
        format!("{pkg}/package-info")
    };
    let this_class = cp.class(&internal_name)?;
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
    let has_deprecated = pkg_decl.annotations.iter().any(|ann| {
        let segs: Vec<&str> = ann.name.parts.iter().map(|i| i.name.as_str()).collect();
        resolve_type_name(&segs, "", file.id, table).is_some_and(|n| n == "java/lang/Deprecated")
    });
    if has_deprecated {
        let name_index = cp.utf8("Deprecated")?;
        attributes.push(Attribute::Deprecated { name_index });
    }
    attributes.extend(ann_attrs);

    let (constant_pool, _) = cp.into_parts();
    let class_file = ClassFile {
        version: options.target_version.class_file_version(),
        constant_pool,
        access_flags: ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT
            | ClassAccessFlags::SYNTHETIC,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes,
        code_source_url: None,
    };
    if options.verify_bytecode {
        class_file.verify()?;
    }
    let mut bytes = Vec::with_capacity(256);
    class_file.to_bytes(&mut bytes)?;
    Ok(Some(EmittedClass {
        binary_name: internal_name.replace('/', "."),
        internal_name,
        file_id: file.id,
        bytes,
    }))
}

#[expect(clippy::too_many_arguments, reason = "recursive nested type emission")]
fn emit_type_decl(
    decl: &TypeDecl,
    arena: &AstArena,
    pkg: &str,
    enclosing: Option<&str>,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    private_access: &mut PrivateAccessTable,
    options: &CompilerOptions,
    enclosing_ctx: Option<&AnonEmitCtx<'_>>,
    shared_switch_maps: Option<&mut EnumSwitchMapTable>,
    out: &mut Vec<EmittedClass>,
) -> Result<()> {
    let Some(name_ident) = decl.name() else {
        return Ok(());
    };
    let internal_name = if let Some(enc) = enclosing {
        format!("{enc}${}", name_ident.name)
    } else if pkg.is_empty() {
        name_ident.name.as_str().to_string()
    } else {
        format!("{pkg}/{}", name_ident.name)
    };
    let Some(cls) = table.get_class(&internal_name) else {
        return Ok(());
    };

    let (class_anns, members, enum_constants): (&[Annotation], &[MemberDecl], &[EnumConstant]) =
        match decl {
            TypeDecl::Class(d) => (&d.modifiers.annotations, &d.members, &[]),
            TypeDecl::Interface(d) => (&d.modifiers.annotations, &d.members, &[]),
            TypeDecl::Enum(d) => (&d.modifiers.annotations, &d.members, &d.constants),
            TypeDecl::Annotation(d) => (&d.modifiers.annotations, &d.members, &[]),
            TypeDecl::Record(d) => (&d.modifiers.annotations, &d.members, &[]),
            TypeDecl::Error(_) => return Ok(()),
        };

    let mut owned_switch_maps = None;
    let switch_maps = match shared_switch_maps {
        Some(existing) => existing,
        None => owned_switch_maps.insert(EnumSwitchMapTable::new(
            crate::codegen::emit_body::enum_switch_map_class_name(&internal_name, table),
        )),
    };

    // A member can instantiate a local class from the enclosing scope. It
    // reads captures through its enclosing instance, not new fields of its own.
    let member_ctx =
        enclosing_ctx.and_then(|ctx| AnonEmitCtx::named(ctx.local_class_captures, &[]));
    emit_class_with_members(
        &cls,
        Some(decl),
        class_anns,
        members,
        enum_constants,
        arena,
        file,
        table,
        sema,
        private_access,
        options,
        None,
        member_ctx.as_ref(),
        switch_maps,
        out,
    )?;

    for m in members {
        if let MemberDecl::Type(nested) = m {
            emit_type_decl(
                nested,
                arena,
                pkg,
                Some(&internal_name),
                file,
                table,
                sema,
                private_access,
                options,
                member_ctx.as_ref(),
                Some(switch_maps),
                out,
            )?;
        }
    }

    if let Some(owned) = owned_switch_maps {
        for (name, map) in &owned.entries {
            emit_enum_switch_map_class(name, map, file, table, options, out)?;
        }
    }
    Ok(())
}

/// Return `(has_code, needs_stack_map)` for `method`.
///
/// By JVMS §4.7.4 (matching `ristretto_classfile::verifiers::bytecode::InferenceVerifier`),
/// a method with zero jump/switch instructions and zero exception handlers never emits a
/// `StackMapTable` attribute, so full abstract interpretation can be skipped safely.
fn method_code_stack_map_need(method: &Method) -> (bool, bool) {
    for attr in &method.attributes {
        if let Attribute::Code {
            code,
            exception_table,
            ..
        } = attr
        {
            let needs =
                !exception_table.is_empty() || code.iter().any(instruction_has_branch_target);
            return (true, needs);
        }
    }
    (false, false)
}

const fn instruction_has_branch_target(inst: &Instruction) -> bool {
    matches!(
        inst,
        Instruction::Ifeq(_)
            | Instruction::Ifne(_)
            | Instruction::Iflt(_)
            | Instruction::Ifge(_)
            | Instruction::Ifgt(_)
            | Instruction::Ifle(_)
            | Instruction::If_icmpeq(_)
            | Instruction::If_icmpne(_)
            | Instruction::If_icmplt(_)
            | Instruction::If_icmpge(_)
            | Instruction::If_icmpgt(_)
            | Instruction::If_icmple(_)
            | Instruction::If_acmpeq(_)
            | Instruction::If_acmpne(_)
            | Instruction::Goto(_)
            | Instruction::Goto_w(_)
            | Instruction::Jsr(_)
            | Instruction::Jsr_w(_)
            | Instruction::Ifnull(_)
            | Instruction::Ifnonnull(_)
            | Instruction::Tableswitch(_)
            | Instruction::Lookupswitch(_)
    )
}

struct AnonEmitCtx<'a> {
    is_anonymous: bool,
    local_class_captures: &'a ahash::AHashMap<Symbol, Vec<crate::codegen::emit_body::LocalSlot>>,
    captures: &'a [CaptureField],
    super_ctor_desc: &'a str,
    super_ctor_params: &'a [Type],
    super_outer: Option<&'a str>,
}

impl<'a> AnonEmitCtx<'a> {
    fn named(
        local_class_captures: &'a ahash::AHashMap<
            Symbol,
            Vec<crate::codegen::emit_body::LocalSlot>,
        >,
        captures: &'a [CaptureField],
    ) -> Option<Self> {
        (!local_class_captures.is_empty()).then_some(Self {
            is_anonymous: false,
            local_class_captures,
            captures,
            super_ctor_desc: "()V",
            super_ctor_params: &[],
            super_outer: None,
        })
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "complete JVM ClassFile assembly for classes, interfaces, enums, records, and anonymous classes"
)]
fn emit_class_with_members(
    cls: &ClassSymbol,
    type_decl: Option<&TypeDecl>,
    class_anns: &[Annotation],
    members: &[MemberDecl],
    enum_constants: &[EnumConstant],
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    private_access: &mut PrivateAccessTable,
    options: &CompilerOptions,
    enclosing_method: Option<(&str, &str, &str)>,
    anon_ctx: Option<&AnonEmitCtx<'_>>,
    enum_switch_maps: &mut EnumSwitchMapTable,
    out: &mut Vec<EmittedClass>,
) -> Result<()> {
    let mut cp = ConstantPoolBuilder::new();
    let this_class = cp.class(&cls.internal_name)?;
    let super_name = cls
        .super_class
        .as_ref()
        .map_or_else(|| "java/lang/Object".to_string(), Type::internal_name);
    let super_class = if cls.internal_name == Symbol::OBJECT {
        0
    } else {
        cp.class(&super_name)?
    };

    let mut interfaces = Vec::with_capacity(cls.interfaces.len());
    for iface in &cls.interfaces {
        interfaces.push(cp.class(&iface.internal_name())?);
    }

    let captured_local_fields = anon_ctx.map_or(&[][..], |ctx| ctx.captures);
    if !captured_local_fields.is_empty() {
        private_access
            .capture_fields
            .insert(cls.internal_name, captured_local_fields.to_vec());
    }

    // A record component and its field share target 0x13. Reuse the encoded
    // type paths for the implicit accessor and canonical parameters (JLS 8.10).
    let mut component_types = ahash::AHashMap::new();
    let mut varargs_declaration = None;
    let mut ctor_visible = Vec::new();
    let mut ctor_invisible = Vec::new();
    if let Some(TypeDecl::Record(record)) = type_decl {
        for (idx, comp) in record.components.iter().enumerate() {
            let mut visible = Vec::new();
            let mut invisible = Vec::new();
            let (leading, ellipsis) = comp.annotation_sites();
            if !ellipsis.is_empty() {
                varargs_declaration = Some((comp.name.name, leading));
            }
            let (_, type_use) = split_decl_and_type_use_anns(
                leading,
                "RECORD_COMPONENT",
                &cls.internal_name,
                file.id,
                table,
            );
            let extra = u8::from(comp.is_varargs);
            let target = TargetType::Empty { target_type: 0x13 };
            collect_type_annotations_slice(
                &mut cp,
                arena,
                ellipsis,
                &target,
                &[],
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut visible,
                &mut invisible,
            )?;
            collect_type_annotations_slice(
                &mut cp,
                arena,
                &type_use,
                &target,
                &element_path(&comp.ty, extra, &cls.internal_name, file.id, table),
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut visible,
                &mut invisible,
            )?;
            collect_type_ref_annotations(
                &mut cp,
                arena,
                &comp.ty,
                &target,
                &mut array_path(extra),
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut visible,
                &mut invisible,
            )?;
            let parameter = TargetType::FormalParameter {
                target_type: 0x16,
                formal_parameter_index: u8::try_from(idx).unwrap_or_default(),
            };
            ctor_visible.extend(retarget(&visible, &parameter));
            ctor_invisible.extend(retarget(&invisible, &parameter));
            component_types.insert(comp.name.name.as_str(), (visible, invisible));
        }
    }
    // Only leading annotations can propagate as declarations. Even an
    // annotation with multiple targets on the ellipsis applies to the array alone.
    let propagated = |rc: &crate::sema::env::RecordCompSymbol, target: &str| {
        let annotations = match varargs_declaration {
            Some((name, leading)) if name == rc.name => leading,
            _ => rc.annotations.as_slice(),
        };
        component_annotations(cls, annotations, target, table)
    };
    // Constructor result annotations share the method's type-annotation
    // attributes with the receiver, parameters and throws types.
    let constructor_annotations =
        |cp: &mut ConstantPoolBuilder,
         method: &mut Method,
         annotations: &[Annotation],
         visible: &mut Vec<TypeAnnotation>,
         invisible: &mut Vec<TypeAnnotation>| {
            let (decl, result) = split_decl_and_type_use_anns(
                annotations,
                "CONSTRUCTOR",
                &cls.internal_name,
                file.id,
                table,
            );
            if !decl.is_empty() {
                emit_annotations_attrs(
                    cp,
                    arena,
                    &decl,
                    &cls.internal_name,
                    file.id,
                    table,
                    sema,
                    &mut method.attributes,
                )?;
            }
            collect_type_annotations_slice(
                cp,
                arena,
                &result,
                &TargetType::Empty { target_type: 0x14 },
                &[],
                &cls.internal_name,
                file.id,
                table,
                sema,
                visible,
                invisible,
            )
        };
    let mut add_component_parameters =
        |cp: &mut ConstantPoolBuilder, method: &mut Method, annotations: &[Annotation]| {
            constructor_annotations(
                cp,
                method,
                annotations,
                &mut ctor_visible,
                &mut ctor_invisible,
            )?;
            let parameters: Vec<_> = cls
                .record_components
                .iter()
                .map(|rc| propagated(rc, "PARAMETER"))
                .collect();
            let params: Vec<_> = parameters.iter().map(Vec::as_slice).collect();
            emit_parameter_annotations(
                cp,
                arena,
                &params,
                cls,
                table,
                sema,
                &mut method.attributes,
            )?;
            push_type_annotation_attrs(
                cp,
                std::mem::take(&mut ctor_visible),
                std::mem::take(&mut ctor_invisible),
                &mut method.attributes,
            )
        };

    // 2. Collect field initializers and initializer blocks for constructors & `<clinit>`
    let mut instance_inits: Vec<InstanceInitItem<'_>> = Vec::new();
    let mut static_inits: Vec<StaticInitItem<'_>> = Vec::new();
    for m in members {
        match m {
            MemberDecl::Field(f) => {
                let is_static =
                    f.modifiers.flags.contains(ModifierFlags::STATIC) || cls.is_interface();
                for vd in &f.declarators {
                    if let Some(init_expr) = vd.init
                        && let Some(fsym) = cls.fields.iter().find(|fs| fs.name == vd.name.name)
                    {
                        // Compile-time constant static final fields that fit in `ConstantValue` need no `<clinit>` store!
                        if is_static
                            && fsym.is_final()
                            && fsym
                                .const_value
                                .as_ref()
                                .is_some_and(crate::codegen::emit_body::fits_constant_value_attr)
                        {
                            continue;
                        }
                        if is_static {
                            static_inits.push(StaticInitItem::Field(fsym, init_expr));
                        } else {
                            instance_inits.push(InstanceInitItem::Field(fsym, init_expr));
                        }
                    }
                }
            }
            MemberDecl::Initializer {
                is_static: true,
                block,
                ..
            } => static_inits.push(StaticInitItem::Block(block)),
            MemberDecl::Initializer {
                is_static: false,
                block,
                ..
            } => instance_inits.push(InstanceInitItem::Block(block)),
            _ => {}
        }
    }

    // 2b. Pre-intern `ldc`-eligible constants (Strings, wide ints/floats) into CP slots #1..=#255
    // before method/field/attribute refs so bytecode uses 2-byte `ldc` instead of 3-byte `ldc_w`.
    preintern_class_ldc_constants(
        &mut cp,
        members,
        enum_constants,
        &instance_inits,
        &static_inits,
        arena,
        sema,
        options,
    )?;

    // 3. Emit methods & constructors
    let mut cf_methods = Vec::new();
    let mut lambda_counter = 0u32;
    // A lambda nested in a static initializer is emitted after the assertion prologue;
    // scope the scan strictly to this class (excluding local and anonymous classes).
    let mut uses_assertions = static_inits_contain_direct_assert(arena, &static_inits)
        || enum_constants
            .iter()
            .flat_map(|ec| &ec.args)
            .any(|&arg| expr_contains_direct_assert(arena, arg));
    let mut all_pending_lambdas: Vec<PendingLambdaMethod> = Vec::new();
    let mut all_pending_anons: Vec<PendingAnonClass> = Vec::new();
    let mut all_pending_array_ctors: Vec<PendingArrayCtor> = Vec::new();
    let mut all_pending_locals: Vec<PendingLocalClass> = Vec::new();
    let enum_has_constant_bodies =
        cls.kind == ClassKind::Enum && enum_constants.iter().any(|c| c.body.is_some());

    // Emit explicit AST methods and constructors
    let mut emitted_ctor_descs: ahash::AHashSet<Symbol> = ahash::AHashSet::new();
    let mut emitted_method_keys: ahash::AHashSet<(Symbol, Symbol)> = ahash::AHashSet::new();

    for m in members {
        match m {
            MemberDecl::Method(md) => {
                let Some(msym) = find_method_sym(cls, &md.name.name, md.params.len(), md.name.span)
                else {
                    continue;
                };
                emitted_method_keys.insert((msym.name, msym.descriptor));
                let mut method = emit_ast_method(
                    cls,
                    msym,
                    md.body.as_ref(),
                    &md.params,
                    captured_local_fields,
                    anon_ctx,
                    arena,
                    file,
                    table,
                    sema,
                    private_access,
                    options,
                    &mut cp,
                    enum_switch_maps,
                    &mut lambda_counter,
                    &mut uses_assertions,
                    &mut all_pending_lambdas,
                    &mut all_pending_anons,
                    &mut all_pending_array_ctors,
                    &mut all_pending_locals,
                )?;
                let mut vis_ta = Vec::new();
                let mut invis_ta = Vec::new();
                if !md.modifiers.annotations.is_empty() {
                    let (decl_anns, type_use_anns) = split_decl_and_type_use_anns(
                        &md.modifiers.annotations,
                        "METHOD",
                        &cls.internal_name,
                        file.id,
                        table,
                    );
                    if !decl_anns.is_empty() {
                        emit_annotations_attrs(
                            &mut cp,
                            arena,
                            &decl_anns,
                            &cls.internal_name,
                            file.id,
                            table,
                            sema,
                            &mut method.attributes,
                        )?;
                    }
                    if !type_use_anns.is_empty()
                        && !matches!(md.return_type, crate::ast::TypeRef::Void(_))
                    {
                        collect_type_annotations_slice(
                            &mut cp,
                            arena,
                            &type_use_anns,
                            &TargetType::Empty { target_type: 0x14 },
                            &element_path(
                                &md.return_type,
                                md.extra_return_dims,
                                &cls.internal_name,
                                file.id,
                                table,
                            ),
                            &cls.internal_name,
                            file.id,
                            table,
                            sema,
                            &mut vis_ta,
                            &mut invis_ta,
                        )?;
                    }
                }
                collect_method_type_annotations(
                    &mut cp,
                    arena,
                    &md.type_params,
                    Some((&md.return_type, md.extra_return_dims)),
                    0,
                    md.receiver_param.as_ref(),
                    &md.params,
                    &md.throws,
                    &cls.internal_name,
                    file.id,
                    table,
                    sema,
                    &mut vis_ta,
                    &mut invis_ta,
                )?;
                push_type_annotation_attrs(&mut cp, vis_ta, invis_ta, &mut method.attributes)?;
                if let Some(def_val) = md.default_value.as_ref()
                    && let Some(elem) = encode_annotation_value(
                        &mut cp,
                        arena,
                        def_val,
                        Some(&msym.return_type),
                        &cls.internal_name,
                        file.id,
                        table,
                        sema,
                    )?
                {
                    let attr_name = cp.utf8("AnnotationDefault")?;
                    method.attributes.push(Attribute::AnnotationDefault {
                        name_index: attr_name,
                        element: elem,
                    });
                }
                cf_methods.push(method);
            }
            MemberDecl::Constructor(cd) => {
                let Some(msym) = find_method_sym(cls, "<init>", cd.params.len(), cd.name.span)
                else {
                    continue;
                };
                emitted_ctor_descs.insert(msym.descriptor);
                let mut method = emit_constructor(
                    cls,
                    msym,
                    Some(&cd.body),
                    &cd.params,
                    &instance_inits,
                    false,
                    enclosing_method.is_some(),
                    captured_local_fields,
                    anon_ctx,
                    arena,
                    file,
                    table,
                    sema,
                    private_access,
                    options,
                    &mut cp,
                    enum_switch_maps,
                    &mut lambda_counter,
                    &mut uses_assertions,
                    &mut all_pending_lambdas,
                    &mut all_pending_anons,
                    &mut all_pending_array_ctors,
                    &mut all_pending_locals,
                )?;
                if enum_has_constant_bodies {
                    method.access_flags.remove(MethodAccessFlags::PRIVATE);
                }
                {
                    let mut vis_ta = Vec::new();
                    let mut invis_ta = Vec::new();
                    constructor_annotations(
                        &mut cp,
                        &mut method,
                        &cd.modifiers.annotations,
                        &mut vis_ta,
                        &mut invis_ta,
                    )?;
                    collect_method_type_annotations(
                        &mut cp,
                        arena,
                        &cd.type_params,
                        None,
                        captured_local_fields.len(),
                        cd.receiver_param.as_ref(),
                        &cd.params,
                        &cd.throws,
                        &cls.internal_name,
                        file.id,
                        table,
                        sema,
                        &mut vis_ta,
                        &mut invis_ta,
                    )?;
                    push_type_annotation_attrs(&mut cp, vis_ta, invis_ta, &mut method.attributes)?;
                }
                cf_methods.push(method);
            }
            MemberDecl::CompactConstructor(cc) => {
                let Some(msym) =
                    find_method_sym(cls, "<init>", cls.record_components.len(), cc.name.span)
                else {
                    continue;
                };
                emitted_ctor_descs.insert(msym.descriptor);
                let mut method = emit_constructor(
                    cls,
                    msym,
                    Some(&cc.body),
                    &[],
                    &instance_inits,
                    true,
                    enclosing_method.is_some(),
                    captured_local_fields,
                    anon_ctx,
                    arena,
                    file,
                    table,
                    sema,
                    private_access,
                    options,
                    &mut cp,
                    enum_switch_maps,
                    &mut lambda_counter,
                    &mut uses_assertions,
                    &mut all_pending_lambdas,
                    &mut all_pending_anons,
                    &mut all_pending_array_ctors,
                    &mut all_pending_locals,
                )?;
                add_component_parameters(&mut cp, &mut method, &cc.modifiers.annotations)?;
                cf_methods.push(method);
            }
            _ => {}
        }
    }

    // Emit synthesized constructors (default class ctor, record canonical ctor, enum ctor, anonymous ctor)
    if let Some(actx) = anon_ctx
        && actx.is_anonymous
    {
        let anon_ctor_sym = MethodSymbol {
            owner: cls.internal_name,
            name: Symbol::INIT,
            type_params: Vec::new(),
            params: actx.super_ctor_params.to_vec(),
            param_names: Vec::new(),
            return_type: Type::Void,
            throws: Vec::new(),
            access_flags: 0,
            descriptor: Symbol::intern(actx.super_ctor_desc),
            override_span: None,
            has_default_value: false,
            deprecated: false,
            safe_varargs: false,
            is_polymorphic_signature: false,
            span: cls.span,
        };
        let method = emit_constructor(
            cls,
            &anon_ctor_sym,
            None,
            &[],
            &instance_inits,
            false,
            enclosing_method.is_some(),
            captured_local_fields,
            Some(actx),
            arena,
            file,
            table,
            sema,
            private_access,
            options,
            &mut cp,
            enum_switch_maps,
            &mut lambda_counter,
            &mut uses_assertions,
            &mut all_pending_lambdas,
            &mut all_pending_anons,
            &mut all_pending_array_ctors,
            &mut all_pending_locals,
        )?;
        cf_methods.push(method);
    } else {
        for msym in &cls.methods {
            if msym.is_constructor() && !emitted_ctor_descs.contains(&msym.descriptor) {
                emitted_ctor_descs.insert(msym.descriptor);
                let mut method = emit_constructor(
                    cls,
                    msym,
                    None,
                    &[],
                    &instance_inits,
                    cls.kind == ClassKind::Record,
                    enclosing_method.is_some(),
                    captured_local_fields,
                    anon_ctx,
                    arena,
                    file,
                    table,
                    sema,
                    private_access,
                    options,
                    &mut cp,
                    enum_switch_maps,
                    &mut lambda_counter,
                    &mut uses_assertions,
                    &mut all_pending_lambdas,
                    &mut all_pending_anons,
                    &mut all_pending_array_ctors,
                    &mut all_pending_locals,
                )?;
                if enum_has_constant_bodies {
                    method.access_flags.remove(MethodAccessFlags::PRIVATE);
                }
                if cls.kind == ClassKind::Record {
                    add_component_parameters(&mut cp, &mut method, &[])?;
                }
                cf_methods.push(method);
            }
        }
    }

    // Emit synthesized Record methods (accessors + `equals`/`hashCode`/`toString` via `ObjectMethods.bootstrap`)
    if cls.kind == ClassKind::Record {
        for rc in &cls.record_components {
            let desc = method_descriptor(&[], &rc.ty);
            if emitted_method_keys.insert((Symbol::intern(&rc.name), Symbol::intern(&desc))) {
                let mut accessor =
                    emit_record_accessor(&mut cp, cls, &rc.name, &rc.ty, &desc, options)?;
                let anns = propagated(rc, "METHOD");
                emit_annotations_attrs(
                    &mut cp,
                    arena,
                    &anns,
                    &cls.internal_name,
                    file.id,
                    table,
                    sema,
                    &mut accessor.attributes,
                )?;
                if let Some((vis, invis)) = component_types.get(rc.name.as_str()) {
                    let ret = TargetType::Empty { target_type: 0x14 };
                    push_type_annotation_attrs(
                        &mut cp,
                        retarget(vis, &ret),
                        retarget(invis, &ret),
                        &mut accessor.attributes,
                    )?;
                }
                cf_methods.push(accessor);
            }
        }
        if emitted_method_keys.insert((
            Symbol::intern("equals"),
            Symbol::intern("(Ljava/lang/Object;)Z"),
        )) {
            cf_methods.push(emit_record_object_method(
                &mut cp,
                cls,
                "equals",
                "(Ljava/lang/Object;)Z",
                options,
            )?);
        }
        if emitted_method_keys.insert((Symbol::intern("hashCode"), Symbol::intern("()I"))) {
            cf_methods.push(emit_record_object_method(
                &mut cp, cls, "hashCode", "()I", options,
            )?);
        }
        if emitted_method_keys.insert((
            Symbol::intern("toString"),
            Symbol::intern("()Ljava/lang/String;"),
        )) {
            cf_methods.push(emit_record_object_method(
                &mut cp,
                cls,
                "toString",
                "()Ljava/lang/String;",
                options,
            )?);
        }
    }

    // Emit synthesized Enum methods (`values()`, `valueOf(String)`)
    let values_field = super::synthetic_field_name(cls, "$VALUES");
    let mut values_factory = String::new();
    if cls.kind == ClassKind::Enum {
        values_factory.push_str("$values");
        while cls
            .methods
            .iter()
            .any(|m| m.name == values_factory.as_str() && m.params.is_empty())
        {
            values_factory.push('$');
        }
        cf_methods.push(emit_enum_values_factory(
            &mut cp,
            cls,
            enum_constants,
            &values_factory,
            options,
        )?);
        cf_methods.push(emit_enum_values(&mut cp, cls, &values_field, options)?);
        cf_methods.push(emit_enum_value_of(&mut cp, cls, options)?);
    }

    // Emit synthetic bridge methods computed in Phase 3
    // Forwarding interface methods need default method support.
    if (!cls.is_interface() || options.target_version.feature() >= 8)
        && let Some(bridges) = table.bridge_methods.get(&cls.internal_name)
    {
        for bridge in bridges {
            if emitted_method_keys.insert((
                Symbol::intern(&bridge.name),
                Symbol::intern(&bridge.bridge_descriptor),
            )) {
                let mut bm = emit_bridge_method(&mut cp, cls, bridge, table, options)?;
                // Copy ABI metadata (`Exceptions`, `MethodParameters`, annotations) from the
                // target method onto its bridge, matching `OpenJDK javac`.
                let target_name_idx = cp.utf8(&bridge.name)?;
                let target_desc_idx = cp.utf8(&bridge.target_descriptor)?;
                if let Some(target_m) = cf_methods.iter().find(|m| {
                    m.name_index == target_name_idx && m.descriptor_index == target_desc_idx
                }) {
                    for attr in &target_m.attributes {
                        if matches!(
                            attr,
                            Attribute::Exceptions { .. }
                                | Attribute::MethodParameters { .. }
                                | Attribute::RuntimeVisibleAnnotations { .. }
                                | Attribute::RuntimeInvisibleAnnotations { .. }
                        ) {
                            bm.attributes.push(attr.clone());
                        }
                    }
                }
                cf_methods.push(bm);
            }
        }
    }

    // Emit synthetic static `Outer.super.m(...)` accessors needed by inner/anonymous classes
    if let Some(accessors) = sema.super_accessors.get(cls.internal_name.as_str()) {
        for acc in accessors {
            if emitted_method_keys.insert((
                Symbol::intern(&acc.accessor_name),
                Symbol::intern(&acc.accessor_descriptor),
            )) {
                cf_methods.push(emit_super_accessor(&mut cp, acc, options)?);
            }
        }
    }

    // Emit synthetic accessors for nested classes and legacy constructor bridges.
    for acc in private_access.accessors_for(cls.internal_name) {
        if emitted_method_keys.insert((
            Symbol::intern(&acc.accessor_name),
            Symbol::intern(&acc.accessor_descriptor),
        )) {
            cf_methods.push(emit_private_accessor(&mut cp, acc)?);
        }
    }

    // Emit synthetic lambda helper methods collected during body emission (iterative loop in case
    // lambdas nest!) BEFORE `<clinit>` so `assert` inside a lambda triggers `$assertionsDisabled`.
    let mut lambda_idx = 0usize;
    while lambda_idx < all_pending_lambdas.len() {
        let pending = all_pending_lambdas.remove(0);
        let m = emit_lambda_helper(
            cls,
            &pending,
            captured_local_fields,
            arena,
            file,
            table,
            sema,
            private_access,
            options,
            &mut cp,
            enum_switch_maps,
            &mut lambda_counter,
            &mut uses_assertions,
            &mut all_pending_lambdas,
            &mut all_pending_anons,
            &mut all_pending_array_ctors,
            &mut all_pending_locals,
        )?;
        cf_methods.push(m);
        lambda_idx = 0;
    }

    // Emit `<clinit>` if needed (static field inits, static blocks, enum constant construction, or `$assertionsDisabled`)
    if !static_inits.is_empty() || cls.kind == ClassKind::Enum || uses_assertions {
        cf_methods.push(emit_clinit(
            cls,
            &static_inits,
            enum_constants,
            &values_field,
            &values_factory,
            uses_assertions,
            arena,
            file,
            table,
            sema,
            private_access,
            options,
            &mut cp,
            enum_switch_maps,
            &mut lambda_counter,
            &mut all_pending_lambdas,
            &mut all_pending_anons,
            &mut all_pending_array_ctors,
            &mut all_pending_locals,
        )?);
        // Drain any lambdas discovered inside `<clinit>` (static field initializers / static blocks).
        while !all_pending_lambdas.is_empty() {
            let pending = all_pending_lambdas.remove(0);
            let m = emit_lambda_helper(
                cls,
                &pending,
                captured_local_fields,
                arena,
                file,
                table,
                sema,
                private_access,
                options,
                &mut cp,
                enum_switch_maps,
                &mut lambda_counter,
                &mut uses_assertions,
                &mut all_pending_lambdas,
                &mut all_pending_anons,
                &mut all_pending_array_ctors,
                &mut all_pending_locals,
            )?;
            cf_methods.push(m);
        }
    }

    // Emit synthetic array-constructor helper methods (`T[]::new`)
    for ac in &all_pending_array_ctors {
        cf_methods.push(emit_array_ctor_helper(&mut cp, ac, options)?);
    }

    if !cp.serializable_sites.is_empty() {
        cf_methods.push(emit_lambda_deserializer(&mut cp, options)?);
    }

    // 3b. Emit fields AFTER methods so method `ldc` constants occupy low CP indices (#1..#255).
    let mut field_info_map = ahash::AHashMap::new();
    for m in members {
        if let MemberDecl::Field(fd) = m {
            for vd in &fd.declarators {
                let ann_ty = vd.annotated_ty.as_deref().unwrap_or(&fd.ty);
                let ann_extra_dims = if vd.annotated_ty.is_some() {
                    0
                } else {
                    vd.extra_dims
                };
                field_info_map.insert(
                    vd.name.name.as_str(),
                    (&fd.modifiers.annotations, ann_ty, ann_extra_dims),
                );
            }
        }
    }
    let mut cf_fields = Vec::new();
    for field in &cls.fields {
        let mut f = build_field(&mut cp, field)?;
        if let Some(&(anns, field_ty_ref, extra_dims)) = field_info_map.get(field.name.as_str()) {
            let mut vis_ta = Vec::new();
            let mut invis_ta = Vec::new();
            if !anns.is_empty() {
                let (decl_anns, type_use_anns) =
                    split_decl_and_type_use_anns(anns, "FIELD", &cls.internal_name, file.id, table);
                if !decl_anns.is_empty() {
                    emit_annotations_attrs(
                        &mut cp,
                        arena,
                        &decl_anns,
                        &cls.internal_name,
                        file.id,
                        table,
                        sema,
                        &mut f.attributes,
                    )?;
                }
                if !type_use_anns.is_empty() {
                    collect_type_annotations_slice(
                        &mut cp,
                        arena,
                        &type_use_anns,
                        &TargetType::Empty { target_type: 0x13 },
                        &element_path(field_ty_ref, extra_dims, &cls.internal_name, file.id, table),
                        &cls.internal_name,
                        file.id,
                        table,
                        sema,
                        &mut vis_ta,
                        &mut invis_ta,
                    )?;
                }
            }
            collect_type_ref_annotations(
                &mut cp,
                arena,
                field_ty_ref,
                &TargetType::Empty { target_type: 0x13 },
                &mut array_path(extra_dims),
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut vis_ta,
                &mut invis_ta,
            )?;
            push_type_annotation_attrs(&mut cp, vis_ta, invis_ta, &mut f.attributes)?;
        }
        if let Some(constant) = enum_constants
            .iter()
            .find(|c| c.name.name == field.name.as_str())
        {
            emit_annotations_attrs(
                &mut cp,
                arena,
                &constant.annotations,
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut f.attributes,
            )?;
        }
        if let Some(rc) = cls
            .record_components
            .iter()
            .find(|rc| rc.name == field.name.as_str())
        {
            if let Some((vis, invis)) = component_types.get(rc.name.as_str()) {
                push_type_annotation_attrs(&mut cp, vis.clone(), invis.clone(), &mut f.attributes)?;
            }
            let anns = propagated(rc, "FIELD");
            emit_annotations_attrs(
                &mut cp,
                arena,
                &anns,
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut f.attributes,
            )?;
        }
        cf_fields.push(f);
    }
    // Synthetic enclosing instance `final synthetic this$0` for non-static inner & anonymous classes
    if cls.needs_outer_this()
        && let Some(enc) = cls.enclosing_class
    {
        let enc_desc = format!("L{enc};");
        let name_index = cp.utf8(&super::synthetic_field_name(cls, "this$0"))?;
        let descriptor_index = cp.utf8(&enc_desc)?;
        cf_fields.push(Field {
            access_flags: FieldAccessFlags::FINAL | FieldAccessFlags::SYNTHETIC,
            name_index,
            descriptor_index,
            field_type: ristretto_classfile::FieldType::parse(&enc_desc)?,
            attributes: Vec::new(),
        });
    }
    // Synthetic captured local `final synthetic val$<name>` fields for anonymous classes
    if let Some(actx) = anon_ctx {
        for field in actx.captures {
            let desc = field.local.ty.descriptor();
            let name_index = cp.utf8(&field.field_name)?;
            let descriptor_index = cp.utf8(&desc)?;
            cf_fields.push(Field {
                access_flags: FieldAccessFlags::FINAL | FieldAccessFlags::SYNTHETIC,
                name_index,
                descriptor_index,
                field_type: ristretto_classfile::FieldType::parse(&desc)?,
                attributes: Vec::new(),
            });
        }
    }
    // Enum synthetic `$VALUES` array field
    if cls.kind == ClassKind::Enum {
        let arr_desc = format!("[L{};", cls.internal_name);
        let name_index = cp.utf8(&values_field)?;
        let descriptor_index = cp.utf8(&arr_desc)?;
        cf_fields.push(Field {
            access_flags: FieldAccessFlags::PRIVATE
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL
                | FieldAccessFlags::SYNTHETIC,
            name_index,
            descriptor_index,
            field_type: ristretto_classfile::FieldType::parse(&arr_desc)?,
            attributes: Vec::new(),
        });
    }
    if uses_assertions {
        let name_index = cp.utf8(&super::synthetic_field_name(cls, "$assertionsDisabled"))?;
        let descriptor_index = cp.utf8("Z")?;
        let mut flags =
            FieldAccessFlags::STATIC | FieldAccessFlags::FINAL | FieldAccessFlags::SYNTHETIC;
        // JVMS §4.5: all fields of an interface must have `ACC_PUBLIC | ACC_STATIC | ACC_FINAL`.
        if cls.is_interface() {
            flags |= FieldAccessFlags::PUBLIC;
        }
        cf_fields.push(Field {
            access_flags: flags,
            name_index,
            descriptor_index,
            field_type: ristretto_classfile::FieldType::Base(
                ristretto_classfile::BaseType::Boolean,
            ),
            attributes: Vec::new(),
        });
    }

    // 4. Class attributes
    let mut attributes = Vec::new();
    if options.debug_info.source {
        let name_index = cp.utf8("SourceFile")?;
        let source_file_index = cp.utf8(file.file_name())?;
        attributes.push(Attribute::SourceFile {
            name_index,
            source_file_index,
        });
    }

    // Generic class Signature
    if let Some(sig) = build_class_generic_signature(cls, table) {
        let name_index = cp.utf8("Signature")?;
        let signature_index = cp.utf8(&sig)?;
        attributes.push(Attribute::Signature {
            name_index,
            signature_index,
        });
    }

    // Record attribute (Java 16+)
    if cls.kind == ClassKind::Record {
        let mut records = Vec::with_capacity(cls.record_components.len());
        for rc in &cls.record_components {
            let mut comp_attrs = Vec::new();
            if let Some((vis, invis)) = component_types.remove(rc.name.as_str()) {
                push_type_annotation_attrs(&mut cp, vis, invis, &mut comp_attrs)?;
            }
            let anns = propagated(rc, "RECORD_COMPONENT");
            emit_annotations_attrs(
                &mut cp,
                arena,
                &anns,
                &cls.internal_name,
                file.id,
                table,
                sema,
                &mut comp_attrs,
            )?;
            if rc.ty.needs_generic_signature() {
                let s_name = cp.utf8("Signature")?;
                let s_idx = cp.utf8(&rc.ty.generic_signature())?;
                comp_attrs.push(Attribute::Signature {
                    name_index: s_name,
                    signature_index: s_idx,
                });
            }
            records.push(Record {
                name_index: cp.utf8(&rc.name)?,
                descriptor_index: cp.utf8(&rc.ty.descriptor())?,
                attributes: comp_attrs,
            });
        }
        let name_index = cp.utf8("Record")?;
        attributes.push(Attribute::Record {
            name_index,
            records,
        });
    }

    // PermittedSubclasses attribute (Java 17+)
    if options.target_version.feature() >= 17
        && (!cls.permitted_subclasses.is_empty() || enum_has_constant_bodies)
    {
        let mut class_indexes = Vec::with_capacity(cls.permitted_subclasses.len());
        for sub in &cls.permitted_subclasses {
            class_indexes.push(cp.class(sub)?);
        }
        if enum_has_constant_bodies {
            // Constant-specific subclasses have already been allocated their binary names by <clinit>.
            for anon in &all_pending_anons {
                if anon.super_class == cls.internal_name {
                    class_indexes.push(cp.class(&anon.internal_name)?);
                }
            }
        }
        let name_index = cp.utf8("PermittedSubclasses")?;
        attributes.push(Attribute::PermittedSubclasses {
            name_index,
            class_indexes,
        });
    }

    // NestHost / NestMembers (Java 11+)
    if options.target_version.uses_nestmates() {
        if cls.enclosing_class.is_some() {
            let host = cls.nest_host_name();
            if host != cls.internal_name {
                let name_index = cp.utf8("NestHost")?;
                let host_class_index = cp.class(host)?;
                attributes.push(Attribute::NestHost {
                    name_index,
                    host_class_index,
                });
            }
        } else {
            let prefix = format!("{}$", cls.internal_name);
            let mut nest_members: Vec<String> = table
                .nest_members
                .get(cls.internal_name.as_str())
                .cloned()
                .unwrap_or_default();
            for anon in &all_pending_anons {
                if anon.internal_name.starts_with(&prefix) {
                    nest_members.push(anon.internal_name.clone());
                }
            }
            nest_members.sort();
            nest_members.dedup();
            if !nest_members.is_empty() {
                let mut class_indexes = Vec::with_capacity(nest_members.len());
                for nm in &nest_members {
                    class_indexes.push(cp.class(nm)?);
                }
                let name_index = cp.utf8("NestMembers")?;
                attributes.push(Attribute::NestMembers {
                    name_index,
                    class_indexes,
                });
            }
        }
    }

    // EnclosingMethod (for anonymous/local classes)
    if let Some((enc_cls, enc_m_name, enc_m_desc)) = enclosing_method {
        let name_index = cp.utf8("EnclosingMethod")?;
        let class_index = cp.class(enc_cls)?;
        let method_index = if enc_m_name.is_empty() {
            0
        } else {
            cp.name_and_type(enc_m_name, enc_m_desc)?
        };
        attributes.push(Attribute::EnclosingMethod {
            name_index,
            class_index,
            method_index,
        });
    }

    if cls.deprecated {
        let name_index = cp.utf8("Deprecated")?;
        attributes.push(Attribute::Deprecated { name_index });
    }
    if !class_anns.is_empty() {
        emit_annotations_attrs(
            &mut cp,
            arena,
            class_anns,
            cls.enclosing_class.as_deref().unwrap_or(&cls.internal_name),
            file.id,
            table,
            sema,
            &mut attributes,
        )?;
    }
    if let Some(td) = type_decl {
        let mut class_vis_ta = Vec::new();
        let mut class_invis_ta = Vec::new();
        collect_class_type_annotations(
            &mut cp,
            arena,
            td,
            &cls.internal_name,
            file.id,
            table,
            sema,
            &mut class_vis_ta,
            &mut class_invis_ta,
        )?;
        push_type_annotation_attrs(&mut cp, class_vis_ta, class_invis_ta, &mut attributes)?;
    }

    // BootstrapMethods attribute (must come after all methods have added their invokedynamic BSMs!)
    let bsm_list = cp.bootstrap_methods().to_vec();
    if !bsm_list.is_empty() {
        let name_index = cp.utf8("BootstrapMethods")?;
        attributes.push(Attribute::BootstrapMethods {
            name_index,
            methods: bsm_list,
        });
    }

    // InnerClasses attribute (JVMS §4.7.6): emitted after fields, methods, annotations, and
    // BootstrapMethods so `cp.nested_class_refs()` captures every referenced nested class.
    emit_inner_classes_attr(
        &mut cp,
        this_class,
        cls,
        enclosing_method,
        &all_pending_anons,
        &all_pending_locals,
        table,
        &mut attributes,
    )?;

    let (constant_pool, _) = cp.into_parts();
    let mut class_file = ClassFile {
        version: options.target_version.class_file_version(),
        constant_pool,
        // The JVM uses ACC_PUBLIC on protected member classes. InnerClasses
        // carries the original source visibility for Java compilers.
        access_flags: ClassAccessFlags::from_bits_truncate(
            cls.access_flags | u16::from(cls.source_modifiers.contains(ModifierFlags::PROTECTED)),
        ),
        this_class,
        super_class,
        interfaces,
        fields: cf_fields,
        methods: cf_methods,
        attributes,
        code_source_url: None,
    };

    // Compute JVMS-verified `StackMapTable` frames for Java 6+ using `ristretto_classfile`,
    // processing ONLY methods with branch targets or exception handlers while sharing one
    // `StackMapEncoder` across all selected methods in the class.
    if options.target_version.requires_stack_map_table() {
        let mut need_smt_indices: smallvec::SmallVec<[usize; 8]> = smallvec::SmallVec::new();
        for (idx, method) in class_file.methods.iter().enumerate() {
            let (_, needs_smt) = method_code_stack_map_need(method);
            if needs_smt {
                need_smt_indices.push(idx);
            }
        }
        if !need_smt_indices.is_empty() {
            let smt_result =
                compute_stack_maps_for_methods(&mut class_file, &need_smt_indices, table);
            smt_result.map_err(|e| {
                let methods_summary: Vec<String> = class_file
                    .methods
                    .iter()
                    .map(|m| {
                        let n = class_file
                            .constant_pool
                            .try_get_utf8(m.name_index)
                            .map_or_default(ristretto_classfile::JavaStr::to_rust_string);
                        let d = class_file
                            .constant_pool
                            .try_get_utf8(m.descriptor_index)
                            .map_or_default(ristretto_classfile::JavaStr::to_rust_string);
                        format!("{n}{d}")
                    })
                    .collect();
                crate::error::Error::Internal(format!(
                    "stack map verification failed in {} (methods: [{}]): {e}",
                    cls.internal_name,
                    methods_summary.join(", ")
                ))
            })?;
        }
    }

    if options.verify_bytecode {
        class_file.verify()?;
    }

    let mut bytes = Vec::with_capacity(1024);
    class_file.to_bytes(&mut bytes)?;

    out.push(EmittedClass {
        binary_name: cls.internal_name.replace('/', "."),
        internal_name: cls.internal_name.as_str().to_string(),
        file_id: file.id,
        bytes,
    });

    // Emit any anonymous classes discovered inside this class!
    for anon in all_pending_anons {
        let mut anon_sym = table.get_class(&anon.internal_name).map_or_else(
            || ClassSymbol {
                internal_name: Symbol::intern(&anon.internal_name),
                simple_name: Symbol::EMPTY,
                package: cls.package,
                enclosing_class: Some(Symbol::intern(&anon.enclosing_class)),
                nest_host: cls.nest_host,
                kind: ClassKind::Class,
                access_flags: 0x0020,
                source_modifiers: ModifierFlags::EMPTY,
                is_source: true,
                file_id: file.id,
                span: cls.span,
                name_span: cls.name_span,
                type_params: Vec::new(),
                super_class: Some(Type::class(&anon.super_class)),
                interfaces: anon.interfaces.iter().map(Type::class).collect(),
                permitted_subclasses: Vec::new(),
                fields: Vec::new(),
                methods: Vec::new(),
                record_components: Vec::new(),
                nested_classes: ahash::AHashMap::new(),
                enum_constants: Vec::new(),
                enum_has_bodyless_constant: false,
                is_compact_source: false,
                is_in_static_context: !anon.has_outer_this,
                is_diamond_anon: false,
                deprecated: false,
                has_functional_interface_annotation: false,
                documented: false,
                inherited: false,
                retention: None,
                annotation_targets: None,
                repeatable_container: None,
                module_name: None,
                method_index: ahash::AHashMap::new(),
                field_index: ahash::AHashMap::new(),
                members_indexed: false,
            },
            |c| (*c).clone(),
        );
        anon_sym.is_in_static_context = !anon.has_outer_this;
        let enc_m = anon
            .enclosing_method
            .as_ref()
            .map(|(n, d)| (anon.enclosing_class.as_str(), n.as_str(), d.as_str()))
            .or(Some((anon.enclosing_class.as_str(), "", "")));
        let actx = AnonEmitCtx {
            is_anonymous: true,
            local_class_captures: &anon.local_class_captures,
            captures: &anon.captures,
            super_ctor_desc: &anon.super_ctor_desc,
            super_ctor_params: &anon.super_ctor_params,
            super_outer: anon.super_outer.as_deref(),
        };
        emit_class_with_members(
            &anon_sym,
            None,
            &[],
            &anon.members,
            &[],
            arena,
            file,
            table,
            sema,
            private_access,
            options,
            enc_m,
            Some(&actx),
            enum_switch_maps,
            out,
        )?;
        for m in &anon.members {
            if let MemberDecl::Type(nested) = m {
                emit_type_decl(
                    nested,
                    arena,
                    anon_sym.package.as_str(),
                    Some(anon_sym.internal_name.as_str()),
                    file,
                    table,
                    sema,
                    private_access,
                    options,
                    Some(&actx),
                    Some(enum_switch_maps),
                    out,
                )?;
            }
        }
    }

    // Emit any local classes declared inside methods/blocks (`Stmt::LocalType`)
    for local in all_pending_locals {
        if let Some(mut lsym) = table
            .get_class_sym(local.internal_name)
            .map(|c| (*c).clone())
        {
            lsym.is_in_static_context = !local.has_outer_this;
            let (l_anns, l_members, l_ecs): (&[Annotation], &[MemberDecl], &[EnumConstant]) =
                match &local.decl {
                    TypeDecl::Class(d) => (&d.modifiers.annotations, &d.members, &[]),
                    TypeDecl::Interface(d) => (&d.modifiers.annotations, &d.members, &[]),
                    TypeDecl::Enum(d) => (&d.modifiers.annotations, &d.members, &d.constants),
                    TypeDecl::Annotation(d) => (&d.modifiers.annotations, &d.members, &[]),
                    TypeDecl::Record(d) => (&d.modifiers.annotations, &d.members, &[]),
                    TypeDecl::Error(_) => continue,
                };
            let enc_m = local
                .enclosing_method
                .as_ref()
                .map(|(n, d)| (local.enclosing_class.as_str(), n.as_str(), d.as_str()))
                .or(Some((local.enclosing_class.as_str(), "", "")));
            let local_ctx = AnonEmitCtx::named(&local.local_class_captures, &local.captures);
            emit_class_with_members(
                &lsym,
                Some(&local.decl),
                l_anns,
                l_members,
                l_ecs,
                arena,
                file,
                table,
                sema,
                private_access,
                options,
                enc_m,
                local_ctx.as_ref(),
                enum_switch_maps,
                out,
            )?;
            for m in l_members {
                if let MemberDecl::Type(nested) = m {
                    emit_type_decl(
                        nested,
                        arena,
                        lsym.package.as_str(),
                        Some(lsym.internal_name.as_str()),
                        file,
                        table,
                        sema,
                        private_access,
                        options,
                        local_ctx.as_ref(),
                        Some(enum_switch_maps),
                        out,
                    )?;
                }
            }
        }
    }

    Ok(())
}

enum InstanceInitItem<'a> {
    Field(&'a FieldSymbol, ExprId),
    Block(&'a Block),
}

enum StaticInitItem<'a> {
    Field(&'a FieldSymbol, ExprId),
    Block(&'a Block),
}

fn find_method_sym<'a>(
    cls: &'a ClassSymbol,
    name: &str,
    param_count: usize,
    span: crate::span::Span,
) -> Option<&'a MethodSymbol> {
    cls.methods
        .iter()
        .find(|m| m.name == name && m.span == span)
        .or_else(|| {
            cls.methods
                .iter()
                .find(|m| m.name == name && m.params.len() == param_count)
        })
}

fn build_field(cp: &mut ConstantPoolBuilder, field: &FieldSymbol) -> Result<Field> {
    let desc = field.ty.descriptor();
    let name_index = cp.utf8(&field.name)?;
    let descriptor_index = cp.utf8(&desc)?;
    let mut attributes = Vec::new();

    if field.ty.needs_generic_signature() {
        let s_name = cp.utf8("Signature")?;
        let s_idx = cp.utf8(&field.ty.generic_signature())?;
        attributes.push(Attribute::Signature {
            name_index: s_name,
            signature_index: s_idx,
        });
    }
    // Binary consumers need instance constants too. The JVM only initializes
    // static fields from this attribute, so instance stores still go in <init>.
    if field.is_final()
        && let Some(raw_cv) = field.const_value.as_ref()
        && crate::codegen::emit_body::fits_constant_value_attr(raw_cv)
    {
        // Coerce compile-time constant to match the field's exact JVM descriptor (JVMS §4.7.2:
        // e.g. `static final double X = 0;` must emit CONSTANT_Double, not CONSTANT_Integer!).
        let coerced = if let Type::Primitive(pk) = &field.ty {
            raw_cv
                .cast_to_primitive(*pk)
                .unwrap_or_else(|| raw_cv.clone())
        } else {
            raw_cv.clone()
        };
        let cv_idx = match &coerced {
            ConstValue::Bool(b) => cp.integer(i32::from(*b))?,
            ConstValue::Byte(v) => cp.integer(i32::from(*v))?,
            ConstValue::Short(v) => cp.integer(i32::from(*v))?,
            ConstValue::Char(v) => cp.integer(i32::from(*v))?,
            ConstValue::Int(v) => cp.integer(*v)?,
            ConstValue::Long(v) => cp.long(*v)?,
            ConstValue::Float(v) => cp.float(*v)?,
            ConstValue::Double(v) => cp.double(*v)?,
            ConstValue::String(s) => cp.literal_string(s)?,
        };
        let attr_name = cp.utf8("ConstantValue")?;
        attributes.push(Attribute::ConstantValue {
            name_index: attr_name,
            constant_value_index: cv_idx,
        });
    }
    if field.deprecated {
        let attr_name = cp.utf8("Deprecated")?;
        attributes.push(Attribute::Deprecated {
            name_index: attr_name,
        });
    }

    Ok(Field {
        access_flags: FieldAccessFlags::from_bits_truncate(field.access_flags),
        name_index,
        descriptor_index,
        field_type: ristretto_classfile::FieldType::parse(&desc)?,
        attributes,
    })
}

fn check_parameter_slots(
    msym: &MethodSymbol,
    params: &[Type],
    file: &SourceFile,
    options: &CompilerOptions,
) -> Result<()> {
    // JVMS 4.3.3 includes the receiver and counts long/double twice. Abstract
    // and native methods never go through the Code attribute's local checks.
    let slots = usize::from(!msym.is_static())
        + params
            .iter()
            .map(|t| usize::from(t.slot_size()))
            .sum::<usize>();
    if slots > usize::from(u8::MAX) {
        let diagnostic = crate::diagnostic::Diagnostic::error(
            crate::diagnostic::DiagnosticCode::GENERAL,
            msym.span,
            "too many parameters",
        );
        return Err(crate::Error::CompilationFailed {
            error_count: 1,
            rendered: crate::diagnostic::render_diagnostics(
                &[diagnostic],
                std::slice::from_ref(file),
                options.error_format,
                options.color_mode,
            ),
        });
    }
    Ok(())
}

#[expect(clippy::too_many_arguments, reason = "method emission context")]
fn emit_ast_method(
    cls: &ClassSymbol,
    msym: &MethodSymbol,
    body: Option<&Block>,
    ast_params: &[crate::ast::Param],
    captured_local_fields: &[CaptureField],
    anon_ctx: Option<&AnonEmitCtx<'_>>,
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    private_access: &PrivateAccessTable,
    options: &CompilerOptions,
    cp: &mut ConstantPoolBuilder,
    enum_switch_maps: &mut EnumSwitchMapTable,
    lambda_counter: &mut u32,
    uses_assertions: &mut bool,
    pending_lambdas: &mut Vec<PendingLambdaMethod>,
    pending_anons: &mut Vec<PendingAnonClass>,
    pending_array_ctors: &mut Vec<PendingArrayCtor>,
    pending_locals: &mut Vec<PendingLocalClass>,
) -> Result<Method> {
    check_parameter_slots(msym, &msym.params, file, options)?;
    let name_index = cp.utf8(&msym.name)?;
    let descriptor_index = cp.utf8(&msym.descriptor)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::from_bits_truncate(msym.access_flags),
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };

    add_common_method_attrs(cp, msym, table, &mut method.attributes)?;
    if options.parameters && !ast_params.is_empty() {
        let names = &msym.param_names;
        emit_parameters(cp, names, 0, ast_params, cls, false, &mut method.attributes)?;
    }
    emit_parameter_annotations(
        cp,
        arena,
        &parameter_annotations(ast_params),
        cls,
        table,
        sema,
        &mut method.attributes,
    )?;

    if let Some(block) = body {
        let mut slot = u16::from(!msym.is_static());
        let mut param_slots = Vec::with_capacity(msym.params.len());
        for (idx, pty) in msym.params.iter().enumerate() {
            let pname = msym
                .param_names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("arg{idx}"));
            param_slots.push((pname, slot, pty.clone()));
            slot += pty.slot_size().max(1);
        }

        let mut emitter = BodyEmitter::new(
            &cls.internal_name,
            &msym.name,
            &msym.descriptor,
            msym.is_static(),
            msym.return_type.clone(),
            slot,
            options.target_version,
            arena,
            file,
            table,
            sema,
            private_access,
            cp,
            enum_switch_maps,
            lambda_counter,
            uses_assertions,
            pending_array_ctors,
        );
        emitter.emit_local_vars = options.debug_info.vars;
        emitter.captured_local_fields = captured_local_fields.to_vec();
        if let Some(actx) = anon_ctx {
            emitter.local_class_captures = actx.local_class_captures.clone();
        }
        let start_lbl = emitter.code.new_label();
        emitter.code.bind(start_lbl);
        if !msym.is_static() {
            emitter.bind_param_local(
                "this".to_string(),
                0,
                Type::class_sym(cls.internal_name),
                start_lbl,
            );
        }
        for (pname, pslot, pty) in param_slots {
            emitter.bind_param_local(pname, pslot, pty, start_lbl);
        }
        emitter.mark_parameter_spans(ast_params);
        emitter.emit_block(block)?;
        if emitter.alive && msym.return_type == Type::Void && !emitter.code.ends_with_terminator() {
            emitter.code.emit(Instruction::Return);
        }
        emitter.finish_root_scope();
        pending_lambdas.append(&mut emitter.pending_lambdas);
        pending_anons.append(&mut emitter.pending_anons);
        pending_locals.append(&mut emitter.pending_locals);
        let code_attr = emitter.code.finish(cp, &method, options.debug_info)?;
        method.attributes.push(code_attr);
    }

    Ok(method)
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Emits constructor hidden params, this$0/captures, JEP 513 prologue, super/this call, initializers, and record assignments"
)]
fn emit_constructor(
    cls: &ClassSymbol,
    msym: &MethodSymbol,
    body: Option<&Block>,
    ast_params: &[crate::ast::Param],
    instance_inits: &[InstanceInitItem<'_>],
    is_record_canonical: bool,
    is_local_or_anon: bool,
    captured_local_fields: &[CaptureField],
    anon_ctx: Option<&AnonEmitCtx<'_>>,
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    private_access: &PrivateAccessTable,
    options: &CompilerOptions,
    cp: &mut ConstantPoolBuilder,
    enum_switch_maps: &mut EnumSwitchMapTable,
    lambda_counter: &mut u32,
    uses_assertions: &mut bool,
    pending_lambdas: &mut Vec<PendingLambdaMethod>,
    pending_anons: &mut Vec<PendingAnonClass>,
    pending_array_ctors: &mut Vec<PendingArrayCtor>,
    pending_locals: &mut Vec<PendingLocalClass>,
) -> Result<Method> {
    // Prepend hidden constructor parameters:
    // - Enum: `(Ljava/lang/String;I` (JLS §8.9.2)
    // - Non-static inner / anonymous class: `(L<enclosing>;` (`this$0`, JLS §8.1.3)
    // - Anonymous class captured locals: `val$<name>` parameters
    let mut full_params = Vec::new();
    let mut full_names = Vec::new();
    let has_outer_this = cls.needs_outer_this();
    let mut hidden_prefix_count = 0usize;
    if cls.kind == ClassKind::Enum {
        full_params.push(Type::string());
        full_params.push(Type::Primitive(crate::ast::PrimitiveKind::Int));
        full_names.push("$enum$name".to_string());
        full_names.push("$enum$ordinal".to_string());
        hidden_prefix_count += 2;
    } else if has_outer_this && let Some(enc) = cls.enclosing_class {
        full_params.push(Type::class_sym(enc));
        full_names.push(super::synthetic_field_name(cls, "this$0").into_owned());
        hidden_prefix_count += 1;
    }
    let capture_start = full_params.len();
    for field in captured_local_fields {
        full_params.push(field.local.ty.clone());
        full_names.push(field.field_name.clone());
        hidden_prefix_count += 1;
    }
    full_params.extend(msym.params.iter().cloned());
    for (idx, _) in msym.params.iter().enumerate() {
        full_names.push(
            msym.param_names
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("arg{idx}")),
        );
    }
    check_parameter_slots(msym, &full_params, file, options)?;
    let full_desc = method_descriptor(&full_params, &Type::Void);

    let name_index = cp.utf8("<init>")?;
    let descriptor_index = cp.utf8(&full_desc)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::from_bits_truncate(msym.access_flags),
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    add_common_method_attrs(cp, msym, table, &mut method.attributes)?;
    let canonical = cls.kind == ClassKind::Record
        && msym.params.len() == cls.record_components.len()
        && msym
            .params
            .iter()
            .zip(&cls.record_components)
            .all(|(p, c)| p.erasure() == c.ty.erasure());
    if (options.parameters || canonical) && !full_names.is_empty() {
        emit_parameters(
            cp,
            &full_names,
            hidden_prefix_count,
            ast_params,
            cls,
            canonical && ast_params.is_empty(),
            &mut method.attributes,
        )?;
    }
    // JDK `Constructor.handleParameterNumberMismatch` only pads leading synthetic
    // parameters for enums and non-static member classes, not local classes.
    // Pad all leading hidden parameters (`this$0` + captured locals) for local
    // constructors so `getParameterAnnotations()` aligns with `getParameters()`.
    let pad_hidden_params = is_local_or_anon || !captured_local_fields.is_empty();
    let mut annotations = Vec::with_capacity(if pad_hidden_params {
        hidden_prefix_count + ast_params.len()
    } else {
        ast_params.len()
    });
    if pad_hidden_params {
        annotations.resize(hidden_prefix_count, &[][..]);
    }
    annotations.extend(parameter_annotations(ast_params));
    emit_parameter_annotations(
        cp,
        arena,
        &annotations,
        cls,
        table,
        sema,
        &mut method.attributes,
    )?;

    let mut slot = 1u16;
    let mut param_slots = Vec::with_capacity(full_params.len());
    for (pname, pty) in full_names.into_iter().zip(full_params) {
        param_slots.push((pname, slot, pty.clone()));
        slot += pty.slot_size().max(1);
    }

    let mut emitter = BodyEmitter::new(
        &cls.internal_name,
        "<init>",
        &full_desc,
        false,
        Type::Void,
        slot,
        options.target_version,
        arena,
        file,
        table,
        sema,
        private_access,
        cp,
        enum_switch_maps,
        lambda_counter,
        uses_assertions,
        pending_array_ctors,
    );
    emitter.emit_local_vars = options.debug_info.vars;
    emitter.captured_local_fields = captured_local_fields.to_vec();
    if let Some(actx) = anon_ctx {
        emitter.local_class_captures = actx.local_class_captures.clone();
    }
    let start_lbl = emitter.code.new_label();
    emitter.code.bind(start_lbl);
    emitter.bind_param_local(
        "this".to_string(),
        0,
        Type::class_sym(cls.internal_name),
        start_lbl,
    );
    for (index, (pname, pslot, pty)) in param_slots.iter().enumerate() {
        let declaration = if index < hidden_prefix_count {
            Some(crate::Span::SYNTHETIC)
        } else {
            ast_params
                .get(index - hidden_prefix_count)
                .map(|p| p.name.span)
        };
        emitter.bind_declared_param(pname.clone(), *pslot, pty.clone(), start_lbl, declaration);
    }
    // Also bind each captured outer local by its source name to its constructor parameter slot so
    // `super(capturedVar)` / early-ctor prologue expressions read the parameter slot instead of
    // emitting `getfield` on `uninitializedThis` (JVMS §4.10.2.4)!
    for (idx, field) in captured_local_fields.iter().enumerate() {
        if let Some((_, pslot, _)) = param_slots.get(capture_start + idx) {
            emitter.bind_declared_param(
                field.local.name.clone(),
                *pslot,
                field.local.ty.clone(),
                start_lbl,
                field.local.declaration,
            );
        }
    }

    let super_name = cls
        .super_class
        .as_ref()
        .map_or_else(|| "java/lang/Object".to_string(), Type::internal_name);

    // Locate explicit `super(...)` / `this(...)` call index (may appear after prologue statements in Java 25 JEP 513!).
    let explicit_ctor_idx = body.and_then(|b| {
        arena
            .stmt_list(b.stmts)
            .iter()
            .position(|&s| matches!(arena.stmt(s), Stmt::ExplicitConstructorCall(_)))
    });
    let calls_this = explicit_ctor_idx
        .and_then(|idx| arena.stmt_list(body?.stmts).get(idx).copied())
        .is_some_and(|s| {
            matches!(
                arena.stmt(s),
                Stmt::ExplicitConstructorCall(c) if !c.is_super
            )
        });

    // Store synthetic `this$0` and anonymous `val$<name>` fields BEFORE `super(...)` (JVMS-valid on `uninitializedThis`,
    // matching OpenJDK `javac` so superclass constructors calling overridden methods see initialized outer/captured fields!).
    if !calls_this {
        if has_outer_this && let Some(enc) = cls.enclosing_class {
            emitter.code.emit(Instruction::Aload_0);
            emitter.code.emit(Instruction::Aload_1);
            let fref = emitter.cp.field_ref(
                &cls.internal_name,
                &super::synthetic_field_name(cls, "this$0"),
                &format!("L{enc};"),
            )?;
            emitter.code.emit(Instruction::Putfield(fref));
        }
        for (idx, field) in captured_local_fields.iter().enumerate() {
            if let Some((_, pslot, _)) = param_slots.get(capture_start + idx) {
                let field_name = &field.field_name;
                let cty = &field.local.ty;
                emitter.code.emit(Instruction::Aload_0);
                emitter.code.emit_load(cty, *pslot);
                let fref =
                    emitter
                        .cp
                        .field_ref(&cls.internal_name, field_name, &cty.descriptor())?;
                emitter.code.emit(Instruction::Putfield(fref));
            }
        }
    }

    if let Some(b) = body {
        if let Some(ctor_idx) = explicit_ctor_idx {
            let stmts = arena.stmt_list(b.stmts);
            // Emit JEP 513 prologue statements and explicit `super(...)`/`this(...)` in early
            // construction context (`this` is still `uninitializedThis`!).
            emitter.in_early_ctor = true;
            for &s in stmts.get(..ctor_idx).unwrap_or(&[]) {
                emitter.emit_stmt_id(s)?;
            }
            if let Some(&ctor_stmt) = stmts.get(ctor_idx) {
                emitter.emit_stmt_id(ctor_stmt)?;
            }
            emitter.in_early_ctor = false;
            if !calls_this {
                emit_instance_initializers(&mut emitter, instance_inits)?;
            }
            for &s in stmts.get(ctor_idx + 1..).unwrap_or(&[]) {
                if !emitter.alive {
                    break;
                }
                emitter.emit_stmt_id(s)?;
            }
        } else {
            // Implicit `super()` call
            emit_implicit_super_call(&mut emitter, cls, &super_name, msym.span)?;
            emit_instance_initializers(&mut emitter, instance_inits)?;
            emitter.emit_block(b)?;
        }
    } else if let Some(actx) = anon_ctx
        && actx.is_anonymous
    {
        // Anonymous class synthetic `<init>`: forward superclass arguments to `super.<init>(...)`!
        emitter.code.emit(Instruction::Aload_0);
        if actx.super_outer.is_none()
            && let Some(sc) = table.get_class(&super_name)
            && let Some(sc_enc) = sema.constructor_outer(&sc)
        {
            emitter.emit_super_outer(&sc_enc)?;
        }
        let mut args = param_slots.iter().skip(hidden_prefix_count);
        if actx.super_outer.is_some()
            && let Some((_, slot, ty)) = args.next()
        {
            emitter.code.emit_load(ty, *slot);
        }
        let parent = Symbol::intern(&super_name);
        let captures = emitter.emit_local_captures(parent, true)?;
        let mut descriptor = actx.super_ctor_desc.to_owned();
        if !captures.is_empty() {
            let offset = table
                .get_class_sym(parent)
                .and_then(|cls| sema.constructor_outer(&cls))
                .map_or(1, |enc| enc.len() + 3);
            descriptor.insert_str(
                offset,
                &captures.iter().map(Type::descriptor).collect::<String>(),
            );
        }
        for (_, pslot, pty) in args {
            emitter.code.emit_load(pty, *pslot);
        }
        emitter.emit_ctor_invoke(parent, &descriptor)?;
        emit_instance_initializers(&mut emitter, instance_inits)?;
    } else {
        emit_implicit_super_call(&mut emitter, cls, &super_name, msym.span)?;
        emit_instance_initializers(&mut emitter, instance_inits)?;
    }

    // Record canonical/compact constructor assigns component fields from component parameters!
    if is_record_canonical && !calls_this {
        for (rc, (_, pslot, pty)) in cls
            .record_components
            .iter()
            .zip(param_slots.iter().skip(hidden_prefix_count))
        {
            emitter.code.emit(Instruction::Aload_0);
            emitter.code.emit_load(pty, *pslot);
            let fref = emitter
                .cp
                .field_ref(&cls.internal_name, &rc.name, &rc.ty.descriptor())?;
            emitter.code.emit(Instruction::Putfield(fref));
        }
    }

    if emitter.alive && !emitter.code.ends_with_terminator() {
        emitter.code.emit(Instruction::Return);
    }

    emitter.finish_root_scope();
    pending_lambdas.append(&mut emitter.pending_lambdas);
    pending_anons.append(&mut emitter.pending_anons);
    pending_locals.append(&mut emitter.pending_locals);
    let code_attr = emitter.code.finish(cp, &method, options.debug_info)?;
    method.attributes.push(code_attr);
    Ok(method)
}

fn emit_implicit_super_call(
    emitter: &mut BodyEmitter<'_>,
    cls: &ClassSymbol,
    super_name: &str,
    ctor_span: crate::span::Span,
) -> Result<()> {
    if cls.internal_name == Symbol::OBJECT {
        return Ok(());
    }
    emitter.code.emit(Instruction::Aload_0);
    if cls.kind == ClassKind::Enum {
        emitter.code.emit(Instruction::Aload_1);
        emitter.code.emit(Instruction::Iload_2);
        let mref = emitter
            .cp
            .method_ref("java/lang/Enum", "<init>", "(Ljava/lang/String;I)V")?;
        emitter.code.emit(Instruction::Invokespecial(mref));
        return Ok(());
    }
    let super_sym = Symbol::intern(super_name);
    let sc_enc_opt = emitter
        .table
        .get_class_sym(super_sym)
        .and_then(|sc| emitter.sema.constructor_outer(&sc));
    if let Some(sc_enc) = sc_enc_opt {
        emitter.emit_super_outer(&sc_enc)?;
    }
    let captures: String = emitter
        .emit_local_captures(super_sym, true)?
        .iter()
        .map(Type::descriptor)
        .collect();
    if let Some(crate::sema::env::Resolution::Method(m)) = emitter
        .sema
        .implicit_super_resolutions
        .get(&(cls.internal_name, ctor_span))
    {
        let m = std::sync::Arc::clone(m);
        emitter.emit_call_arguments(&[], &m.param_types, m.varargs_elem_type.as_ref())?;
        let mut full_desc = if sc_enc_opt.is_some() {
            full_ctor_descriptor(
                super_sym,
                m.descriptor.as_str(),
                m.param_types.len(),
                emitter.table,
            )
        } else {
            m.descriptor.to_string()
        };
        if !captures.is_empty() {
            let offset = sc_enc_opt.map_or(1, |enc| enc.len() + 3);
            full_desc.insert_str(offset, &captures);
        }
        emitter.emit_ctor_invoke(super_sym, &full_desc)?;
    } else if let Some(sc_enc) = sc_enc_opt {
        let desc = format!("(L{sc_enc};{captures})V");
        emitter.emit_ctor_invoke(super_sym, &desc)?;
    } else {
        emitter.emit_ctor_invoke(super_sym, &format!("({captures})V"))?;
    }
    Ok(())
}

fn emit_instance_initializers(
    emitter: &mut BodyEmitter<'_>,
    inits: &[InstanceInitItem<'_>],
) -> Result<()> {
    let prior = emitter.enclosing_method.take();
    for item in inits {
        match item {
            InstanceInitItem::Field(fsym, expr) => {
                emitter.code.emit(Instruction::Aload_0);
                emitter.emit_expr_converted(*expr, &fsym.ty)?;
                let fref = emitter
                    .cp
                    .field_ref(&fsym.owner, &fsym.name, &fsym.ty.descriptor())?;
                emitter.code.emit(Instruction::Putfield(fref));
            }
            InstanceInitItem::Block(block) => {
                emitter.emit_block(block)?;
            }
        }
    }
    emitter.enclosing_method = prior;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Emits static initializer including $assertionsDisabled, enum constants + $VALUES, and static field/block initializers"
)]
fn emit_clinit(
    cls: &ClassSymbol,
    static_inits: &[StaticInitItem<'_>],
    enum_constants: &[EnumConstant],
    values_field: &str,
    values_factory: &str,
    uses_assertions: bool,
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    private_access: &PrivateAccessTable,
    options: &CompilerOptions,
    cp: &mut ConstantPoolBuilder,
    enum_switch_maps: &mut EnumSwitchMapTable,
    lambda_counter: &mut u32,
    pending_lambdas: &mut Vec<PendingLambdaMethod>,
    pending_anons: &mut Vec<PendingAnonClass>,
    pending_array_ctors: &mut Vec<PendingArrayCtor>,
    pending_locals: &mut Vec<PendingLocalClass>,
) -> Result<Method> {
    let name_index = cp.utf8("<clinit>")?;
    let descriptor_index = cp.utf8("()V")?;
    let mut method = Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    let mut dummy_assert = uses_assertions;
    let mut emitter = BodyEmitter::new(
        &cls.internal_name,
        "<clinit>",
        "()V",
        true,
        Type::Void,
        0,
        options.target_version,
        arena,
        file,
        table,
        sema,
        private_access,
        cp,
        enum_switch_maps,
        lambda_counter,
        &mut dummy_assert,
        pending_array_ctors,
    );
    emitter.emit_local_vars = options.debug_info.vars;

    // Assertion status belongs to the lexically enclosing top-level class (JLS 14.10).
    if uses_assertions {
        let mut host = cls.internal_name;
        let mut enclosing = cls.enclosing_class;
        while let Some(outer) = enclosing {
            host = outer;
            enclosing = table
                .get_source_class_sym(outer)
                .and_then(|c| c.enclosing_class);
        }
        emitter.emit_reference_class_literal(&host)?;
        let das = emitter
            .cp
            .method_ref("java/lang/Class", "desiredAssertionStatus", "()Z")?;
        emitter.code.emit(Instruction::Invokevirtual(das));
        let is_disabled = emitter.code.new_label();
        let store_lbl = emitter.code.new_label();
        emitter.code.branch(BranchKind::Ifeq, is_disabled);
        emitter.code.emit(Instruction::Iconst_0);
        emitter.code.branch(BranchKind::Goto, store_lbl);
        emitter.code.bind(is_disabled);
        emitter.code.emit(Instruction::Iconst_1);
        emitter.code.bind(store_lbl);
        let fref = emitter.cp.field_ref(
            &cls.internal_name,
            &super::synthetic_field_name(cls, "$assertionsDisabled"),
            "Z",
        )?;
        emitter.code.emit(Instruction::Putstatic(fref));
    }

    // Enum constants + `$VALUES` initialization
    if cls.kind == ClassKind::Enum {
        let cls_desc = format!("L{};", cls.internal_name);
        let arr_desc = format!("[L{};", cls.internal_name);
        let mut enum_anon_counter = 0u32;
        for (ord, ec) in enum_constants.iter().enumerate() {
            let Some(crate::sema::env::Resolution::Method(m)) =
                sema.ctor_call_resolutions.get(&ec.span)
            else {
                return Err(crate::Error::Internal(format!(
                    "missing constructor resolution for {}",
                    ec.name.name
                )));
            };
            let descriptor = &m.descriptor;
            let param_types = &m.param_types;
            let varargs_elem_type = &m.varargs_elem_type;

            let alloc_cls_name = if ec.body.is_some() {
                enum_anon_counter += 1;
                table
                    .local_class_names
                    .get(&(ec.span.file, ec.span))
                    .map_or_else(
                        || format!("{}${enum_anon_counter}", cls.internal_name),
                        ToString::to_string,
                    )
            } else {
                cls.internal_name.as_str().to_string()
            };
            let alloc_cidx = emitter.cp.class(&alloc_cls_name)?;

            emitter.code.emit(Instruction::New(alloc_cidx));
            emitter.code.emit(Instruction::Dup);
            let sidx = emitter.cp.string(&ec.name.name)?;
            emitter.code.emit_ldc(sidx);
            emitter
                .code
                .emit_int_const(emitter.cp, i32::try_from(ord).unwrap_or(0))?;

            emitter.emit_call_arguments(&ec.args, param_types, varargs_elem_type.as_ref())?;
            let ctor_desc = format!(
                "(Ljava/lang/String;I{}",
                descriptor.strip_prefix('(').unwrap_or(descriptor)
            );
            if let Some(ec_body) = ec.body.as_ref() {
                emitter.pending_anons.push(PendingAnonClass {
                    internal_name: alloc_cls_name.clone(),
                    super_class: cls.internal_name.as_str().to_string(),
                    interfaces: Vec::new(),
                    enclosing_class: cls.internal_name.as_str().to_string(),
                    has_outer_this: false,
                    captures: Vec::new(),
                    local_class_captures: ahash::AHashMap::new(),
                    super_ctor_desc: ctor_desc.clone(),
                    super_ctor_params: crate::codegen::private_access::parse_descriptor_types(
                        &ctor_desc,
                    )
                    .0,
                    enclosing_method: None,
                    super_outer: None,
                    members: ec_body.clone(),
                });
            }
            let mref = emitter
                .cp
                .method_ref(&alloc_cls_name, "<init>", &ctor_desc)?;
            emitter.code.emit(Instruction::Invokespecial(mref));
            let fref = emitter
                .cp
                .field_ref(&cls.internal_name, &ec.name.name, &cls_desc)?;
            emitter.code.emit(Instruction::Putstatic(fref));
        }
        let factory =
            emitter
                .cp
                .method_ref(&cls.internal_name, values_factory, &format!("(){arr_desc}"))?;
        emitter.code.emit(Instruction::Invokestatic(factory));
        let vfref = emitter
            .cp
            .field_ref(&cls.internal_name, values_field, &arr_desc)?;
        emitter.code.emit(Instruction::Putstatic(vfref));
    }

    for item in static_inits {
        match item {
            StaticInitItem::Field(fsym, expr) => {
                emitter.emit_expr_converted(*expr, &fsym.ty)?;
                let fref = emitter
                    .cp
                    .field_ref(&fsym.owner, &fsym.name, &fsym.ty.descriptor())?;
                emitter.code.emit(Instruction::Putstatic(fref));
            }
            StaticInitItem::Block(block) => {
                emitter.emit_block(block)?;
            }
        }
    }

    if emitter.alive && !emitter.code.ends_with_terminator() {
        emitter.code.emit(Instruction::Return);
    }

    emitter.finish_root_scope();
    pending_lambdas.append(&mut emitter.pending_lambdas);
    pending_anons.append(&mut emitter.pending_anons);
    pending_locals.append(&mut emitter.pending_locals);
    let code_attr = emitter.code.finish(cp, &method, options.debug_info)?;
    method.attributes.push(code_attr);
    Ok(method)
}

#[expect(clippy::too_many_arguments, reason = "lambda helper emission context")]
fn emit_lambda_helper(
    cls: &ClassSymbol,
    pending: &PendingLambdaMethod,
    captured_local_fields: &[CaptureField],
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    sema: &UnitSema,
    private_access: &PrivateAccessTable,
    options: &CompilerOptions,
    cp: &mut ConstantPoolBuilder,
    enum_switch_maps: &mut EnumSwitchMapTable,
    lambda_counter: &mut u32,
    uses_assertions: &mut bool,
    pending_lambdas: &mut Vec<PendingLambdaMethod>,
    pending_anons: &mut Vec<PendingAnonClass>,
    pending_array_ctors: &mut Vec<PendingArrayCtor>,
    pending_locals: &mut Vec<PendingLocalClass>,
) -> Result<Method> {
    let mut flags = MethodAccessFlags::PRIVATE | MethodAccessFlags::SYNTHETIC;
    if pending.is_static {
        flags |= MethodAccessFlags::STATIC;
    }
    let name_index = cp.utf8(&pending.name)?;
    let descriptor_index = cp.utf8(&pending.descriptor)?;
    let mut method = Method {
        access_flags: flags,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };

    let mut slot = u16::from(!pending.is_static);
    let mut param_slots = Vec::new();
    for local in &pending.captures {
        param_slots.push((
            local.name.clone(),
            slot,
            local.ty.clone(),
            local.declaration,
        ));
        slot += local.ty.slot_size().max(1);
    }
    for (pname, pty, decl) in &pending.params {
        param_slots.push((pname.clone(), slot, pty.clone(), *decl));
        slot += pty.slot_size().max(1);
    }

    let enclosing = cp.lambda_enclosing_methods.remove(&pending.name);
    let mut emitter = BodyEmitter::new(
        &cls.internal_name,
        &pending.name,
        &pending.descriptor,
        pending.is_static,
        pending.return_type.clone(),
        slot,
        options.target_version,
        arena,
        file,
        table,
        sema,
        private_access,
        cp,
        enum_switch_maps,
        lambda_counter,
        uses_assertions,
        pending_array_ctors,
    );
    emitter.emit_local_vars = options.debug_info.vars;
    emitter.captured_local_fields = captured_local_fields.to_vec();
    emitter.local_class_captures = pending.local_class_captures.clone();
    emitter.enclosing_method = enclosing
        .as_ref()
        .map(|(name, desc)| (name.as_str(), desc.as_str()));
    let start_lbl = emitter.code.new_label();
    emitter.code.bind(start_lbl);
    if !pending.is_static {
        emitter.bind_param_local(
            "this".to_string(),
            0,
            Type::class_sym(cls.internal_name),
            start_lbl,
        );
    }
    for (pname, pslot, pty, decl) in param_slots {
        emitter.bind_declared_param(pname, pslot, pty, start_lbl, decl);
    }

    match &pending.body {
        ImplementationBody::Adapter(target) => {
            emitter.emit_method_ref_adapter(target, &pending.params)?;
        }
        ImplementationBody::Lambda(LambdaBody::Expr(expr)) => {
            emitter.mark_span(arena.expr(*expr).span);
            if pending.return_type == Type::Void {
                let t = emitter.emit_expr_for_effect(*expr)?;
                emitter.code.emit_pop(&t);
                emitter.code.emit(Instruction::Return);
            } else {
                emitter.emit_expr_converted(*expr, &pending.return_type)?;
                emitter.code.emit_return(&pending.return_type);
            }
        }
        ImplementationBody::Lambda(LambdaBody::Block(block)) => {
            emitter.emit_block(block)?;
            if emitter.alive
                && pending.return_type == Type::Void
                && !emitter.code.ends_with_terminator()
            {
                emitter.code.emit(Instruction::Return);
            }
        }
    }

    emitter.finish_root_scope();
    pending_lambdas.append(&mut emitter.pending_lambdas);
    pending_anons.append(&mut emitter.pending_anons);
    pending_locals.append(&mut emitter.pending_locals);
    let code_attr = emitter.code.finish(cp, &method, options.debug_info)?;
    method.attributes.push(code_attr);
    Ok(method)
}

/// Accept only descriptors and handles recorded at serializable sites in this class.
/// Reuse the original invokedynamic after validating and unpacking its captures.
#[expect(
    clippy::too_many_lines,
    reason = "Emits hash-dispatched $deserializeLambda$ validation and capture unpacking"
)]
fn emit_lambda_deserializer(
    cp: &mut ConstantPoolBuilder,
    options: &CompilerOptions,
) -> Result<Method> {
    const SERIALIZED: &str = "java/lang/invoke/SerializedLambda";
    struct SiteMeta {
        kind_code: i32,
        owner: String,
        impl_name: String,
        impl_desc: String,
        site: crate::codegen::cp::SerializableSite,
    }
    let mut method = Method {
        access_flags: MethodAccessFlags::STATIC
            | MethodAccessFlags::PRIVATE
            | MethodAccessFlags::SYNTHETIC,
        name_index: cp.utf8("$deserializeLambda$")?,
        descriptor_index: cp.utf8("(Ljava/lang/invoke/SerializedLambda;)Ljava/lang/Object;")?,
        attributes: Vec::new(),
    };
    let sites = std::mem::take(&mut cp.serializable_sites);
    let mut code = CodeBuilder::new(1);
    let equals = cp.method_ref("java/lang/String", "equals", "(Ljava/lang/Object;)Z")?;
    let capture = cp.method_ref(SERIALIZED, "getCapturedArg", "(I)Ljava/lang/Object;")?;

    let mut metas = Vec::with_capacity(sites.len());
    for site in sites {
        let pool = cp.pool();
        let (kind, index) = pool.try_get_method_handle(site.implementation)?;
        let (class, nat) = pool
            .try_get_method_ref(*index)
            .or_else(|_| pool.try_get_interface_method_ref(*index))?;
        let (name, desc) = pool.try_get_name_and_type(*nat)?;
        let owner = pool.try_get_class(*class)?.to_rust_string();
        let impl_name = pool.try_get_utf8(*name)?.to_rust_string();
        let impl_desc = pool.try_get_utf8(*desc)?.to_rust_string();
        metas.push(SiteMeta {
            kind_code: i32::from(kind.kind()),
            owner,
            impl_name,
            impl_desc,
            site,
        });
    }

    let fail_lbl = code.new_label();
    let emit_site = |code: &mut CodeBuilder,
                     cp: &mut ConstantPoolBuilder,
                     meta: &SiteMeta,
                     next: crate::codegen::code::Label|
     -> Result<()> {
        for (getter, expected) in [
            ("getImplMethodKind", meta.kind_code),
            (
                "getCapturedArgCount",
                i32::try_from(meta.site.captures.len()).unwrap_or(0),
            ),
        ] {
            code.emit(Instruction::Aload_0);
            code.emit(Instruction::Invokevirtual(
                cp.method_ref(SERIALIZED, getter, "()I")?,
            ));
            code.emit_int_const(cp, expected)?;
            code.branch(BranchKind::IfIcmpne, next);
        }
        for (getter, expected) in [
            ("getImplClass", meta.owner.as_str()),
            ("getImplMethodName", meta.impl_name.as_str()),
            ("getImplMethodSignature", meta.impl_desc.as_str()),
            (
                "getFunctionalInterfaceClass",
                meta.site.target.interface_name.as_str(),
            ),
            (
                "getFunctionalInterfaceMethodName",
                meta.site.target.sam_name.as_str(),
            ),
            (
                "getFunctionalInterfaceMethodSignature",
                meta.site.target.sam_erased_descriptor.as_str(),
            ),
            (
                "getInstantiatedMethodType",
                meta.site.target.instantiated_descriptor.as_str(),
            ),
        ] {
            code.emit_ldc(cp.string(expected)?);
            code.emit(Instruction::Aload_0);
            code.emit(Instruction::Invokevirtual(cp.method_ref(
                SERIALIZED,
                getter,
                "()Ljava/lang/String;",
            )?));
            code.emit(Instruction::Invokevirtual(equals));
            code.branch(BranchKind::Ifeq, next);
        }
        for (i, ty) in meta.site.captures.iter().enumerate() {
            code.emit(Instruction::Aload_0);
            code.emit_int_const(cp, i32::try_from(i).unwrap_or(0))?;
            code.emit(Instruction::Invokevirtual(capture));
            let boxed = ty.boxed().erasure().internal_name();
            if boxed != "java/lang/Object" {
                code.emit(Instruction::Checkcast(cp.class(&boxed)?));
            }
            if let Type::Primitive(p) = ty {
                let (name, desc) = crate::codegen::emit_body::unbox_method(*p);
                code.emit(Instruction::Invokevirtual(
                    cp.method_ref(&boxed, name, desc)?,
                ));
            }
        }
        code.emit(Instruction::Invokedynamic(meta.site.indy));
        code.emit(Instruction::Areturn);
        Ok(())
    };

    if metas.len() >= 2 {
        // Dispatch by Java `String.hashCode()` of `getImplMethodName()` via `lookupswitch`.
        let mut buckets: std::collections::BTreeMap<i32, Vec<usize>> =
            std::collections::BTreeMap::new();
        for (idx, m) in metas.iter().enumerate() {
            let h = java_str_hash(&m.impl_name);
            buckets.entry(h).or_default().push(idx);
        }
        let get_name = cp.method_ref(SERIALIZED, "getImplMethodName", "()Ljava/lang/String;")?;
        let hash_code = cp.method_ref("java/lang/String", "hashCode", "()I")?;
        code.emit(Instruction::Aload_0);
        code.emit(Instruction::Invokevirtual(get_name));
        code.emit(Instruction::Invokevirtual(hash_code));
        let mut pairs = Vec::with_capacity(buckets.len());
        let mut bucket_entries = Vec::with_capacity(buckets.len());
        for (h, idxs) in buckets {
            let lbl = code.new_label();
            pairs.push((h, lbl));
            bucket_entries.push((lbl, idxs));
        }
        code.lookup_switch(fail_lbl, pairs);
        for (blbl, idxs) in bucket_entries {
            code.bind(blbl);
            for (pos, m_idx) in idxs.iter().enumerate() {
                let is_last = pos + 1 == idxs.len();
                let next = if is_last { fail_lbl } else { code.new_label() };
                if let Some(meta) = metas.get(*m_idx) {
                    emit_site(&mut code, cp, meta, next)?;
                }
                if !is_last {
                    code.bind(next);
                }
            }
        }
    } else {
        for meta in &metas {
            emit_site(&mut code, cp, meta, fail_lbl)?;
        }
    }

    code.bind(fail_lbl);
    let error = "java/lang/IllegalArgumentException";
    code.emit(Instruction::New(cp.class(error)?));
    code.emit(Instruction::Dup);
    code.emit(Instruction::Invokespecial(
        cp.method_ref(error, "<init>", "()V")?,
    ));
    code.emit(Instruction::Athrow);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn java_str_hash(s: &str) -> i32 {
    let mut h: i32 = 0;
    for u in s.encode_utf16() {
        h = h.wrapping_mul(31).wrapping_add(i32::from(u));
    }
    h
}

/// Emit one lazy ordinal map with `NoSuchFieldError` guards for binary compatibility.
fn emit_enum_switch_map_class(
    enum_internal: &str,
    entry: &crate::codegen::cp::EnumSwitchMapEntry,
    file: &SourceFile,
    table: &SymbolTable,
    options: &CompilerOptions,
    out: &mut Vec<EmittedClass>,
) -> Result<()> {
    let mut cp = ConstantPoolBuilder::new();
    let helper_name = &entry.helper_class;
    let this_class = cp.class(helper_name)?;
    let super_class = cp.class("java/lang/Object")?;

    let fields = vec![Field {
        access_flags: FieldAccessFlags::STATIC
            | FieldAccessFlags::FINAL
            | FieldAccessFlags::SYNTHETIC,
        name_index: cp.utf8(&entry.field_name)?,
        descriptor_index: cp.utf8("[I")?,
        field_type: ristretto_classfile::FieldType::parse("[I")?,
        attributes: Vec::new(),
    }];

    let mut clinit = Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index: cp.utf8("<clinit>")?,
        descriptor_index: cp.utf8("()V")?,
        attributes: Vec::new(),
    };
    let mut code = CodeBuilder::new(0);
    let nsfe_cls = cp.class("java/lang/NoSuchFieldError")?;
    {
        let enum_desc = format!("L{enum_internal};");
        let values_desc = format!("()[{enum_desc}");
        let values_ref = cp.method_ref(enum_internal, "values", &values_desc)?;
        let ord_ref = cp.method_ref(enum_internal, "ordinal", "()I")?;
        let map_field = cp.field_ref(helper_name, &entry.field_name, "[I")?;

        code.emit(Instruction::Invokestatic(values_ref));
        code.emit(Instruction::Arraylength);
        code.emit(Instruction::Newarray(
            ristretto_classfile::attributes::ArrayType::Int,
        ));
        code.emit(Instruction::Putstatic(map_field));

        for (pos, cname) in entry.constants.iter().enumerate() {
            let start = code.new_label();
            let end = code.new_label();
            let handler = code.new_label();
            let next = code.new_label();
            let cfield = cp.field_ref(enum_internal, cname, &enum_desc)?;
            code.bind(start);
            code.emit(Instruction::Getstatic(map_field));
            code.emit(Instruction::Getstatic(cfield));
            code.emit(Instruction::Invokevirtual(ord_ref));
            code.emit_int_const(&mut cp, i32::try_from(pos + 1).unwrap_or(1))?;
            code.emit(Instruction::Iastore);
            code.bind(end);
            code.branch(BranchKind::Goto, next);
            code.add_exception(start, end, handler, nsfe_cls);
            code.bind(handler);
            code.emit(Instruction::Pop);
            code.bind(next);
        }
    }
    code.emit(Instruction::Return);
    clinit
        .attributes
        .push(code.finish(&mut cp, &clinit, options.debug_info)?);

    let mut attributes = Vec::new();
    if options.debug_info.source {
        attributes.push(Attribute::SourceFile {
            name_index: cp.utf8("SourceFile")?,
            source_file_index: cp.utf8(file.file_name())?,
        });
    }
    let (constant_pool, _) = cp.into_parts();
    let mut class_file = ClassFile {
        version: options.target_version.class_file_version(),
        constant_pool,
        access_flags: ClassAccessFlags::SUPER | ClassAccessFlags::SYNTHETIC,
        this_class,
        super_class,
        interfaces: Vec::new(),
        fields,
        methods: vec![clinit],
        attributes,
        code_source_url: None,
    };
    if options.target_version.requires_stack_map_table() {
        compute_stack_maps_for_methods(&mut class_file, &[0], table)?;
    }
    if options.verify_bytecode {
        class_file.verify()?;
    }
    let mut bytes = Vec::with_capacity(512);
    class_file.to_bytes(&mut bytes)?;
    out.push(EmittedClass {
        binary_name: helper_name.replace('/', "."),
        internal_name: helper_name.clone(),
        file_id: file.id,
        bytes,
    });
    Ok(())
}

fn static_inits_contain_direct_assert(arena: &AstArena, inits: &[StaticInitItem<'_>]) -> bool {
    inits.iter().any(|init| match init {
        StaticInitItem::Block(b) => block_contains_direct_assert(arena, b),
        StaticInitItem::Field(_, e) => expr_contains_direct_assert(arena, *e),
    })
}

fn block_contains_direct_assert(arena: &AstArena, block: &Block) -> bool {
    arena
        .stmt_list(block.stmts)
        .iter()
        .any(|&sid| stmt_contains_direct_assert(arena, sid))
}

fn stmt_contains_direct_assert(arena: &AstArena, sid: StmtId) -> bool {
    crate::grow_stack(|| stmt_contains_direct_assert_inner(arena, sid))
}

fn stmt_contains_direct_assert_inner(arena: &AstArena, sid: StmtId) -> bool {
    match arena.stmt(sid) {
        Stmt::Assert { .. } => true,
        Stmt::LocalType(_)
        | Stmt::Empty(_)
        | Stmt::Error(_)
        | Stmt::Break { .. }
        | Stmt::Continue { .. }
        | Stmt::Return { value: None, .. } => false,
        Stmt::Block(b) => block_contains_direct_assert(arena, b),
        Stmt::LocalVar(id, _) => arena.local_var(*id).declarators.iter().any(|d| {
            d.init
                .is_some_and(|e| expr_contains_direct_assert(arena, e))
        }),
        Stmt::Expr(e, _)
        | Stmt::Throw { value: e, .. }
        | Stmt::Yield { value: e, .. }
        | Stmt::Return { value: Some(e), .. } => expr_contains_direct_assert(arena, *e),
        Stmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            expr_contains_direct_assert(arena, *cond)
                || stmt_contains_direct_assert(arena, *then_branch)
                || else_branch.is_some_and(|eb| stmt_contains_direct_assert(arena, eb))
        }
        Stmt::While { cond, body, .. } | Stmt::DoWhile { body, cond, .. } => {
            expr_contains_direct_assert(arena, *cond) || stmt_contains_direct_assert(arena, *body)
        }
        Stmt::For(f) => {
            f.init.as_ref().is_some_and(|i| match i {
                ForInit::LocalVar(v) => v.declarators.iter().any(|d| {
                    d.init
                        .is_some_and(|e| expr_contains_direct_assert(arena, e))
                }),
                ForInit::Exprs(es) => arena
                    .expr_list(*es)
                    .iter()
                    .any(|&e| expr_contains_direct_assert(arena, e)),
            }) || f
                .cond
                .is_some_and(|c| expr_contains_direct_assert(arena, c))
                || arena
                    .expr_list(f.update)
                    .iter()
                    .any(|&u| expr_contains_direct_assert(arena, u))
                || stmt_contains_direct_assert(arena, f.body)
        }
        Stmt::EnhancedFor(ef) => {
            expr_contains_direct_assert(arena, ef.iterable)
                || stmt_contains_direct_assert(arena, ef.body)
        }
        Stmt::Switch(sw) => switch_contains_direct_assert(arena, sw),
        Stmt::Synchronized(s) => {
            expr_contains_direct_assert(arena, s.expr)
                || block_contains_direct_assert(arena, &s.body)
        }
        Stmt::Try(t) => {
            t.resources.iter().any(|r| match r {
                TryResource::VarDecl { init, .. } => expr_contains_direct_assert(arena, *init),
                TryResource::Expr(e) => expr_contains_direct_assert(arena, *e),
            }) || block_contains_direct_assert(arena, &t.body)
                || t.catches
                    .iter()
                    .any(|c| block_contains_direct_assert(arena, &c.body))
                || t.finally
                    .as_ref()
                    .is_some_and(|f| block_contains_direct_assert(arena, f))
        }
        Stmt::Labeled { stmt, .. } => stmt_contains_direct_assert(arena, *stmt),
        Stmt::ExplicitConstructorCall(c) => {
            c.qualifier
                .is_some_and(|q| expr_contains_direct_assert(arena, q))
                || arena
                    .expr_list(c.args)
                    .iter()
                    .any(|&a| expr_contains_direct_assert(arena, a))
        }
    }
}

fn switch_contains_direct_assert(arena: &AstArena, sw: &SwitchBlock) -> bool {
    expr_contains_direct_assert(arena, sw.selector)
        || sw.arms.iter().any(|arm| {
            arm.guard
                .is_some_and(|g| expr_contains_direct_assert(arena, g))
                || match &arm.body {
                    SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                        expr_contains_direct_assert(arena, *e)
                    }
                    SwitchArmBody::Block(b) => block_contains_direct_assert(arena, b),
                    SwitchArmBody::Stmts(ss) => arena
                        .stmt_list(*ss)
                        .iter()
                        .any(|&s| stmt_contains_direct_assert(arena, s)),
                }
        })
}

fn expr_contains_direct_assert(arena: &AstArena, eid: ExprId) -> bool {
    crate::grow_stack(|| expr_contains_direct_assert_inner(arena, eid))
}

fn expr_contains_direct_assert_inner(arena: &AstArena, eid: ExprId) -> bool {
    use crate::ast::ExprKind;
    match &arena.expr(eid).kind {
        ExprKind::Lambda(lam) => match &lam.body {
            LambdaBody::Expr(e) => expr_contains_direct_assert(arena, *e),
            LambdaBody::Block(b) => block_contains_direct_assert(arena, b),
        },
        ExprKind::NewClass(nc) => {
            // Do NOT descend into `anonymous_body`: assertions there belong to the anonymous class!
            nc.qualifier
                .is_some_and(|q| expr_contains_direct_assert(arena, q))
                || arena
                    .expr_list(nc.args)
                    .iter()
                    .any(|&a| expr_contains_direct_assert(arena, a))
        }
        ExprKind::Switch(sw) => switch_contains_direct_assert(arena, sw),
        ExprKind::Paren(e)
        | ExprKind::Unary { expr: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::FieldAccess { receiver: e, .. } => expr_contains_direct_assert(arena, *e),
        ExprKind::InstanceOf(io) => expr_contains_direct_assert(arena, io.expr),
        ExprKind::MethodRef(mr) => {
            if let MethodRefReceiver::Expr(e) = &mr.receiver {
                expr_contains_direct_assert(arena, *e)
            } else {
                false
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
            expr_contains_direct_assert(arena, *left) || expr_contains_direct_assert(arena, *right)
        }
        ExprKind::Conditional {
            cond,
            then_expr,
            else_expr,
        } => {
            expr_contains_direct_assert(arena, *cond)
                || expr_contains_direct_assert(arena, *then_expr)
                || expr_contains_direct_assert(arena, *else_expr)
        }
        ExprKind::MethodCall(id) => {
            let mc = arena.method_call(*id);
            mc.receiver
                .is_some_and(|r| expr_contains_direct_assert(arena, r))
                || arena
                    .expr_list(mc.args)
                    .iter()
                    .any(|&a| expr_contains_direct_assert(arena, a))
        }
        ExprKind::NewArray(na) => {
            na.dims
                .iter()
                .flatten()
                .any(|&d| expr_contains_direct_assert(arena, d))
                || na.initializer.as_ref().is_some_and(|ai| {
                    arena
                        .expr_list(ai.elements)
                        .iter()
                        .any(|&e| expr_contains_direct_assert(arena, e))
                })
        }
        ExprKind::ArrayInit(ai) => arena
            .expr_list(ai.elements)
            .iter()
            .any(|&e| expr_contains_direct_assert(arena, e)),
        _ => false,
    }
}

fn emit_array_ctor_helper(
    cp: &mut ConstantPoolBuilder,
    ac: &PendingArrayCtor,
    options: &CompilerOptions,
) -> Result<Method> {
    let desc = format!("(I){}", ac.array_type.descriptor());
    let name_index = cp.utf8(&ac.name)?;
    let descriptor_index = cp.utf8(&desc)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PRIVATE
            | MethodAccessFlags::STATIC
            | MethodAccessFlags::SYNTHETIC,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    let mut code = CodeBuilder::new(1);
    code.emit(Instruction::Iload_0);
    if let Type::Array(elem) = &ac.array_type {
        match elem.as_ref() {
            Type::Primitive(p) => {
                let at = match p {
                    crate::ast::PrimitiveKind::Boolean => {
                        ristretto_classfile::attributes::ArrayType::Boolean
                    }
                    crate::ast::PrimitiveKind::Char => {
                        ristretto_classfile::attributes::ArrayType::Char
                    }
                    crate::ast::PrimitiveKind::Float => {
                        ristretto_classfile::attributes::ArrayType::Float
                    }
                    crate::ast::PrimitiveKind::Double => {
                        ristretto_classfile::attributes::ArrayType::Double
                    }
                    crate::ast::PrimitiveKind::Byte => {
                        ristretto_classfile::attributes::ArrayType::Byte
                    }
                    crate::ast::PrimitiveKind::Short => {
                        ristretto_classfile::attributes::ArrayType::Short
                    }
                    crate::ast::PrimitiveKind::Int => {
                        ristretto_classfile::attributes::ArrayType::Int
                    }
                    crate::ast::PrimitiveKind::Long => {
                        ristretto_classfile::attributes::ArrayType::Long
                    }
                };
                code.emit(Instruction::Newarray(at));
            }
            other => {
                let cidx = cp.class(&other.internal_name())?;
                code.emit(Instruction::Anewarray(cidx));
            }
        }
    }
    code.emit(Instruction::Areturn);
    let code_attr = code.finish(cp, &method, options.debug_info)?;
    method.attributes.push(code_attr);
    Ok(method)
}

fn emit_record_accessor(
    cp: &mut ConstantPoolBuilder,
    cls: &ClassSymbol,
    comp_name: &str,
    comp_ty: &Type,
    desc: &str,
    options: &CompilerOptions,
) -> Result<Method> {
    let name_index = cp.utf8(comp_name)?;
    let descriptor_index = cp.utf8(desc)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };
    if comp_ty.needs_generic_signature() {
        method.attributes.push(Attribute::Signature {
            name_index: cp.utf8("Signature")?,
            signature_index: cp.utf8(&format!("(){}", comp_ty.generic_signature()))?,
        });
    }
    let mut code = CodeBuilder::new(1);
    code.emit(Instruction::Aload_0);
    let fref = cp.field_ref(&cls.internal_name, comp_name, &comp_ty.descriptor())?;
    code.emit(Instruction::Getfield(fref));
    code.emit_return(comp_ty);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn emit_record_object_method(
    cp: &mut ConstantPoolBuilder,
    cls: &ClassSymbol,
    name: &str,
    desc: &str,
    options: &CompilerOptions,
) -> Result<Method> {
    let name_index = cp.utf8(name)?;
    let descriptor_index = cp.utf8(desc)?;
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::FINAL,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    };

    let bsm_mref = cp.method_ref(
        "java/lang/runtime/ObjectMethods",
        "bootstrap",
        "(Ljava/lang/invoke/MethodHandles$Lookup;Ljava/lang/String;Ljava/lang/invoke/TypeDescriptor;Ljava/lang/Class;Ljava/lang/String;[Ljava/lang/invoke/MethodHandle;)Ljava/lang/Object;",
    )?;
    let bsm_handle = cp.method_handle(ReferenceKind::InvokeStatic, bsm_mref)?;
    let this_cls = cp.class(&cls.internal_name)?;
    let names_joined = cls
        .record_components
        .iter()
        .map(|rc| rc.name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let names_str = cp.string(&names_joined)?;
    let mut bsm_args = vec![this_cls, names_str];
    for rc in &cls.record_components {
        let fref = cp.field_ref(&cls.internal_name, &rc.name, &rc.ty.descriptor())?;
        let fh = cp.method_handle(ReferenceKind::GetField, fref)?;
        bsm_args.push(fh);
    }
    let bsm_idx = cp.add_bootstrap_method(bsm_handle, bsm_args)?;

    let (indy_desc, initial_slots) = match name {
        "equals" => (
            format!("(L{};Ljava/lang/Object;)Z", cls.internal_name),
            2u16,
        ),
        "hashCode" => (format!("(L{};)I", cls.internal_name), 1u16),
        _ => (format!("(L{};)Ljava/lang/String;", cls.internal_name), 1u16),
    };
    let indy = cp.invoke_dynamic(bsm_idx, name, &indy_desc)?;
    let mut code = CodeBuilder::new(initial_slots);
    code.emit(Instruction::Aload_0);
    if name == "equals" {
        code.emit(Instruction::Aload_1);
    }
    code.emit(Instruction::Invokedynamic(indy));
    match name {
        "equals" | "hashCode" => code.emit(Instruction::Ireturn),
        _ => code.emit(Instruction::Areturn),
    }
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    if name == "equals" && options.parameters {
        method.attributes.push(Attribute::MethodParameters {
            name_index: cp.utf8("MethodParameters")?,
            parameters: vec![MethodParameter {
                name_index: cp.utf8("o")?,
                access_flags: MethodParameterAccessFlags::MANDATED,
            }],
        });
    }
    Ok(method)
}

// Keep array construction in a private synthetic method as javac does. This
// also leaves space in <clinit> for large enums with many constant initializers.
fn emit_enum_values_factory(
    cp: &mut ConstantPoolBuilder,
    cls: &ClassSymbol,
    constants: &[EnumConstant],
    name: &str,
    options: &CompilerOptions,
) -> Result<Method> {
    let desc = format!("L{};", cls.internal_name);
    let mut method = Method {
        access_flags: MethodAccessFlags::PRIVATE
            | MethodAccessFlags::STATIC
            | MethodAccessFlags::SYNTHETIC,
        name_index: cp.utf8(name)?,
        descriptor_index: cp.utf8(&format!("()[{desc}"))?,
        attributes: Vec::new(),
    };
    let mut code = CodeBuilder::new(0);
    code.emit_int_const(cp, i32::try_from(constants.len()).unwrap_or(0))?;
    code.emit(Instruction::Anewarray(cp.class(&cls.internal_name)?));
    for (ord, constant) in constants.iter().enumerate() {
        code.emit(Instruction::Dup);
        code.emit_int_const(cp, i32::try_from(ord).unwrap_or(0))?;
        let field = cp.field_ref(&cls.internal_name, &constant.name.name, &desc)?;
        code.emit(Instruction::Getstatic(field));
        code.emit(Instruction::Aastore);
    }
    code.emit(Instruction::Areturn);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn emit_enum_values(
    cp: &mut ConstantPoolBuilder,
    cls: &ClassSymbol,
    values_field: &str,
    options: &CompilerOptions,
) -> Result<Method> {
    let arr_desc = format!("[L{};", cls.internal_name);
    let desc = format!("(){arr_desc}");
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: cp.utf8("values")?,
        descriptor_index: cp.utf8(&desc)?,
        attributes: Vec::new(),
    };
    let mut code = CodeBuilder::new(0);
    let vfref = cp.field_ref(&cls.internal_name, values_field, &arr_desc)?;
    let clone_ref = cp.method_ref(&arr_desc, "clone", "()Ljava/lang/Object;")?;
    let arr_cls = cp.class(&arr_desc)?;
    code.emit(Instruction::Getstatic(vfref));
    code.emit(Instruction::Invokevirtual(clone_ref));
    code.emit(Instruction::Checkcast(arr_cls));
    code.emit(Instruction::Areturn);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn emit_enum_value_of(
    cp: &mut ConstantPoolBuilder,
    cls: &ClassSymbol,
    options: &CompilerOptions,
) -> Result<Method> {
    let desc = format!("(Ljava/lang/String;)L{};", cls.internal_name);
    let mut method = Method {
        access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
        name_index: cp.utf8("valueOf")?,
        descriptor_index: cp.utf8(&desc)?,
        attributes: Vec::new(),
    };
    let mut code = CodeBuilder::new(1);
    let this_cls = cp.class(&cls.internal_name)?;
    let vo_ref = cp.method_ref(
        "java/lang/Enum",
        "valueOf",
        "(Ljava/lang/Class;Ljava/lang/String;)Ljava/lang/Enum;",
    )?;
    code.emit_ldc(this_cls);
    code.emit(Instruction::Aload_0);
    code.emit(Instruction::Invokestatic(vo_ref));
    code.emit(Instruction::Checkcast(this_cls));
    code.emit(Instruction::Areturn);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn emit_bridge_method(
    cp: &mut ConstantPoolBuilder,
    cls: &ClassSymbol,
    bridge: &BridgeMethod,
    table: &SymbolTable,
    options: &CompilerOptions,
) -> Result<Method> {
    let mut method = Method {
        access_flags: (MethodAccessFlags::from_bits_truncate(bridge.access_flags)
            & !MethodAccessFlags::VARARGS)
            | MethodAccessFlags::BRIDGE
            | MethodAccessFlags::SYNTHETIC,
        name_index: cp.utf8(&bridge.name)?,
        descriptor_index: cp.utf8(&bridge.bridge_descriptor)?,
        attributes: Vec::new(),
    };
    let mut slots = 1u16;
    for p in &bridge.bridge_params {
        slots += p.slot_size().max(1);
    }
    let mut code = CodeBuilder::new(slots);
    code.emit(Instruction::Aload_0);
    let mut slot = 1u16;
    for (bp, tp) in bridge.bridge_params.iter().zip(bridge.target_params.iter()) {
        code.emit_load(bp, slot);
        if bp.is_reference()
            && tp.is_reference()
            && bp.internal_symbol() != tp.internal_symbol()
            && !tp.is_object()
        {
            let cidx = cp.class(&tp.internal_name())?;
            code.emit(Instruction::Checkcast(cidx));
        }
        slot += bp.slot_size().max(1);
    }
    if let Some(target_owner) = bridge.target_owner {
        let mref = cp.method_ref(&target_owner, &bridge.name, &bridge.target_descriptor)?;
        code.emit(Instruction::Invokespecial(mref));
    } else if bridge.is_interface {
        let mref =
            cp.interface_method_ref(&cls.internal_name, &bridge.name, &bridge.target_descriptor)?;
        code.emit(Instruction::Invokeinterface(
            mref,
            u8::try_from(slots).unwrap_or(1),
        ));
    } else {
        let mref = cp.method_ref(&cls.internal_name, &bridge.name, &bridge.target_descriptor)?;
        code.emit(Instruction::Invokevirtual(mref));
    }
    if bridge.target_return.is_reference()
        && let Some((_, desc)) = bridge.bridge_descriptor.rsplit_once(')')
    {
        let required = Type::from_descriptor(desc);
        if !crate::types::hierarchy::is_subtype(table, &bridge.target_return, &required) {
            code.emit(Instruction::Checkcast(cp.class(&required.internal_name())?));
        }
    }
    code.emit_return(&bridge.target_return);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn emit_super_accessor(
    cp: &mut ConstantPoolBuilder,
    acc: &crate::sema::env::SuperAccessor,
    options: &CompilerOptions,
) -> Result<Method> {
    let mut method = Method {
        access_flags: MethodAccessFlags::STATIC | MethodAccessFlags::SYNTHETIC,
        name_index: cp.utf8(&acc.accessor_name)?,
        descriptor_index: cp.utf8(&acc.accessor_descriptor)?,
        attributes: Vec::new(),
    };
    let mut slots = 1u16; // slot 0 = enclosing `Outer` receiver
    for p in &acc.param_types {
        slots += p.slot_size().max(1);
    }
    let mut code = CodeBuilder::new(slots);
    code.emit(Instruction::Aload_0);
    let mut slot = 1u16;
    for p in &acc.param_types {
        code.emit_load(p, slot);
        slot += p.slot_size().max(1);
    }
    let mref = if acc.target_is_interface {
        cp.interface_method_ref(&acc.target_owner, &acc.target_name, &acc.target_descriptor)?
    } else {
        cp.method_ref(&acc.target_owner, &acc.target_name, &acc.target_descriptor)?
    };
    code.emit(Instruction::Invokespecial(mref));
    code.emit_return(&acc.return_type);
    method
        .attributes
        .push(code.finish(cp, &method, options.debug_info)?);
    Ok(method)
}

fn emit_parameters(
    cp: &mut ConstantPoolBuilder,
    names: &[String],
    prefix: usize,
    params: &[crate::ast::Param],
    cls: &ClassSymbol,
    mandated_params: bool,
    attrs: &mut Vec<Attribute>,
) -> Result<()> {
    let mut parameters = Vec::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        let mut flags = MethodParameterAccessFlags::empty();
        if index < prefix {
            if index == 0
                && cls.needs_outer_this()
                && !cls.source_modifiers.contains(ModifierFlags::PRIVATE)
            {
                flags |= MethodParameterAccessFlags::MANDATED;
            } else {
                flags |= MethodParameterAccessFlags::SYNTHETIC;
            }
            if cls.kind != ClassKind::Enum {
                flags |= MethodParameterAccessFlags::FINAL;
            }
        } else {
            if mandated_params {
                flags |= MethodParameterAccessFlags::MANDATED;
            }
            if params
                .get(index - prefix)
                .is_some_and(|p| p.modifiers.flags.contains(ModifierFlags::FINAL))
            {
                flags |= MethodParameterAccessFlags::FINAL;
            }
        }
        parameters.push(MethodParameter {
            name_index: cp.utf8(name)?,
            access_flags: flags,
        });
    }
    attrs.push(Attribute::MethodParameters {
        name_index: cp.utf8("MethodParameters")?,
        parameters,
    });
    Ok(())
}

fn parameter_annotations(params: &[crate::ast::Param]) -> Vec<&[Annotation]> {
    params
        .iter()
        .map(|p| p.modifiers.annotations.as_slice())
        .collect()
}

fn component_annotations(
    cls: &ClassSymbol,
    annotations: &[Annotation],
    target: &str,
    table: &SymbolTable,
) -> Vec<Annotation> {
    annotations
        .iter()
        .filter(|ann| {
            let parts: Vec<_> = ann.name.parts.iter().map(|p| p.name.as_str()).collect();
            resolve_type_name(&parts, &cls.internal_name, cls.file_id, table)
                .and_then(|n| table.get_class(&n))
                .is_some_and(|c| {
                    c.annotation_targets
                        .as_ref()
                        .is_none_or(|targets| targets.iter().any(|t| t == target))
                })
        })
        .cloned()
        .collect()
}

fn emit_parameter_annotations(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    params: &[&[Annotation]],
    cls: &ClassSymbol,
    table: &SymbolTable,
    sema: &UnitSema,
    attrs: &mut Vec<Attribute>,
) -> Result<()> {
    if params.iter().all(|p| p.is_empty()) {
        return Ok(());
    }
    let mut visible = Vec::with_capacity(params.len());
    let mut invisible = Vec::with_capacity(params.len());
    for p in params {
        let (decl_anns, _) =
            split_decl_and_type_use_anns(p, "PARAMETER", &cls.internal_name, cls.file_id, table);
        let (runtime, class) = encode_annotations(
            cp,
            arena,
            &decl_anns,
            &cls.internal_name,
            cls.file_id,
            table,
            sema,
        )?;
        visible.push(ParameterAnnotation {
            annotations: runtime,
        });
        invisible.push(ParameterAnnotation { annotations: class });
    }
    if visible.iter().any(|p| !p.annotations.is_empty()) {
        attrs.push(Attribute::RuntimeVisibleParameterAnnotations {
            name_index: cp.utf8("RuntimeVisibleParameterAnnotations")?,
            parameter_annotations: visible,
        });
    }
    if invisible.iter().any(|p| !p.annotations.is_empty()) {
        attrs.push(Attribute::RuntimeInvisibleParameterAnnotations {
            name_index: cp.utf8("RuntimeInvisibleParameterAnnotations")?,
            parameter_annotations: invisible,
        });
    }
    Ok(())
}

fn add_common_method_attrs(
    cp: &mut ConstantPoolBuilder,
    msym: &MethodSymbol,
    table: &SymbolTable,
    attrs: &mut Vec<Attribute>,
) -> Result<()> {
    if !msym.throws.is_empty() {
        let mut exception_indexes = Vec::with_capacity(msym.throws.len());
        for t in &msym.throws {
            exception_indexes.push(cp.class(&t.internal_name())?);
        }
        attrs.push(Attribute::Exceptions {
            name_index: cp.utf8("Exceptions")?,
            exception_indexes,
        });
    }
    if let Some(sig) = build_method_generic_signature(msym, table) {
        attrs.push(Attribute::Signature {
            name_index: cp.utf8("Signature")?,
            signature_index: cp.utf8(&sig)?,
        });
    }
    if msym.deprecated {
        attrs.push(Attribute::Deprecated {
            name_index: cp.utf8("Deprecated")?,
        });
    }
    Ok(())
}

/// JVMS §4.7.9.1: Encode formal type parameters, emitting an empty class bound (`:`) before an
/// interface-only first bound (`<T::Ljava/lang/Comparable<TT;>;>`).
fn append_type_params_signature(
    s: &mut String,
    type_params: &[crate::sema::env::TypeParamSymbol],
    table: &SymbolTable,
) {
    if type_params.is_empty() {
        return;
    }
    s.push('<');
    for tp in type_params {
        s.push_str(&tp.name);
        if tp.bounds.is_empty() {
            s.push_str(":Ljava/lang/Object;");
        } else {
            let first_is_interface = matches!(
                tp.bounds.first(),
                Some(Type::Class(ct))
                    if table.get_class_sym(ct.internal_name).is_some_and(|c| c.is_interface())
            );
            if first_is_interface {
                s.push(':');
            }
            for b in &tp.bounds {
                s.push(':');
                s.push_str(&b.generic_signature());
            }
        }
    }
    s.push('>');
}

fn build_class_generic_signature(cls: &ClassSymbol, table: &SymbolTable) -> Option<String> {
    let needs = !cls.type_params.is_empty()
        || cls
            .super_class
            .as_ref()
            .is_some_and(Type::needs_generic_signature)
        || cls.interfaces.iter().any(Type::needs_generic_signature);
    if !needs {
        return None;
    }
    let mut s = String::new();
    append_type_params_signature(&mut s, &cls.type_params, table);
    if let Some(sc) = cls.super_class.as_ref() {
        s.push_str(&sc.generic_signature());
    } else {
        s.push_str("Ljava/lang/Object;");
    }
    for iface in &cls.interfaces {
        s.push_str(&iface.generic_signature());
    }
    Some(s)
}

fn build_method_generic_signature(msym: &MethodSymbol, table: &SymbolTable) -> Option<String> {
    let needs = !msym.type_params.is_empty()
        || msym.params.iter().any(Type::needs_generic_signature)
        || msym.return_type.needs_generic_signature()
        || msym.throws.iter().any(Type::needs_generic_signature);
    if !needs {
        return None;
    }
    let mut s = String::new();
    append_type_params_signature(&mut s, &msym.type_params, table);
    s.push('(');
    for p in &msym.params {
        s.push_str(&p.generic_signature());
    }
    s.push(')');
    s.push_str(&msym.return_type.generic_signature());
    if msym.throws.iter().any(Type::needs_generic_signature) {
        for t in &msym.throws {
            s.push('^');
            s.push_str(&t.generic_signature());
        }
    }
    Some(s)
}

/// JVMS §4.7.6: Emit the `InnerClasses` attribute covering `cls` itself (if nested/local/anon),
/// direct member nested classes, local and anonymous classes declared inside `cls`, every nested
/// class referenced in the constant pool, and transitive enclosing classes.
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "InnerClasses emission collects self, direct nested, local/anon, CP refs, and transitive outer chains"
)]
fn emit_inner_classes_attr(
    cp: &mut ConstantPoolBuilder,
    this_class: u16,
    cls: &ClassSymbol,
    enclosing_method: Option<(&str, &str, &str)>,
    pending_anons: &[PendingAnonClass],
    pending_locals: &[PendingLocalClass],
    table: &SymbolTable,
    attributes: &mut Vec<Attribute>,
) -> Result<()> {
    let nested_flags = |inner: &ClassSymbol| {
        let modifiers =
            crate::sema::env::method_access_flags(inner.source_modifiers, false, true, false);
        // Strip ACC_SUPER (0x0020, invalid in InnerClasses) and replace visibility/static bits
        // with the declared inner modifiers.
        let mut flags = NestedClassAccessFlags::from_bits_truncate(
            (inner.access_flags & !0x002f) | (modifiers & 0x000f),
        );
        // Local declarations cannot spell out the implicit static modifier.
        if matches!(
            inner.kind,
            ClassKind::Interface | ClassKind::Enum | ClassKind::Record | ClassKind::Annotation
        ) {
            flags.insert(NestedClassAccessFlags::STATIC);
        }
        flags
    };

    let mut seen: ahash::AHashSet<Symbol> = ahash::AHashSet::new();
    let mut raw_entries: Vec<(
        Symbol,
        Option<Symbol>,
        Option<Symbol>,
        NestedClassAccessFlags,
    )> = Vec::new();
    let mut worklist: Vec<Symbol> = Vec::new();

    // 1. `cls` itself if nested/local/anonymous
    if let Some(outer) = cls.enclosing_class {
        let is_anonymous = cls.simple_name.is_empty();
        let outer_opt = if is_anonymous || enclosing_method.is_some() {
            None
        } else {
            Some(outer)
        };
        let name_opt = if is_anonymous {
            None
        } else {
            Some(cls.simple_name)
        };
        if seen.insert(cls.internal_name) {
            raw_entries.push((cls.internal_name, outer_opt, name_opt, nested_flags(cls)));
        }
        worklist.push(outer);
    }

    // 2. Direct member nested classes of `cls`
    let mut direct_nested: Vec<(Symbol, Symbol)> =
        cls.nested_classes.iter().map(|(&s, &n)| (n, s)).collect();
    direct_nested.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
    for (inner_internal, simple) in direct_nested {
        if let Some(icls) = table.get_class_sym(inner_internal)
            && seen.insert(inner_internal)
        {
            raw_entries.push((
                inner_internal,
                Some(cls.internal_name),
                Some(simple),
                nested_flags(&icls),
            ));
        }
    }

    // 3. Anonymous classes created directly inside `cls`
    for anon in pending_anons {
        let sym = Symbol::intern(&anon.internal_name);
        if seen.insert(sym) {
            let flags = table
                .get_class_sym(sym)
                .map_or_else(NestedClassAccessFlags::empty, |c| nested_flags(&c));
            raw_entries.push((sym, None, None, flags));
        }
    }

    // 4. Local classes declared directly inside `cls`
    for local in pending_locals {
        if seen.insert(local.internal_name)
            && let Some(lsym) = table.get_class_sym(local.internal_name)
        {
            let name_opt = if lsym.simple_name.is_empty() {
                None
            } else {
                Some(lsym.simple_name)
            };
            raw_entries.push((local.internal_name, None, name_opt, nested_flags(&lsym)));
        }
    }

    // 5. All nested classes referenced via `CONSTANT_Class_info` in the constant pool, plus
    //    transitive enclosing member classes.
    for name in cp.nested_class_refs() {
        worklist.push(Symbol::intern(name));
    }
    let mut wl_idx = 0usize;
    while let Some(&sym) = worklist.get(wl_idx) {
        wl_idx += 1;
        if seen.contains(&sym) {
            continue;
        }
        let Some(icls) = table.get_class_sym(sym) else {
            continue;
        };
        let Some(outer) = icls.enclosing_class else {
            continue;
        };
        let is_anonymous = icls.simple_name.is_empty();
        let is_local = !is_anonymous
            && icls.is_source
            && table
                .get_class_sym(outer)
                .is_some_and(|o| o.nested_classes.get(&icls.simple_name) != Some(&sym));
        let outer_opt = if is_anonymous || is_local {
            None
        } else {
            Some(outer)
        };
        let name_opt = if is_anonymous {
            None
        } else {
            Some(icls.simple_name)
        };
        if seen.insert(sym) {
            raw_entries.push((sym, outer_opt, name_opt, nested_flags(&icls)));
        }
        if !seen.contains(&outer) {
            worklist.push(outer);
        }
    }

    if raw_entries.is_empty() {
        return Ok(());
    }

    // Keep deterministic ordering (put `cls` first if present, sort remaining by internal name).
    raw_entries.sort_by(|a, b| {
        let a_self = a.0 == cls.internal_name;
        let b_self = b.0 == cls.internal_name;
        b_self
            .cmp(&a_self)
            .then_with(|| a.0.as_str().cmp(b.0.as_str()))
    });

    let mut inner_entries = Vec::with_capacity(raw_entries.len());
    for (inner_sym, outer_opt, name_opt, access_flags) in raw_entries {
        let class_info_index = if inner_sym == cls.internal_name {
            this_class
        } else {
            cp.class(&inner_sym)?
        };
        let outer_class_info_index = match outer_opt {
            None => 0,
            Some(o) if o == cls.internal_name => this_class,
            Some(o) => cp.class(&o)?,
        };
        let name_index = match name_opt {
            None => 0,
            Some(n) => cp.utf8(&n)?,
        };
        inner_entries.push(InnerClass {
            class_info_index,
            outer_class_info_index,
            name_index,
            access_flags,
        });
    }

    let name_index = cp.utf8("InnerClasses")?;
    attributes.push(Attribute::InnerClasses {
        name_index,
        classes: inner_entries,
    });
    Ok(())
}

/// Emit a JPMS `module-info.class` from a [`ModuleDecl`].
#[expect(
    clippy::too_many_lines,
    reason = "Encodes all JPMS Module, ModulePackages, SourceFile, and annotation attributes"
)]
fn emit_module_info(
    decl: &ModuleDecl,
    arena: &AstArena,
    file: &SourceFile,
    table: &SymbolTable,
    options: &CompilerOptions,
    sema: &UnitSema,
) -> Result<EmittedClass> {
    let mut cp = ConstantPoolBuilder::new();
    let module_type = |span: &crate::Span| {
        sema.module_types
            .get(span)
            .ok_or_else(|| crate::Error::Internal("unresolved module service".into()))
    };
    let this_class = cp.class("module-info")?;
    let mod_name = decl.name.to_dotted();
    let module_name_index = cp.module(&mod_name)?;
    let mut flags = ModuleAccessFlags::empty();
    if decl.is_open {
        flags |= ModuleAccessFlags::OPEN;
    }

    let mut requires = Vec::new();
    let mut has_java_base = false;
    let mut exports = Vec::new();
    let mut opens = Vec::new();
    let mut uses = Vec::new();
    let mut provides = Vec::new();
    let mut mod_packages: ahash::AHashSet<String> =
        table.source_modules.get(&mod_name).map_or_default(|m| {
            m.packages
                .iter()
                .filter(|p| !p.is_empty())
                .cloned()
                .collect()
        });

    for dir in &decl.directives {
        match dir {
            ModuleDirective::Requires {
                is_transitive,
                is_static,
                module,
                ..
            } => {
                let mname = module.to_dotted();
                if mname == "java.base" {
                    has_java_base = true;
                }
                let mut rflags = RequiresFlags::empty();
                if *is_transitive {
                    rflags |= RequiresFlags::TRANSITIVE;
                }
                if *is_static {
                    rflags |= RequiresFlags::STATIC_PHASE;
                }
                requires.push(Requires {
                    index: cp.module(&mname)?,
                    flags: rflags,
                    version_index: 0,
                });
            }
            ModuleDirective::Exports { package, to, .. } => {
                let pkg = package.to_internal();
                if !pkg.is_empty() {
                    mod_packages.insert(pkg.clone());
                }
                let mut to_index = Vec::with_capacity(to.len());
                for t in to {
                    to_index.push(cp.module(&t.to_dotted())?);
                }
                exports.push(Exports {
                    index: cp.package(&pkg)?,
                    flags: ExportsFlags::empty(),
                    to_index,
                });
            }
            ModuleDirective::Opens { package, to, .. } => {
                let pkg = package.to_internal();
                if !pkg.is_empty() {
                    mod_packages.insert(pkg.clone());
                }
                let mut to_index = Vec::with_capacity(to.len());
                for t in to {
                    to_index.push(cp.module(&t.to_dotted())?);
                }
                opens.push(Opens {
                    index: cp.package(&pkg)?,
                    flags: OpensFlags::empty(),
                    to_index,
                });
            }
            ModuleDirective::Uses { service, .. } => {
                uses.push(cp.class(module_type(&service.span)?)?);
            }
            ModuleDirective::Provides { service, with, .. } => {
                let mut with_index = Vec::with_capacity(with.len());
                for w in with {
                    with_index.push(cp.class(module_type(&w.span)?)?);
                }
                provides.push(Provides {
                    index: cp.class(module_type(&service.span)?)?,
                    with_index,
                });
            }
        }
    }

    // JVMS §4.7.25: every module except `java.base` implicitly requires `java.base` (MANDATED).
    if !has_java_base && mod_name != "java.base" {
        requires.insert(
            0,
            Requires {
                index: cp.module("java.base")?,
                flags: RequiresFlags::MANDATED,
                version_index: 0,
            },
        );
    }

    let mut attributes = Vec::new();
    if options.debug_info.source {
        attributes.push(Attribute::SourceFile {
            name_index: cp.utf8("SourceFile")?,
            source_file_index: cp.utf8(file.file_name())?,
        });
    }
    attributes.push(Attribute::Module {
        name_index: cp.utf8("Module")?,
        module: Box::new(ModuleAttribute {
            module_name_index,
            flags,
            version_index: match &options.module_version {
                Some(version) => cp.utf8(version)?,
                None => 0,
            },
            requires,
            exports,
            opens,
            uses,
            provides,
        }),
    });
    if !mod_packages.is_empty() {
        let mut sorted_pkgs: Vec<String> = mod_packages.into_iter().collect();
        sorted_pkgs.sort();
        let mut package_indexes = Vec::with_capacity(sorted_pkgs.len());
        for pkg in &sorted_pkgs {
            package_indexes.push(cp.package(pkg)?);
        }
        attributes.push(Attribute::ModulePackages {
            name_index: cp.utf8("ModulePackages")?,
            package_indexes,
        });
    }
    if !decl.annotations.is_empty() {
        emit_annotations_attrs(
            &mut cp,
            arena,
            &decl.annotations,
            "",
            file.id,
            table,
            sema,
            &mut attributes,
        )?;
    }

    let (constant_pool, _) = cp.into_parts();
    let class_file = ClassFile {
        version: options.target_version.class_file_version(),
        constant_pool,
        access_flags: ClassAccessFlags::MODULE,
        this_class,
        super_class: 0,
        interfaces: Vec::new(),
        fields: Vec::new(),
        methods: Vec::new(),
        attributes,
        code_source_url: None,
    };

    let mut bytes = Vec::with_capacity(512);
    class_file.to_bytes(&mut bytes)?;
    Ok(EmittedClass {
        binary_name: "module-info".to_string(),
        internal_name: "module-info".to_string(),
        file_id: file.id,
        bytes,
    })
}

fn retarget(annotations: &[TypeAnnotation], target: &TargetType) -> Vec<TypeAnnotation> {
    annotations
        .iter()
        .map(|a| TypeAnnotation {
            target_type: target.clone(),
            ..a.clone()
        })
        .collect()
}

fn array_path(dimensions: u8) -> Vec<TargetPath> {
    vec![
        TargetPath {
            type_path_kind: 0,
            type_argument_index: 0
        };
        usize::from(dimensions)
    ]
}

// An unqualified member type may omit any number of enclosing types.
// These levels still contribute INNER_TYPE steps to the JVM type path.
fn append_implicit_owners(
    path: &mut Vec<TargetPath>,
    name: &str,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) {
    let mut resolved = resolve_type_name(&[name], enclosing_class, file_id, table)
        .and_then(|n| table.get_class(&n));
    while let Some(cls) = resolved
        && cls.is_inner_class()
        && let Some(owner) = cls.enclosing_class
        && path.len() < usize::from(u8::MAX)
    {
        path.push(TargetPath {
            type_path_kind: 1,
            type_argument_index: 0,
        });
        resolved = table.get_class_sym(owner);
    }
}

fn element_path(
    mut ty: &crate::ast::TypeRef,
    mut dimensions: u8,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> Vec<TargetPath> {
    while let crate::ast::TypeRef::Array { element, .. } = ty {
        dimensions = dimensions.saturating_add(1);
        ty = element;
    }
    let mut path = array_path(dimensions);
    if let crate::ast::TypeRef::Named { segments, .. } = ty
        && let Some(first) = segments.first()
    {
        append_implicit_owners(&mut path, &first.name.name, enclosing_class, file_id, table);
    }
    path
}

/// Partition annotations attached to a declaration into declaration-target annotations and
/// `TYPE_USE` annotations (an annotation targeting both appears in both).
fn split_decl_and_type_use_anns(
    anns: &[Annotation],
    decl_target: &str,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> (Vec<Annotation>, Vec<Annotation>) {
    let mut decl = Vec::new();
    let mut type_use = Vec::new();
    for ann in anns {
        let parts: Vec<_> = ann.name.parts.iter().map(|p| p.name.as_str()).collect();
        let targets = resolve_type_name(&parts, enclosing_class, file_id, table)
            .and_then(|n| table.get_class(&n))
            .and_then(|c| c.annotation_targets.clone());
        match targets {
            None => decl.push(ann.clone()),
            Some(ts) => {
                let is_tu = ts.iter().any(|t| t == "TYPE_USE");
                let is_decl = ts
                    .iter()
                    .any(|t| t == decl_target || (decl_target == "ANNOTATION_TYPE" && t == "TYPE"));
                if is_decl || !is_tu {
                    decl.push(ann.clone());
                }
                if is_tu {
                    type_use.push(ann.clone());
                }
            }
        }
    }
    (decl, type_use)
}

#[expect(
    clippy::too_many_arguments,
    reason = "type-annotation attribute encoder"
)]
fn collect_type_annotations_slice(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    anns: &[Annotation],
    target_type: &TargetType,
    type_path: &[TargetPath],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
    vis_out: &mut Vec<TypeAnnotation>,
    invis_out: &mut Vec<TypeAnnotation>,
) -> Result<()> {
    if anns.is_empty() {
        return Ok(());
    }
    let (visible, invisible) =
        encode_annotations(cp, arena, anns, enclosing_class, file_id, table, sema)?;
    for a in visible {
        vis_out.push(TypeAnnotation {
            target_type: target_type.clone(),
            type_path: type_path.to_owned(),
            type_index: a.type_index,
            elements: a.elements,
        });
    }
    for a in invisible {
        invis_out.push(TypeAnnotation {
            target_type: target_type.clone(),
            type_path: type_path.to_owned(),
            type_index: a.type_index,
            elements: a.elements,
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "recursive TypeRef path walker"
)]
fn collect_type_ref_annotations(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    tr: &crate::ast::TypeRef,
    target_type: &TargetType,
    path: &mut Vec<TargetPath>,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
    vis_out: &mut Vec<TypeAnnotation>,
    invis_out: &mut Vec<TypeAnnotation>,
) -> Result<()> {
    use crate::ast::{TypeRef, WildcardBound};
    match tr {
        TypeRef::Primitive { annotations, .. } => {
            collect_type_annotations_slice(
                cp,
                arena,
                annotations,
                target_type,
                path,
                enclosing_class,
                file_id,
                table,
                sema,
                vis_out,
                invis_out,
            )?;
        }
        TypeRef::Array {
            element,
            annotations,
            ..
        } => {
            collect_type_annotations_slice(
                cp,
                arena,
                annotations,
                target_type,
                path,
                enclosing_class,
                file_id,
                table,
                sema,
                vis_out,
                invis_out,
            )?;
            path.push(TargetPath {
                type_path_kind: 0,
                type_argument_index: 0,
            });
            collect_type_ref_annotations(
                cp,
                arena,
                element,
                target_type,
                path,
                enclosing_class,
                file_id,
                table,
                sema,
                vis_out,
                invis_out,
            )?;
            let _ = path.pop();
        }
        TypeRef::Named { segments, .. } => {
            if !segments
                .iter()
                .any(|s| !s.annotations.is_empty() || s.type_args.is_some())
            {
                return Ok(());
            }
            let outer_depth = path.len();
            if let Some(first) = segments.first() {
                append_implicit_owners(path, &first.name.name, enclosing_class, file_id, table);
            }
            let mut names = Vec::with_capacity(segments.len());
            for seg in segments {
                names.push(seg.name.name.as_str());
                // Package qualifiers and static member selections do not add
                // INNER_TYPE steps. Reset INNER_TYPE steps across static nested
                // classes inside inner classes (Java 16+).
                if names.len() > 1
                    && let Some(c) = resolve_type_name(&names, enclosing_class, file_id, table)
                        .and_then(|name| table.get_class(&name))
                {
                    if c.is_inner_class() {
                        path.push(TargetPath {
                            type_path_kind: 1,
                            type_argument_index: 0,
                        });
                    } else {
                        path.truncate(outer_depth);
                    }
                }
                if !seg.annotations.is_empty() {
                    collect_type_annotations_slice(
                        cp,
                        arena,
                        &seg.annotations,
                        target_type,
                        path,
                        enclosing_class,
                        file_id,
                        table,
                        sema,
                        vis_out,
                        invis_out,
                    )?;
                }
                if let Some(targs) = &seg.type_args {
                    for (arg_idx, arg) in targs.iter().enumerate() {
                        path.push(TargetPath {
                            type_path_kind: 3,
                            type_argument_index: u8::try_from(arg_idx).unwrap_or(0),
                        });
                        collect_type_ref_annotations(
                            cp,
                            arena,
                            arg,
                            target_type,
                            path,
                            enclosing_class,
                            file_id,
                            table,
                            sema,
                            vis_out,
                            invis_out,
                        )?;
                        let _ = path.pop();
                    }
                }
            }
            path.truncate(outer_depth);
        }
        TypeRef::Wildcard {
            annotations, bound, ..
        } => {
            collect_type_annotations_slice(
                cp,
                arena,
                annotations,
                target_type,
                path,
                enclosing_class,
                file_id,
                table,
                sema,
                vis_out,
                invis_out,
            )?;
            if let Some(WildcardBound::Extends(inner) | WildcardBound::Super(inner)) = bound {
                path.push(TargetPath {
                    type_path_kind: 2,
                    type_argument_index: 0,
                });
                collect_type_ref_annotations(
                    cp,
                    arena,
                    inner,
                    target_type,
                    path,
                    enclosing_class,
                    file_id,
                    table,
                    sema,
                    vis_out,
                    invis_out,
                )?;
                let _ = path.pop();
            }
        }
        TypeRef::Void(_)
        | TypeRef::Var(_)
        | TypeRef::Intersection(_, _)
        | TypeRef::Union(_, _)
        | TypeRef::Error(_) => {}
    }
    Ok(())
}

/// JVMS §4.7.20.1: if the first bound of a type parameter is an interface,
/// `bound_index` 0 is reserved for implicit `java/lang/Object` so the first
/// declared bound has `bound_index = 1`.
fn first_bound_offset(
    bounds: &[crate::ast::TypeRef],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> usize {
    let Some(crate::ast::TypeRef::Named { segments, .. }) = bounds.first() else {
        return 0;
    };
    let names: Vec<&str> = segments.iter().map(|s| s.name.name.as_str()).collect();
    if let Some(internal) = resolve_type_name(&names, enclosing_class, file_id, table)
        && table.get_class(&internal).is_some_and(|c| c.is_interface())
    {
        return 1;
    }
    0
}

#[expect(
    clippy::too_many_arguments,
    reason = "class-level type-annotation collector"
)]
fn collect_class_type_annotations(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    decl: &TypeDecl,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
    vis_out: &mut Vec<TypeAnnotation>,
    invis_out: &mut Vec<TypeAnnotation>,
) -> Result<()> {
    let (type_params, super_type, interfaces): (
        &[crate::ast::TypeParam],
        Option<&crate::ast::TypeRef>,
        &[crate::ast::TypeRef],
    ) = match decl {
        TypeDecl::Class(d) => (&d.type_params, d.extends.as_ref(), &d.implements),
        TypeDecl::Interface(d) => (&d.type_params, None, &d.extends),
        TypeDecl::Enum(d) => (&[], None, &d.implements),
        TypeDecl::Record(d) => (&d.type_params, None, &d.implements),
        TypeDecl::Annotation(_) | TypeDecl::Error(_) => return Ok(()),
    };
    for (tp_idx, tp) in type_params.iter().enumerate() {
        let tp_u8 = u8::try_from(tp_idx).unwrap_or(0);
        collect_type_annotations_slice(
            cp,
            arena,
            &tp.annotations,
            &TargetType::TypeParameter {
                target_type: 0x00,
                type_parameter_index: tp_u8,
            },
            &[],
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
        let offset = first_bound_offset(&tp.bounds, enclosing_class, file_id, table);
        for (b_idx, bound) in tp.bounds.iter().enumerate() {
            collect_type_ref_annotations(
                cp,
                arena,
                bound,
                &TargetType::TypeParameterBound {
                    target_type: 0x11,
                    type_parameter_index: tp_u8,
                    bound_index: u8::try_from(b_idx + offset).unwrap_or(0),
                },
                &mut Vec::new(),
                enclosing_class,
                file_id,
                table,
                sema,
                vis_out,
                invis_out,
            )?;
        }
    }
    if let Some(ext) = super_type {
        collect_type_ref_annotations(
            cp,
            arena,
            ext,
            &TargetType::SuperType {
                target_type: 0x10,
                supertype_index: 0xFFFF,
            },
            &mut Vec::new(),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
    }
    for (i_idx, iface) in interfaces.iter().enumerate() {
        collect_type_ref_annotations(
            cp,
            arena,
            iface,
            &TargetType::SuperType {
                target_type: 0x10,
                supertype_index: u16::try_from(i_idx).unwrap_or(0),
            },
            &mut Vec::new(),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "method/ctor type-annotation collector"
)]
fn collect_method_type_annotations(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    type_params: &[crate::ast::TypeParam],
    return_type: Option<(&crate::ast::TypeRef, u8)>,
    captures: usize,
    receiver: Option<&crate::ast::ReceiverParam>,
    params: &[crate::ast::Param],
    throws: &[crate::ast::TypeRef],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
    vis_out: &mut Vec<TypeAnnotation>,
    invis_out: &mut Vec<TypeAnnotation>,
) -> Result<()> {
    for (tp_idx, tp) in type_params.iter().enumerate() {
        let tp_u8 = u8::try_from(tp_idx).unwrap_or(0);
        collect_type_annotations_slice(
            cp,
            arena,
            &tp.annotations,
            &TargetType::TypeParameter {
                target_type: 0x01,
                type_parameter_index: tp_u8,
            },
            &[],
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
        let offset = first_bound_offset(&tp.bounds, enclosing_class, file_id, table);
        for (b_idx, bound) in tp.bounds.iter().enumerate() {
            collect_type_ref_annotations(
                cp,
                arena,
                bound,
                &TargetType::TypeParameterBound {
                    target_type: 0x12,
                    type_parameter_index: tp_u8,
                    bound_index: u8::try_from(b_idx + offset).unwrap_or(0),
                },
                &mut Vec::new(),
                enclosing_class,
                file_id,
                table,
                sema,
                vis_out,
                invis_out,
            )?;
        }
    }
    if let Some(receiver) = receiver {
        collect_type_ref_annotations(
            cp,
            arena,
            &receiver.ty,
            &TargetType::Empty { target_type: 0x15 },
            &mut Vec::new(),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
    }
    if let Some((rt, extra_dims)) = return_type {
        collect_type_ref_annotations(
            cp,
            arena,
            rt,
            &TargetType::Empty { target_type: 0x14 },
            &mut array_path(extra_dims),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
    }
    // javac puts captured locals at the end. Here the captured values are
    // inserted before user arguments so constructor references can bind
    // them directly. Translate indices crossing that insertion point, leaving
    // an enclosing instance (when present) in its original position.
    let capture_start = usize::from(
        captures != 0
            && table
                .get_class(enclosing_class)
                .is_some_and(|c| c.needs_outer_this()),
    );
    for (p_idx, p) in params.iter().enumerate() {
        let index = if p_idx < capture_start {
            p_idx
        } else {
            p_idx + captures
        };
        let tt = TargetType::FormalParameter {
            target_type: 0x16,
            formal_parameter_index: u8::try_from(index).unwrap_or(0),
        };
        collect_type_annotations_slice(
            cp,
            arena,
            &p.varargs_annotations,
            &tt,
            &[],
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
        let (_, tu_anns) = split_decl_and_type_use_anns(
            &p.modifiers.annotations,
            "PARAMETER",
            enclosing_class,
            file_id,
            table,
        );
        collect_type_annotations_slice(
            cp,
            arena,
            &tu_anns,
            &tt,
            &element_path(
                &p.ty,
                p.extra_dims.saturating_add(u8::from(p.is_varargs)),
                enclosing_class,
                file_id,
                table,
            ),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
        collect_type_ref_annotations(
            cp,
            arena,
            &p.ty,
            &tt,
            &mut array_path(p.extra_dims.saturating_add(u8::from(p.is_varargs))),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
    }
    for (t_idx, tr) in throws.iter().enumerate() {
        collect_type_ref_annotations(
            cp,
            arena,
            tr,
            &TargetType::Throws {
                target_type: 0x17,
                throws_type_index: u16::try_from(t_idx).unwrap_or(0),
            },
            &mut Vec::new(),
            enclosing_class,
            file_id,
            table,
            sema,
            vis_out,
            invis_out,
        )?;
    }
    Ok(())
}

pub(super) fn code_type_annotations(
    emitter: &mut BodyEmitter<'_>,
    ty: &crate::ast::TypeRef,
    modifiers: &[Annotation],
    extra_dims: u8,
    declaration: &str,
) -> Result<super::code::CodeTypeAnnotations> {
    let mut result = super::code::CodeTypeAnnotations::default();
    // The bytecode builder installs the actual target after computing the layout.
    let pending = TargetType::Empty { target_type: 0x13 };
    if !modifiers.is_empty() {
        let (_, type_use) = split_decl_and_type_use_anns(
            modifiers,
            declaration,
            emitter.class_name,
            emitter.file.id,
            emitter.table,
        );
        collect_type_annotations_slice(
            emitter.cp,
            emitter.arena,
            &type_use,
            &pending,
            &element_path(
                ty,
                extra_dims,
                emitter.class_name,
                emitter.file.id,
                emitter.table,
            ),
            emitter.class_name,
            emitter.file.id,
            emitter.table,
            emitter.sema,
            &mut result.visible,
            &mut result.invisible,
        )?;
    }
    collect_type_ref_annotations(
        emitter.cp,
        emitter.arena,
        ty,
        &pending,
        &mut array_path(extra_dims),
        emitter.class_name,
        emitter.file.id,
        emitter.table,
        emitter.sema,
        &mut result.visible,
        &mut result.invisible,
    )?;
    Ok(result)
}

pub(super) fn push_type_annotation_attrs(
    cp: &mut ConstantPoolBuilder,
    vis: Vec<TypeAnnotation>,
    invis: Vec<TypeAnnotation>,
    out_attrs: &mut Vec<Attribute>,
) -> Result<()> {
    if !vis.is_empty() {
        out_attrs.push(Attribute::RuntimeVisibleTypeAnnotations {
            name_index: cp.utf8("RuntimeVisibleTypeAnnotations")?,
            type_annotations: vis,
        });
    }
    if !invis.is_empty() {
        out_attrs.push(Attribute::RuntimeInvisibleTypeAnnotations {
            name_index: cp.utf8("RuntimeInvisibleTypeAnnotations")?,
            type_annotations: invis,
        });
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "annotation attribute encoding context"
)]
fn emit_annotations_attrs(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    anns: &[Annotation],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
    out_attrs: &mut Vec<Attribute>,
) -> Result<()> {
    let (visible, invisible) =
        encode_annotations(cp, arena, anns, enclosing_class, file_id, table, sema)?;
    if !visible.is_empty() {
        let name_index = cp.utf8("RuntimeVisibleAnnotations")?;
        out_attrs.push(Attribute::RuntimeVisibleAnnotations {
            name_index,
            annotations: visible,
        });
    }
    if !invisible.is_empty() {
        let name_index = cp.utf8("RuntimeInvisibleAnnotations")?;
        out_attrs.push(Attribute::RuntimeInvisibleAnnotations {
            name_index,
            annotations: invisible,
        });
    }
    Ok(())
}

fn encode_annotations(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    anns: &[Annotation],
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
) -> Result<(Vec<CfAnnotation>, Vec<CfAnnotation>)> {
    let mut visible = Vec::new();
    let mut invisible = Vec::new();

    let mut groups = indexmap::IndexMap::<String, Vec<&Annotation>>::new();
    for ann in anns {
        let parts: Vec<_> = ann.name.parts.iter().map(|p| p.name.as_str()).collect();
        let internal =
            resolve_type_name(&parts, enclosing_class, file_id, table).ok_or_else(|| {
                crate::Error::Internal(format!("unresolved annotation {}", ann.name.to_dotted()))
            })?;
        groups.entry(internal).or_default().push(ann);
    }
    for (name, group) in groups {
        let container = if group.len() > 1 {
            table
                .get_class(&name)
                .and_then(|c| c.repeatable_container.clone())
        } else {
            None
        };
        let encoded_name = container.as_deref().unwrap_or(&name);
        let retention = table
            .get_class(encoded_name)
            .and_then(|c| c.retention.clone());
        if retention.as_deref() == Some("SOURCE") {
            continue;
        }
        let encoded = if container.is_some() {
            let mut values = Vec::new();
            for ann in group {
                let annotation = encode_annotation(
                    cp,
                    arena,
                    ann,
                    &name,
                    enclosing_class,
                    file_id,
                    table,
                    sema,
                )?;
                values.push(AnnotationElement::Annotation { annotation });
            }
            CfAnnotation {
                type_index: cp.utf8(&format!("L{encoded_name};"))?,
                elements: vec![AnnotationValuePair {
                    name_index: cp.utf8("value")?,
                    value: AnnotationElement::Array { values },
                }],
            }
        } else {
            encode_annotation(
                cp,
                arena,
                group
                    .first()
                    .ok_or_else(|| crate::Error::Internal("empty annotation group".into()))?,
                &name,
                enclosing_class,
                file_id,
                table,
                sema,
            )?
        };
        if retention.as_deref() == Some("RUNTIME") {
            visible.push(encoded);
        } else {
            invisible.push(encoded);
        }
    }
    Ok((visible, invisible))
}

#[expect(clippy::too_many_arguments, reason = "annotation encoding context")]
fn encode_annotation(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    ann: &Annotation,
    ann_internal: &str,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
) -> Result<CfAnnotation> {
    let type_desc = format!("L{ann_internal};");
    let type_index = cp.utf8(&type_desc)?;
    let ann_cls = table.get_class(ann_internal);
    let mut elements = Vec::with_capacity(ann.args.len());
    for arg in &ann.args {
        let elem_name = arg.name.as_ref().map_or("value", |id| id.name.as_str());
        let expected_ty = ann_cls
            .as_ref()
            .and_then(|c| c.methods.iter().find(|m| m.name == elem_name))
            .map(|m| m.return_type.clone());
        let val = encode_annotation_value(
            cp,
            arena,
            &arg.value,
            expected_ty.as_ref(),
            enclosing_class,
            file_id,
            table,
            sema,
        )?
        .ok_or_else(|| {
            crate::error::Error::Internal(format!("missing annotation value for {elem_name}"))
        })?;
        elements.push(AnnotationValuePair {
            name_index: cp.utf8(elem_name)?,
            value: val,
        });
    }
    Ok(CfAnnotation {
        type_index,
        elements,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "annotation value encoding context"
)]
fn encode_annotation_value(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    val: &AnnotationValue,
    expected_ty: Option<&Type>,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
) -> Result<Option<AnnotationElement>> {
    // JLS §9.7.1: single element value for an array-typed annotation element wraps into a 1-element Array.
    if let Some(Type::Array(elem_ty)) = expected_ty
        && !matches!(val, AnnotationValue::Array(_, _))
    {
        if let Some(single) = encode_annotation_value(
            cp,
            arena,
            val,
            Some(elem_ty.as_ref()),
            enclosing_class,
            file_id,
            table,
            sema,
        )? {
            return Ok(Some(AnnotationElement::Array {
                values: vec![single],
            }));
        }
        return Ok(None);
    }

    match val {
        AnnotationValue::Annotation(nested) => {
            let segs: Vec<&str> = nested.name.parts.iter().map(|p| p.name.as_str()).collect();
            let Some(ann_internal) = resolve_type_name(&segs, enclosing_class, file_id, table)
            else {
                return Ok(None);
            };
            let encoded = encode_annotation(
                cp,
                arena,
                nested,
                &ann_internal,
                enclosing_class,
                file_id,
                table,
                sema,
            )?;
            Ok(Some(AnnotationElement::Annotation {
                annotation: encoded,
            }))
        }
        AnnotationValue::Array(items, _) => {
            let elem_ty = match expected_ty {
                Some(Type::Array(e)) => Some(e.as_ref()),
                _ => None,
            };
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                if let Some(enc) = encode_annotation_value(
                    cp,
                    arena,
                    item,
                    elem_ty,
                    enclosing_class,
                    file_id,
                    table,
                    sema,
                )? {
                    values.push(enc);
                }
            }
            Ok(Some(AnnotationElement::Array { values }))
        }
        AnnotationValue::Expr(expr) => encode_annotation_expr(
            cp,
            arena,
            *expr,
            expected_ty,
            enclosing_class,
            file_id,
            table,
            sema,
        ),
    }
}

fn annotation_literal_descriptor(
    tr: &crate::ast::TypeRef,
    literal_type: &Type,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
) -> String {
    // Class<T> retains the resolution in lexical scope, including local and
    // shadowing types. Primitive and void literals have a boxed T instead.
    if matches!(
        tr,
        crate::ast::TypeRef::Named { .. } | crate::ast::TypeRef::Array { .. }
    ) && let Type::Class(ct) = literal_type
        && let Some(crate::types::TypeArg::Exact(target)) = ct.args.first()
    {
        return target.descriptor();
    }
    crate::sema::enter::resolve_type_ref(
        tr,
        enclosing_class,
        file_id,
        &ahash::AHashMap::new(),
        table,
        &mut crate::diagnostic::DiagnosticBag::new(),
    )
    .descriptor()
}

#[expect(
    clippy::too_many_arguments,
    reason = "annotation expression encoding context"
)]
fn encode_annotation_expr(
    cp: &mut ConstantPoolBuilder,
    arena: &AstArena,
    expr_id: ExprId,
    expected_ty: Option<&Type>,
    enclosing_class: &str,
    file_id: crate::span::FileId,
    table: &SymbolTable,
    sema: &UnitSema,
) -> Result<Option<AnnotationElement>> {
    let expr = arena.expr(expr_id);
    // 1. Class literal (`String.class`, `int.class`, `void.class`)
    if let ExprKind::ClassLiteral(tr) = &expr.kind {
        let desc = annotation_literal_descriptor(
            tr,
            sema.get_type(expr_id),
            enclosing_class,
            file_id,
            table,
        );
        return Ok(Some(AnnotationElement::Class {
            class_info_index: cp.utf8(&desc)?,
        }));
    }

    // 2. Enum constant (`RetentionPolicy.RUNTIME` or statically imported `RUNTIME`)
    if let Some(Type::Class(ct)) = expected_ty
        && table
            .get_class_sym(ct.internal_name)
            .is_some_and(|c| c.kind == ClassKind::Enum)
        && let Some(cn) = arena.annotation_enum_name(expr_id)
    {
        let type_desc = format!("L{};", ct.internal_name);
        return Ok(Some(AnnotationElement::Enum {
            type_name_index: cp.utf8(&type_desc)?,
            const_name_index: cp.utf8(cn.as_str())?,
        }));
    }

    // 3. Compile-time constant expression (primitive or String)
    let cv = sema
        .get_const(expr_id)
        .cloned()
        .or_else(|| crate::sema::const_eval::eval_const_expr(arena, expr_id, &|_| None));
    if let Some(raw_cv) = cv {
        let coerced = if let Some(Type::Primitive(pk)) = expected_ty {
            raw_cv.cast_to_primitive(*pk).unwrap_or(raw_cv)
        } else {
            raw_cv
        };
        let elem = match coerced {
            ConstValue::Bool(b) => AnnotationElement::Boolean {
                const_value_index: cp.integer(i32::from(b))?,
            },
            ConstValue::Byte(v) => AnnotationElement::Byte {
                const_value_index: cp.integer(i32::from(v))?,
            },
            ConstValue::Char(v) => AnnotationElement::Char {
                const_value_index: cp.integer(i32::from(v))?,
            },
            ConstValue::Short(v) => AnnotationElement::Short {
                const_value_index: cp.integer(i32::from(v))?,
            },
            ConstValue::Int(v) => AnnotationElement::Int {
                const_value_index: cp.integer(v)?,
            },
            ConstValue::Long(v) => AnnotationElement::Long {
                const_value_index: cp.long(v)?,
            },
            ConstValue::Float(v) => AnnotationElement::Float {
                const_value_index: cp.float(v)?,
            },
            ConstValue::Double(v) => AnnotationElement::Double {
                const_value_index: cp.double(v)?,
            },
            ConstValue::String(s) => AnnotationElement::String {
                const_value_index: cp.literal_utf8(&s)?,
            },
        };
        return Ok(Some(elem));
    }

    Ok(None)
}

#[expect(
    clippy::too_many_arguments,
    reason = "collects ldc-eligible constants across all bodies emitted into one class constant pool"
)]
fn preintern_class_ldc_constants(
    cp: &mut ConstantPoolBuilder,
    members: &[MemberDecl],
    enum_constants: &[EnumConstant],
    instance_inits: &[InstanceInitItem<'_>],
    static_inits: &[StaticInitItem<'_>],
    arena: &AstArena,
    sema: &UnitSema,
    options: &CompilerOptions,
) -> Result<()> {
    // Fast O(1) skip for small files whose constant pool cannot exceed 255 entries.
    if arena.exprs.len() < 120 && members.len() < 20 && enum_constants.len() < 40 {
        return Ok(());
    }
    let use_indy_concat =
        options.target_version.class_file_version() >= ristretto_classfile::JAVA_9;
    let mut collector = LdcCollector {
        arena,
        sema,
        use_indy_concat,
        counts: ahash::AHashMap::new(),
        exprs_visited: 0,
    };

    for m in members {
        match m {
            MemberDecl::Method(md) => {
                if let Some(body) = &md.body {
                    collector.visit_block(*body, 0);
                }
            }
            MemberDecl::Constructor(cd) => {
                collector.visit_block(cd.body, 0);
            }
            MemberDecl::CompactConstructor(cc) => {
                collector.visit_block(cc.body, 0);
            }
            _ => {}
        }
    }
    for item in instance_inits {
        match item {
            InstanceInitItem::Field(_, init) => collector.visit_expr(*init, 0),
            InstanceInitItem::Block(block) => collector.visit_block(**block, 0),
        }
    }
    for item in static_inits {
        match item {
            StaticInitItem::Field(_, init) => collector.visit_expr(*init, 0),
            StaticInitItem::Block(block) => collector.visit_block(**block, 0),
        }
    }
    for ec in enum_constants {
        collector.record_str(ec.name.name.as_str());
        for &arg in &ec.args {
            collector.visit_expr(arg, 0);
        }
    }

    if collector.counts.is_empty()
        || (collector.exprs_visited < 120 && members.len() + enum_constants.len() < 20)
    {
        return Ok(());
    }

    let ranked: Vec<(LdcConst<'_>, u32)> = collector.counts.into_iter().collect();
    cp.preintern_ldc_constants(ranked, !enum_constants.is_empty())
}

struct LdcCollector<'a> {
    arena: &'a AstArena,
    sema: &'a UnitSema,
    use_indy_concat: bool,
    counts: ahash::AHashMap<LdcConst<'a>, u32>,
    exprs_visited: usize,
}

impl<'a> LdcCollector<'a> {
    #[inline]
    fn record(&mut self, item: LdcConst<'a>) {
        *self.counts.entry(item).or_insert(0) += 1;
    }

    #[inline]
    fn record_str(&mut self, s: &'a str) {
        if s.len() <= 21_845 {
            self.record(LdcConst::Str(s));
        }
    }

    #[inline]
    fn record_utf16(&mut self, units: &'a [u16]) {
        if units.len() <= 21_845 {
            self.record(LdcConst::Utf16(units));
        }
    }

    fn record_const(&mut self, cv: &'a ConstValue) {
        match cv {
            ConstValue::String(units) => self.record_utf16(units),
            ConstValue::Int(v) if i16::try_from(*v).is_err() => {
                self.record(LdcConst::Int(*v));
            }
            ConstValue::Float(v) => {
                let bits = v.to_bits();
                if bits != 0.0f32.to_bits() && bits != 1.0f32.to_bits() && bits != 2.0f32.to_bits()
                {
                    self.record(LdcConst::Float(bits));
                }
            }
            _ => {}
        }
    }

    fn visit_block(&mut self, block: Block, depth: u32) {
        for &stmt_id in self.arena.stmt_list(block.stmts) {
            self.visit_stmt(stmt_id, depth + 1);
        }
    }

    fn visit_switch(&mut self, sw: &SwitchBlock, depth: u32) {
        self.visit_expr(sw.selector, depth + 1);
        for arm in &sw.arms {
            for label in &arm.labels {
                if let SwitchLabel::Expr(e) = label
                    && let Some(ConstValue::String(units)) = self.sema.get_const(*e)
                {
                    self.record_utf16(units);
                }
            }
            if let Some(guard) = arm.guard {
                self.visit_expr(guard, depth + 1);
            }
            match &arm.body {
                SwitchArmBody::Expr(e) | SwitchArmBody::Throw(e, _) => {
                    self.visit_expr(*e, depth + 1);
                }
                SwitchArmBody::Block(b) => self.visit_block(*b, depth + 1),
                SwitchArmBody::Stmts(stmts) => {
                    for &sid in self.arena.stmt_list(*stmts) {
                        self.visit_stmt(sid, depth + 1);
                    }
                }
            }
        }
    }

    #[inline]
    fn visit_stmt(&mut self, stmt_id: StmtId, depth: u32) {
        if depth & 15 == 15 {
            crate::grow_stack(|| {
                self.visit_stmt_inner(stmt_id, depth);
            });
        } else {
            self.visit_stmt_inner(stmt_id, depth);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustive Stmt traversal for ldc-eligible constant pre-interning"
    )]
    fn visit_stmt_inner(&mut self, stmt_id: StmtId, depth: u32) {
        let next = depth + 1;
        match self.arena.stmt(stmt_id) {
            Stmt::Block(b) => self.visit_block(*b, next),
            Stmt::LocalVar(lv_id, _) => {
                for vd in &self.arena.local_var(*lv_id).declarators {
                    if let Some(init) = vd.init {
                        self.visit_expr(init, next);
                    }
                }
            }
            Stmt::Expr(e, _) | Stmt::Throw { value: e, .. } | Stmt::Yield { value: e, .. } => {
                self.visit_expr(*e, next);
            }
            Stmt::Return { value, .. } => {
                if let Some(e) = value {
                    self.visit_expr(*e, next);
                }
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => match self.sema.get_const(*cond) {
                Some(ConstValue::Bool(true)) => self.visit_stmt(*then_branch, next),
                Some(ConstValue::Bool(false)) => {
                    if let Some(eb) = else_branch {
                        self.visit_stmt(*eb, next);
                    }
                }
                _ => {
                    self.visit_expr(*cond, next);
                    self.visit_stmt(*then_branch, next);
                    if let Some(eb) = else_branch {
                        self.visit_stmt(*eb, next);
                    }
                }
            },
            Stmt::Switch(sw) => self.visit_switch(sw, next),
            Stmt::While { cond, body, .. } => {
                if !matches!(self.sema.get_const(*cond), Some(ConstValue::Bool(false))) {
                    self.visit_expr(*cond, next);
                    self.visit_stmt(*body, next);
                }
            }
            Stmt::DoWhile { body, cond, .. } => {
                self.visit_stmt(*body, next);
                self.visit_expr(*cond, next);
            }
            Stmt::For(f) => {
                if let Some(init) = &f.init {
                    match init {
                        ForInit::LocalVar(lv) => {
                            for vd in &lv.declarators {
                                if let Some(e) = vd.init {
                                    self.visit_expr(e, next);
                                }
                            }
                        }
                        ForInit::Exprs(list) => {
                            for &e in self.arena.expr_list(*list) {
                                self.visit_expr(e, next);
                            }
                        }
                    }
                }
                let dead_body = f.cond.is_some_and(|c| {
                    matches!(self.sema.get_const(c), Some(ConstValue::Bool(false)))
                });
                if let Some(c) = f.cond
                    && !dead_body
                {
                    self.visit_expr(c, next);
                }
                if !dead_body {
                    for &e in self.arena.expr_list(f.update) {
                        self.visit_expr(e, next);
                    }
                    self.visit_stmt(f.body, next);
                }
            }
            Stmt::EnhancedFor(ef) => {
                self.visit_expr(ef.iterable, next);
                self.visit_stmt(ef.body, next);
            }
            Stmt::Try(t) => {
                for r in &t.resources {
                    match r {
                        TryResource::VarDecl { init, .. } => self.visit_expr(*init, next),
                        TryResource::Expr(e) => self.visit_expr(*e, next),
                    }
                }
                self.visit_block(t.body, next);
                for c in &t.catches {
                    self.visit_block(c.body, next);
                }
                if let Some(fin) = t.finally {
                    self.visit_block(fin, next);
                }
            }
            Stmt::Synchronized(s) => {
                self.visit_expr(s.expr, next);
                self.visit_block(s.body, next);
            }
            Stmt::Assert { cond, message, .. } => {
                self.visit_expr(*cond, next);
                if let Some(m) = message {
                    self.visit_expr(*m, next);
                }
            }
            Stmt::Labeled { stmt, .. } => self.visit_stmt(*stmt, next),
            Stmt::ExplicitConstructorCall(c) => {
                if let Some(q) = c.qualifier {
                    self.visit_expr(q, next);
                }
                for &e in self.arena.expr_list(c.args) {
                    self.visit_expr(e, next);
                }
            }
            Stmt::LocalType(_)
            | Stmt::Break { .. }
            | Stmt::Continue { .. }
            | Stmt::Empty(_)
            | Stmt::Error(_) => {}
        }
    }

    /// Visit an operand of a non-constant Java 9+ String concatenation (`invokedynamic`).
    /// Constant leaves are folded into the BSM recipe rather than emitted via `ldc`, while
    /// non-constant subexpressions (e.g. `"x=" + foo("bar")`) are visited normally.
    fn visit_concat_operand(&mut self, expr_id: ExprId, depth: u32) {
        if depth & 15 == 15 {
            crate::grow_stack(|| {
                self.visit_concat_operand_inner(expr_id, depth);
            });
        } else {
            self.visit_concat_operand_inner(expr_id, depth);
        }
    }

    fn visit_concat_operand_inner(&mut self, expr_id: ExprId, depth: u32) {
        if self.sema.get_const(expr_id).is_some() {
            return;
        }
        let next = depth + 1;
        match &self.arena.expr(expr_id).kind {
            ExprKind::Paren(inner) => self.visit_concat_operand(*inner, next),
            ExprKind::Literal(_) => {}
            ExprKind::Binary {
                op: BinaryOp::Add,
                left,
                right,
            } if self.sema.get_type(expr_id).is_string() => {
                self.visit_concat_operand(*left, next);
                self.visit_concat_operand(*right, next);
            }
            _ => self.visit_expr(expr_id, next),
        }
    }

    #[inline]
    fn visit_expr(&mut self, expr_id: ExprId, depth: u32) {
        if depth & 15 == 15 {
            crate::grow_stack(|| {
                self.visit_expr_inner(expr_id, depth);
            });
        } else {
            self.visit_expr_inner(expr_id, depth);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive ExprKind traversal for ldc-eligible constant pre-interning"
    )]
    fn visit_expr_inner(&mut self, expr_id: ExprId, depth: u32) {
        self.exprs_visited += 1;
        if let Some(cv) = self.sema.get_const(expr_id) {
            self.record_const(cv);
            return;
        }
        let next = depth + 1;
        match &self.arena.expr(expr_id).kind {
            ExprKind::Literal(lit) => match lit {
                Literal::String(id) => self.record_utf16(self.arena.string(*id)),
                Literal::Int(v) if i16::try_from(*v).is_err() => {
                    self.record(LdcConst::Int(*v));
                }
                Literal::Float(bits)
                    if *bits != 0.0f32.to_bits()
                        && *bits != 1.0f32.to_bits()
                        && *bits != 2.0f32.to_bits() =>
                {
                    self.record(LdcConst::Float(*bits));
                }
                _ => {}
            },
            ExprKind::Paren(inner) | ExprKind::Unary { expr: inner, .. } => {
                self.visit_expr(*inner, next);
            }
            ExprKind::FieldAccess { receiver, .. } => self.visit_expr(*receiver, next),
            ExprKind::MethodCall(call_id) => {
                let call = self.arena.method_call(*call_id);
                if let Some(recv) = call.receiver {
                    self.visit_expr(recv, next);
                }
                for &arg in self.arena.expr_list(call.args) {
                    self.visit_expr(arg, next);
                }
            }
            ExprKind::NewClass(nc) => {
                if let Some(q) = nc.qualifier {
                    self.visit_expr(q, next);
                }
                for &arg in self.arena.expr_list(nc.args) {
                    self.visit_expr(arg, next);
                }
                // Anonymous class body has its own constant pool; do not walk `nc.anonymous_body`.
            }
            ExprKind::NewArray(na) => {
                for d in na.dims.iter().flatten() {
                    self.visit_expr(*d, next);
                }
                if let Some(init) = na.initializer {
                    for &e in self.arena.expr_list(init.elements) {
                        self.visit_expr(e, next);
                    }
                }
            }
            ExprKind::ArrayInit(init) => {
                for &e in self.arena.expr_list(init.elements) {
                    self.visit_expr(e, next);
                }
            }
            ExprKind::ArrayAccess { array, index } => {
                self.visit_expr(*array, next);
                self.visit_expr(*index, next);
            }
            ExprKind::Cast { expr, .. } => self.visit_expr(*expr, next),
            ExprKind::InstanceOf(io) => self.visit_expr(io.expr, next),
            ExprKind::Binary { op, left, right } => {
                if *op == BinaryOp::Add
                    && self.use_indy_concat
                    && self.sema.get_type(expr_id).is_string()
                {
                    self.visit_concat_operand(*left, next);
                    self.visit_concat_operand(*right, next);
                } else {
                    self.visit_expr(*left, next);
                    self.visit_expr(*right, next);
                }
            }
            ExprKind::Assign { op, target, value } => {
                self.visit_expr(*target, next);
                if *op == AssignOp::AddAssign
                    && self.use_indy_concat
                    && self.sema.get_type(*target).is_string()
                {
                    self.visit_concat_operand(*value, next);
                } else {
                    self.visit_expr(*value, next);
                }
            }
            ExprKind::Conditional {
                cond,
                then_expr,
                else_expr,
            } => match self.sema.get_const(*cond) {
                Some(ConstValue::Bool(true)) => self.visit_expr(*then_expr, next),
                Some(ConstValue::Bool(false)) => self.visit_expr(*else_expr, next),
                _ => {
                    self.visit_expr(*cond, next);
                    self.visit_expr(*then_expr, next);
                    self.visit_expr(*else_expr, next);
                }
            },
            ExprKind::Switch(sw) => self.visit_switch(sw, next),
            ExprKind::Lambda(lam) => match &lam.body {
                LambdaBody::Expr(e) => self.visit_expr(*e, next),
                LambdaBody::Block(b) => self.visit_block(*b, next),
            },
            ExprKind::MethodRef(mr) => {
                if let MethodRefReceiver::Expr(e) = &mr.receiver {
                    self.visit_expr(*e, next);
                }
            }
            ExprKind::Ident(_)
            | ExprKind::This(_)
            | ExprKind::Super(_)
            | ExprKind::ClassLiteral(_)
            | ExprKind::Error => {}
        }
    }
}
