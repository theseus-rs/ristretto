use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{
    BaseType, ClassAccessFlags, ClassFile, Constant, ConstantPool, Field, FieldAccessFlags,
    FieldType, JAVA_25, ReferenceKind,
};
use ristretto_javap::{Options, Visibility, format_class_file};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "constructs fields covering every Java visibility level and constant type"
)]
fn format_visibility_filters_and_constants() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Demo").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let source_attr_name = cp.add_utf8("SourceFile").unwrap();
    let source_file = cp.add_utf8("Demo.java").unwrap();
    let cv_attr_name = cp.add_utf8("ConstantValue").unwrap();

    let pub_name = cp.add_utf8("PUB_STR").unwrap();
    let str_desc = cp.add_utf8("Ljava/lang/String;").unwrap();
    let str_val = cp.add_string("hi\t\"x\"\n\u{00ff}").unwrap();

    let prot_name = cp.add_utf8("PROT_CHAR").unwrap();
    let char_desc = cp.add_utf8("C").unwrap();
    let char_val = cp.add_integer(i32::from(b'\n')).unwrap();

    let pkg_name = cp.add_utf8("PKG_BOOL").unwrap();
    let bool_desc = cp.add_utf8("Z").unwrap();
    let bool_val = cp.add_integer(1).unwrap();

    let priv_name = cp.add_utf8("privFloat").unwrap();
    let float_desc = cp.add_utf8("F").unwrap();
    let float_val = cp.add_float(f32::NAN).unwrap();

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![],
        fields: vec![
            Field {
                access_flags: FieldAccessFlags::PUBLIC
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: pub_name,
                descriptor_index: str_desc,
                field_type: FieldType::Object("java/lang/String".into()),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: str_val,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::PROTECTED
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: prot_name,
                descriptor_index: char_desc,
                field_type: FieldType::Base(BaseType::Char),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: char_val,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::STATIC | FieldAccessFlags::FINAL,
                name_index: pkg_name,
                descriptor_index: bool_desc,
                field_type: FieldType::Base(BaseType::Boolean),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: bool_val,
                }],
            },
            Field {
                access_flags: FieldAccessFlags::PRIVATE
                    | FieldAccessFlags::STATIC
                    | FieldAccessFlags::FINAL,
                name_index: priv_name,
                descriptor_index: float_desc,
                field_type: FieldType::Base(BaseType::Float),
                attributes: vec![Attribute::ConstantValue {
                    name_index: cv_attr_name,
                    constant_value_index: float_val,
                }],
            },
        ],
        methods: vec![],
        attributes: vec![Attribute::SourceFile {
            name_index: source_attr_name,
            source_file_index: source_file,
        }],
        code_source_url: None,
    };

    let pub_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Public)
            .with_constants(true),
    )
    .unwrap();
    assert!(
        pub_out.contains(
            "public static final java.lang.String PUB_STR = \"hi\\t\\\"x\\\"\\n\\u00ff\";"
        )
    );
    assert!(!pub_out.contains("PROT_CHAR"));
    assert!(!pub_out.contains("PKG_BOOL"));
    assert!(!pub_out.contains("privFloat"));

    let prot_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Protected)
            .with_constants(true),
    )
    .unwrap();
    assert!(prot_out.contains("protected static final char PROT_CHAR = '\\n';"));
    assert!(!prot_out.contains("PKG_BOOL"));

    let pkg_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Package)
            .with_constants(true),
    )
    .unwrap();
    assert!(pkg_out.contains("static final boolean PKG_BOOL = true;"));
    assert!(!pkg_out.contains("privFloat"));

    let priv_out = format_class_file(
        &class_file,
        &Options::new()
            .with_visibility(Visibility::Private)
            .with_constants(true),
    )
    .unwrap();
    assert!(priv_out.contains("private static final float privFloat = NaNf;"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "exercises every constant pool tag, reference kind, float/double/string/char literal format"
)]
fn format_all_constant_pool_entries_reference_kinds_and_literals() {
    let mut cp = ConstantPool::default();
    let this_class = cp.add_class("demo/Constants").unwrap();
    let super_class = cp.add_class("java/lang/Object").unwrap();
    let array_class = cp.add_class("[I").unwrap();
    let empty_class = cp.add_class("").unwrap();
    let slash_class = cp.add_class("/bad").unwrap();
    let cv_name = cp.add_utf8("ConstantValue").unwrap();

    // All 9 ReferenceKind variants in MethodHandle entries.
    let fref = cp.add_field_ref(this_class, "x", "I").unwrap();
    let mref = cp.add_method_ref(this_class, "m", "()V").unwrap();
    let imref = cp
        .add_interface_method_ref(this_class, "im", "()V")
        .unwrap();
    for (kind, target) in [
        (ReferenceKind::GetField, fref),
        (ReferenceKind::GetStatic, fref),
        (ReferenceKind::PutField, fref),
        (ReferenceKind::PutStatic, fref),
        (ReferenceKind::InvokeVirtual, mref),
        (ReferenceKind::InvokeStatic, mref),
        (ReferenceKind::InvokeSpecial, mref),
        (ReferenceKind::NewInvokeSpecial, mref),
        (ReferenceKind::InvokeInterface, imref),
    ] {
        cp.add_method_handle(kind, target).unwrap();
    }

    // InvokeDynamic & Dynamic constants
    let nat = cp.add_name_and_type("dyn", "()V").unwrap();
    let indy = cp
        .add(Constant::InvokeDynamic {
            bootstrap_method_attr_index: 0,
            name_and_type_index: nat,
        })
        .unwrap();
    let _ = indy;
    let _ = (array_class, empty_class, slash_class);

    // Escaped strings & surrogate pair emoji
    let escaped_str = cp
        .add_string("\t\n\r'\"\\\u{0008}\u{000C}\u{0001}\u{007f}\u{1f600}")
        .unwrap();

    // All float and double formatting branches
    let float_cases: &[(&str, f32)] = &[
        ("F_POS_ZERO", 0.0f32),
        ("F_NEG_ZERO", -0.0f32),
        ("F_INF", f32::INFINITY),
        ("F_NEG_INF", f32::NEG_INFINITY),
        ("F_MIN", f32::from_bits(1)),
        ("F_NEG_MIN", f32::from_bits(0x8000_0001)),
        ("F_SCI_SMALL", 1.0e-5f32),
        ("F_SCI_LARGE", 1.0e10f32),
        ("F_INT", 42.0f32),
    ];
    let double_cases: &[(&str, f64)] = &[
        ("D_NAN", f64::NAN),
        ("D_POS_ZERO", 0.0f64),
        ("D_NEG_ZERO", -0.0f64),
        ("D_INF", f64::INFINITY),
        ("D_NEG_INF", f64::NEG_INFINITY),
        ("D_MIN", f64::from_bits(1)),
        ("D_NEG_MIN", f64::from_bits(0x8000_0000_0000_0001)),
        ("D_SCI_SMALL", 1.0e-5f64),
        ("D_SCI_LARGE", 1.0e10f64),
        ("D_INT", 42.0f64),
    ];

    let mut fields = Vec::new();
    let f_desc = cp.add_utf8("F").unwrap();
    for (name, val) in float_cases {
        let n = cp.add_utf8(*name).unwrap();
        let idx = cp.add_float(*val).unwrap();
        fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL,
            name_index: n,
            descriptor_index: f_desc,
            field_type: FieldType::Base(BaseType::Float),
            attributes: vec![Attribute::ConstantValue {
                name_index: cv_name,
                constant_value_index: idx,
            }],
        });
    }
    let d_desc = cp.add_utf8("D").unwrap();
    for (name, val) in double_cases {
        let n = cp.add_utf8(*name).unwrap();
        let idx = cp.add_double(*val).unwrap();
        fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL,
            name_index: n,
            descriptor_index: d_desc,
            field_type: FieldType::Base(BaseType::Double),
            attributes: vec![Attribute::ConstantValue {
                name_index: cv_name,
                constant_value_index: idx,
            }],
        });
    }

    // Inline constants for Z=false, B, S, I, J, C (surrogate + control), String, and invalid CP idx
    let str_desc = cp.add_utf8("Ljava/lang/String;").unwrap();
    let z_desc = cp.add_utf8("Z").unwrap();
    let b_desc = cp.add_utf8("B").unwrap();
    let s_desc = cp.add_utf8("S").unwrap();
    let c_desc = cp.add_utf8("C").unwrap();
    let i_desc = cp.add_utf8("I").unwrap();
    let j_desc = cp.add_utf8("J").unwrap();

    let zero_i = cp.add_integer(0).unwrap();
    let neg_b = cp.add_integer(-5).unwrap();
    let surr_c = cp.add_integer(0xD800).unwrap();
    let long_v = cp.add_long(9_999_999_999).unwrap();

    for (name, desc, ty, val_idx, extra_flags) in [
        (
            "STR_ESC",
            str_desc,
            FieldType::Object("java/lang/String".into()),
            escaped_str,
            FieldAccessFlags::empty(),
        ),
        (
            "BOOL_FALSE",
            z_desc,
            FieldType::Base(BaseType::Boolean),
            zero_i,
            FieldAccessFlags::VOLATILE,
        ),
        (
            "BYTE_V",
            b_desc,
            FieldType::Base(BaseType::Byte),
            neg_b,
            FieldAccessFlags::TRANSIENT,
        ),
        (
            "SHORT_V",
            s_desc,
            FieldType::Base(BaseType::Short),
            neg_b,
            FieldAccessFlags::SYNTHETIC,
        ),
        (
            "CHAR_SURR",
            c_desc,
            FieldType::Base(BaseType::Char),
            surr_c,
            FieldAccessFlags::ENUM,
        ),
        (
            "INT_V",
            i_desc,
            FieldType::Base(BaseType::Int),
            zero_i,
            FieldAccessFlags::empty(),
        ),
        (
            "LONG_V",
            j_desc,
            FieldType::Base(BaseType::Long),
            long_v,
            FieldAccessFlags::empty(),
        ),
        (
            "BAD_CV",
            i_desc,
            FieldType::Base(BaseType::Int),
            u16::MAX,
            FieldAccessFlags::empty(),
        ),
        (
            "NON_LIT_CV",
            i_desc,
            FieldType::Base(BaseType::Int),
            this_class,
            FieldAccessFlags::empty(),
        ),
    ] {
        let n = cp.add_utf8(name).unwrap();
        fields.push(Field {
            access_flags: FieldAccessFlags::PUBLIC
                | FieldAccessFlags::STATIC
                | FieldAccessFlags::FINAL
                | extra_flags,
            name_index: n,
            descriptor_index: desc,
            field_type: ty,
            attributes: vec![Attribute::ConstantValue {
                name_index: cv_name,
                constant_value_index: val_idx,
            }],
        });
    }

    let class_file = ClassFile {
        version: JAVA_25,
        constant_pool: cp,
        access_flags: ClassAccessFlags::PUBLIC | ClassAccessFlags::SUPER,
        this_class,
        super_class,
        interfaces: vec![],
        fields,
        methods: vec![],
        attributes: vec![],
        code_source_url: None,
    };

    let out = format_class_file(&class_file, &Options::verbose().with_constants(true)).unwrap();
    for expected in [
        "REF_getField",
        "REF_getStatic",
        "REF_putField",
        "REF_putStatic",
        "REF_invokeVirtual",
        "REF_invokeStatic",
        "REF_invokeSpecial",
        "REF_newInvokeSpecial",
        "REF_invokeInterface",
        "InvokeDynamic",
        "InterfaceMethodref",
        "= 0.0f;",
        "= -0.0f;",
        "= Infinityf;",
        "= -Infinityf;",
        "= 1.4E-45f;",
        "= -1.4E-45f;",
        "= 42.0f;",
        "= NaNd;",
        "= 0.0d;",
        "= -0.0d;",
        "= Infinityd;",
        "= -Infinityd;",
        "= 4.9E-324d;",
        "= -4.9E-324d;",
        "= 42.0d;",
        "= false;",
        "= -5;",
        "= '\\ud800';",
        "= 9999999999l;",
        "\\ud83d\\ude00",
        "ConstantValue: #65535",
        "ACC_VOLATILE",
        "ACC_TRANSIENT",
        "ACC_SYNTHETIC",
        "ACC_ENUM",
    ] {
        assert!(out.contains(expected), "missing `{expected}` in:\n{out}");
    }
}
