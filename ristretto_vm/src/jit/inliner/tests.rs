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
        let mut cha = c
            .cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let mut cha = c
            .cha
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
