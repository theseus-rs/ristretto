//! Pure-Rust library unit and integration tests for `ristretto_serialver` (no filesystem or CLI
//! feature required; runs identically on native and WebAssembly targets).

use ristretto_classfile::attributes::{Attribute, InnerClass, Instruction, NestedClassAccessFlags};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, ConstantPool, Error as CfError, Field,
    FieldAccessFlags, FieldType, JAVA_21, Method, MethodAccessFlags,
};
use ristretto_serialver::{
    ClassProvider, Error, InMemoryClassProvider, SerialVerResolver, SerialVersionSource,
    compute_array_serial_version_uid, compute_default_serial_version_uid,
    effective_class_modifiers, explicit_serial_version_uid, format_declaration, format_output,
    is_enum_class, is_record_class, serial_version_uid, serial_version_uid_from_bytes,
};

fn build_class_bytes(class_file: &ClassFile<'_>) -> Result<Vec<u8>, CfError> {
    let mut bytes = Vec::new();
    class_file.to_bytes(&mut bytes)?;
    Ok(bytes)
}

fn empty_serializable_class(
    name: &str,
    flags: ClassAccessFlags,
) -> Result<ClassFile<'static>, CfError> {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class(name)?;
    let super_class = cp.add_class("java/lang/Object")?;
    let serializable = cp.add_class("java/io/Serializable")?;
    Ok(ClassFile {
        version: JAVA_21,
        access_flags: flags,
        constant_pool: cp,
        this_class,
        super_class,
        interfaces: vec![serializable],
        ..Default::default()
    })
}

fn add_long_constant_field(
    cf: &mut ClassFile<'_>,
    name: &str,
    flags: FieldAccessFlags,
    value: i64,
) -> Result<(), CfError> {
    let name_index = cf.constant_pool.add_utf8(name)?;
    let descriptor_index = cf.constant_pool.add_utf8("J")?;
    let attr_name_index = cf.constant_pool.add_utf8("ConstantValue")?;
    let constant_value_index = cf.constant_pool.add_long(value)?;
    cf.fields.push(Field {
        access_flags: flags,
        name_index,
        descriptor_index,
        field_type: FieldType::Base(BaseType::Long),
        attributes: vec![Attribute::ConstantValue {
            name_index: attr_name_index,
            constant_value_index,
        }],
    });
    Ok(())
}

fn add_int_constant_field(
    cf: &mut ClassFile<'_>,
    name: &str,
    descriptor: &str,
    field_type: FieldType,
    flags: FieldAccessFlags,
    value: i32,
) -> Result<(), CfError> {
    let name_index = cf.constant_pool.add_utf8(name)?;
    let descriptor_index = cf.constant_pool.add_utf8(descriptor)?;
    let attr_name_index = cf.constant_pool.add_utf8("ConstantValue")?;
    let constant_value_index = cf.constant_pool.add_integer(value)?;
    cf.fields.push(Field {
        access_flags: flags,
        name_index,
        descriptor_index,
        field_type,
        attributes: vec![Attribute::ConstantValue {
            name_index: attr_name_index,
            constant_value_index,
        }],
    });
    Ok(())
}

fn add_method(
    cf: &mut ClassFile<'_>,
    name: &str,
    descriptor: &str,
    flags: MethodAccessFlags,
) -> Result<(), CfError> {
    let name_index = cf.constant_pool.add_utf8(name)?;
    let descriptor_index = cf.constant_pool.add_utf8(descriptor)?;
    cf.methods.push(Method {
        access_flags: flags,
        name_index,
        descriptor_index,
        attributes: Vec::new(),
    });
    Ok(())
}

#[test]
fn formatting_helpers_match_openjdk_25() {
    assert_eq!(
        format_declaration(-6_849_794_470_754_667_710),
        "private static final long serialVersionUID = -6849794470754667710L;"
    );
    assert_eq!(
        format_output("java.lang.String", -6_849_794_470_754_667_710),
        "java.lang.String:    private static final long serialVersionUID = -6849794470754667710L;"
    );
}

#[test]
fn array_suids_match_known_openjdk_values() {
    let pub_mod = ClassAccessFlags::PUBLIC.bits();
    assert_eq!(
        compute_array_serial_version_uid("[I", pub_mod).unwrap(),
        5_600_894_804_908_749_477
    );
    assert_eq!(
        compute_array_serial_version_uid("[[I", pub_mod).unwrap(),
        1_727_100_010_502_261_052
    );
    assert_eq!(
        compute_array_serial_version_uid("[Ljava.lang.String;", pub_mod).unwrap(),
        -5_921_575_005_990_323_385
    );
    assert_eq!(
        compute_array_serial_version_uid("[Ljava.lang.Object;", pub_mod).unwrap(),
        -8_012_369_246_846_506_644
    );
    assert_eq!(
        compute_array_serial_version_uid("[Z", pub_mod).unwrap(),
        6_309_297_032_502_205_922
    );
    assert_eq!(
        compute_array_serial_version_uid("[B", pub_mod).unwrap(),
        -5_984_413_125_824_719_648
    );
    assert_eq!(
        compute_array_serial_version_uid("[C", pub_mod).unwrap(),
        -5_753_798_564_021_173_076
    );
    assert_eq!(
        compute_array_serial_version_uid("[S", pub_mod).unwrap(),
        -1_188_055_269_542_874_886
    );
    assert_eq!(
        compute_array_serial_version_uid("[J", pub_mod).unwrap(),
        8_655_923_659_555_304_851
    );
    assert_eq!(
        compute_array_serial_version_uid("[F", pub_mod).unwrap(),
        836_686_056_779_680_834
    );
    assert_eq!(
        compute_array_serial_version_uid("[D", pub_mod).unwrap(),
        4_514_449_696_888_150_558
    );
    // Package-private component class has `PUBLIC` cleared (0x0410 rather than 0x0411).
    assert_eq!(
        compute_array_serial_version_uid("[Lpkg.PkgPrivateTop;", 0).unwrap(),
        7_055_949_352_995_875_710
    );
}

#[test]
fn serializable_interface_clears_abstract_when_no_methods() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("java/io/Serializable").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let cf = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC
            | ClassAccessFlags::INTERFACE
            | ClassAccessFlags::ABSTRACT,
        constant_pool: cp,
        this_class,
        super_class,
        ..Default::default()
    };
    // Exact OpenJDK 25 value for `java.io.Serializable`.
    assert_eq!(
        compute_default_serial_version_uid(&cf).unwrap(),
        1_196_656_838_076_753_133
    );
}

#[test]
fn interface_with_only_private_method_keeps_abstract_bit() {
    let mut cf = empty_serializable_class(
        "pkg/EdgeCases$OnlyPrivateMethodIface",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT,
    )
    .unwrap();
    add_method(&mut cf, "p", "()V", MethodAccessFlags::PRIVATE).unwrap();
    assert_eq!(
        compute_default_serial_version_uid(&cf).unwrap(),
        6_273_092_043_985_930_991
    );
}

#[test]
fn interface_with_only_clinit_clears_abstract_bit() {
    let mut cf = empty_serializable_class(
        "pkg/EdgeCases$OnlyClinitIface",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::INTERFACE | ClassAccessFlags::ABSTRACT,
    )
    .unwrap();
    let name_idx = cf.constant_pool.add_utf8("X").unwrap();
    let desc_idx = cf.constant_pool.add_utf8("Ljava/lang/Object;").unwrap();
    cf.fields.push(Field {
        access_flags: FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
        name_index: name_idx,
        descriptor_index: desc_idx,
        field_type: FieldType::Object("java/lang/Object".into()),
        attributes: Vec::new(),
    });
    add_method(&mut cf, "<clinit>", "()V", MethodAccessFlags::STATIC).unwrap();
    assert_eq!(
        compute_default_serial_version_uid(&cf).unwrap(),
        -6_423_903_788_505_438_385
    );
}

#[test]
fn inner_classes_attribute_overrides_class_modifiers_for_protected_nested_class() {
    // javac emits `ACC_PUBLIC | ACC_SUPER` in ClassFile.access_flags for a `protected` nested
    // class, while InnerClasses stores `ACC_PROTECTED | ACC_STATIC`.
    let mut cf = empty_serializable_class(
        "pkg/EdgeCases$ProtStatic",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
    )
    .unwrap();
    let outer_class = cf.constant_pool.add_class("pkg/EdgeCases").unwrap();
    let inner_name = cf.constant_pool.add_utf8("ProtStatic").unwrap();
    let attr_name = cf.constant_pool.add_utf8("InnerClasses").unwrap();
    cf.attributes.push(Attribute::InnerClasses {
        name_index: attr_name,
        classes: vec![InnerClass {
            class_info_index: cf.this_class,
            outer_class_info_index: outer_class,
            name_index: inner_name,
            access_flags: NestedClassAccessFlags::PROTECTED | NestedClassAccessFlags::STATIC,
        }],
    });
    add_method(&mut cf, "<init>", "()V", MethodAccessFlags::PROTECTED).unwrap();

    assert_eq!(
        effective_class_modifiers(&cf),
        (NestedClassAccessFlags::PROTECTED | NestedClassAccessFlags::STATIC).bits()
    );
    assert_eq!(
        compute_default_serial_version_uid(&cf).unwrap(),
        7_822_571_050_506_007_505
    );
}

#[test]
fn explicit_serial_version_uid_visibilities_and_widening() {
    for (vis, expected) in [
        (FieldAccessFlags::PRIVATE, 42i64),
        (FieldAccessFlags::PUBLIC, -1i64),
        (FieldAccessFlags::PROTECTED, 0i64),
        (FieldAccessFlags::empty(), 1_234_567_890_123_456_789i64),
    ] {
        let mut cf =
            empty_serializable_class("com/example/Explicit", ClassAccessFlags::PUBLIC).unwrap();
        add_long_constant_field(
            &mut cf,
            "serialVersionUID",
            vis | FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
            expected,
        )
        .unwrap();
        assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(expected));
        assert_eq!(serial_version_uid(&cf).unwrap(), expected);
        assert_eq!(
            serial_version_uid_from_bytes(&build_class_bytes(&cf).unwrap()).unwrap(),
            expected
        );
    }

    // Integral primitive widening matching `Field.getLong(null)`.
    for (desc, ty, raw, expected) in [
        ("I", FieldType::Base(BaseType::Int), -42i32, -42i64),
        ("S", FieldType::Base(BaseType::Short), -7i32, -7i64),
        ("B", FieldType::Base(BaseType::Byte), -3i32, -3i64),
        ("C", FieldType::Base(BaseType::Char), 0xFFFE, 0xFFFEi64),
    ] {
        let mut cf =
            empty_serializable_class("com/example/Widen", ClassAccessFlags::PUBLIC).unwrap();
        add_int_constant_field(
            &mut cf,
            "serialVersionUID",
            desc,
            ty,
            FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
            raw,
        )
        .unwrap();
        assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(expected));
    }

    // Non-final and non-static fields are ignored.
    let mut non_final =
        empty_serializable_class("com/example/NonFinal", ClassAccessFlags::PUBLIC).unwrap();
    add_long_constant_field(
        &mut non_final,
        "serialVersionUID",
        FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
        99,
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&non_final).unwrap(), None);

    let mut non_static =
        empty_serializable_class("com/example/NonStatic", ClassAccessFlags::PUBLIC).unwrap();
    add_long_constant_field(
        &mut non_static,
        "serialVersionUID",
        FieldAccessFlags::PRIVATE | FieldAccessFlags::FINAL,
        99,
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&non_static).unwrap(), None);
}

#[test]
fn clinit_initialized_serial_version_uid_folding() {
    let mut cf =
        empty_serializable_class("com/example/ClinitUid", ClassAccessFlags::PUBLIC).unwrap();
    let field_name = cf.constant_pool.add_utf8("serialVersionUID").unwrap();
    let field_desc = cf.constant_pool.add_utf8("J").unwrap();
    cf.fields.push(Field {
        access_flags: FieldAccessFlags::PRIVATE
            | FieldAccessFlags::STATIC
            | FieldAccessFlags::FINAL,
        name_index: field_name,
        descriptor_index: field_desc,
        field_type: FieldType::Base(BaseType::Long),
        attributes: Vec::new(),
    });

    // Helper: `private static long compute() { return (1L << 10) + 5L; }` -> 1029L
    let helper_name = cf.constant_pool.add_utf8("compute").unwrap();
    let helper_desc = cf.constant_pool.add_utf8("()J").unwrap();
    let code_attr = cf.constant_pool.add_utf8("Code").unwrap();
    let five_const = cf.constant_pool.add_long(5).unwrap();
    cf.methods.push(Method {
        access_flags: MethodAccessFlags::PRIVATE | MethodAccessFlags::STATIC,
        name_index: helper_name,
        descriptor_index: helper_desc,
        attributes: vec![Attribute::Code {
            name_index: code_attr,
            max_stack: 4,
            max_locals: 0,
            code: vec![
                Instruction::Lconst_1,
                Instruction::Bipush(10),
                Instruction::Lshl,
                Instruction::Ldc2_w(five_const),
                Instruction::Ladd,
                Instruction::Lreturn,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    });

    // `<clinit>`: `serialVersionUID = compute();`
    let clinit_name = cf.constant_pool.add_utf8("<clinit>").unwrap();
    let clinit_desc = cf.constant_pool.add_utf8("()V").unwrap();
    let helper_ref = cf
        .constant_pool
        .add_method_ref(cf.this_class, "compute", "()J")
        .unwrap();
    let field_ref = cf
        .constant_pool
        .add_field_ref(cf.this_class, "serialVersionUID", "J")
        .unwrap();
    cf.methods.push(Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index: clinit_name,
        descriptor_index: clinit_desc,
        attributes: vec![Attribute::Code {
            name_index: code_attr,
            max_stack: 2,
            max_locals: 0,
            code: vec![
                Instruction::Invokestatic(helper_ref),
                Instruction::Putstatic(field_ref),
                Instruction::Return,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    });

    assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(1029));
    assert_eq!(serial_version_uid(&cf).unwrap(), 1029);
}

#[test]
fn enum_and_record_rules() {
    // Enum always returns 0L, even with an explicit serialVersionUID field.
    let mut enum_pool = ConstantPool::default();
    let this_class = enum_pool.add_class("com/example/Color").unwrap();
    let super_class = enum_pool.add_class("java/lang/Enum").unwrap();
    let mut enum_class = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL | ClassAccessFlags::ENUM,
        constant_pool: enum_pool,
        this_class,
        super_class,
        ..Default::default()
    };
    add_long_constant_field(
        &mut enum_class,
        "serialVersionUID",
        FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
        12345,
    )
    .unwrap();
    assert!(is_enum_class(&enum_class));
    assert!(!is_record_class(&enum_class));
    assert_eq!(serial_version_uid(&enum_class).unwrap(), 0);

    // Record without explicit SUID -> 0L; with explicit SUID -> explicit value.
    let mut record_pool = ConstantPool::default();
    let rec_this = record_pool.add_class("com/example/Point").unwrap();
    let rec_super = record_pool.add_class("java/lang/Record").unwrap();
    let ser_iface = record_pool.add_class("java/io/Serializable").unwrap();
    let rec_attr = record_pool.add_utf8("Record").unwrap();
    let mut record_class = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::FINAL,
        constant_pool: record_pool,
        this_class: rec_this,
        super_class: rec_super,
        interfaces: vec![ser_iface],
        attributes: vec![Attribute::Record {
            name_index: rec_attr,
            records: Vec::new(),
        }],
        ..Default::default()
    };
    assert!(is_record_class(&record_class));
    assert_eq!(serial_version_uid(&record_class).unwrap(), 0);

    add_long_constant_field(
        &mut record_class,
        "serialVersionUID",
        FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
        777,
    )
    .unwrap();
    assert_eq!(serial_version_uid(&record_class).unwrap(), 777);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "constructs an in-memory multi-class hierarchy covering inheritance, enums, nested classes, arrays, and error states"
)]
fn in_memory_resolver_hierarchy_nested_arrays_and_errors() {
    let mut provider = InMemoryClassProvider::new();

    // Base implements Serializable
    let base = empty_serializable_class("com/example/Base", ClassAccessFlags::PUBLIC).unwrap();
    provider
        .insert_class_bytes(build_class_bytes(&base).unwrap())
        .unwrap();

    // Child extends Base (indirectly Serializable!)
    let mut child_cp = ConstantPool::default();
    let child_this = child_cp.add_class("com/example/Child").unwrap();
    let child_super = child_cp.add_class("com/example/Base").unwrap();
    let child = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: child_cp,
        this_class: child_this,
        super_class: child_super,
        ..Default::default()
    };
    let child_bytes = build_class_bytes(&child).unwrap();
    provider.insert("com.example.Child", child_bytes);

    // NonSerializable extends Object
    let mut ns_cp = ConstantPool::default();
    let ns_this = ns_cp.add_class("com/example/Plain").unwrap();
    let ns_super = ns_cp.add_class("java/lang/Object").unwrap();
    let plain = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: ns_cp,
        this_class: ns_this,
        super_class: ns_super,
        ..Default::default()
    };
    provider
        .insert_class_bytes(build_class_bytes(&plain).unwrap())
        .unwrap();

    // Nested class `com/example/Outer$Inner`
    let inner =
        empty_serializable_class("com/example/Outer$Inner", ClassAccessFlags::PUBLIC).unwrap();
    provider
        .insert_class_bytes(build_class_bytes(&inner).unwrap())
        .unwrap();

    // Anonymous enum subclass `com/example/MyEnum$1` extending `com/example/MyEnum`
    let mut my_enum_cp = ConstantPool::default();
    let my_enum_this = my_enum_cp.add_class("com/example/MyEnum").unwrap();
    let my_enum_super = my_enum_cp.add_class("java/lang/Enum").unwrap();
    let my_enum = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::ENUM,
        constant_pool: my_enum_cp,
        this_class: my_enum_this,
        super_class: my_enum_super,
        ..Default::default()
    };
    provider
        .insert_class_bytes(build_class_bytes(&my_enum).unwrap())
        .unwrap();

    let mut enum_sub_cp = ConstantPool::default();
    let enum_sub_this = enum_sub_cp.add_class("com/example/MyEnum$1").unwrap();
    let enum_sub_super = enum_sub_cp.add_class("com/example/MyEnum").unwrap();
    let enum_sub = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::FINAL, // Deliberately without ACC_ENUM to test hierarchy!
        constant_pool: enum_sub_cp,
        this_class: enum_sub_this,
        super_class: enum_sub_super,
        ..Default::default()
    };
    provider
        .insert_class_bytes(build_class_bytes(&enum_sub).unwrap())
        .unwrap();

    // Sub extending missing superclass
    let mut orphan_cp = ConstantPool::default();
    let orphan_this = orphan_cp.add_class("com/example/Orphan").unwrap();
    let orphan_super = orphan_cp.add_class("com/example/Missing").unwrap();
    let orphan = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: orphan_cp,
        this_class: orphan_this,
        super_class: orphan_super,
        ..Default::default()
    };
    provider
        .insert_class_bytes(build_class_bytes(&orphan).unwrap())
        .unwrap();

    assert_eq!(provider.len(), 7);
    assert!(!provider.is_empty());

    let resolver = SerialVerResolver::new(provider);

    // Indirectly serializable subclass
    let child_info = resolver.resolve("com.example.Child").unwrap();
    assert_eq!(child_info.source, SerialVersionSource::Computed);
    assert_eq!(
        child_info.serial_version_uid,
        compute_default_serial_version_uid(&child).unwrap()
    );

    // Nested class resolved via `.` fallback AND `$` direct
    let dot_info = resolver.resolve("com.example.Outer.Inner").unwrap();
    let dollar_info = resolver.resolve("com.example.Outer$Inner").unwrap();
    assert_eq!(dot_info.serial_version_uid, dollar_info.serial_version_uid);
    assert_eq!(dot_info.requested_name, "com.example.Outer.Inner");
    assert_eq!(dot_info.class_name, "com.example.Outer$Inner");
    assert!(
        dot_info
            .format_output()
            .starts_with("com.example.Outer.Inner:    ")
    );

    // Array of non-serializable class IS serializable!
    let plain_arr = resolver.resolve("[Lcom.example.Plain;").unwrap();
    assert_eq!(plain_arr.source, SerialVersionSource::Array);

    // Array of nested class via `.` fallback
    let inner_arr_dot = resolver.resolve("[Lcom.example.Outer.Inner;").unwrap();
    let inner_arr_dollar = resolver.resolve("[Lcom.example.Outer$Inner;").unwrap();
    assert_eq!(
        inner_arr_dot.serial_version_uid,
        inner_arr_dollar.serial_version_uid
    );

    // Primitive array & 255/256 dimension limits
    let int_arr = resolver.resolve("[I").unwrap();
    assert_eq!(int_arr.serial_version_uid, 5_600_894_804_908_749_477);
    let dim_255 = format!("{}I", "[".repeat(255));
    assert!(resolver.resolve(&dim_255).is_ok());
    let dim_256 = format!("{}I", "[".repeat(256));
    assert!(matches!(
        resolver.resolve(&dim_256),
        Err(Error::ClassNotFound(_))
    ));
    assert!(matches!(
        resolver.resolve("[V"),
        Err(Error::ClassNotFound(_))
    ));

    // Enum anonymous subclass -> Enum source, 0L
    let enum_sub_info = resolver.resolve("com.example.MyEnum$1").unwrap();
    assert_eq!(enum_sub_info.source, SerialVersionSource::Enum);
    assert_eq!(enum_sub_info.serial_version_uid, 0);

    // Non-serializable class
    assert!(matches!(
        resolver.resolve("com.example.Plain"),
        Err(Error::NotSerializable(name)) if name == "com.example.Plain"
    ));

    // Missing class & malformed names
    for bad in ["com.example.Nope", "com/example/Base", "", ".", "a..b"] {
        assert!(
            matches!(resolver.resolve(bad), Err(Error::ClassNotFound(_))),
            "expected ClassNotFound for {bad:?}"
        );
    }

    // Missing superclass
    assert!(matches!(
        resolver.resolve("com.example.Orphan"),
        Err(Error::MissingSupertype { missing, .. }) if missing == "com.example.Missing"
    ));

    // Invalid raw bytes error
    assert!(matches!(
        serial_version_uid_from_bytes(b"not a classfile"),
        Err(Error::ClassFile(CfError::InvalidMagicNumber(_)))
    ));
}

#[test]
fn field_filtering_method_filtering_and_masking() {
    let mut cf = empty_serializable_class("com/example/Members", ClassAccessFlags::PUBLIC).unwrap();

    // Fields: `private static` and `private transient` must NOT affect SUID;
    // `private` instance field and `public static` field MUST affect SUID;
    // `SYNTHETIC` flag on fields must be masked out.
    let add_field = |cf: &mut ClassFile<'_>, name: &str, flags: FieldAccessFlags| {
        let name_index = cf.constant_pool.add_utf8(name).unwrap();
        let descriptor_index = cf.constant_pool.add_utf8("I").unwrap();
        cf.fields.push(Field {
            access_flags: flags,
            name_index,
            descriptor_index,
            field_type: FieldType::Base(BaseType::Int),
            attributes: Vec::new(),
        });
    };

    add_field(&mut cf, "inst", FieldAccessFlags::PRIVATE);
    add_field(
        &mut cf,
        "pubStat",
        FieldAccessFlags::PUBLIC | FieldAccessFlags::STATIC,
    );
    let baseline = compute_default_serial_version_uid(&cf).unwrap();

    // Adding `private static`, `private transient`, `private <init>`, `private` method,
    // and toggling `SYNTHETIC` / `BRIDGE` / `VARARGS` on existing members must NOT change SUID!
    let mut cf2 = cf.clone();
    add_field(
        &mut cf2,
        "ignoredPrivStatic",
        FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
    );
    add_field(
        &mut cf2,
        "ignoredPrivTransient",
        FieldAccessFlags::PRIVATE | FieldAccessFlags::TRANSIENT,
    );
    add_method(&mut cf2, "<init>", "()V", MethodAccessFlags::PRIVATE).unwrap();
    add_method(&mut cf2, "secret", "()V", MethodAccessFlags::PRIVATE).unwrap();
    cf2.fields.first_mut().unwrap().access_flags |= FieldAccessFlags::SYNTHETIC;
    assert_eq!(compute_default_serial_version_uid(&cf2).unwrap(), baseline);

    // Adding a `public` method MUST change SUID, and adding `BRIDGE | SYNTHETIC | VARARGS` to it
    // must NOT change it further.
    add_method(
        &mut cf,
        "work",
        "([Ljava/lang/String;)V",
        MethodAccessFlags::PUBLIC,
    )
    .unwrap();
    let with_method = compute_default_serial_version_uid(&cf).unwrap();
    assert_ne!(with_method, baseline);

    let mut cf3 = cf.clone();
    cf3.methods.first_mut().unwrap().access_flags |=
        MethodAccessFlags::BRIDGE | MethodAccessFlags::VARARGS | MethodAccessFlags::SYNTHETIC;
    assert_eq!(
        compute_default_serial_version_uid(&cf3).unwrap(),
        with_method
    );
}

#[test]
fn cyclic_hierarchy_and_case_mismatch_are_handled_safely() {
    let mut provider = InMemoryClassProvider::new();

    // Circular superclass: CycleA -> CycleB -> CycleA (malformed bytecode must not hang)
    for (this_name, super_name) in [
        ("com/example/CycleA", "com/example/CycleB"),
        ("com/example/CycleB", "com/example/CycleA"),
    ] {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class(this_name).unwrap();
        let super_class = cp.add_class(super_name).unwrap();
        let cf = ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC,
            constant_pool: cp,
            this_class,
            super_class,
            ..Default::default()
        };
        provider
            .insert_class_bytes(build_class_bytes(&cf).unwrap())
            .unwrap();
    }

    // Wrong-case entry simulating a case-insensitive filesystem returning `Foo.class` for `foo`
    let foo = empty_serializable_class("com/example/Foo", ClassAccessFlags::PUBLIC).unwrap();
    provider.insert("com/example/foo", build_class_bytes(&foo).unwrap());

    let resolver = SerialVerResolver::new(provider);
    assert!(matches!(
        resolver.resolve("com.example.CycleA"),
        Err(Error::NotSerializable(_))
    ));
    assert!(matches!(
        resolver.resolve("com.example.foo"),
        Err(Error::ClassNotFound(_))
    ));
}

#[test]
fn utf16_sorting_orders_supplementary_characters_before_private_use_bmp() {
    // In UTF-16 (Java String.compareTo), U+10000 encodes as surrogate pair [0xD800, 0xDC00]
    // which sorts BEFORE U+E000 ([0xE000]). In raw UTF-8/MUTF-8 bytes, 0xED < 0xEE also puts
    // surrogates before U+E000, while U+D7FF ([0xD7FF]) sorts BEFORE U+10000 ([0xD800, 0xDC00]).
    let build_with_fields = |first: &str, second: &str| {
        let mut cf =
            empty_serializable_class("com/example/UnicodeSort", ClassAccessFlags::PUBLIC).unwrap();
        for name in [first, second] {
            let name_index = cf.constant_pool.add_utf8(name).unwrap();
            let descriptor_index = cf.constant_pool.add_utf8("I").unwrap();
            cf.fields.push(Field {
                access_flags: FieldAccessFlags::PUBLIC,
                name_index,
                descriptor_index,
                field_type: FieldType::Base(BaseType::Int),
                attributes: Vec::new(),
            });
        }
        compute_default_serial_version_uid(&cf).unwrap()
    };

    // Order of fields in the class file must not affect the sorted SHA-1 digest.
    let uid_ab = build_with_fields("\u{10000}", "\u{E000}");
    let uid_ba = build_with_fields("\u{E000}", "\u{10000}");
    assert_eq!(uid_ab, uid_ba);

    let uid_cd = build_with_fields("\u{D7FF}", "\u{10000}");
    let uid_dc = build_with_fields("\u{10000}", "\u{D7FF}");
    assert_eq!(uid_cd, uid_dc);
}

#[test]
fn clinit_parse_long_and_dynamic_fallback() {
    // Static initializer calling `Long.parseLong("-9876543210")`
    let mut cf =
        empty_serializable_class("com/example/ParseUid", ClassAccessFlags::PUBLIC).unwrap();
    let field_name = cf.constant_pool.add_utf8("serialVersionUID").unwrap();
    let field_desc = cf.constant_pool.add_utf8("J").unwrap();
    cf.fields.push(Field {
        access_flags: FieldAccessFlags::PRIVATE
            | FieldAccessFlags::STATIC
            | FieldAccessFlags::FINAL,
        name_index: field_name,
        descriptor_index: field_desc,
        field_type: FieldType::Base(BaseType::Long),
        attributes: Vec::new(),
    });
    let str_idx = cf.constant_pool.add_string("-9876543210").unwrap();
    let long_cls = cf.constant_pool.add_class("java/lang/Long").unwrap();
    let parse_ref = cf
        .constant_pool
        .add_method_ref(long_cls, "parseLong", "(Ljava/lang/String;)J")
        .unwrap();
    let field_ref = cf
        .constant_pool
        .add_field_ref(cf.this_class, "serialVersionUID", "J")
        .unwrap();
    let clinit_name = cf.constant_pool.add_utf8("<clinit>").unwrap();
    let clinit_desc = cf.constant_pool.add_utf8("()V").unwrap();
    let code_attr = cf.constant_pool.add_utf8("Code").unwrap();
    cf.methods.push(Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index: clinit_name,
        descriptor_index: clinit_desc,
        attributes: vec![Attribute::Code {
            name_index: code_attr,
            max_stack: 2,
            max_locals: 0,
            code: vec![
                Instruction::Ldc_w(str_idx),
                Instruction::Invokestatic(parse_ref),
                Instruction::Putstatic(field_ref),
                Instruction::Return,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    });
    assert_eq!(
        explicit_serial_version_uid(&cf).unwrap(),
        Some(-9_876_543_210)
    );

    // Truly dynamic `<clinit>` (`System.currentTimeMillis()`) returns `None` instead of guessing.
    let mut dyn_cf =
        empty_serializable_class("com/example/DynUid", ClassAccessFlags::PUBLIC).unwrap();
    let f_name = dyn_cf.constant_pool.add_utf8("serialVersionUID").unwrap();
    let f_desc = dyn_cf.constant_pool.add_utf8("J").unwrap();
    dyn_cf.fields.push(Field {
        access_flags: FieldAccessFlags::PRIVATE
            | FieldAccessFlags::STATIC
            | FieldAccessFlags::FINAL,
        name_index: f_name,
        descriptor_index: f_desc,
        field_type: FieldType::Base(BaseType::Long),
        attributes: Vec::new(),
    });
    let sys_cls = dyn_cf.constant_pool.add_class("java/lang/System").unwrap();
    let time_ref = dyn_cf
        .constant_pool
        .add_method_ref(sys_cls, "currentTimeMillis", "()J")
        .unwrap();
    let dyn_field_ref = dyn_cf
        .constant_pool
        .add_field_ref(dyn_cf.this_class, "serialVersionUID", "J")
        .unwrap();
    let dyn_clinit_name = dyn_cf.constant_pool.add_utf8("<clinit>").unwrap();
    let dyn_clinit_desc = dyn_cf.constant_pool.add_utf8("()V").unwrap();
    let dyn_code_attr = dyn_cf.constant_pool.add_utf8("Code").unwrap();
    dyn_cf.methods.push(Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index: dyn_clinit_name,
        descriptor_index: dyn_clinit_desc,
        attributes: vec![Attribute::Code {
            name_index: dyn_code_attr,
            max_stack: 2,
            max_locals: 0,
            code: vec![
                Instruction::Invokestatic(time_ref),
                Instruction::Putstatic(dyn_field_ref),
                Instruction::Return,
            ],
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    });
    assert_eq!(explicit_serial_version_uid(&dyn_cf).unwrap(), None);
}

fn make_clinit_suid_class(
    class_name: &str,
    field_desc: &str,
    field_type: FieldType,
) -> Result<(ClassFile<'static>, u16), CfError> {
    let mut cf = empty_serializable_class(class_name, ClassAccessFlags::PUBLIC)?;
    let field_name = cf.constant_pool.add_utf8("serialVersionUID")?;
    let desc_idx = cf.constant_pool.add_utf8(field_desc)?;
    cf.fields.push(Field {
        access_flags: FieldAccessFlags::PRIVATE
            | FieldAccessFlags::STATIC
            | FieldAccessFlags::FINAL,
        name_index: field_name,
        descriptor_index: desc_idx,
        field_type,
        attributes: Vec::new(),
    });
    let field_ref =
        cf.constant_pool
            .add_field_ref(cf.this_class, "serialVersionUID", field_desc)?;
    Ok((cf, field_ref))
}

fn attach_static_method(
    cf: &mut ClassFile<'_>,
    name: &str,
    descriptor: &str,
    code: Vec<Instruction>,
) -> Result<(), CfError> {
    let name_index = cf.constant_pool.add_utf8(name)?;
    let descriptor_index = cf.constant_pool.add_utf8(descriptor)?;
    let code_attr = cf.constant_pool.add_utf8("Code")?;
    cf.methods.push(Method {
        access_flags: MethodAccessFlags::PRIVATE | MethodAccessFlags::STATIC,
        name_index,
        descriptor_index,
        attributes: vec![Attribute::Code {
            name_index: code_attr,
            max_stack: 16,
            max_locals: 16,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        }],
    });
    Ok(())
}

#[test]
fn resolver_provider_adapters_constructors_and_edge_cases() {
    let base = empty_serializable_class("com/example/Base", ClassAccessFlags::PUBLIC).unwrap();
    let base_bytes = build_class_bytes(&base).unwrap();

    let mut plain_cp = ConstantPool::default();
    let plain_this = plain_cp.add_class("com/example/IfaceOrphan").unwrap();
    let plain_super = plain_cp.add_class("java/lang/Object").unwrap();
    let missing_i1 = plain_cp.add_class("com/example/MissingIface1").unwrap();
    let missing_i2 = plain_cp.add_class("com/example/MissingIface2").unwrap();
    let iface_orphan = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: plain_cp,
        this_class: plain_this,
        super_class: plain_super,
        interfaces: vec![missing_i1, missing_i2],
        ..Default::default()
    };
    let iface_orphan_bytes = build_class_bytes(&iface_orphan).unwrap();

    // `from_class_bytes` with both dot and internal names
    let provider = InMemoryClassProvider::from_class_bytes(&[
        ("com.example.Base", &base_bytes),
        ("com/example/IfaceOrphan", &iface_orphan_bytes),
    ]);
    assert_eq!(provider.len(), 2);

    // `ClassProvider` impl for `&P` and `SerialVerResolver::provider` + `format_declaration`
    let ref_resolver = SerialVerResolver::new(&provider);
    assert_eq!(ref_resolver.provider().len(), 2);
    let info = ref_resolver.resolve("com.example.Base").unwrap();
    assert_eq!(
        info.format_declaration(),
        format_declaration(info.serial_version_uid)
    );

    // `ClassProvider` impl for `Box<P>`
    let boxed: Box<dyn ClassProvider> = Box::new(provider);
    let box_resolver = SerialVerResolver::new(boxed);
    assert_eq!(
        box_resolver
            .resolve("com.example.Base")
            .unwrap()
            .serial_version_uid,
        info.serial_version_uid
    );

    // `from_raw_classes` success and error paths
    let raw_provider =
        InMemoryClassProvider::from_raw_classes(&[&base_bytes, &iface_orphan_bytes]).unwrap();
    assert_eq!(raw_provider.len(), 2);
    assert!(InMemoryClassProvider::from_raw_classes(&[b"not-a-class"]).is_err());

    let raw_resolver = SerialVerResolver::new(raw_provider);

    // Invalid reference array element binary names -> ClassNotFound
    for bad_arr in ["[Lbad/slash;", "[L;", "[La..b;", "[L.Lead;", "[LTrail.;"] {
        assert!(
            matches!(raw_resolver.resolve(bad_arr), Err(Error::ClassNotFound(_))),
            "expected ClassNotFound for {bad_arr}"
        );
    }

    // Missing superinterface during BFS sets `first_missing` on first missing ancestor
    assert!(matches!(
        raw_resolver.resolve("com.example.IfaceOrphan"),
        Err(Error::MissingSupertype { missing, .. }) if missing == "com.example.MissingIface1"
    ));
}

#[test]
fn suid_edge_cases_inner_class_alias_enum_record_constant_value_and_clinit_descriptor() {
    // 1. `effective_class_modifiers` matching by class name when `class_info_index != this_class`
    let mut cf = empty_serializable_class(
        "pkg/Outer$Alias",
        ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
    )
    .unwrap();
    let alias_utf8 = cf.constant_pool.add_utf8("pkg/Outer$Alias").unwrap();
    let alias_class = cf.constant_pool.add(Constant::Class(alias_utf8)).unwrap();
    assert_ne!(alias_class, cf.this_class);
    let outer_class = cf.constant_pool.add_class("pkg/Outer").unwrap();
    let inner_name = cf.constant_pool.add_utf8("Alias").unwrap();
    let attr_name = cf.constant_pool.add_utf8("InnerClasses").unwrap();
    cf.attributes.push(Attribute::InnerClasses {
        name_index: attr_name,
        classes: vec![InnerClass {
            class_info_index: alias_class,
            outer_class_info_index: outer_class,
            name_index: inner_name,
            access_flags: NestedClassAccessFlags::PRIVATE | NestedClassAccessFlags::STATIC,
        }],
    });
    assert_eq!(
        effective_class_modifiers(&cf),
        (NestedClassAccessFlags::PRIVATE | NestedClassAccessFlags::STATIC).bits()
    );

    // 2. `is_enum_class` for `java/lang/Enum` itself (without ACC_ENUM) and subclass of Enum
    let mut enum_base_cp = ConstantPool::default();
    let enum_this = enum_base_cp.add_class("java/lang/Enum").unwrap();
    let obj_super = enum_base_cp.add_class("java/lang/Object").unwrap();
    let enum_base = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::ABSTRACT,
        constant_pool: enum_base_cp,
        this_class: enum_this,
        super_class: obj_super,
        ..Default::default()
    };
    assert!(is_enum_class(&enum_base));

    // 3. `is_record_class` when `super_class == 0` (e.g. `java/lang/Object`)
    let mut obj_pool = ConstantPool::default();
    let obj_this = obj_pool.add_class("java/lang/Object").unwrap();
    let obj_class = ClassFile {
        version: JAVA_21,
        access_flags: ClassAccessFlags::PUBLIC,
        constant_pool: obj_pool,
        this_class: obj_this,
        super_class: 0,
        ..Default::default()
    };
    assert!(!is_record_class(&obj_class));

    // 4. `explicit_serial_version_uid`: non-ConstantValue attribute + mismatched ConstantValue type
    let mut mismatch_cf =
        empty_serializable_class("com/example/Mismatch", ClassAccessFlags::PUBLIC).unwrap();
    let f_name = mismatch_cf
        .constant_pool
        .add_utf8("serialVersionUID")
        .unwrap();
    let f_desc = mismatch_cf.constant_pool.add_utf8("J").unwrap();
    let syn_attr = mismatch_cf.constant_pool.add_utf8("Synthetic").unwrap();
    let cv_attr = mismatch_cf.constant_pool.add_utf8("ConstantValue").unwrap();
    let int_val = mismatch_cf.constant_pool.add_integer(42).unwrap();
    mismatch_cf.fields.push(Field {
        access_flags: FieldAccessFlags::PRIVATE
            | FieldAccessFlags::STATIC
            | FieldAccessFlags::FINAL,
        name_index: f_name,
        descriptor_index: f_desc,
        field_type: FieldType::Base(BaseType::Long),
        attributes: vec![
            Attribute::Synthetic {
                name_index: syn_attr,
            },
            Attribute::ConstantValue {
                name_index: cv_attr,
                constant_value_index: int_val,
            },
        ],
    });
    assert_eq!(explicit_serial_version_uid(&mismatch_cf).unwrap(), None);

    // 5. `<clinit>` with non-`()V` descriptor is ignored in default SUID computation
    let plain =
        empty_serializable_class("com/example/WeirdClinit", ClassAccessFlags::PUBLIC).unwrap();
    let mut with_weird = plain.clone();
    add_method(
        &mut with_weird,
        "<clinit>",
        "(I)V",
        MethodAccessFlags::STATIC,
    )
    .unwrap();
    assert_eq!(
        compute_default_serial_version_uid(&with_weird).unwrap(),
        compute_default_serial_version_uid(&plain).unwrap()
    );
}

#[test]
fn clinit_int_constants_arithmetic_shifts_and_conversions() {
    let (mut cf, field_ref) =
        make_clinit_suid_class("com/example/IntOps", "J", FieldType::Base(BaseType::Long)).unwrap();
    let int_2000 = cf.constant_pool.add_integer(2000).unwrap();
    let int_2000_u8 = u8::try_from(int_2000).unwrap();
    let code = vec![
        Instruction::Nop,
        Instruction::Iconst_m1,
        Instruction::Iconst_0,
        Instruction::Iadd,
        Instruction::Iconst_1,
        Instruction::Iadd,
        Instruction::Iconst_2,
        Instruction::Iadd,
        Instruction::Iconst_3,
        Instruction::Iadd,
        Instruction::Iconst_4,
        Instruction::Iadd,
        Instruction::Iconst_5,
        Instruction::Iadd, // 14
        Instruction::Bipush(10),
        Instruction::Sipush(1000),
        Instruction::Iadd, // 1010
        Instruction::Iadd, // 1024
        Instruction::Ldc(int_2000_u8),
        Instruction::Isub, // -976
        Instruction::Ineg, // 976
        Instruction::Iconst_3,
        Instruction::Imul, // 2928
        Instruction::Iconst_5,
        Instruction::Idiv, // 585
        Instruction::Bipush(100),
        Instruction::Irem, // 85
        Instruction::Bipush(0x3F),
        Instruction::Iand, // 21
        Instruction::Bipush(0x40),
        Instruction::Ior, // 85
        Instruction::Bipush(0x0F),
        Instruction::Ixor, // 90
        Instruction::Iconst_2,
        Instruction::Ishl, // 360
        Instruction::Iconst_1,
        Instruction::Ishr, // 180
        Instruction::Ineg, // -180
        Instruction::Iconst_4,
        Instruction::Iushr, // 268_435_444
        Instruction::I2b,   // -12
        Instruction::I2l,
        Instruction::Putstatic(field_ref),
        Instruction::Return,
    ];
    attach_static_method(&mut cf, "<clinit>", "()V", code).unwrap();
    assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(-12));

    // Verify `I2s` and `I2c` conversions explicitly
    let (mut cf_s, f_s) =
        make_clinit_suid_class("com/example/I2s", "J", FieldType::Base(BaseType::Long)).unwrap();
    let big_int = cf_s.constant_pool.add_integer(0x0001_FFFE).unwrap();
    attach_static_method(
        &mut cf_s,
        "<clinit>",
        "()V",
        vec![
            Instruction::Ldc_w(big_int),
            Instruction::I2s,
            Instruction::I2l,
            Instruction::Putstatic(f_s),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_s).unwrap(), Some(-2));

    let (mut cf_c, f_c) =
        make_clinit_suid_class("com/example/I2c", "J", FieldType::Base(BaseType::Long)).unwrap();
    attach_static_method(
        &mut cf_c,
        "<clinit>",
        "()V",
        vec![
            Instruction::Iconst_m1,
            Instruction::I2c,
            Instruction::I2l,
            Instruction::Putstatic(f_c),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_c).unwrap(), Some(65_535));
}

#[test]
fn clinit_long_constants_arithmetic_shifts_and_conversions() {
    let (mut cf, field_ref) =
        make_clinit_suid_class("com/example/LongOps", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let c100 = cf.constant_pool.add_long(100).unwrap();
    let c21 = cf.constant_pool.add_long(21).unwrap();
    let c3 = cf.constant_pool.add_long(3).unwrap();
    let c7 = cf.constant_pool.add_long(7).unwrap();
    let c10 = cf.constant_pool.add_long(10).unwrap();
    let cff = cf.constant_pool.add_long(0xFF).unwrap();
    let c100h = cf.constant_pool.add_long(0x100).unwrap();
    let c0f = cf.constant_pool.add_long(0x0F).unwrap();
    let code = vec![
        Instruction::Lconst_0,
        Instruction::Lconst_1,
        Instruction::Ladd, // 1
        Instruction::Ldc2_w(c100),
        Instruction::Ladd, // 101
        Instruction::Ldc2_w(c21),
        Instruction::Lsub, // 80
        Instruction::Ldc2_w(c3),
        Instruction::Lmul, // 240
        Instruction::Ldc2_w(c7),
        Instruction::Ldiv, // 34
        Instruction::Ldc2_w(c10),
        Instruction::Lrem, // 4
        Instruction::Lneg, // -4
        Instruction::Ldc2_w(cff),
        Instruction::Land, // 252
        Instruction::Ldc2_w(c100h),
        Instruction::Lor, // 508
        Instruction::Ldc2_w(c0f),
        Instruction::Lxor, // 499
        Instruction::Iconst_2,
        Instruction::Lshl, // 1996
        Instruction::Iconst_1,
        Instruction::Lshr, // 998
        Instruction::Lneg, // -998
        Instruction::Iconst_4,
        Instruction::Lushr, // 1_152_921_504_606_846_913
        Instruction::Putstatic(field_ref),
        Instruction::Return,
    ];
    attach_static_method(&mut cf, "<clinit>", "()V", code).unwrap();
    assert_eq!(
        explicit_serial_version_uid(&cf).unwrap(),
        Some(1_152_921_504_606_846_913)
    );

    // Verify `L2i` truncation
    let (mut cf_l2i, f_l2i) =
        make_clinit_suid_class("com/example/L2i", "J", FieldType::Base(BaseType::Long)).unwrap();
    let big_long = cf_l2i
        .constant_pool
        .add_long(0x0000_0001_0000_002A)
        .unwrap();
    attach_static_method(
        &mut cf_l2i,
        "<clinit>",
        "()V",
        vec![
            Instruction::Ldc2_w(big_long),
            Instruction::L2i,
            Instruction::I2l,
            Instruction::Putstatic(f_l2i),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_l2i).unwrap(), Some(42));
}

#[test]
fn clinit_locals_and_stack_manipulation() {
    // Int locals (0..3, byte index, wide index, plus overwrite)
    let (mut cf_i, f_i) =
        make_clinit_suid_class("com/example/LocalsI", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    attach_static_method(
        &mut cf_i,
        "<clinit>",
        "()V",
        vec![
            Instruction::Iconst_1,
            Instruction::Istore_0,
            Instruction::Iconst_2,
            Instruction::Istore_1,
            Instruction::Iconst_3,
            Instruction::Istore_2,
            Instruction::Iconst_4,
            Instruction::Istore_3,
            Instruction::Iconst_5,
            Instruction::Istore(4),
            Instruction::Bipush(10),
            Instruction::Istore_w(8),
            // Overwrite existing local slot 0
            Instruction::Bipush(20),
            Instruction::Istore_0,
            Instruction::Iload_0,
            Instruction::Iload_1,
            Instruction::Iadd,
            Instruction::Iload_2,
            Instruction::Iadd,
            Instruction::Iload_3,
            Instruction::Iadd,
            Instruction::Iload(4),
            Instruction::Iadd,
            Instruction::Iload_w(8),
            Instruction::Iadd,
            Instruction::I2l,
            Instruction::Putstatic(f_i),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_i).unwrap(), Some(44));

    // Long & reference locals
    let (mut cf_la, f_la) =
        make_clinit_suid_class("com/example/LocalsLA", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let str_idx = cf_la.constant_pool.add_string("100").unwrap();
    let long_cls = cf_la.constant_pool.add_class("java/lang/Long").unwrap();
    let parse_ref = cf_la
        .constant_pool
        .add_method_ref(long_cls, "parseLong", "(Ljava/lang/String;)J")
        .unwrap();
    attach_static_method(
        &mut cf_la,
        "<clinit>",
        "()V",
        vec![
            Instruction::Ldc_w(str_idx),
            Instruction::Astore_0,
            Instruction::Aload_0,
            Instruction::Astore_1,
            Instruction::Aload_1,
            Instruction::Astore_2,
            Instruction::Aload_2,
            Instruction::Astore_3,
            Instruction::Aload_3,
            Instruction::Astore(4),
            Instruction::Aload(4),
            Instruction::Astore_w(8),
            Instruction::Aload_w(8),
            Instruction::Invokestatic(parse_ref), // 100L
            Instruction::Lstore_0,
            Instruction::Lload_0,
            Instruction::Lstore_1,
            Instruction::Lload_1,
            Instruction::Lstore_2,
            Instruction::Lload_2,
            Instruction::Lstore_3,
            Instruction::Lload_3,
            Instruction::Lstore(5),
            Instruction::Lload(5),
            Instruction::Lstore_w(9),
            Instruction::Lload_w(9),
            Instruction::Putstatic(f_la),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_la).unwrap(), Some(100));
}

#[test]
fn clinit_stack_manipulation_ops() {
    // Stack manipulation: Pop, Pop2 (long & 2 ints), Dup, Dup2 (long & 2 ints), Swap
    let (mut cf_st, f_st) =
        make_clinit_suid_class("com/example/StackOps", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let c7 = cf_st.constant_pool.add_long(7).unwrap();
    let c99 = cf_st.constant_pool.add_long(99).unwrap();
    attach_static_method(
        &mut cf_st,
        "<clinit>",
        "()V",
        vec![
            // Dup on empty stack (no-op) and Swap on 1-element stack (no-op)
            Instruction::Dup,
            Instruction::Iconst_3,
            Instruction::Swap,
            // Pop2 on two ints leaves 3 on stack
            Instruction::Iconst_4,
            Instruction::Iconst_5,
            Instruction::Pop2,
            // Pop leaves 3 on stack
            Instruction::Iconst_2,
            Instruction::Pop,
            // Dup: 3 + 3 = 6
            Instruction::Dup,
            Instruction::Iadd,
            // Swap: (2 - 6) = -4 -> push 2, swap with 6 => stack [2, 6], Isub => 2 - 6 = -4
            Instruction::Iconst_2,
            Instruction::Swap,
            Instruction::Isub,
            // Dup2 on two ints: push 5 -> stack [-4, 5], Dup2 -> [-4, 5, -4, 5], sum = 2
            Instruction::Iconst_5,
            Instruction::Dup2,
            Instruction::Iadd,
            Instruction::Iadd,
            Instruction::Iadd,
            Instruction::I2l, // 2L
            // Dup2 on long: push 7L, Dup2 -> [2L, 7L, 7L], add -> 14L, add -> 16L
            Instruction::Ldc2_w(c7),
            Instruction::Dup2,
            Instruction::Ladd,
            Instruction::Ladd,
            // Pop2 on long: push 99L, Pop2 -> leaves 16L
            Instruction::Ldc2_w(c99),
            Instruction::Pop2,
            Instruction::Putstatic(f_st),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_st).unwrap(), Some(16));

    // Reading an uninitialized local yields Unknown -> None
    let (mut cf_uninit, f_uninit) = make_clinit_suid_class(
        "com/example/UninitLocal",
        "J",
        FieldType::Base(BaseType::Long),
    )
    .unwrap();
    attach_static_method(
        &mut cf_uninit,
        "<clinit>",
        "()V",
        vec![
            Instruction::Iload(20),
            Instruction::I2l,
            Instruction::Putstatic(f_uninit),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_uninit).unwrap(), None);
}

#[test]
fn clinit_descriptor_widening_via_clinit() {
    // Widening for I, S, B, C descriptors via `<clinit>`
    for (desc, ty, init_val, expected) in [
        ("I", FieldType::Base(BaseType::Int), -1234, -1234i64),
        ("S", FieldType::Base(BaseType::Short), 0x0001_FFFE, -2i64),
        ("B", FieldType::Base(BaseType::Byte), 0x01FF, -1i64),
        ("C", FieldType::Base(BaseType::Char), -1, 65_535i64),
    ] {
        let (mut cf, field_ref) =
            make_clinit_suid_class("com/example/WidenClinit", desc, ty).unwrap();
        let c = cf.constant_pool.add_integer(init_val).unwrap();
        attach_static_method(
            &mut cf,
            "<clinit>",
            "()V",
            vec![
                Instruction::Ldc_w(c),
                Instruction::Putstatic(field_ref),
                Instruction::Return,
            ],
        )
        .unwrap();
        assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(expected));
    }
}

#[test]
fn clinit_primitive_boxing_and_unboxing() {
    // Boxing & unboxing via Integer/Short/Byte/Character valueOf + *Value / longValue
    for (owner, box_desc, unbox_name, unbox_desc, field_desc, field_ty, input, expected) in [
        (
            "java/lang/Integer",
            "(I)Ljava/lang/Integer;",
            "intValue",
            "()I",
            "I",
            FieldType::Base(BaseType::Int),
            11,
            11i64,
        ),
        (
            "java/lang/Short",
            "(S)Ljava/lang/Short;",
            "shortValue",
            "()S",
            "S",
            FieldType::Base(BaseType::Short),
            22,
            22i64,
        ),
        (
            "java/lang/Byte",
            "(B)Ljava/lang/Byte;",
            "byteValue",
            "()B",
            "B",
            FieldType::Base(BaseType::Byte),
            33,
            33i64,
        ),
        (
            "java/lang/Character",
            "(C)Ljava/lang/Character;",
            "charValue",
            "()C",
            "C",
            FieldType::Base(BaseType::Char),
            65,
            65i64,
        ),
        (
            "java/lang/Integer",
            "(I)Ljava/lang/Integer;",
            "longValue",
            "()J",
            "J",
            FieldType::Base(BaseType::Long),
            44,
            44i64,
        ),
        (
            "java/lang/Short",
            "(S)Ljava/lang/Short;",
            "longValue",
            "()J",
            "J",
            FieldType::Base(BaseType::Long),
            55,
            55i64,
        ),
        (
            "java/lang/Byte",
            "(B)Ljava/lang/Byte;",
            "longValue",
            "()J",
            "J",
            FieldType::Base(BaseType::Long),
            66,
            66i64,
        ),
    ] {
        let (mut cf, field_ref) =
            make_clinit_suid_class("com/example/Boxed", field_desc, field_ty).unwrap();
        let cls = cf.constant_pool.add_class(owner).unwrap();
        let box_ref = cf
            .constant_pool
            .add_method_ref(cls, "valueOf", box_desc)
            .unwrap();
        let unbox_ref = cf
            .constant_pool
            .add_method_ref(cls, unbox_name, unbox_desc)
            .unwrap();
        attach_static_method(
            &mut cf,
            "<clinit>",
            "()V",
            vec![
                Instruction::Bipush(input),
                Instruction::Invokestatic(box_ref),
                Instruction::Invokevirtual(unbox_ref),
                Instruction::Putstatic(field_ref),
                Instruction::Return,
            ],
        )
        .unwrap();
        assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(expected));
    }
}

#[test]
fn clinit_long_string_parsing_and_unsupported_invokevirtual() {
    // `Long.valueOf(String)` + `Long.longValue()`
    let (mut cf_ls, f_ls) =
        make_clinit_suid_class("com/example/LongStr", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let s_idx = cf_ls.constant_pool.add_string("456").unwrap();
    let long_cls = cf_ls.constant_pool.add_class("java/lang/Long").unwrap();
    let val_of = cf_ls
        .constant_pool
        .add_method_ref(long_cls, "valueOf", "(Ljava/lang/String;)Ljava/lang/Long;")
        .unwrap();
    let long_val = cf_ls
        .constant_pool
        .add_method_ref(long_cls, "longValue", "()J")
        .unwrap();
    attach_static_method(
        &mut cf_ls,
        "<clinit>",
        "()V",
        vec![
            Instruction::Ldc_w(s_idx),
            Instruction::Invokestatic(val_of),
            Instruction::Invokevirtual(long_val),
            Instruction::Putstatic(f_ls),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_ls).unwrap(), Some(456));

    // `Long.parseLong` given an invalid string or a non-String value on stack (`as_str` -> None)
    for push_int in [false, true] {
        let (mut cf_bad_str, f_bad_str) =
            make_clinit_suid_class("com/example/BadStr", "J", FieldType::Base(BaseType::Long))
                .unwrap();
        let bad_s = cf_bad_str.constant_pool.add_string("not-a-number").unwrap();
        let long_cls2 = cf_bad_str
            .constant_pool
            .add_class("java/lang/Long")
            .unwrap();
        let parse_ref = cf_bad_str
            .constant_pool
            .add_method_ref(long_cls2, "parseLong", "(Ljava/lang/String;)J")
            .unwrap();
        let arg_op = if push_int {
            Instruction::Iconst_1
        } else {
            Instruction::Ldc_w(bad_s)
        };
        attach_static_method(
            &mut cf_bad_str,
            "<clinit>",
            "()V",
            vec![
                arg_op,
                Instruction::Invokestatic(parse_ref),
                Instruction::Putstatic(f_bad_str),
                Instruction::Return,
            ],
        )
        .unwrap();
        assert_eq!(explicit_serial_version_uid(&cf_bad_str).unwrap(), None);
    }

    // Unsupported `Invokevirtual` returns `None`
    let (mut cf_bad_virt, f_bad_virt) =
        make_clinit_suid_class("com/example/BadVirt", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let obj_cls = cf_bad_virt
        .constant_pool
        .add_class("java/lang/Object")
        .unwrap();
    let hash_ref = cf_bad_virt
        .constant_pool
        .add_method_ref(obj_cls, "hashCode", "()I")
        .unwrap();
    attach_static_method(
        &mut cf_bad_virt,
        "<clinit>",
        "()V",
        vec![
            Instruction::Iconst_1,
            Instruction::Invokevirtual(hash_ref),
            Instruction::I2l,
            Instruction::Putstatic(f_bad_virt),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_bad_virt).unwrap(), None);
}

#[test]
fn clinit_helper_methods_return_types_and_failures() {
    // Helper returning `int` (`Ireturn`) and helper returning `String` (`Areturn`)
    let (mut cf, field_ref) =
        make_clinit_suid_class("com/example/Helpers", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let str_idx = cf.constant_pool.add_string("700").unwrap();
    let long_cls = cf.constant_pool.add_class("java/lang/Long").unwrap();
    let parse_ref = cf
        .constant_pool
        .add_method_ref(long_cls, "parseLong", "(Ljava/lang/String;)J")
        .unwrap();
    attach_static_method(
        &mut cf,
        "getInt",
        "()I",
        vec![Instruction::Bipush(77), Instruction::Ireturn],
    )
    .unwrap();
    attach_static_method(
        &mut cf,
        "getStr",
        "()Ljava/lang/String;",
        vec![Instruction::Ldc_w(str_idx), Instruction::Areturn],
    )
    .unwrap();
    let get_int_ref = cf
        .constant_pool
        .add_method_ref(cf.this_class, "getInt", "()I")
        .unwrap();
    let get_str_ref = cf
        .constant_pool
        .add_method_ref(cf.this_class, "getStr", "()Ljava/lang/String;")
        .unwrap();
    attach_static_method(
        &mut cf,
        "<clinit>",
        "()V",
        vec![
            Instruction::Invokestatic(get_int_ref),
            Instruction::I2l,
            Instruction::Invokestatic(get_str_ref),
            Instruction::Invokestatic(parse_ref),
            Instruction::Ladd,
            Instruction::Putstatic(field_ref),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf).unwrap(), Some(777));

    // Helper failing cases: `Return`, unsupported opcode, fall-off end, no `Code` attr
    for (helper_name, helper_code) in [
        ("retVoid", Some(vec![Instruction::Return])),
        (
            "badOp",
            Some(vec![Instruction::Aconst_null, Instruction::Lreturn]),
        ),
        ("fallOff", Some(vec![Instruction::Nop])),
        ("noCode", None),
    ] {
        let (mut cf_h, f_h) = make_clinit_suid_class(
            "com/example/BadHelper",
            "J",
            FieldType::Base(BaseType::Long),
        )
        .unwrap();
        if let Some(code) = helper_code {
            attach_static_method(&mut cf_h, helper_name, "()J", code).unwrap();
        } else {
            let n = cf_h.constant_pool.add_utf8(helper_name).unwrap();
            let d = cf_h.constant_pool.add_utf8("()J").unwrap();
            let syn = cf_h.constant_pool.add_utf8("Synthetic").unwrap();
            cf_h.methods.push(Method {
                access_flags: MethodAccessFlags::PRIVATE | MethodAccessFlags::STATIC,
                name_index: n,
                descriptor_index: d,
                attributes: vec![Attribute::Synthetic { name_index: syn }],
            });
        }
        let h_ref = cf_h
            .constant_pool
            .add_method_ref(cf_h.this_class, helper_name, "()J")
            .unwrap();
        attach_static_method(
            &mut cf_h,
            "<clinit>",
            "()V",
            vec![
                Instruction::Invokestatic(h_ref),
                Instruction::Putstatic(f_h),
                Instruction::Return,
            ],
        )
        .unwrap();
        assert_eq!(explicit_serial_version_uid(&cf_h).unwrap(), None);
    }
}

#[test]
fn clinit_helper_depth_limit_and_missing_code_attribute() {
    // Exceeding MAX_HELPER_DEPTH (4): h0 -> h1 -> h2 -> h3 -> h4
    let (mut cf_deep, f_deep) = make_clinit_suid_class(
        "com/example/DeepHelper",
        "J",
        FieldType::Base(BaseType::Long),
    )
    .unwrap();
    let h0 = cf_deep
        .constant_pool
        .add_method_ref(cf_deep.this_class, "h0", "()J")
        .unwrap();
    let h1 = cf_deep
        .constant_pool
        .add_method_ref(cf_deep.this_class, "h1", "()J")
        .unwrap();
    let h2 = cf_deep
        .constant_pool
        .add_method_ref(cf_deep.this_class, "h2", "()J")
        .unwrap();
    let h3 = cf_deep
        .constant_pool
        .add_method_ref(cf_deep.this_class, "h3", "()J")
        .unwrap();
    let h4 = cf_deep
        .constant_pool
        .add_method_ref(cf_deep.this_class, "h4", "()J")
        .unwrap();
    attach_static_method(
        &mut cf_deep,
        "h4",
        "()J",
        vec![Instruction::Lconst_1, Instruction::Lreturn],
    )
    .unwrap();
    attach_static_method(
        &mut cf_deep,
        "h3",
        "()J",
        vec![Instruction::Invokestatic(h4), Instruction::Lreturn],
    )
    .unwrap();
    attach_static_method(
        &mut cf_deep,
        "h2",
        "()J",
        vec![Instruction::Invokestatic(h3), Instruction::Lreturn],
    )
    .unwrap();
    attach_static_method(
        &mut cf_deep,
        "h1",
        "()J",
        vec![Instruction::Invokestatic(h2), Instruction::Lreturn],
    )
    .unwrap();
    attach_static_method(
        &mut cf_deep,
        "h0",
        "()J",
        vec![Instruction::Invokestatic(h1), Instruction::Lreturn],
    )
    .unwrap();
    attach_static_method(
        &mut cf_deep,
        "<clinit>",
        "()V",
        vec![
            Instruction::Invokestatic(h0),
            Instruction::Putstatic(f_deep),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_deep).unwrap(), None);

    // `<clinit>` without `Code` attribute (only Synthetic) -> None
    let (mut cf_nocode, _) =
        make_clinit_suid_class("com/example/NoCode", "J", FieldType::Base(BaseType::Long)).unwrap();
    let cl_name = cf_nocode.constant_pool.add_utf8("<clinit>").unwrap();
    let cl_desc = cf_nocode.constant_pool.add_utf8("()V").unwrap();
    let syn_name = cf_nocode.constant_pool.add_utf8("Synthetic").unwrap();
    cf_nocode.methods.push(Method {
        access_flags: MethodAccessFlags::STATIC,
        name_index: cl_name,
        descriptor_index: cl_desc,
        attributes: vec![Attribute::Synthetic {
            name_index: syn_name,
        }],
    });
    assert_eq!(explicit_serial_version_uid(&cf_nocode).unwrap(), None);
}

#[test]
fn clinit_putstatic_falloff_and_malformed_field_refs() {
    // Fall-off end without `Return`, plus Putstatic on non-target & malformed FieldRefs
    let (mut cf_put, field_ref) =
        make_clinit_suid_class("com/example/PutEdge", "J", FieldType::Base(BaseType::Long))
            .unwrap();
    let utf8_idx = cf_put.constant_pool.add_utf8("dummy").unwrap();
    let int_idx = cf_put.constant_pool.add_integer(1).unwrap();
    let other_cls = cf_put.constant_pool.add_class("com/example/Other").unwrap();
    let other_cls_ref = cf_put
        .constant_pool
        .add_field_ref(other_cls, "serialVersionUID", "J")
        .unwrap();
    let other_fld_ref = cf_put
        .constant_pool
        .add_field_ref(cf_put.this_class, "other", "J")
        .unwrap();
    let valid_nat = cf_put
        .constant_pool
        .add_name_and_type("serialVersionUID", "J")
        .unwrap();
    let bad_cls_fref = cf_put
        .constant_pool
        .add(Constant::FieldRef {
            class_index: utf8_idx,
            name_and_type_index: valid_nat,
        })
        .unwrap();
    let bad_nat_fref = cf_put
        .constant_pool
        .add(Constant::FieldRef {
            class_index: cf_put.this_class,
            name_and_type_index: utf8_idx,
        })
        .unwrap();
    let bad_name_nat = cf_put
        .constant_pool
        .add(Constant::NameAndType {
            name_index: int_idx,
            descriptor_index: utf8_idx,
        })
        .unwrap();
    let bad_name_fref = cf_put
        .constant_pool
        .add(Constant::FieldRef {
            class_index: cf_put.this_class,
            name_and_type_index: bad_name_nat,
        })
        .unwrap();
    let bad_desc_nat = cf_put
        .constant_pool
        .add(Constant::NameAndType {
            name_index: utf8_idx,
            descriptor_index: int_idx,
        })
        .unwrap();
    let bad_desc_fref = cf_put
        .constant_pool
        .add(Constant::FieldRef {
            class_index: cf_put.this_class,
            name_and_type_index: bad_desc_nat,
        })
        .unwrap();
    let c55 = cf_put.constant_pool.add_long(55).unwrap();
    attach_static_method(
        &mut cf_put,
        "<clinit>",
        "()V",
        vec![
            Instruction::Lconst_1,
            Instruction::Putstatic(utf8_idx), // not FieldRef
            Instruction::Lconst_1,
            Instruction::Putstatic(bad_cls_fref), // bad class_index
            Instruction::Lconst_1,
            Instruction::Putstatic(other_cls_ref), // wrong owner class
            Instruction::Lconst_1,
            Instruction::Putstatic(bad_nat_fref), // bad nat_index
            Instruction::Lconst_1,
            Instruction::Putstatic(bad_name_fref), // bad name_index
            Instruction::Lconst_1,
            Instruction::Putstatic(bad_desc_fref), // bad desc_index
            Instruction::Lconst_1,
            Instruction::Putstatic(other_fld_ref), // wrong field name
            Instruction::Ldc2_w(c55),
            Instruction::Putstatic(field_ref),
            // Deliberately no `Return` so loop falls off end and returns `assigned`
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_put).unwrap(), Some(55));
}

#[test]
fn clinit_malformed_method_refs() {
    // 1. Malformed MethodRefs for both `Invokestatic` and `Invokevirtual`
    for use_virtual in [false, true] {
        for case in 0..5u8 {
            let (mut cf_m, f_m) = make_clinit_suid_class(
                "com/example/BadMethodRef",
                "J",
                FieldType::Base(BaseType::Long),
            )
            .unwrap();
            let u = cf_m.constant_pool.add_utf8("x").unwrap();
            let i = cf_m.constant_pool.add_integer(1).unwrap();
            let valid_nat = cf_m.constant_pool.add_name_and_type("x", "()J").unwrap();
            let bad_name_nat = cf_m
                .constant_pool
                .add(Constant::NameAndType {
                    name_index: i,
                    descriptor_index: u,
                })
                .unwrap();
            let bad_desc_nat = cf_m
                .constant_pool
                .add(Constant::NameAndType {
                    name_index: u,
                    descriptor_index: i,
                })
                .unwrap();
            let idx = match case {
                0 => u,
                1 => cf_m
                    .constant_pool
                    .add(Constant::MethodRef {
                        class_index: u,
                        name_and_type_index: valid_nat,
                    })
                    .unwrap(),
                2 => cf_m
                    .constant_pool
                    .add(Constant::MethodRef {
                        class_index: cf_m.this_class,
                        name_and_type_index: u,
                    })
                    .unwrap(),
                3 => cf_m
                    .constant_pool
                    .add(Constant::MethodRef {
                        class_index: cf_m.this_class,
                        name_and_type_index: bad_name_nat,
                    })
                    .unwrap(),
                _ => cf_m
                    .constant_pool
                    .add(Constant::MethodRef {
                        class_index: cf_m.this_class,
                        name_and_type_index: bad_desc_nat,
                    })
                    .unwrap(),
            };
            let call = if use_virtual {
                Instruction::Invokevirtual(idx)
            } else {
                Instruction::Invokestatic(idx)
            };
            attach_static_method(
                &mut cf_m,
                "<clinit>",
                "()V",
                vec![call, Instruction::Putstatic(f_m), Instruction::Return],
            )
            .unwrap();
            assert_eq!(explicit_serial_version_uid(&cf_m).unwrap(), None);
        }
    }
}

#[test]
fn clinit_div_zero_unknown_operands_and_float_constant() {
    // Division/remainder by zero, type-mismatched ops, unsupported opcode, Float constant
    let mut cases: Vec<Vec<Instruction>> = vec![
        vec![
            Instruction::Iconst_5,
            Instruction::Iconst_0,
            Instruction::Idiv,
            Instruction::I2l,
        ],
        vec![
            Instruction::Iconst_5,
            Instruction::Iconst_0,
            Instruction::Irem,
            Instruction::I2l,
        ],
        vec![
            Instruction::Lconst_1,
            Instruction::Lconst_0,
            Instruction::Ldiv,
        ],
        vec![
            Instruction::Lconst_1,
            Instruction::Lconst_0,
            Instruction::Lrem,
        ],
        vec![
            Instruction::Lconst_1,
            Instruction::Lconst_1,
            Instruction::Iadd,
            Instruction::I2l,
        ],
        vec![
            Instruction::Iconst_1,
            Instruction::Iconst_1,
            Instruction::Ladd,
        ],
        vec![Instruction::Lconst_1, Instruction::Idiv, Instruction::I2l],
        vec![Instruction::Iconst_1, Instruction::Ldiv],
        vec![
            Instruction::Iconst_1,
            Instruction::Iconst_1,
            Instruction::Lshl,
        ],
        vec![
            Instruction::Iconst_1,
            Instruction::Iconst_1,
            Instruction::Lshr,
        ],
        vec![
            Instruction::Iconst_1,
            Instruction::Iconst_1,
            Instruction::Lushr,
        ],
        vec![Instruction::Aconst_null, Instruction::Lconst_1],
    ];
    for mut ops in cases.drain(..) {
        let (mut cf_z, f_z) =
            make_clinit_suid_class("com/example/FailOp", "J", FieldType::Base(BaseType::Long))
                .unwrap();
        ops.push(Instruction::Putstatic(f_z));
        ops.push(Instruction::Return);
        attach_static_method(&mut cf_z, "<clinit>", "()V", ops).unwrap();
        assert_eq!(explicit_serial_version_uid(&cf_z).unwrap(), None);
    }

    let (mut cf_fl, f_fl) = make_clinit_suid_class(
        "com/example/FloatConst",
        "J",
        FieldType::Base(BaseType::Long),
    )
    .unwrap();
    let fl_idx = cf_fl.constant_pool.add_float(1.5).unwrap();
    attach_static_method(
        &mut cf_fl,
        "<clinit>",
        "()V",
        vec![
            Instruction::Ldc_w(fl_idx),
            Instruction::Putstatic(f_fl),
            Instruction::Return,
        ],
    )
    .unwrap();
    assert_eq!(explicit_serial_version_uid(&cf_fl).unwrap(), None);
}
