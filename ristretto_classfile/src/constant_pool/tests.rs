use super::{ConstantEntry, ConstantPool};
use crate::Error::{InvalidConstantPoolIndex, InvalidConstantPoolIndexType, IoError};
use crate::ReferenceKind;
use crate::byte_reader::ByteReader;
use crate::constant::Constant;
use crate::error::Result;
use std::fmt::Debug;

#[test]
fn test_constant_pool_entry_to_string() {
    assert_eq!(
        "Integer 42",
        ConstantEntry::Constant(Constant::Integer(42)).to_string()
    );
    assert_eq!("", ConstantEntry::Placeholder.to_string());
}

#[test]
fn test_get_zero_none() {
    let constant_pool = ConstantPool::default();
    assert!(constant_pool.get(0).is_none());
}

#[test]
fn test_get() {
    let mut constant_pool = ConstantPool::default();
    assert!(constant_pool.get(1).is_none());
    constant_pool.push(Constant::utf8("foo"));
    assert!(constant_pool.get(1).is_some());
}

#[test]
fn test_try_get_zero_error() {
    let constant_pool = ConstantPool::default();
    assert_eq!(Err(InvalidConstantPoolIndex(0)), constant_pool.try_get(0));
}

#[test]
fn test_try_get() {
    let mut constant_pool = ConstantPool::default();
    assert!(constant_pool.try_get(1).is_err());
    constant_pool.push(Constant::utf8("foo"));
    assert!(constant_pool.try_get(1).is_ok());
}

#[test]
fn test_set() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("foo"));
    assert_eq!(Some(&Constant::utf8("foo")), constant_pool.get(1));
    constant_pool
        .set(1, Constant::utf8("baz"))
        .expect("Failed to set constant");
    assert_eq!(Some(&Constant::utf8("baz")), constant_pool.get(1));
    assert_eq!(
        Err(InvalidConstantPoolIndex(2)),
        constant_pool.set(2, Constant::utf8("missing"))
    );
}

#[test]
fn test_get_unchecked_placeholder() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::Long(42));
    assert_eq!(Some(&Constant::Long(42)), constant_pool.get_unchecked(1));
    assert_eq!(None, constant_pool.get_unchecked(2));
}

#[test]
fn test_utf8() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("foo"));
    assert!(constant_pool.get(1).is_some());
    assert_eq!(1, constant_pool.len());
}

#[test]
fn test_integer() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::Integer(42));
    assert!(constant_pool.get(1).is_some());
    assert_eq!(1, constant_pool.len());
}

#[test]
fn test_long() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::Long(1_234_567_890));
    assert!(constant_pool.get(1).is_some());
    assert!(constant_pool.get(2).is_none());
    assert_eq!(2, constant_pool.len());
}

#[test]
fn test_len() {
    let mut constant_pool = ConstantPool::default();
    assert_eq!(0, constant_pool.len());
    constant_pool.push(Constant::Integer(42));
    assert_eq!(1, constant_pool.len());
}

#[test]
fn test_is_empty() {
    let mut constant_pool = ConstantPool::default();
    assert!(constant_pool.is_empty());
    constant_pool.push(Constant::Integer(42));
    assert!(!constant_pool.is_empty());
}

#[test]
fn test_iter() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("foo"));
    constant_pool.push(Constant::Integer(42));
    constant_pool.push(Constant::Long(1_234_567_890));
    let mut iter = constant_pool.iter();
    assert_eq!(Some(&Constant::utf8("foo")), iter.next());
    assert_eq!(Some(&Constant::Integer(42)), iter.next());
    assert_eq!(Some(&Constant::Long(1_234_567_890)), iter.next());
    assert_eq!(None, iter.next());
}

#[test]
fn test_into_iter() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("foo"));
    for constant in &constant_pool {
        assert_eq!(Constant::utf8("foo"), *constant);
    }
}

#[test]
fn test_double() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::Double(std::f64::consts::PI));
    assert!(constant_pool.get(1).is_some());
    assert!(constant_pool.get(2).is_none());
    assert_eq!(2, constant_pool.len());
}

#[test]
fn test_to_string() {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("foo"));
    constant_pool.push(Constant::Integer(42));
    constant_pool.push(Constant::Long(1_234_567_890));
    let expected = "   #1 = Utf8               foo\n   #2 = Integer            42\n   #3 = Long               1234567890\n";
    assert_eq!(expected, constant_pool.to_string());
}

#[test]
fn test_serialization() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let integer_constant = Constant::Integer(42);
    let long_constant = Constant::Long(1_234_567_890);

    constant_pool.push(integer_constant.clone());
    constant_pool.push(long_constant.clone());

    let expected_bytes = [0, 4, 3, 0, 0, 0, 42, 5, 0, 0, 0, 0, 73, 150, 2, 210];
    let mut bytes = Vec::new();
    constant_pool.to_bytes(&mut bytes)?;
    assert_eq!(expected_bytes, &*bytes);
    let mut bytes = ByteReader::new(&expected_bytes);
    assert_eq!(constant_pool, ConstantPool::from_bytes(&mut bytes)?);
    Ok(())
}

fn test_try_get_constant<T>(
    f: for<'a> fn(&'a ConstantPool<'static>, u16) -> Result<&'a T>,
    constant: Constant<'static>,
) where
    T: Debug + PartialEq + ?Sized,
{
    let mut constant_pool = ConstantPool::default();
    if matches!(constant, Constant::Utf8(_)) {
        constant_pool.push(Constant::Integer(42));
    } else {
        constant_pool.push(Constant::utf8("foo"));
    }
    constant_pool.push(constant);
    assert_eq!(Err(InvalidConstantPoolIndex(0)), f(&constant_pool, 0));
    assert_eq!(Err(InvalidConstantPoolIndexType(1)), f(&constant_pool, 1));
    assert!(f(&constant_pool, 2).is_ok());
}

fn test_try_get_constant_tuple<A, B>(
    f: for<'a> fn(&'a ConstantPool<'static>, u16) -> Result<(&'a A, &'a B)>,
    constant: Constant<'static>,
) where
    A: Debug + PartialEq,
    B: Debug + PartialEq,
{
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("foo"));
    constant_pool.push(constant);
    assert_eq!(Err(InvalidConstantPoolIndex(0)), f(&constant_pool, 0));
    assert_eq!(Err(InvalidConstantPoolIndexType(1)), f(&constant_pool, 1));
    assert!(f(&constant_pool, 2).is_ok());
}

#[test]
fn test_add_utf8() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_utf8("foo")?;
    assert_eq!(1, index);
    assert_eq!(Some(&Constant::utf8("foo")), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_utf8() {
    test_try_get_constant(ConstantPool::try_get_utf8, Constant::utf8("foo"));
}

#[test]
fn test_try_get_formatted_string_utf8() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_utf8("foo")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("foo", value);
    Ok(())
}

#[test]
fn test_add_integer() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_integer(42)?;
    assert_eq!(1, index);
    assert_eq!(Some(&Constant::Integer(42)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_integer() {
    test_try_get_constant(ConstantPool::try_get_integer, Constant::Integer(42));
}

#[test]
fn test_try_get_formatted_string_integer() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_integer(42)?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("42", value);
    Ok(())
}

#[test]
fn test_add_float() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_float(std::f32::consts::PI)?;
    assert_eq!(1, index);
    assert_eq!(
        Some(&Constant::Float(std::f32::consts::PI)),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_float() {
    test_try_get_constant(
        ConstantPool::try_get_float,
        Constant::Float(std::f32::consts::PI),
    );
}

#[test]
fn test_try_get_formatted_string_float() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_float(std::f32::consts::PI)?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("3.1415927", value);
    Ok(())
}

#[test]
fn test_add_long() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_long(i64::MAX)?;
    assert_eq!(1, index);
    assert_eq!(Some(&Constant::Long(i64::MAX)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_long() {
    test_try_get_constant(ConstantPool::try_get_long, Constant::Long(i64::MAX));
}

#[test]
fn test_try_get_formatted_string_long() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_long(42)?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("42", value);
    Ok(())
}

#[test]
fn test_add_double() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_double(std::f64::consts::PI)?;
    assert_eq!(1, index);
    assert_eq!(
        Some(&Constant::Double(std::f64::consts::PI)),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_double() {
    test_try_get_constant(
        ConstantPool::try_get_double,
        Constant::Double(std::f64::consts::PI),
    );
}

#[test]
fn test_try_get_formatted_string_double() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_double(std::f64::consts::PI)?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("3.141592653589793", value);
    Ok(())
}

#[test]
fn test_add_class() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_class("java/lang/Object")?;
    assert_eq!(2, index);
    assert_eq!(Some(&Constant::Class(1)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_class() {
    test_try_get_constant(ConstantPool::try_get_class, Constant::Class(1));
}

#[test]
fn test_try_get_formatted_string_class() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_class("Foo")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Class Foo", value);
    Ok(())
}

#[test]
fn test_try_get_class_name() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    constant_pool.push(Constant::utf8("java/lang/Object"));
    constant_pool.push(Constant::Class(1));
    let class_name = constant_pool.try_get_class(2)?;
    assert_eq!("java/lang/Object", class_name);
    Ok(())
}

#[test]
fn test_add_string() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_string("foo")?;
    assert_eq!(2, index);
    assert_eq!(Some(&Constant::String(1)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_string() {
    test_try_get_constant(ConstantPool::try_get_string, Constant::String(1));
}

#[test]
fn test_try_get_formatted_string_string() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_string("foo")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("String foo", value);
    Ok(())
}

#[test]
fn test_add_field_ref() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_field_ref(1, "out", "Ljava/io/PrintStream;")?;
    assert_eq!(4, index);
    assert_eq!(
        Some(&Constant::FieldRef {
            class_index: 1,
            name_and_type_index: 3
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_field_ref() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_field_ref,
        Constant::FieldRef {
            class_index: 1,
            name_and_type_index: 3,
        },
    );
}

#[test]
fn test_try_get_formatted_string_field_ref() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let class_index = constant_pool.add_class("Foo")?;
    let index = constant_pool.add_field_ref(class_index, "x", "I")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Field Foo.x", value);
    Ok(())
}

#[test]
fn test_add_method_ref() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_method_ref(1, "println", "(Ljava/lang/String;)V")?;
    assert_eq!(4, index);
    assert_eq!(
        Some(&Constant::MethodRef {
            class_index: 1,
            name_and_type_index: 3
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_method_ref() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_method_ref,
        Constant::MethodRef {
            class_index: 1,
            name_and_type_index: 3,
        },
    );
}

#[test]
fn test_try_get_formatted_string_method_ref() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let class_index = constant_pool.add_class("Foo")?;
    let index = constant_pool.add_method_ref(class_index, "x", "()V")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Method Foo.x()V", value);
    Ok(())
}

#[test]
fn test_add_interface_method_ref() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_interface_method_ref(1, "println", "(Ljava/lang/String;)V")?;
    assert_eq!(4, index);
    assert_eq!(
        Some(&Constant::InterfaceMethodRef {
            class_index: 1,
            name_and_type_index: 3
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_interface_method_ref() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_interface_method_ref,
        Constant::InterfaceMethodRef {
            class_index: 1,
            name_and_type_index: 3,
        },
    );
}

#[test]
fn test_try_get_formatted_string_interface_method_ref() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let class_index = constant_pool.add_class("Foo")?;
    let index = constant_pool.add_interface_method_ref(class_index, "x", "()V")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Interface method Foo.x()V", value);
    Ok(())
}

#[test]
fn test_add_name_and_type() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_name_and_type("name", "type")?;
    assert_eq!(3, index);
    assert_eq!(
        Some(&Constant::NameAndType {
            name_index: 1,
            descriptor_index: 2
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_name_and_type() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_name_and_type,
        Constant::NameAndType {
            name_index: 1,
            descriptor_index: 2,
        },
    );
}

#[test]
fn test_try_get_formatted_string_name_and_type() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_name_and_type("x", "I")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Name x, Descriptor I", value);
    Ok(())
}

#[test]
fn test_add_method_handle() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_method_handle(ReferenceKind::GetField, 1)?;
    assert_eq!(1, index);
    assert_eq!(
        Some(&Constant::MethodHandle {
            reference_kind: ReferenceKind::GetField,
            reference_index: 1
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_method_handle() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_method_handle,
        Constant::MethodHandle {
            reference_kind: ReferenceKind::GetField,
            reference_index: 1,
        },
    );
}

#[test]
fn test_try_get_formatted_string_method_handle() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let class_index = constant_pool.add_class("Foo")?;
    let field_index = constant_pool.add_field_ref(class_index, "x", "I")?;
    let index = constant_pool.add_method_handle(ReferenceKind::GetField, field_index)?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Method handle GetField Field Foo.x", value);
    Ok(())
}

#[test]
fn test_add_method_type() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_method_type("()V")?;
    assert_eq!(2, index);
    assert_eq!(Some(&Constant::MethodType(1)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_method_type() {
    test_try_get_constant(ConstantPool::try_get_method_type, Constant::MethodType(1));
}

#[test]
fn test_try_get_formatted_string_method_type() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_method_type("()V")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Method type ()V", value);
    Ok(())
}

#[test]
fn test_add_dynamic() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_dynamic(1, "name", "type")?;
    assert_eq!(4, index);
    assert_eq!(
        Some(&Constant::Dynamic {
            bootstrap_method_attr_index: 1,
            name_and_type_index: 3
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_dynamic() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_dynamic,
        Constant::Dynamic {
            bootstrap_method_attr_index: 1,
            name_and_type_index: 3,
        },
    );
}

#[test]
fn test_try_get_formatted_string_dynamic() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let class_index = constant_pool.add_class("Foo")?;
    let method_index = constant_pool.add_method_ref(class_index, "x", "()V")?;
    let index = constant_pool.add_dynamic(method_index, "x", "()I")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Dynamic #6:x:()I", value);
    Ok(())
}

#[test]
fn test_add_invoke_dynamic() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_invoke_dynamic(1, "name", "type")?;
    assert_eq!(4, index);
    assert_eq!(
        Some(&Constant::InvokeDynamic {
            bootstrap_method_attr_index: 1,
            name_and_type_index: 3
        }),
        constant_pool.get(index)
    );
    Ok(())
}

#[test]
fn test_try_get_invoke_dynamic() {
    test_try_get_constant_tuple(
        ConstantPool::try_get_invoke_dynamic,
        Constant::InvokeDynamic {
            bootstrap_method_attr_index: 1,
            name_and_type_index: 3,
        },
    );
}

#[test]
fn test_try_get_formatted_string_invoke_dynamic() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let class_index = constant_pool.add_class("Foo")?;
    let method_index = constant_pool.add_method_ref(class_index, "x", "()V")?;
    let index = constant_pool.add_invoke_dynamic(method_index, "x", "()I")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("InvokeDynamic #6:x:()I", value);
    Ok(())
}

#[test]
fn test_add_module() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_module("module")?;
    assert_eq!(2, index);
    assert_eq!(Some(&Constant::Module(1)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_module() {
    test_try_get_constant(ConstantPool::try_get_module, Constant::Module(1));
}

#[test]
fn test_try_get_formatted_string_module() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_module("foo")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Module foo", value);
    Ok(())
}

#[test]
fn test_add_package() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_package("package")?;
    assert_eq!(2, index);
    assert_eq!(Some(&Constant::Package(1)), constant_pool.get(index));
    Ok(())
}

#[test]
fn test_try_get_package() {
    test_try_get_constant(ConstantPool::try_get_package, Constant::Package(1));
}

#[test]
fn test_try_get_formatted_string_package() -> Result<()> {
    let mut constant_pool = ConstantPool::default();
    let index = constant_pool.add_package("foo")?;
    let value = constant_pool.try_get_formatted_string(index)?;
    assert_eq!("Package foo", value);
    Ok(())
}

#[test]
fn test_from_bytes_invalid_tag() {
    let data = vec![0, 0, 10];
    let mut bytes = ByteReader::new(&data);
    assert_eq!(
        Err(IoError("Invalid constant pool count".to_string())),
        ConstantPool::from_bytes(&mut bytes)
    );
}

#[test]
fn test_format_method_handle_rejects_cycles() {
    for target in [1, 2] {
        let mut pool = ConstantPool::new();
        pool.add(Constant::MethodHandle {
            reference_kind: ReferenceKind::InvokeStatic,
            reference_index: target,
        })
        .unwrap();
        pool.add(Constant::MethodHandle {
            reference_kind: ReferenceKind::InvokeStatic,
            reference_index: 1,
        })
        .unwrap();
        assert!(
            matches!(pool.try_get_formatted_string(1), Err(InvalidConstantPoolIndexType(index)) if index == target)
        );
    }
}
