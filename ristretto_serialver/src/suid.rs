//! Core Java Object Serialization Specification §4.6 `serialVersionUID` calculation.

use crate::clinit::evaluate_clinit_serial_version_uid;
use crate::error::{Error, Result};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{
    CLASS_INITIALIZER_NAME, CONSTRUCTOR_NAME, ClassAccessFlags, ClassFile, Constant,
    FieldAccessFlags, MethodAccessFlags, mutf8,
};
use sha1::{Digest, Sha1};
use std::borrow::Cow;
use std::cmp::Ordering;

/// Class modifier mask from Java Object Serialization Specification §4.6:
/// `PUBLIC | FINAL | INTERFACE | ABSTRACT` (`0x0611`).
const CLASS_MODIFIER_MASK: u16 = ClassAccessFlags::PUBLIC.bits()
    | ClassAccessFlags::FINAL.bits()
    | ClassAccessFlags::INTERFACE.bits()
    | ClassAccessFlags::ABSTRACT.bits();

/// Field modifier mask from Java Object Serialization Specification §4.6:
/// `PUBLIC | PRIVATE | PROTECTED | STATIC | FINAL | VOLATILE | TRANSIENT` (`0x00DF`).
const FIELD_MODIFIER_MASK: u16 = FieldAccessFlags::PUBLIC.bits()
    | FieldAccessFlags::PRIVATE.bits()
    | FieldAccessFlags::PROTECTED.bits()
    | FieldAccessFlags::STATIC.bits()
    | FieldAccessFlags::FINAL.bits()
    | FieldAccessFlags::VOLATILE.bits()
    | FieldAccessFlags::TRANSIENT.bits();

/// Method and constructor modifier mask from Java Object Serialization Specification §4.6:
/// `PUBLIC | PRIVATE | PROTECTED | STATIC | FINAL | SYNCHRONIZED | NATIVE | ABSTRACT | STRICT`
/// (`0x0D3F`).
const METHOD_MODIFIER_MASK: u16 = MethodAccessFlags::PUBLIC.bits()
    | MethodAccessFlags::PRIVATE.bits()
    | MethodAccessFlags::PROTECTED.bits()
    | MethodAccessFlags::STATIC.bits()
    | MethodAccessFlags::FINAL.bits()
    | MethodAccessFlags::SYNCHRONIZED.bits()
    | MethodAccessFlags::NATIVE.bits()
    | MethodAccessFlags::ABSTRACT.bits()
    | MethodAccessFlags::STRICT.bits();

const ACC_PUBLIC: u16 = 0x0001;
const ACC_PRIVATE: u16 = 0x0002;
const ACC_STATIC: u16 = 0x0008;
const ACC_FINAL: u16 = 0x0010;
const ACC_TRANSIENT: u16 = 0x0080;
const ACC_INTERFACE: u16 = 0x0200;
const ACC_ABSTRACT: u16 = 0x0400;

/// Returns the effective JVM reflection modifiers (`Class.getModifiers()`) for `class_file`.
///
/// For nested classes and interfaces, `HotSpot`'s `Class.getModifiers()` returns the
/// `inner_class_access_flags` recorded in the `InnerClasses` attribute rather than the top-level
/// `ClassFile.access_flags` (for example, `javac` emits `ACC_PUBLIC` in `ClassFile.access_flags`
/// for a `protected` nested class while storing `ACC_PROTECTED` in `InnerClasses`).
#[must_use]
pub fn effective_class_modifiers(class_file: &ClassFile<'_>) -> u16 {
    let this_name = class_file.class_name().ok();
    for attr in &class_file.attributes {
        if let Attribute::InnerClasses { classes, .. } = attr {
            for entry in classes {
                if entry.class_info_index == class_file.this_class {
                    return entry.access_flags.bits();
                }
                if let Some(target_name) = this_name
                    && let Ok(entry_name) = class_file
                        .constant_pool
                        .try_get_class(entry.class_info_index)
                    && entry_name.as_bytes() == target_name.as_bytes()
                {
                    return entry.access_flags.bits();
                }
            }
        }
    }
    class_file.access_flags.bits()
}

/// Returns `true` if `class_file` directly represents `java.lang.Enum` or an enum class.
///
/// Note that an anonymous enum-constant subclass may require superclass hierarchy traversal (as
/// performed by [`crate::SerialVerResolver`]) if its `ACC_ENUM` flag is absent.
#[must_use]
pub fn is_enum_class(class_file: &ClassFile<'_>) -> bool {
    if class_file.access_flags.contains(ClassAccessFlags::ENUM) {
        return true;
    }
    if class_file
        .class_name()
        .is_ok_and(|name| name.as_bytes() == b"java/lang/Enum")
    {
        return true;
    }
    class_file.super_class != 0
        && class_file
            .constant_pool
            .try_get_class(class_file.super_class)
            .is_ok_and(|name| name.as_bytes() == b"java/lang/Enum")
}

/// Returns `true` if `class_file` is a Java `record` class (`super_class == java/lang/Record` and
/// a `Record` class attribute is present), matching `Class.isRecord()`.
#[must_use]
pub fn is_record_class(class_file: &ClassFile<'_>) -> bool {
    if class_file.super_class == 0 {
        return false;
    }
    let extends_record = class_file
        .constant_pool
        .try_get_class(class_file.super_class)
        .is_ok_and(|name| name.as_bytes() == b"java/lang/Record");
    if !extends_record {
        return false;
    }
    class_file
        .attributes
        .iter()
        .any(|attr| matches!(attr, Attribute::Record { .. }))
}

/// Returns the explicitly declared `serialVersionUID` on `class_file`, if present.
///
/// Matches `java.io.ObjectStreamClass.getDeclaredSUID`:
/// - Looks for a declared field named `serialVersionUID` with both `ACC_STATIC` and `ACC_FINAL`
///   (regardless of visibility: `public`, `protected`, package-private, or `private`).
/// - Accepts `long` (`J`) as well as widening primitive integral types (`int`, `short`, `byte`,
///   `char`) accepted by `java.lang.reflect.Field.getLong(null)`.
/// - Reads the `ConstantValue` attribute when present, or attempts static constant evaluation of
///   `<clinit>` when the field is initialized in a static initializer block.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if referenced constant-pool entries are invalid.
pub fn explicit_serial_version_uid(class_file: &ClassFile<'_>) -> Result<Option<i64>> {
    let required_flags = FieldAccessFlags::STATIC | FieldAccessFlags::FINAL;

    for field in &class_file.fields {
        let name = class_file.constant_pool.try_get_utf8(field.name_index)?;
        if name.as_bytes() != b"serialVersionUID" {
            continue;
        }
        if !field.access_flags.contains(required_flags) {
            return Ok(None);
        }

        let descriptor = class_file
            .constant_pool
            .try_get_utf8(field.descriptor_index)?;
        let desc_bytes = descriptor.as_bytes();
        if !matches!(desc_bytes, b"J" | b"I" | b"S" | b"B" | b"C") {
            return Ok(None);
        }

        for attr in &field.attributes {
            if let Attribute::ConstantValue {
                constant_value_index,
                ..
            } = attr
            {
                let constant = class_file.constant_pool.try_get(*constant_value_index)?;
                return match (desc_bytes, constant) {
                    (b"J", Constant::Long(value)) => Ok(Some(*value)),
                    (b"I", Constant::Integer(value)) => Ok(Some(i64::from(*value))),
                    (b"S", Constant::Integer(value)) => {
                        let [b0, b1, ..] = value.to_le_bytes();
                        Ok(Some(i64::from(i16::from_le_bytes([b0, b1]))))
                    }
                    (b"B", Constant::Integer(value)) => {
                        let [low, ..] = value.to_le_bytes();
                        Ok(Some(i64::from(i8::from_le_bytes([low]))))
                    }
                    (b"C", Constant::Integer(value)) => Ok(Some(i64::from(*value & 0xFFFF))),
                    _ => Ok(None),
                };
            }
        }

        // Field is `static final` with compatible primitive type, but has no ConstantValue
        // attribute; attempt static constant evaluation of `<clinit>`.
        return Ok(evaluate_clinit_serial_version_uid(class_file, desc_bytes));
    }

    Ok(None)
}

/// Computes the default `serialVersionUID` for `class_file` using the SHA-1 algorithm defined in
/// the Java Object Serialization Specification §4.6 (`ObjectStreamClass.computeDefaultSUID`).
///
/// This computes the hash directly from `class_file` without performing a superclass/interface
/// `Serializable` hierarchy check, making it suitable for standalone embedded use.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if required constant-pool entries cannot be resolved, or
/// [`Error::UtfDataFormat`] if any encoded name or descriptor exceeds 65,535 bytes.
pub fn compute_default_serial_version_uid(class_file: &ClassFile<'_>) -> Result<i64> {
    let mut data = Vec::with_capacity(256);

    // 1. Class name (binary name with `.` instead of `/`)
    let class_name = class_file.class_name()?;
    let binary_name = replace_slash_with_dot(class_name.as_bytes());
    write_mutf8(&mut data, &binary_name)?;

    // Collect methods split into `<clinit>`, constructors (`<init>`), and regular methods.
    let mut has_clinit = false;
    let mut constructors: Vec<(&[u8], u16)> = Vec::new();
    let mut regular_methods: Vec<(&[u8], &[u8], u16)> = Vec::new();

    for method in &class_file.methods {
        let name = class_file
            .constant_pool
            .try_get_utf8(method.name_index)?
            .as_bytes();
        let descriptor = class_file
            .constant_pool
            .try_get_utf8(method.descriptor_index)?
            .as_bytes();

        if name == CLASS_INITIALIZER_NAME.as_bytes() {
            if descriptor == b"()V" {
                has_clinit = true;
            }
            continue;
        }
        let mods = method.access_flags.bits() & METHOD_MODIFIER_MASK;
        if name == CONSTRUCTOR_NAME.as_bytes() {
            constructors.push((descriptor, mods));
        } else {
            regular_methods.push((name, descriptor, mods));
        }
    }

    // 2. Class modifiers (`PUBLIC | FINAL | INTERFACE | ABSTRACT`).
    // For interfaces, `ABSTRACT` is set iff the interface declares at least one regular method
    // (`Class.getDeclaredMethods().length > 0`, which excludes `<clinit>` but includes private
    // interface methods).
    let mut class_mods = effective_class_modifiers(class_file) & CLASS_MODIFIER_MASK;
    if (class_mods & ACC_INTERFACE) != 0 {
        if regular_methods.is_empty() {
            class_mods &= !ACC_ABSTRACT;
        } else {
            class_mods |= ACC_ABSTRACT;
        }
    }
    write_int(&mut data, i32::from(class_mods));

    // 3. Direct interface names, sorted lexicographically by binary name (Java String.compareTo).
    let mut interface_names: Vec<Cow<'_, [u8]>> = Vec::with_capacity(class_file.interfaces.len());
    for &iface_index in &class_file.interfaces {
        let iface = class_file.constant_pool.try_get_class(iface_index)?;
        interface_names.push(replace_slash_with_dot(iface.as_bytes()));
    }
    interface_names.sort_by(|a, b| cmp_mutf8_java(a, b));
    for iface_name in &interface_names {
        write_mutf8(&mut data, iface_name)?;
    }

    // 4. Fields: sorted by name; omit those that are `PRIVATE` and (`STATIC` or `TRANSIENT`).
    let mut fields: Vec<(&[u8], u16, &[u8])> = Vec::with_capacity(class_file.fields.len());
    for field in &class_file.fields {
        let name = class_file
            .constant_pool
            .try_get_utf8(field.name_index)?
            .as_bytes();
        let descriptor = class_file
            .constant_pool
            .try_get_utf8(field.descriptor_index)?
            .as_bytes();
        let mods = field.access_flags.bits() & FIELD_MODIFIER_MASK;
        fields.push((name, mods, descriptor));
    }
    fields.sort_by(|a, b| cmp_mutf8_java(a.0, b.0));
    for (name, mods, descriptor) in fields {
        if (mods & ACC_PRIVATE) == 0 || (mods & (ACC_STATIC | ACC_TRANSIENT)) == 0 {
            write_mutf8(&mut data, name)?;
            write_int(&mut data, i32::from(mods));
            // Field descriptors retain `/` package separators per spec §4.6.
            write_mutf8(&mut data, descriptor)?;
        }
    }

    // 5. Static initializer `<clinit>`, if declared.
    if has_clinit {
        write_mutf8(&mut data, CLASS_INITIALIZER_NAME.as_bytes())?;
        write_int(&mut data, i32::from(ACC_STATIC));
        write_mutf8(&mut data, b"()V")?;
    }

    // 6. Constructors (`<init>`): sorted by raw JVM descriptor (with `/`), omit `PRIVATE`,
    //    write descriptor with `/` replaced by `.`.
    constructors.sort_by(|a, b| cmp_mutf8_java(a.0, b.0));
    for (descriptor, mods) in constructors {
        if (mods & ACC_PRIVATE) == 0 {
            write_mutf8(&mut data, CONSTRUCTOR_NAME.as_bytes())?;
            write_int(&mut data, i32::from(mods));
            let dotted = replace_slash_with_dot(descriptor);
            write_mutf8(&mut data, &dotted)?;
        }
    }

    // 7. Regular methods: sorted by `(name, raw JVM descriptor with `/`)`, omit `PRIVATE`,
    //    write descriptor with `/` replaced by `.`.
    regular_methods.sort_by(|a, b| cmp_mutf8_java(a.0, b.0).then_with(|| cmp_mutf8_java(a.1, b.1)));
    for (name, descriptor, mods) in regular_methods {
        if (mods & ACC_PRIVATE) == 0 {
            write_mutf8(&mut data, name)?;
            write_int(&mut data, i32::from(mods));
            let dotted = replace_slash_with_dot(descriptor);
            write_mutf8(&mut data, &dotted)?;
        }
    }

    Ok(sha1_to_suid(&data))
}

/// Computes the `serialVersionUID` for a JVM array class (e.g., `"[I"`, `"[Ljava.lang.String;"`).
///
/// `binary_array_name` must be the JVM `Class.getName()` representation (using `.` separators for
/// reference element classes). `element_modifiers` are the effective modifiers of the innermost
/// element type (for primitive arrays, `ClassAccessFlags::PUBLIC.bits()`).
///
/// # Errors
///
/// Returns [`Error::UtfDataFormat`] if `binary_array_name` exceeds 65,535 bytes in MUTF-8.
pub fn compute_array_serial_version_uid(
    binary_array_name: &str,
    element_modifiers: u16,
) -> Result<i64> {
    let mut data = Vec::with_capacity(binary_array_name.len() + 8);
    let encoded_name = mutf8::to_bytes(binary_array_name)?;
    write_mutf8(&mut data, &encoded_name)?;

    // In the JVM, array class modifiers are `FINAL | ABSTRACT` plus the innermost element's
    // visibility (`PUBLIC` after masking with `CLASS_MODIFIER_MASK`). Interfaces are omitted for
    // array classes per `ObjectStreamClass.computeDefaultSUID`.
    let array_mods = (element_modifiers & ACC_PUBLIC) | ACC_FINAL | ACC_ABSTRACT;
    write_int(&mut data, i32::from(array_mods));

    Ok(sha1_to_suid(&data))
}

/// Computes the effective `serialVersionUID` for a single parsed [`ClassFile`], assuming the class
/// is serializable.
///
/// Follows `OpenJDK` 25 `ObjectStreamClass` precedence:
/// 1. Enum classes (`ACC_ENUM` or superclass `java/lang/Enum`) return `0`.
/// 2. Explicitly declared `static final` `serialVersionUID` fields return their declared value.
/// 3. Java `record` classes without an explicit `serialVersionUID` return `0`.
/// 4. All other classes compute the §4.6 SHA-1 default `serialVersionUID`.
///
/// For full `java.io.Serializable` hierarchy verification (including indirect superclasses,
/// superinterfaces, anonymous enum subclasses, nested-class `.` to `$` fallback, and array types),
/// use [`crate::SerialVerResolver`].
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if constant-pool entries are invalid, or [`Error::UtfDataFormat`]
/// if an encoded string exceeds 65,535 bytes.
pub fn serial_version_uid(class_file: &ClassFile<'_>) -> Result<i64> {
    if is_enum_class(class_file) {
        return Ok(0);
    }
    if let Some(explicit) = explicit_serial_version_uid(class_file)? {
        return Ok(explicit);
    }
    if is_record_class(class_file) {
        return Ok(0);
    }
    compute_default_serial_version_uid(class_file)
}

/// Parses raw `.class` bytes and computes the effective `serialVersionUID` without requiring a
/// superclass hierarchy lookup.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if `bytes` is not a valid JVM class file, or
/// [`Error::UtfDataFormat`] if an encoded string exceeds 65,535 bytes.
pub fn serial_version_uid_from_bytes(bytes: &[u8]) -> Result<i64> {
    let class_file = ClassFile::from_slice(bytes)?;
    serial_version_uid(&class_file)
}

/// Formats a Java field declaration for `serial_version_uid`.
///
/// Example: `"private static final long serialVersionUID = -6849794470754667710L;"`
#[must_use]
pub fn format_declaration(serial_version_uid: i64) -> String {
    format!("private static final long serialVersionUID = {serial_version_uid}L;")
}

/// Formats a complete `OpenJDK` 25 `serialver` output line for `class_name` and
/// `serial_version_uid`.
///
/// Example: `"java.lang.String:    private static final long serialVersionUID = -6849794470754667710L;"`
#[must_use]
pub fn format_output(class_name: &str, serial_version_uid: i64) -> String {
    format!(
        "{class_name}:    {}",
        format_declaration(serial_version_uid)
    )
}

fn write_mutf8(buf: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    let len = u16::try_from(bytes.len()).map_err(|_| Error::UtfDataFormat(bytes.len()))?;
    buf.extend_from_slice(&len.to_be_bytes());
    buf.extend_from_slice(bytes);
    Ok(())
}

fn write_int(buf: &mut Vec<u8>, value: i32) {
    buf.extend_from_slice(&value.to_be_bytes());
}

fn replace_slash_with_dot(bytes: &[u8]) -> Cow<'_, [u8]> {
    if !bytes.contains(&b'/') {
        return Cow::Borrowed(bytes);
    }
    let replaced = bytes
        .iter()
        .map(|&b| if b == b'/' { b'.' } else { b })
        .collect();
    Cow::Owned(replaced)
}

fn cmp_mutf8_java(a: &[u8], b: &[u8]) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.cmp(b);
    }
    match (mutf8::to_utf16(a), mutf8::to_utf16(b)) {
        (Ok(ua), Ok(ub)) => ua.cmp(&ub),
        _ => a.cmp(b),
    }
}

fn sha1_to_suid(data: &[u8]) -> i64 {
    let digest = Sha1::digest(data);
    let mut bytes = [0u8; 8];
    for (slot, byte) in bytes.iter_mut().zip(digest.iter().copied()) {
        *slot = byte;
    }
    i64::from_le_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmp_mutf8_java_falls_back_to_byte_order_on_invalid_mutf8() {
        assert_eq!(cmp_mutf8_java(&[0xFF, 0x01], &[0xFF, 0x02]), Ordering::Less);
        assert_eq!(
            cmp_mutf8_java(&[0xFF, 0x02], &[0xFF, 0x01]),
            Ordering::Greater
        );
    }
}
