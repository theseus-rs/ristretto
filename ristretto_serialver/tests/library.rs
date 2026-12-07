//! Pure-Rust library unit and integration tests for `ristretto_serialver` (no filesystem or CLI
//! feature required; runs identically on native and WebAssembly targets).

use ristretto_classfile::attributes::{Attribute, InnerClass, Instruction, NestedClassAccessFlags};
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, ConstantPool, Error as CfError, Field, FieldAccessFlags,
    FieldType, JAVA_21, Method, MethodAccessFlags,
};
use ristretto_serialver::{
    Error, InMemoryClassProvider, SerialVerResolver, SerialVersionSource,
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
