//! Pure-Rust JVM `.class` file transformations used by `jlink` plugins
//! (`--strip-debug` / `--strip-java-debug-attributes` and `--vendor-*` `VersionProps` patching).

use crate::error::{Error, Result};
use ristretto_classfile::ClassFile;
use ristretto_classfile::attributes::{Attribute, Instruction};

/// Strip Java debug attributes from a compiled `.class` file using `ristretto_classfile`.
///
/// Removes:
/// - Class-level `SourceFile` and `SourceDebugExtension`
/// - Method-level `MethodParameters`
/// - `Code`-level `LineNumberTable`, `LocalVariableTable`, and `LocalVariableTypeTable`
///
/// Returns `(output_bytes, modified)`. When no debug attributes are present, the original bytes
/// are returned untouched with `modified = false`.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if `bytes` cannot be parsed or re-serialized as a valid JVM
/// class file.
pub fn strip_debug_attributes(bytes: &[u8]) -> Result<(Vec<u8>, bool)> {
    let mut class_file = ClassFile::from_slice(bytes)?.into_owned();
    let mut modified = false;

    let before_class_attrs = class_file.attributes.len();
    class_file.attributes.retain(|attr| {
        !matches!(
            attr,
            Attribute::SourceFile { .. } | Attribute::SourceDebugExtension { .. }
        )
    });
    if class_file.attributes.len() != before_class_attrs {
        modified = true;
    }

    for method in &mut class_file.methods {
        let before_method_attrs = method.attributes.len();
        method
            .attributes
            .retain(|attr| !matches!(attr, Attribute::MethodParameters { .. }));
        if method.attributes.len() != before_method_attrs {
            modified = true;
        }

        for attr in &mut method.attributes {
            if let Attribute::Code { attributes, .. } = attr {
                let before_code_attrs = attributes.len();
                attributes.retain(|code_attr| {
                    !matches!(
                        code_attr,
                        Attribute::LineNumberTable { .. }
                            | Attribute::LocalVariableTable { .. }
                            | Attribute::LocalVariableTypeTable { .. }
                    )
                });
                if attributes.len() != before_code_attrs {
                    modified = true;
                }
            }
        }
    }

    if !modified {
        return Ok((bytes.to_vec(), false));
    }

    let mut out = Vec::with_capacity(bytes.len());
    class_file.to_bytes(&mut out)?;
    Ok((out, true))
}

/// Patch `java/lang/VersionProps.class` `<clinit>` string constants for `--vendor-version`,
/// `--vendor-bug-url`, and `--vendor-vm-bug-url`, matching `OpenJDK`'s `VersionPropsPlugin`.
///
/// Returns `(output_bytes, modified)`.
///
/// # Errors
///
/// Returns [`Error::ClassFile`] if the class file is malformed or cannot be re-serialized, or
/// [`Error::Plugin`] if constant pool indices cannot be represented.
pub fn patch_version_props(
    bytes: &[u8],
    vendor_version: Option<&str>,
    vendor_bug_url: Option<&str>,
    vendor_vm_bug_url: Option<&str>,
) -> Result<(Vec<u8>, bool)> {
    if vendor_version.is_none() && vendor_bug_url.is_none() && vendor_vm_bug_url.is_none() {
        return Ok((bytes.to_vec(), false));
    }

    let mut class_file = ClassFile::from_slice(bytes)?.into_owned();
    let mut modified = false;

    // Locate `<clinit>()V` index first so we can borrow constant_pool and method cleanly.
    let clinit_idx = class_file.methods.iter().position(|method| {
        let name = class_file
            .constant_pool
            .try_get_utf8(method.name_index)
            .ok()
            .map(|s| s.to_str_lossy());
        let desc = class_file
            .constant_pool
            .try_get_utf8(method.descriptor_index)
            .ok()
            .map(|s| s.to_str_lossy());
        name.as_deref() == Some("<clinit>") && desc.as_deref() == Some("()V")
    });

    let Some(clinit_idx) = clinit_idx else {
        return Ok((bytes.to_vec(), false));
    };

    // Pre-register replacement CONSTANT_String entries in the constant pool.
    let new_vendor_ver_idx = match vendor_version {
        Some(val) => Some(class_file.constant_pool.add_string(val)?),
        None => None,
    };
    let new_bug_url_idx = match vendor_bug_url {
        Some(val) => Some(class_file.constant_pool.add_string(val)?),
        None => None,
    };
    let new_vm_bug_url_idx = match vendor_vm_bug_url {
        Some(val) => Some(class_file.constant_pool.add_string(val)?),
        None => None,
    };

    // Determine target instruction positions to rewrite (must be straight-line `ldc`/`ldc_w`
    // immediately followed by `putstatic <field>`).
    let replacements = collect_version_prop_replacements(
        &class_file,
        clinit_idx,
        new_vendor_ver_idx,
        new_bug_url_idx,
        new_vm_bug_url_idx,
    );

    if replacements.is_empty() {
        return Ok((bytes.to_vec(), false));
    }

    if let Some(method) = class_file.methods.get_mut(clinit_idx) {
        for attr in &mut method.attributes {
            if let Attribute::Code {
                code, attributes, ..
            } = attr
                && apply_version_prop_replacements(code, attributes, &replacements)?
            {
                modified = true;
            }
        }
    }

    if !modified {
        return Ok((bytes.to_vec(), false));
    }

    let mut out = Vec::with_capacity(bytes.len() + 64);
    class_file.to_bytes(&mut out)?;
    Ok((out, true))
}

fn collect_version_prop_replacements(
    class_file: &ClassFile<'_>,
    clinit_idx: usize,
    new_vendor_ver_idx: Option<u16>,
    new_bug_url_idx: Option<u16>,
    new_vm_bug_url_idx: Option<u16>,
) -> Vec<(usize, u16)> {
    let mut replacements = Vec::new();
    let Some(method) = class_file.methods.get(clinit_idx) else {
        return replacements;
    };
    for attr in &method.attributes {
        if let Attribute::Code { code, .. } = attr {
            for pair_idx in 0..code.len().saturating_sub(1) {
                let is_ldc = matches!(
                    code.get(pair_idx),
                    Some(Instruction::Ldc(_) | Instruction::Ldc_w(_))
                );
                if !is_ldc {
                    continue;
                }
                let Some(Instruction::Putstatic(field_ref)) = code.get(pair_idx + 1) else {
                    continue;
                };
                let Ok((_, nat_idx)) = class_file.constant_pool.try_get_field_ref(*field_ref)
                else {
                    continue;
                };
                let Ok((name_idx, _)) = class_file.constant_pool.try_get_name_and_type(*nat_idx)
                else {
                    continue;
                };
                let Ok(field_name) = class_file.constant_pool.try_get_utf8(*name_idx) else {
                    continue;
                };
                let replacement = match field_name.to_str_lossy().as_ref() {
                    "VENDOR_VERSION" => new_vendor_ver_idx,
                    "VENDOR_URL_BUG" => new_bug_url_idx,
                    "VENDOR_URL_VM_BUG" => new_vm_bug_url_idx,
                    _ => None,
                };
                if let Some(str_idx) = replacement {
                    replacements.push((pair_idx, str_idx));
                }
            }
        }
    }
    replacements
}

fn apply_version_prop_replacements(
    code: &mut [Instruction],
    attributes: &mut [Attribute],
    replacements: &[(usize, u16)],
) -> Result<bool> {
    let old_offsets = compute_instruction_offsets(code)?;
    let mut deltas: Vec<(usize, isize)> = Vec::new();
    let mut modified = false;

    for &(inst_idx, str_idx) in replacements {
        if let Some(slot) = code.get_mut(inst_idx) {
            let old_size: isize = match slot {
                Instruction::Ldc(_) => 2,
                Instruction::Ldc_w(_) => 3,
                _ => continue,
            };
            let (new_inst, new_size): (Instruction, isize) =
                if let Ok(small) = u8::try_from(str_idx) {
                    (Instruction::Ldc(small), 2)
                } else {
                    (Instruction::Ldc_w(str_idx), 3)
                };
            *slot = new_inst;
            modified = true;
            if new_size != old_size
                && let Some(&old_pc) = old_offsets.get(inst_idx)
            {
                deltas.push((old_pc, new_size - old_size));
            }
        }
    }

    if !deltas.is_empty() {
        adjust_line_numbers(attributes, &deltas)?;
    }
    Ok(modified)
}

fn compute_instruction_offsets(code: &[Instruction]) -> Result<Vec<usize>> {
    let mut offsets = Vec::with_capacity(code.len());
    let mut pc = 0usize;
    for inst in code {
        offsets.push(pc);
        let encoded = Instruction::encode(std::slice::from_ref(inst))?;
        pc += encoded.len();
    }
    Ok(offsets)
}

fn adjust_line_numbers(attributes: &mut [Attribute], deltas: &[(usize, isize)]) -> Result<()> {
    for attr in attributes {
        if let Attribute::LineNumberTable { line_numbers, .. } = attr {
            for ln in line_numbers {
                let orig = usize::from(ln.start_pc);
                let mut shift = 0isize;
                for &(change_pc, delta) in deltas {
                    if orig > change_pc {
                        shift += delta;
                    }
                }
                let adjusted = orig
                    .checked_add_signed(shift)
                    .ok_or_else(|| Error::Plugin {
                        plugin: "vendor-info".to_string(),
                        message: "line number offset underflow while patching VersionProps"
                            .to_string(),
                    })?;
                ln.start_pc = u16::try_from(adjusted).map_err(|_| Error::Plugin {
                    plugin: "vendor-info".to_string(),
                    message: "line number offset overflow while patching VersionProps".to_string(),
                })?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::attributes::{LineNumber, LocalVariableTable};
    use ristretto_classfile::{
        ClassAccessFlags, Constant, ConstantPool, Field, FieldAccessFlags, FieldType, JAVA_25,
        Method, MethodAccessFlags,
    };

    fn minimal_class_bytes(with_clinit: bool, with_other_putstatic: bool) -> Result<Vec<u8>> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("java/lang/VersionProps")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let mut methods = Vec::new();
        let mut fields = Vec::new();

        if with_clinit {
            let clinit_name = cp.add_utf8("<clinit>")?;
            let clinit_desc = cp.add_utf8("()V")?;
            let code_name = cp.add_utf8("Code")?;
            let synth_name = cp.add_utf8("Synthetic")?;
            let mut code = Vec::new();

            if with_other_putstatic {
                let other_name = cp.add_utf8("OTHER_FIELD")?;
                let str_desc = cp.add_utf8("Ljava/lang/String;")?;
                let other_ref =
                    cp.add_field_ref(this_class, "OTHER_FIELD", "Ljava/lang/String;")?;
                let val_idx = cp.add_string("keep")?;
                let val_u8 =
                    u8::try_from(val_idx).map_err(|_| Error::InvalidModule("cp".to_string()))?;
                fields.push(Field {
                    access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
                    name_index: other_name,
                    descriptor_index: str_desc,
                    field_type: FieldType::Object("java/lang/String".into()),
                    attributes: Vec::new(),
                });
                code.push(Instruction::Ldc(val_u8));
                code.push(Instruction::Putstatic(other_ref));
            }
            code.push(Instruction::Return);

            methods.push(Method {
                access_flags: MethodAccessFlags::STATIC,
                name_index: clinit_name,
                descriptor_index: clinit_desc,
                attributes: vec![
                    Attribute::Synthetic {
                        name_index: synth_name,
                    },
                    Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code,
                        exception_table: Vec::new(),
                        attributes: Vec::new(),
                    },
                ],
            });
        }

        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::SUPER,
            this_class,
            super_class,
            interfaces: Vec::new(),
            fields,
            methods,
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;
        Ok(bytes)
    }

    #[test]
    fn test_patch_version_props_noop_cases() -> Result<()> {
        let no_clinit = minimal_class_bytes(false, false)?;
        let (out, changed) = patch_version_props(&no_clinit, None, None, None)?;
        assert!(!changed);
        assert_eq!(out, no_clinit);

        let (out, changed) = patch_version_props(&no_clinit, Some("v1"), None, None)?;
        assert!(!changed);
        assert_eq!(out, no_clinit);

        let empty_clinit = minimal_class_bytes(true, false)?;
        let (out, changed) = patch_version_props(&empty_clinit, None, Some("https://b"), None)?;
        assert!(!changed);
        assert_eq!(out, empty_clinit);

        let other_field = minimal_class_bytes(true, true)?;
        let (out, changed) = patch_version_props(&other_field, Some("v1"), None, None)?;
        assert!(!changed);
        assert_eq!(out, other_field);
        Ok(())
    }

    #[test]
    fn test_patch_version_props_shrink_ldc_w() -> Result<()> {
        // Build VersionProps using Ldc_w initially so replacing with a small CP string shrinks 3 -> 2 bytes.
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("java/lang/VersionProps")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let str_desc = cp.add_utf8("Ljava/lang/String;")?;
        let bug_name = cp.add_utf8("VENDOR_URL_BUG")?;
        let bug_ref = cp.add_field_ref(this_class, "VENDOR_URL_BUG", "Ljava/lang/String;")?;
        let orig_bug = cp.add_string("https://orig")?;
        let clinit_name = cp.add_utf8("<clinit>")?;
        let clinit_desc = cp.add_utf8("()V")?;
        let code_name = cp.add_utf8("Code")?;
        let synth_name = cp.add_utf8("Synthetic")?;
        let line_table_name = cp.add_utf8("LineNumberTable")?;
        let local_var_name = cp.add_utf8("LocalVariableTable")?;

        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::SUPER,
            this_class,
            super_class,
            interfaces: Vec::new(),
            fields: vec![Field {
                access_flags: FieldAccessFlags::PRIVATE | FieldAccessFlags::STATIC,
                name_index: bug_name,
                descriptor_index: str_desc,
                field_type: FieldType::Object("java/lang/String".into()),
                attributes: Vec::new(),
            }],
            methods: vec![Method {
                access_flags: MethodAccessFlags::STATIC,
                name_index: clinit_name,
                descriptor_index: clinit_desc,
                attributes: vec![
                    Attribute::Synthetic {
                        name_index: synth_name,
                    },
                    Attribute::Code {
                        name_index: code_name,
                        max_stack: 1,
                        max_locals: 0,
                        code: vec![
                            Instruction::Ldc_w(orig_bug),
                            Instruction::Putstatic(bug_ref),
                            Instruction::Return,
                        ],
                        exception_table: Vec::new(),
                        attributes: vec![
                            Attribute::LocalVariableTable {
                                name_index: local_var_name,
                                variables: Vec::<LocalVariableTable>::new(),
                            },
                            Attribute::LineNumberTable {
                                name_index: line_table_name,
                                line_numbers: vec![
                                    LineNumber {
                                        start_pc: 0,
                                        line_number: 1,
                                    },
                                    LineNumber {
                                        start_pc: 6,
                                        line_number: 2,
                                    },
                                ],
                            },
                        ],
                    },
                ],
            }],
            attributes: Vec::new(),
            code_source_url: None,
        };
        let mut bytes = Vec::new();
        cf.to_bytes(&mut bytes)?;

        let (patched, changed) = patch_version_props(&bytes, None, Some("https://new"), None)?;
        assert!(changed);
        let reparsed = ClassFile::from_slice(&patched)?;
        reparsed.verify()?;
        Ok(())
    }

    #[test]
    fn test_collect_apply_and_adjust_line_number_edge_cases() -> Result<()> {
        let mut cp = ConstantPool::default();
        let this_class = cp.add_class("java/lang/VersionProps")?;
        let super_class = cp.add_class("java/lang/Object")?;
        let utf8_idx = cp.add_utf8("not_a_field_ref")?;
        let int_idx = cp.add(Constant::Integer(7))?;
        let bad_nat_field_ref = cp.add(Constant::FieldRef {
            class_index: this_class,
            name_and_type_index: utf8_idx,
        })?;
        let bad_name_nat = cp.add(Constant::NameAndType {
            name_index: int_idx,
            descriptor_index: utf8_idx,
        })?;
        let bad_name_field_ref = cp.add(Constant::FieldRef {
            class_index: this_class,
            name_and_type_index: bad_name_nat,
        })?;
        let clinit_name = cp.add_utf8("<clinit>")?;
        let clinit_desc = cp.add_utf8("()V")?;
        let code_name = cp.add_utf8("Code")?;

        let cf = ClassFile {
            version: JAVA_25,
            constant_pool: cp,
            access_flags: ClassAccessFlags::SUPER,
            this_class,
            super_class,
            interfaces: Vec::new(),
            fields: Vec::new(),
            methods: vec![Method {
                access_flags: MethodAccessFlags::STATIC,
                name_index: clinit_name,
                descriptor_index: clinit_desc,
                attributes: vec![Attribute::Code {
                    name_index: code_name,
                    max_stack: 1,
                    max_locals: 0,
                    code: vec![
                        Instruction::Ldc(1),
                        Instruction::Putstatic(utf8_idx),
                        Instruction::Ldc(1),
                        Instruction::Putstatic(bad_nat_field_ref),
                        Instruction::Ldc(1),
                        Instruction::Putstatic(bad_name_field_ref),
                        Instruction::Return,
                    ],
                    exception_table: Vec::new(),
                    attributes: Vec::new(),
                }],
            }],
            attributes: Vec::new(),
            code_source_url: None,
        };

        assert_eq!(
            collect_version_prop_replacements(&cf, 99, Some(1), None, None),
            Vec::new()
        );
        assert_eq!(
            collect_version_prop_replacements(&cf, 0, Some(1), None, None),
            Vec::new()
        );

        let mut code = vec![Instruction::Return];
        let mut attrs = Vec::new();
        assert!(!apply_version_prop_replacements(
            &mut code,
            &mut attrs,
            &[(0, 1), (5, 1)]
        )?);

        // LineNumberTable underflow and overflow.
        let mut underflow_attrs = vec![Attribute::LineNumberTable {
            name_index: 1,
            line_numbers: vec![LineNumber {
                start_pc: 1,
                line_number: 10,
            }],
        }];
        let err = adjust_line_numbers(&mut underflow_attrs, &[(0, -5)])
            .expect_err("expected underflow error");
        assert!(matches!(err, Error::Plugin { message, .. } if message.contains("underflow")));

        let mut overflow_attrs = vec![Attribute::LineNumberTable {
            name_index: 1,
            line_numbers: vec![LineNumber {
                start_pc: u16::MAX,
                line_number: 10,
            }],
        }];
        let err = adjust_line_numbers(&mut overflow_attrs, &[(0, 1)])
            .expect_err("expected overflow error");
        assert!(matches!(err, Error::Plugin { message, .. } if message.contains("overflow")));
        Ok(())
    }
}
