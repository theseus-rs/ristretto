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
