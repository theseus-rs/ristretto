use super::preload::{method_has_non_throw_alloc, register_inline_class};
use super::*;
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, Field, FieldAccessFlags};

fn build_class(
    name: &str,
    parent: Option<Arc<Class>>,
    with_string_const: bool,
) -> ristretto_classloader::Result<Arc<Class>> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(name)?;
    let super_class = if let Some(p) = &parent {
        pool.add_class(p.name())?
    } else {
        0
    };
    let fields = if with_string_const {
        let fname = pool.add_utf8("LABEL")?;
        let fdesc = pool.add_utf8("Ljava/lang/String;")?;
        let attr_name = pool.add_utf8("ConstantValue")?;
        let str_idx = pool.add_string("hello")?;
        vec![Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL,
            name_index: fname,
            descriptor_index: fdesc,
            field_type: ristretto_classfile::FieldType::Object(
                "java/lang/String".to_owned().into(),
            ),
            attributes: vec![Attribute::ConstantValue {
                name_index: attr_name,
                constant_value_index: str_idx,
            }],
        }]
    } else {
        vec![]
    };
    let class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            super_class,
            fields,
            ..Default::default()
        },
    )?;
    if let Some(p) = parent {
        class.set_parent(Some(p))?;
    }
    Ok(class)
}

#[test]
fn has_trivial_init_chain_guards_jfr_string_constants_and_init_states()
-> ristretto_classloader::Result<()> {
    let plain = build_class("test/Plain", None, false)?;
    assert!(has_trivial_init_chain(&plain));

    // Static final String with ConstantValue requires `initialize_string_constants`.
    let with_str = build_class("test/WithStringConst", None, true)?;
    assert!(!has_trivial_init_chain(&with_str));

    // JFR event hierarchy classes require `initialize_class` for auto-registration.
    let jfr_base = build_class("jdk/jfr/Event", None, false)?;
    assert!(jfr_base.is_jfr_event_hierarchy());
    assert!(!has_trivial_init_chain(&jfr_base));

    // BeingInitialized and Failed classes cannot bypass `initialize_class`.
    let initializing = build_class("test/Initializing", None, false)?;
    let _ = initializing.begin_initialization(1)?;
    assert!(!has_trivial_init_chain(&initializing));

    let failed = build_class("test/Failed", None, false)?;
    failed.fail_initialization("boom".to_owned())?;
    assert!(!has_trivial_init_chain(&failed));
    Ok(())
}

fn build_hierarchy_class<const NF: usize, const NM: usize>(
    name: &str,
    parent: Option<Arc<Class>>,
    fields_spec: &[(&str, FieldAccessFlags)],
    methods_spec: &[(&str, &str, ristretto_classfile::MethodAccessFlags)],
    extra_field_refs: &[(&str, &str, &str); NF],
    extra_method_refs: &[(&str, &str, &str); NM],
) -> ristretto_classloader::Result<(Arc<Class>, [u16; NF], [u16; NM])> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(name)?;
    let super_class = if let Some(p) = &parent {
        pool.add_class(p.name())?
    } else {
        0
    };
    let mut fields = Vec::with_capacity(fields_spec.len());
    for &(fname, flags) in fields_spec {
        let name_index = pool.add_utf8(fname)?;
        let descriptor_index = pool.add_utf8("I")?;
        fields.push(Field {
            access_flags: flags,
            name_index,
            descriptor_index,
            field_type: ristretto_classfile::FieldType::Base(ristretto_classfile::BaseType::Int),
            attributes: vec![],
        });
    }
    let code_attr_name = pool.add_utf8("Code")?;
    let mut methods = Vec::with_capacity(methods_spec.len());
    for &(mname, mdesc, flags) in methods_spec {
        let name_index = pool.add_utf8(mname)?;
        let descriptor_index = pool.add_utf8(mdesc)?;
        let attributes = if flags.contains(ristretto_classfile::MethodAccessFlags::ABSTRACT) {
            vec![]
        } else {
            vec![Attribute::Code {
                name_index: code_attr_name,
                max_stack: 1,
                max_locals: 1,
                code: vec![
                    ristretto_classfile::attributes::Instruction::Iconst_1,
                    ristretto_classfile::attributes::Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }]
        };
        methods.push(ristretto_classfile::Method {
            access_flags: flags,
            name_index,
            descriptor_index,
            attributes,
        });
    }
    let mut field_cp_indices = [0u16; NF];
    for (dst, &(owner, fname, fdesc)) in field_cp_indices.iter_mut().zip(extra_field_refs.iter()) {
        let class_index = pool.add_class(owner)?;
        *dst = pool.add_field_ref(class_index, fname, fdesc)?;
    }
    let mut method_cp_indices = [0u16; NM];
    for (dst, &(owner, mname, mdesc)) in method_cp_indices.iter_mut().zip(extra_method_refs.iter())
    {
        let class_index = pool.add_class(owner)?;
        *dst = pool.add_method_ref(class_index, mname, mdesc)?;
    }
    let has_abstract = methods_spec
        .iter()
        .any(|(_, _, flags)| flags.contains(ristretto_classfile::MethodAccessFlags::ABSTRACT));
    let mut access_flags = ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER;
    if has_abstract {
        access_flags |= ClassAccessFlags::ABSTRACT;
    }
    let class = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags,
            constant_pool: pool,
            this_class,
            super_class,
            fields,
            methods,
            ..Default::default()
        },
    )?;
    if let Some(p) = parent {
        class.set_parent(Some(p))?;
    }
    class.finalize_field_layout()?;
    let _ = class.begin_initialization(1)?;
    class.complete_initialization()?;
    Ok((class, field_cp_indices, method_cp_indices))
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises full JVMS 5.4.4 protected field folding and CHA/method inlining matrix"
)]
fn jvms_5_4_4_protected_field_and_method_inlining_rules() -> crate::Result<()> {
    use ristretto_classfile::MethodAccessFlags;
    use ristretto_jit::fast::InlineProvider;

    let (base, _, _) = build_hierarchy_class(
        "pkga/Base",
        None,
        &[
            ("protInst", FieldAccessFlags::PROTECTED),
            (
                "protStat",
                FieldAccessFlags::PROTECTED | FieldAccessFlags::STATIC,
            ),
        ],
        &[
            (
                "protFinal",
                "()I",
                MethodAccessFlags::PROTECTED | MethodAccessFlags::FINAL,
            ),
            ("protVirtual", "()I", MethodAccessFlags::PROTECTED),
            ("protWidened", "()I", MethodAccessFlags::PROTECTED),
            (
                "protStatic",
                "()I",
                MethodAccessFlags::PROTECTED | MethodAccessFlags::STATIC,
            ),
        ],
        &[],
        &[],
    )?;
    let (sub, sub_fields, sub_calls) = build_hierarchy_class(
        "pkgb/Sub",
        Some(base.clone()),
        &[],
        &[
            ("protVirtual", "()I", MethodAccessFlags::PROTECTED),
            ("protWidened", "()I", MethodAccessFlags::PUBLIC),
        ],
        &[
            ("pkgb/Sub", "protInst", "I"),
            ("pkgc/GrandSub", "protInst", "I"),
            ("pkga/Base", "protInst", "I"),
            ("pkgc/Sibling", "protInst", "I"),
            ("pkgb/SamePkgSibling", "protInst", "I"),
            ("pkga/Base", "protStat", "I"),
            ("pkgb/Sub", "protStat", "I"),
            ("pkgc/Sibling", "protStat", "I"),
        ],
        &[
            ("pkgb/Sub", "protFinal", "()I"),
            ("pkgc/GrandSub", "protFinal", "()I"),
            ("pkga/Base", "protFinal", "()I"),
            ("pkgc/Sibling", "protFinal", "()I"),
            ("pkgb/SamePkgSibling", "protFinal", "()I"),
            ("pkga/Base", "protStatic", "()I"),
            ("pkgb/Sub", "protStatic", "()I"),
            ("pkgc/Sibling", "protStatic", "()I"),
        ],
    )?;
    let (grand_sub, _, _) =
        build_hierarchy_class("pkgc/GrandSub", Some(sub.clone()), &[], &[], &[], &[])?;
    let (sibling, _, _) =
        build_hierarchy_class("pkgc/Sibling", Some(base.clone()), &[], &[], &[], &[])?;
    let (same_pkg_sibling, _, _) = build_hierarchy_class(
        "pkgb/SamePkgSibling",
        Some(base.clone()),
        &[],
        &[],
        &[],
        &[],
    )?;
    let (same_pkg, peer_fields, peer_calls) = build_hierarchy_class(
        "pkga/SamePkg",
        None,
        &[],
        &[],
        &[
            ("pkga/Base", "protInst", "I"),
            ("pkga/Base", "protStat", "I"),
        ],
        &[
            ("pkga/Base", "protFinal", "()I"),
            ("pkga/Base", "protStatic", "()I"),
        ],
    )?;
    let (unrelated, outsider_fields, outsider_calls) = build_hierarchy_class(
        "pkgc/Unrelated",
        None,
        &[],
        &[],
        &[
            ("pkga/Base", "protInst", "I"),
            ("pkga/Base", "protStat", "I"),
        ],
        &[
            ("pkga/Base", "protFinal", "()I"),
            ("pkga/Base", "protWidened", "()I"),
            ("pkga/Base", "protStatic", "()I"),
        ],
    )?;

    let gc = GarbageCollector::new();
    let method_registry = MethodRegistry::new(&ristretto_classfile::JAVA_21)?;
    let reg_vm_cache = crate::reg_vm::RegVmCache::default();
    let compiler = Compiler::new(false, false);
    if let Some(c) = &compiler {
        let mut cha = c.cha.write();
        for cls in [
            &base,
            &sub,
            &grand_sub,
            &sibling,
            &same_pkg_sibling,
            &same_pkg,
            &unrelated,
        ] {
            cha.record_linked(cls);
        }
    }
    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    for cls in [
        &base,
        &sub,
        &grand_sub,
        &sibling,
        &same_pkg_sibling,
        &same_pkg,
        &unrelated,
    ] {
        register_inline_class(cls, &mut by_ptr, &mut by_name);
    }
    let sub_ptr = by_name
        .get("pkgb/Sub")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let same_pkg_ptr = by_name
        .get("pkga/SamePkg")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let unrel_ptr = by_name
        .get("pkgc/Unrelated")
        .map_or(0, |o| Arc::as_ptr(o) as usize);

    let provider = VmInlineProvider {
        ctx: InlineContext {
            compiler: compiler.as_ref(),
            gc: &gc,
            string_pool: None,
            method_registry: &method_registry,
            reg_vm_cache: &reg_vm_cache,
            verify_mode: ristretto_classfile::VerifyMode::None,
            finalization_enabled: false,
            can_redefine_classes: false,
        },
        allow_inlining: true,
        is_tier2: true,
        wide_inline_budget: true,
        root_class: sub.clone(),
        root_method_key: 1,
        root_compile_id: 1,
        root_is_clinit_ptr: None,
        by_ptr,
        by_name,
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        is_mega_specialized: false,
        mega_profile_threshold: None,
        has_bundled_mega_callee: false,
        methods_by_ptr: ahash::AHashMap::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        object_array_type_id: 0,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };

    let [
        inst_via_sub,
        inst_via_grand,
        inst_via_base,
        inst_via_other_pkg_sib,
        inst_via_same_pkg_sib,
        stat_via_base,
        stat_via_sub,
        stat_via_sibling,
    ] = sub_fields;
    let [
        call_via_sub,
        call_via_grand,
        call_via_base,
        call_via_other_pkg_sib,
        call_via_same_pkg_sib,
        static_call_via_base,
        static_call_via_sub,
        static_call_via_sibling,
    ] = sub_calls;
    let [peer_inst_field, peer_static_field] = peer_fields;
    let [peer_final_call, peer_static_call] = peer_calls;
    let [outsider_inst_field, outsider_static_field] = outsider_fields;
    let [
        outsider_final_call,
        outsider_widened_call,
        outsider_static_call,
    ] = outsider_calls;

    // Cross-package subclass instance field folding: T <: D allowed; D <: T and siblings deferred/denied.
    assert!(
        provider
            .resolve_instance_field(sub_ptr, inst_via_sub)
            .is_some()
    );
    assert!(
        provider
            .resolve_instance_field(sub_ptr, inst_via_grand)
            .is_some()
    );
    assert!(
        provider
            .resolve_instance_field(sub_ptr, inst_via_base)
            .is_none()
    );
    assert!(
        provider
            .resolve_instance_field(sub_ptr, inst_via_other_pkg_sib)
            .is_none()
    );
    assert!(
        provider
            .resolve_instance_field(sub_ptr, inst_via_same_pkg_sib)
            .is_none()
    );

    // Cross-package subclass static field folding: allowed via Base, Sub, or Sibling.
    assert!(
        provider
            .resolve_static_field(sub_ptr, stat_via_base)
            .is_some()
    );
    assert!(
        provider
            .resolve_static_field(sub_ptr, stat_via_sub)
            .is_some()
    );
    assert!(
        provider
            .resolve_static_field(sub_ptr, stat_via_sibling)
            .is_some()
    );

    // Same-package non-subclass field folding: allowed.
    assert!(
        provider
            .resolve_instance_field(same_pkg_ptr, peer_inst_field)
            .is_some()
    );
    assert!(
        provider
            .resolve_static_field(same_pkg_ptr, peer_static_field)
            .is_some()
    );

    // Unrelated cross-package class field folding: denied.
    assert!(
        provider
            .resolve_instance_field(unrel_ptr, outsider_inst_field)
            .is_none()
    );
    assert!(
        provider
            .resolve_static_field(unrel_ptr, outsider_static_field)
            .is_none()
    );

    let can_inline = |caller_ptr: usize, kind: u32, cp_idx: u16| -> bool {
        let mut called = false;
        let ok = provider.with_inline_callee(caller_ptr, kind, cp_idx, &mut |_, _, _, _, _, _| {
            called = true;
        });
        ok && called
    };

    // Cross-package subclass protected instance methods: T <: D allowed; Base & siblings denied.
    assert!(can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        call_via_sub
    ));
    assert!(can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        call_via_grand
    ));
    assert!(!can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        call_via_base
    ));
    assert!(!can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        call_via_other_pkg_sib
    ));
    assert!(!can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        call_via_same_pkg_sib
    ));

    // Cross-package subclass protected static methods: allowed via Base, Sub, or Sibling.
    assert!(can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_STATIC,
        static_call_via_base
    ));
    assert!(can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_STATIC,
        static_call_via_sub
    ));
    assert!(can_inline(
        sub_ptr,
        ristretto_jit::fast::FAST_INVOKE_STATIC,
        static_call_via_sibling
    ));

    // Same-package non-subclass: allowed for final/static protected methods.
    assert!(can_inline(
        same_pkg_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        peer_final_call
    ));
    assert!(can_inline(
        same_pkg_ptr,
        ristretto_jit::fast::FAST_INVOKE_STATIC,
        peer_static_call
    ));

    // Unrelated cross-package class: denied even when CHA would devirtualize to a public override!
    assert!(!can_inline(
        unrel_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        outsider_final_call
    ));
    assert!(!can_inline(
        unrel_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        outsider_widened_call
    ));
    assert!(!can_inline(
        unrel_ptr,
        ristretto_jit::fast::FAST_INVOKE_STATIC,
        outsider_static_call
    ));

    // Also test CHA single-target devirtualization specifically when Base is abstract and
    // Sub provides the sole public concrete override of a protected base method.
    let (abs_base, _, _) = build_hierarchy_class(
        "pkgd/AbsBase",
        None,
        &[],
        &[(
            "secret",
            "()I",
            MethodAccessFlags::PROTECTED | MethodAccessFlags::ABSTRACT,
        )],
        &[],
        &[],
    )?;
    let (pub_impl, _, _) = build_hierarchy_class(
        "pkge/PubImpl",
        Some(abs_base.clone()),
        &[],
        &[("secret", "()I", MethodAccessFlags::PUBLIC)],
        &[],
        &[],
    )?;
    let (cha_unrel, _, cha_unrel_calls) = build_hierarchy_class(
        "pkgf/Outsider",
        None,
        &[],
        &[],
        &[],
        &[("pkgd/AbsBase", "secret", "()I")],
    )?;
    let (cha_same_pkg, _, cha_peer_calls) = build_hierarchy_class(
        "pkgd/Peer",
        None,
        &[],
        &[],
        &[],
        &[("pkgd/AbsBase", "secret", "()I")],
    )?;
    if let Some(c) = &compiler {
        let mut cha = c.cha.write();
        cha.record_linked(&abs_base);
        cha.record_linked(&pub_impl);
        cha.record_linked(&cha_unrel);
        cha.record_linked(&cha_same_pkg);
    }
    let mut cha_by_ptr = ahash::AHashMap::default();
    let mut cha_by_name = ahash::AHashMap::default();
    for cls in [&abs_base, &pub_impl, &cha_unrel, &cha_same_pkg] {
        register_inline_class(cls, &mut cha_by_ptr, &mut cha_by_name);
    }
    let cha_unrel_ptr = cha_by_name
        .get("pkgf/Outsider")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let cha_peer_ptr = cha_by_name
        .get("pkgd/Peer")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let cha_provider = VmInlineProvider {
        ctx: InlineContext {
            compiler: compiler.as_ref(),
            gc: &gc,
            string_pool: None,
            method_registry: &method_registry,
            reg_vm_cache: &reg_vm_cache,
            verify_mode: ristretto_classfile::VerifyMode::None,
            finalization_enabled: false,
            can_redefine_classes: false,
        },
        allow_inlining: true,
        is_tier2: true,
        wide_inline_budget: true,
        root_class: cha_unrel.clone(),
        root_method_key: 2,
        root_compile_id: 2,
        root_is_clinit_ptr: None,
        by_ptr: cha_by_ptr,
        by_name: cha_by_name,
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        is_mega_specialized: false,
        mega_profile_threshold: None,
        has_bundled_mega_callee: false,
        methods_by_ptr: ahash::AHashMap::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        object_array_type_id: 0,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };
    let can_inline_cha = |caller_ptr: usize, cp_idx: u16| -> bool {
        let mut called = false;
        let ok = cha_provider.with_inline_callee(
            caller_ptr,
            ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
            cp_idx,
            &mut |_, _, _, _, _, _| {
                called = true;
            },
        );
        ok && called
    };
    let [cha_peer_cp] = cha_peer_calls;
    let [cha_unrel_cp] = cha_unrel_calls;
    if compiler.is_some() {
        // Same-package caller CAN CHA-devirtualize AbsBase.secret -> PubImpl.secret.
        assert!(can_inline_cha(cha_peer_ptr, cha_peer_cp));
    }
    // Cross-package unrelated caller MUST NOT CHA-devirtualize AbsBase.secret -> PubImpl.secret!
    assert!(!can_inline_cha(cha_unrel_ptr, cha_unrel_cp));
    Ok(())
}

#[test]
fn test_method_has_non_throw_alloc_ignores_cold_exception_throws() -> crate::Result<()> {
    use ristretto_classfile::attributes::{Attribute, Instruction};
    use ristretto_classfile::{
        ClassAccessFlags, ClassFile, ConstantPool, MethodAccessFlags, Version,
    };
    use ristretto_classloader::Method;

    let make_method = |code: Vec<Instruction>| -> crate::Result<Method> {
        let mut pool = ConstantPool::default();
        let this_cls = pool.add_class("AllocProbe")?;
        let code_idx = pool.add_utf8("Code")?;
        let name_idx = pool.add_utf8("m")?;
        let desc_idx = pool.add_utf8("()Ljava/lang/Object;")?;
        let cf = ClassFile {
            version: Version::Java17 { minor: 0 },
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: pool,
            this_class: this_cls,
            methods: vec![ristretto_classfile::Method {
                access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
                name_index: name_idx,
                descriptor_index: desc_idx,
                attributes: vec![Attribute::Code {
                    name_index: code_idx,
                    max_stack: 4,
                    max_locals: 2,
                    code,
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            ..Default::default()
        };
        let def = cf
            .methods
            .first()
            .ok_or_else(|| crate::Error::InternalError("missing test method".to_owned()))?;
        Ok(Method::from(&cf, def)?)
    };

    // 1. Cold `new Exception; dup; athrow` is ignored (returns false).
    let throw_only = make_method(vec![
        Instruction::New(1),
        Instruction::Dup,
        Instruction::Athrow,
    ])?;
    assert!(!method_has_non_throw_alloc(&throw_only));

    // 2. Normal `new Foo; dup; areturn` counts as a non-throw allocation (returns true).
    let alloc_ret = make_method(vec![
        Instruction::New(1),
        Instruction::Dup,
        Instruction::Areturn,
    ])?;
    assert!(method_has_non_throw_alloc(&alloc_ret));

    // 3. `newarray` counts as a non-throw allocation (returns true).
    let arr_alloc = make_method(vec![
        Instruction::Iconst_4,
        Instruction::Newarray(ristretto_classfile::attributes::ArrayType::Int),
        Instruction::Areturn,
    ])?;
    assert!(method_has_non_throw_alloc(&arr_alloc));
    Ok(())
}

#[test]
fn has_constant_pool_patch_reports_live_patches_and_fails_closed() -> crate::Result<()> {
    use ristretto_jit::fast::InlineProvider;

    let gc = GarbageCollector::new();
    let method_registry = MethodRegistry::new(&ristretto_classfile::JAVA_21)?;
    let reg_vm_cache = crate::reg_vm::RegVmCache::default();

    let plain = build_class("test/Unpatched", None, false)?;
    let patched = build_class("test/Patched", None, false)?;
    let mut cp_map = ahash::AHashMap::default();
    cp_map.insert(5u16, ristretto_classloader::Value::Int(7));
    patched.set_constant_pool_patches(cp_map)?;

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    register_inline_class(&plain, &mut by_ptr, &mut by_name);
    register_inline_class(&patched, &mut by_ptr, &mut by_name);
    let plain_ptr = by_name
        .get("test/Unpatched")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let patched_ptr = by_name
        .get("test/Patched")
        .map_or(0, |o| Arc::as_ptr(o) as usize);

    let provider = VmInlineProvider {
        ctx: InlineContext {
            compiler: None,
            gc: &gc,
            string_pool: None,
            method_registry: &method_registry,
            reg_vm_cache: &reg_vm_cache,
            verify_mode: ristretto_classfile::VerifyMode::None,
            finalization_enabled: false,
            can_redefine_classes: false,
        },
        allow_inlining: false,
        is_tier2: false,
        wide_inline_budget: false,
        is_mega_specialized: false,
        mega_profile_threshold: None,
        root_class: patched.clone(),
        root_method_key: 1,
        root_compile_id: 1,
        root_is_clinit_ptr: None,
        by_ptr,
        by_name,
        methods_by_ptr: ahash::AHashMap::default(),
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        has_bundled_mega_callee: false,
        object_array_type_id: 0,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };

    assert!(!provider.has_constant_pool_patch(plain_ptr, 5));
    assert!(provider.has_constant_pool_patch(patched_ptr, 5));
    assert!(!provider.has_constant_pool_patch(patched_ptr, 6));
    assert!(provider.has_constant_pool_patch(0xDEAD, 5));
    Ok(())
}

fn build_final_class_in_loader(
    loader: Option<&Arc<ristretto_classloader::ClassLoader>>,
    name: &str,
) -> crate::Result<Arc<Class>> {
    let mut pool = ConstantPool::default();
    let this_class = pool.add_class(name)?;
    let cls = Class::from(
        loader.map(Arc::downgrade),
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::FINAL
                | ClassAccessFlags::SUPER,
            constant_pool: pool,
            this_class,
            ..Default::default()
        },
    )?;
    cls.finalize_field_layout()?;
    Ok(cls)
}

#[test]
fn resolve_exact_type_id_in_mh_thunk_rejects_non_bootstrap_and_cross_loader_classes()
-> crate::Result<()> {
    use ristretto_classloader::{ClassLoader, ClassPath};
    use ristretto_jit::fast::InlineProvider;

    let gc = GarbageCollector::new();
    let method_registry = MethodRegistry::new(&ristretto_classfile::JAVA_21)?;
    let reg_vm_cache = crate::reg_vm::RegVmCache::default();

    let first_loader = ClassLoader::new_custom("mh_thunk_loader_1", ClassPath::new(Vec::new()));
    let second_loader = ClassLoader::new_custom("mh_thunk_loader_2", ClassPath::new(Vec::new()));

    let first_foo = build_final_class_in_loader(Some(&first_loader), "test/CrossLoaderFoo")?;
    let second_foo = build_final_class_in_loader(Some(&second_loader), "test/CrossLoaderFoo")?;
    let boot_final = build_final_class_in_loader(None, "java/lang/FakeBootFinal")?;
    let user_java_final =
        build_final_class_in_loader(Some(&first_loader), "java/lang/FakeUserFinal")?;

    let first_tid = first_foo.gc_type_id(&gc)?;
    let second_tid = second_foo.gc_type_id(&gc)?;
    let boot_tid = boot_final.gc_type_id(&gc)?;
    assert_ne!(first_tid, second_tid);
    assert_ne!(boot_tid, 0);

    let mut classes_by_cp = ahash::AHashMap::default();
    classes_by_cp.insert(1u16, second_foo.clone());
    let thunk_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
        class: first_foo.clone(),
        class_file: first_foo.current_class_file(),
        mh_thunk: Some(Arc::new(crate::fast_jit::mh_compile::MhThunkContext {
            const_objects: ahash::AHashMap::default(),
            classes_by_cp,
            methods_by_cp: ahash::AHashMap::default(),
            fields_by_cp: ahash::AHashMap::default(),
            referenced_classes: vec![second_foo],
            has_unloadable_refs: true,
        })),
    });
    let thunk_ptr = Arc::as_ptr(&thunk_owner) as usize;

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    by_ptr.insert(thunk_ptr, thunk_owner);
    register_inline_class(&first_foo, &mut by_ptr, &mut by_name);
    register_inline_class(&boot_final, &mut by_ptr, &mut by_name);
    register_inline_class(&user_java_final, &mut by_ptr, &mut by_name);

    let provider = VmInlineProvider {
        ctx: InlineContext {
            compiler: None,
            gc: &gc,
            string_pool: None,
            method_registry: &method_registry,
            reg_vm_cache: &reg_vm_cache,
            verify_mode: ristretto_classfile::VerifyMode::None,
            finalization_enabled: false,
            can_redefine_classes: false,
        },
        allow_inlining: false,
        is_tier2: false,
        wide_inline_budget: false,
        is_mega_specialized: false,
        mega_profile_threshold: None,
        root_class: first_foo,
        root_method_key: 1,
        root_compile_id: 1,
        root_is_clinit_ptr: None,
        by_ptr,
        by_name,
        methods_by_ptr: ahash::AHashMap::default(),
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        has_bundled_mega_callee: false,
        object_array_type_id: 0,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };

    // Non-bootstrap descriptor inside an MH thunk must return None even when a same-named
    // final class is present in `thunk.classes_by_cp` and/or `by_name`.
    assert!(
        provider
            .resolve_exact_type_id(thunk_ptr, "Ltest/CrossLoaderFoo;")
            .is_none()
    );
    // Verified bootstrap `java/*` final class is still eligible.
    let resolved_boot = provider.resolve_exact_type_id(thunk_ptr, "Ljava/lang/FakeBootFinal;");
    assert_eq!(resolved_boot.map(|(tid, _)| tid), Some(boot_tid));
    // Non-bootstrap `java/*` class must be rejected.
    assert!(
        provider
            .resolve_exact_type_id(thunk_ptr, "Ljava/lang/FakeUserFinal;")
            .is_none()
    );
    // Array descriptors inside an MH thunk remain rejected.
    assert!(
        provider
            .resolve_exact_type_id(thunk_ptr, "[Ljava/lang/FakeBootFinal;")
            .is_none()
    );
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
#[expect(
    clippy::too_many_lines,
    reason = "covers VmInlineProvider array store, type check, and direct virtual call checks"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vm_inline_provider_array_store_type_check_and_direct_virtual_coverage() -> crate::Result<()>
{
    use ristretto_jit::fast::InlineProvider;

    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let obj_cls = thread.class("java/lang/Object").await?;
    let str_cls = thread.class("java/lang/String").await?;
    let num_cls = thread.class("java/lang/Number").await?;
    let int_cls = thread.class("java/lang/Integer").await?;
    let cs_cls = thread.class("java/lang/CharSequence").await?;
    let obj_arr = thread.class("[Ljava/lang/Object;").await?;
    let str_arr = thread.class("[Ljava/lang/String;").await?;
    let cs_arr = thread.class("[Ljava/lang/CharSequence;").await?;
    let clone_arr = thread.class("[Ljava/lang/Cloneable;").await?;
    let int_arr = thread.class("[I").await?;
    let int_2d = thread.class("[[I").await?;

    // Build a caller class with CP entries pointing to Object, String, Number, CharSequence, [I, String.length()
    let mut cp = ConstantPool::default();
    let caller_this = cp.add_class("InlinerProbe")?;
    let caller_super = cp.add_class("java/lang/Object")?;
    let cp_obj = cp.add_class("java/lang/Object")?;
    let cp_str = cp.add_class("java/lang/String")?;
    let cp_num = cp.add_class("java/lang/Number")?;
    let cp_cs = cp.add_class("java/lang/CharSequence")?;
    let cp_int_arr = cp.add_class("[I")?;
    let cp_str_len = cp.add_method_ref(cp_str, "length", "()I")?;
    let _cp_obj_init = cp.add_method_ref(cp_obj, "<init>", "()V")?;
    let caller = Class::from(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
            constant_pool: cp,
            this_class: caller_this,
            super_class: caller_super,
            ..Default::default()
        },
    )?;
    caller.set_parent(Some(obj_cls.clone()))?;
    caller.finalize_field_layout()?;

    let mut by_ptr = ahash::AHashMap::default();
    let mut by_name = ahash::AHashMap::default();
    for cls in [
        &caller, &obj_cls, &str_cls, &num_cls, &int_cls, &cs_cls, &obj_arr, &str_arr, &cs_arr,
        &clone_arr, &int_arr, &int_2d,
    ] {
        register_inline_class(cls, &mut by_ptr, &mut by_name);
    }
    let caller_ptr = by_name
        .get("InlinerProbe")
        .map_or(0, |o| Arc::as_ptr(o) as usize);

    // Also add an MH thunk owner with classes_by_cp pointing to Object, String, Number, CharSequence
    let mut classes_by_cp = ahash::AHashMap::default();
    classes_by_cp.insert(1u16, obj_cls.clone());
    classes_by_cp.insert(2u16, str_cls.clone());
    classes_by_cp.insert(3u16, num_cls.clone());
    classes_by_cp.insert(4u16, cs_cls.clone());
    let thunk_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
        class: caller.clone(),
        class_file: caller.current_class_file(),
        mh_thunk: Some(Arc::new(crate::fast_jit::mh_compile::MhThunkContext {
            const_objects: ahash::AHashMap::default(),
            classes_by_cp,
            methods_by_cp: ahash::AHashMap::default(),
            fields_by_cp: ahash::AHashMap::default(),
            referenced_classes: Vec::new(),
            has_unloadable_refs: false,
        })),
    });
    let thunk_ptr = Arc::as_ptr(&thunk_owner) as usize;
    by_ptr.insert(thunk_ptr, thunk_owner);

    let obj_arr_tid = obj_arr.gc_type_id(gc)?;
    let str_arr_tid = str_arr.gc_type_id(gc)?;
    let cs_arr_tid = cs_arr.gc_type_id(gc)?;
    let clone_arr_tid = clone_arr.gc_type_id(gc)?;
    let int_arr_tid = int_arr.gc_type_id(gc)?;
    let int_2d_tid = int_2d.gc_type_id(gc)?;
    let str_tid = str_cls.gc_type_id(gc)?;
    let int_tid = int_cls.gc_type_id(gc)?;

    let provider = VmInlineProvider {
        ctx: InlineContext::from_vm(&vm),
        allow_inlining: true,
        is_tier2: true,
        wide_inline_budget: true,
        is_mega_specialized: false,
        mega_profile_threshold: None,
        root_class: caller.clone(),
        root_method_key: 1,
        root_compile_id: 1,
        root_is_clinit_ptr: None,
        by_ptr,
        by_name,
        methods_by_ptr: ahash::AHashMap::default(),
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        has_bundled_mega_callee: false,
        object_array_type_id: obj_arr_tid,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };

    // 1. is_array_store_compatible across all branches
    assert!(!provider.is_array_store_compatible(0, str_tid));
    assert!(provider.is_array_store_compatible(obj_arr_tid, str_tid));
    assert!(!provider.is_array_store_compatible(str_tid, str_tid)); // non-array
    assert!(provider.is_array_store_compatible(str_arr_tid, str_tid));
    assert!(!provider.is_array_store_compatible(str_arr_tid, int_tid));
    assert!(provider.is_array_store_compatible(cs_arr_tid, str_tid));
    assert!(provider.is_array_store_compatible(clone_arr_tid, str_arr_tid));
    assert!(!provider.is_array_store_compatible(str_arr_tid, str_arr_tid));
    let obj_2d = thread.class("[[Ljava/lang/Object;").await?;
    let obj_2d_tid = obj_2d.gc_type_id(gc)?;
    assert!(provider.is_array_store_compatible(obj_2d_tid, obj_arr_tid));
    assert!(!provider.is_array_store_compatible(obj_2d_tid, str_tid));
    let _ = (int_arr_tid, int_2d_tid);

    // 2. resolve_type_check_target for normal caller and MH thunk caller
    assert!(
        provider
            .resolve_type_check_target(caller_ptr, cp_obj)
            .is_some_and(|r| r.is_any_object)
    );
    assert!(
        provider
            .resolve_type_check_target(caller_ptr, cp_str)
            .is_some_and(|r| r.is_exact_iff)
    );
    assert!(
        provider
            .resolve_type_check_target(caller_ptr, cp_num)
            .is_some_and(|r| !r.is_exact_iff)
    );
    assert!(
        provider
            .resolve_type_check_target(caller_ptr, cp_cs)
            .is_none()
    );
    assert!(
        provider
            .resolve_type_check_target(caller_ptr, cp_int_arr)
            .is_some_and(|r| r.is_exact_iff && r.target_type_id == ristretto_gc::TYPE_ID_INT_ARRAY)
    );
    assert!(
        provider
            .resolve_type_check_target(thunk_ptr, 1)
            .is_some_and(|r| r.is_any_object)
    );
    assert!(
        provider
            .resolve_type_check_target(thunk_ptr, 2)
            .is_some_and(|r| r.is_exact_iff)
    );
    assert!(provider.resolve_type_check_target(thunk_ptr, 3).is_some());
    assert!(provider.resolve_type_check_target(thunk_ptr, 4).is_none());

    // 3. is_class_resolved_non_interface, is_direct_virtual_call, is_object_init_noop, resolve_anewarray_type_id
    assert!(provider.is_class_resolved_non_interface(caller_ptr, cp_obj));
    assert!(provider.is_class_resolved_non_interface(caller_ptr, cp_str));
    assert!(!provider.is_class_resolved_non_interface(caller_ptr, cp_cs));
    assert!(!provider.is_class_resolved_non_interface(caller_ptr, 999));
    assert!(!provider.is_class_resolved_non_interface(0xDEAD, cp_str));
    assert!(provider.is_direct_virtual_call(
        caller_ptr,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        cp_str_len
    ));
    let _ = provider.is_object_init_noop(caller_ptr);
    let _ = provider.resolve_anewarray_type_id(caller_ptr, cp_obj);
    let _ = provider.resolve_anewarray_type_id(caller_ptr, cp_str);
    let _ = provider.resolve_anewarray_type_id(caller_ptr, cp_int_arr);
    assert_eq!(
        provider.resolve_final_array_component_type_id(str_arr_tid),
        Some(str_tid)
    );
    assert!(
        provider
            .resolve_final_array_component_type_id(cs_arr_tid)
            .is_none()
    );
    assert!(provider.resolve_final_array_component_type_id(0).is_none());

    // 4. `with_bundled_callee` via `methods_by_ptr`, via `owner.class.methods()` fallback,
    //    unknown class_ptr, and unknown method_ptr!
    let string_owner_ptr = provider
        .by_name
        .get("java/lang/String")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let len_method = str_cls.try_get_method("length", "()I")?;
    let len_mptr = Arc::as_ptr(&len_method) as usize;
    let mut invocations = 0usize;
    assert!(
        provider.with_bundled_callee(string_owner_ptr, len_mptr, &mut |_cf, m| {
            assert_eq!(m.access_flags, *len_method.access_flags());
            invocations += 1;
        })
    );
    assert_eq!(invocations, 1);
    assert!(
        !provider.with_bundled_callee(0xDEAD, len_mptr, &mut |_, _| {
            invocations += 1;
        })
    );
    assert!(
        !provider.with_bundled_callee(string_owner_ptr, 0xDEAD, &mut |_, _| {
            invocations += 1;
        })
    );

    // 5. `is_direct_virtual_call` with MH thunk `methods_by_cp` (final class, final method,
    //    static/interface rejection, CHA single target, and `can_redefine_classes = true`).
    let mut methods_by_cp = ahash::AHashMap::default();
    let cs_len = cs_cls.try_get_method("length", "()I")?;
    let val_of = str_cls.try_get_method("valueOf", "(I)Ljava/lang/String;")?;
    let list_cls = thread.class("java/util/ArrayList").await?;
    let list_size = list_cls.try_get_method("size", "()I")?;
    let obj_get_cls = obj_cls.try_get_method("getClass", "()Ljava/lang/Class;")?;
    methods_by_cp.insert(
        10u16,
        (str_cls.clone(), str_cls.clone(), len_method.clone()),
    );
    methods_by_cp.insert(11u16, (obj_cls.clone(), obj_cls.clone(), obj_get_cls));
    methods_by_cp.insert(12u16, (cs_cls.clone(), cs_cls.clone(), cs_len));
    methods_by_cp.insert(13u16, (str_cls.clone(), str_cls.clone(), val_of));
    methods_by_cp.insert(14u16, (list_cls.clone(), list_cls, list_size));
    let mut methods_by_ptr = ahash::AHashMap::default();
    methods_by_ptr.insert(len_mptr, len_method);

    let thunk_owner2 = Arc::new(crate::fast_jit::CompiledClassOwner {
        class: caller.clone(),
        class_file: caller.current_class_file(),
        mh_thunk: Some(Arc::new(crate::fast_jit::mh_compile::MhThunkContext {
            const_objects: ahash::AHashMap::default(),
            classes_by_cp: ahash::AHashMap::default(),
            methods_by_cp,
            fields_by_cp: ahash::AHashMap::default(),
            referenced_classes: Vec::new(),
            has_unloadable_refs: false,
        })),
    });
    let thunk_ptr2 = Arc::as_ptr(&thunk_owner2) as usize;
    let mut by_ptr2 = ahash::AHashMap::default();
    let mut by_name2 = ahash::AHashMap::default();
    register_inline_class(&str_cls, &mut by_ptr2, &mut by_name2);
    by_ptr2.insert(thunk_ptr2, thunk_owner2);
    let str_ptr2 = by_name2
        .get("java/lang/String")
        .map_or(0, |o| Arc::as_ptr(o) as usize);
    let mut provider2 = VmInlineProvider {
        ctx: InlineContext::from_vm(&vm),
        allow_inlining: true,
        is_tier2: true,
        wide_inline_budget: true,
        is_mega_specialized: false,
        mega_profile_threshold: None,
        root_class: caller.clone(),
        root_method_key: 2,
        root_compile_id: 2,
        root_is_clinit_ptr: None,
        by_ptr: by_ptr2,
        by_name: by_name2,
        methods_by_ptr,
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        has_bundled_mega_callee: false,
        object_array_type_id: obj_arr_tid,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };
    // Hit via `methods_by_ptr` fast path in `with_bundled_callee`.
    assert!(
        provider2.with_bundled_callee(str_ptr2, len_mptr, &mut |_, _| {
            invocations += 1;
        })
    );
    assert_eq!(invocations, 2);

    // Non-virtual kind -> false; unknown caller -> false.
    assert!(!provider2.is_direct_virtual_call(
        thunk_ptr2,
        ristretto_jit::fast::FAST_INVOKE_STATIC,
        10
    ));
    assert!(!provider2.is_direct_virtual_call(
        0xDEAD,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        10
    ));
    // Final class method -> true; final method on non-final class -> true; interface/static -> false.
    assert!(provider2.is_direct_virtual_call(
        thunk_ptr2,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        10
    ));
    assert!(provider2.is_direct_virtual_call(
        thunk_ptr2,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        11
    ));
    assert!(!provider2.is_direct_virtual_call(
        thunk_ptr2,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        12
    ));
    assert!(!provider2.is_direct_virtual_call(
        thunk_ptr2,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        13
    ));
    let _ =
        provider2.is_direct_virtual_call(thunk_ptr2, ristretto_jit::fast::FAST_INVOKE_VIRTUAL, 14);
    provider2.ctx.can_redefine_classes = true;
    assert!(!provider2.is_direct_virtual_call(
        thunk_ptr2,
        ristretto_jit::fast::FAST_INVOKE_VIRTUAL,
        14
    ));
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "end-to-end test covering buffered IC ref commit, permanent-root keying, cleared weak rejection, and unload cleanup"
)]
#[test]
fn inline_provider_buffers_unloadable_ic_refs_until_commit_and_rejects_cleared() -> crate::Result<()>
{
    use ristretto_classloader::{ClassHeapValue, Reference, Value};
    use ristretto_jit::fast::InlineProvider;

    let gc = GarbageCollector::new();
    let method_registry = MethodRegistry::new(&ristretto_classfile::JAVA_21)?;
    let reg_vm_cache = crate::reg_vm::RegVmCache::default();
    let compiler = Compiler::new(false, false).expect("JIT compiler enabled");

    // Permanent root class inlining a weak hidden unloadable class.
    let perm_root = build_final_class_in_loader(None, "test/PermRootInline")?;
    let mut h_pool = ConstantPool::default();
    let h_this = h_pool.add_class("test/WeakHiddenInline")?;
    let weak_hidden = Class::from_hidden_with_options(
        None,
        ClassFile {
            version: ristretto_classfile::JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC
                | ClassAccessFlags::FINAL
                | ClassAccessFlags::SUPER,
            constant_pool: h_pool,
            this_class: h_this,
            ..Default::default()
        },
        99,
        false,
    )?;
    weak_hidden.finalize_field_layout()?;
    assert!(!perm_root.is_unloadable());
    assert!(weak_hidden.is_unloadable());

    let const_val = Value::new_object(&gc, Reference::from(vec![1i8, 2, 3, 4]));
    let Value::Object(Some(const_obj)) = &const_val else {
        panic!("expected managed object");
    };
    let const_hdr = const_obj.header_ptr();
    let chv = ClassHeapValue::unrooted(const_val.clone());

    let mut const_objects = ahash::AHashMap::default();
    const_objects.insert(7u16, (chv.clone(), const_obj.type_id()));
    let hidden_owner = Arc::new(crate::fast_jit::CompiledClassOwner {
        class: weak_hidden.clone(),
        class_file: weak_hidden.current_class_file(),
        mh_thunk: Some(Arc::new(crate::fast_jit::mh_compile::MhThunkContext {
            const_objects,
            classes_by_cp: ahash::AHashMap::default(),
            methods_by_cp: ahash::AHashMap::default(),
            fields_by_cp: ahash::AHashMap::default(),
            referenced_classes: vec![weak_hidden.clone()],
            has_unloadable_refs: true,
        })),
    });
    let hidden_owner_ptr = Arc::as_ptr(&hidden_owner) as usize;
    let hidden_cls_ptr = Arc::as_ptr(&weak_hidden) as usize;
    let perm_root_ptr = Arc::as_ptr(&perm_root) as usize;

    let mut by_ptr = ahash::AHashMap::default();
    by_ptr.insert(hidden_owner_ptr, hidden_owner);

    let provider = VmInlineProvider {
        ctx: InlineContext {
            compiler: Some(&compiler),
            gc: &gc,
            string_pool: None,
            method_registry: &method_registry,
            reg_vm_cache: &reg_vm_cache,
            verify_mode: ristretto_classfile::VerifyMode::None,
            finalization_enabled: false,
            can_redefine_classes: false,
        },
        allow_inlining: true,
        is_tier2: true,
        wide_inline_budget: true,
        is_mega_specialized: false,
        mega_profile_threshold: None,
        root_class: perm_root,
        root_method_key: 1,
        root_compile_id: 1,
        root_is_clinit_ptr: None,
        by_ptr,
        by_name: ahash::AHashMap::default(),
        methods_by_ptr: ahash::AHashMap::default(),
        indy_sites: ahash::AHashMap::default(),
        speculative_by_site: ahash::AHashMap::default(),
        megamorphic_sites: ahash::AHashSet::default(),
        partial_megamorphic_sites: ahash::AHashSet::default(),
        stabilized_loop_callees: ahash::AHashSet::default(),
        has_bundled_mega_callee: false,
        object_array_type_id: 0,
        pending_unloadable_ic_refs: std::sync::Mutex::new(Vec::new()),
    };

    // Resolving const_object must NOT mutate `compiler.unloadable_ic_refs` before publication.
    let resolved = provider.resolve_const_object(hidden_owner_ptr, 7);
    assert!(resolved.is_some());
    assert_eq!(
        provider.pending_unloadable_class_ptrs(),
        vec![hidden_cls_ptr]
    );

    let mut traced_before = Vec::new();
    compiler.trace_caches_for_class(hidden_cls_ptr, &mut |h| traced_before.push(h));
    assert_eq!(traced_before.len(), 0);

    // Committing publishes under the unloadable `weak_hidden` class, never under permanent `perm_root`.
    let pinned = provider.commit_pending_unloadable_ic_refs(&compiler);
    drop(pinned);

    let mut traced_perm = Vec::new();
    compiler.trace_caches_for_class(perm_root_ptr, &mut |h| traced_perm.push(h));
    assert_eq!(traced_perm.len(), 0);

    let mut traced_hidden = Vec::new();
    compiler.trace_caches_for_class(hidden_cls_ptr, &mut |h| traced_hidden.push(h));
    assert_eq!(traced_hidden, vec![const_hdr]);

    // Clearing the weak reference causes `register_unloadable_ic_chv` to reject it.
    if let ClassHeapValue::Unrooted { weak, .. } = &chv {
        weak.clear();
    }
    assert!(!compiler.register_unloadable_ic_chv(hidden_cls_ptr, chv));

    // Clean up via `on_classes_unloaded`.
    let mut unloaded = ahash::AHashSet::default();
    unloaded.insert(hidden_cls_ptr);
    compiler.on_classes_unloaded(&unloaded, &ahash::AHashSet::default());
    let mut traced_after = Vec::new();
    compiler.trace_caches_for_class(hidden_cls_ptr, &mut |h| traced_after.push(h));
    assert_eq!(traced_after.len(), 0);
    Ok(())
}
