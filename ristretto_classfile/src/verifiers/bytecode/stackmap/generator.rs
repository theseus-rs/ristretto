//! Generation of compact `StackMapTable` frames from inferred verification types.

use crate::attributes::{Attribute, AttributeKind, StackFrame, VerificationType as EncodedType};
use crate::verifiers::attributes::verify_retained_code_attributes;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::control_flow::CodeInfo;
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::inference::InferenceVerifier;
use crate::verifiers::bytecode::type_system::{ClassName, VerificationType};
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::verifiers::format;
use crate::{ClassFile, Constant, ConstantPool, JAVA_6, JavaStr, Method, Version};
use ahash::AHashMap;
use std::borrow::Cow;
use std::ops::Range;

/// Fixed front scan window sized for typical `javac`-compiled constant pools, where
/// commonly referenced classes appear near the start of the pool. Because this boundary
/// does not depend on pool length, duplicate selection stays stable when constants are
/// appended across rebuilds.
const CLASS_PREFIX_LIMIT: u16 = 128;

/// Configuration options controlling `StackMapTable` generation.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StackMapOptions {
    /// When `true`, runs backward local-slot liveness analysis and prunes dead non-parameter
    /// local slots at branch and exception-handler targets so emitted frames use compact
    /// `SameFrame`/`ChopFrame` deltas instead of retaining stale block-scoped locals.
    ///
    /// When `false` (the default), all inferred local variable types are retained verbatim.
    pub prune_dead_locals: bool,
}

impl StackMapOptions {
    /// Creates default generation options with dead-local pruning disabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            prune_dead_locals: false,
        }
    }

    /// Enables or disables dead non-parameter local pruning during frame generation.
    #[must_use]
    pub const fn with_prune_dead_locals(mut self, prune_dead_locals: bool) -> Self {
        self.prune_dead_locals = prune_dead_locals;
        self
    }
}

/// Rebuilds the `StackMapTable` for the method at `method_index` after editing its bytecode.
///
/// Infers frames from the method's `Code`, ignoring any existing stack map. All inferred local
/// variable types are retained verbatim (without dead-local pruning); use
/// [`compute_stack_map_with_options`] to control dead-local pruning explicitly. The new table
/// replaces the old one or is added if absent. If no explicit frames are needed, the table is
/// removed. This includes raw tables retained when upgrading a pre-Java 6 class. Native and
/// abstract methods without code are left unchanged. The caller must supply valid `max_stack`
/// and `max_locals`. Offsets in retained `Code` attributes must already match the edited
/// bytecode.
///
/// To rebuild tables for every method in a class while sharing a single constant-pool
/// lookup index, prefer [`compute_stack_maps`].
///
/// The constant pool and the method are updated together. On error the class
/// file is unchanged.
///
/// # Examples
///
/// ```
/// use ristretto_classfile::ClassFile;
/// use ristretto_classfile::verifiers::Result;
/// use ristretto_classfile::verifiers::bytecode::compute_stack_map;
/// use ristretto_classfile::verifiers::context::VerificationContext;
///
/// fn refresh_method<C: VerificationContext>(
///     class: &mut ClassFile<'_>,
///     method_index: usize,
///     context: &C,
/// ) -> Result<()> {
///     compute_stack_map(class, method_index, context)
/// }
/// ```
///
/// # Errors
///
/// Returns an error for an invalid method index or format, legacy `jsr`/`ret`
/// subroutines, failed inference, or a table that cannot be encoded in the
/// target class file. Explicit frames require Java 6 or later. Unreachable
/// blocks and unrepresentable constructor states report the bytecode offset.
pub fn compute_stack_map<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    method_index: usize,
    context: &C,
) -> Result<()> {
    compute_stack_map_with_options(class_file, method_index, context, StackMapOptions::new())
}

/// Rebuilds the `StackMapTable` for the method at `method_index` using the given [`StackMapOptions`].
///
/// Behaves identically to [`compute_stack_map`], except dead non-parameter local pruning is
/// controlled by `options.prune_dead_locals`.
///
/// # Errors
///
/// Returns an error for an invalid method index or format, legacy `jsr`/`ret` subroutines, failed
/// inference, or a table that cannot be encoded in the target class file; see [`compute_stack_map`].
pub fn compute_stack_map_with_options<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    method_index: usize,
    context: &C,
    options: StackMapOptions,
) -> Result<()> {
    let method = class_file.methods.get(method_index).ok_or_else(|| {
        VerifyError::ClassFormatError(format!(
            "Method index {method_index} out of bounds (len {})",
            class_file.methods.len()
        ))
    })?;
    // Check flags and static instruction constraints without validating stale frames.
    let info = format::verify_method_with_code_info(class_file, method)?;
    let mut encoder = StackMapEncoder::new(class_file)?;
    let Some(info) = info else {
        return Ok(());
    };
    let table = encoder.generate(class_file, method, info, context, options.prune_dead_locals)?;
    let pending = encoder.pending;

    // Inference borrows the class. Reborrow the method only after generation succeeds.
    apply_table(class_file, method_index, table);
    for constant in pending {
        class_file.constant_pool.push(constant);
    }
    Ok(())
}

/// Rebuilds the `StackMapTable` for every method in `class_file`.
///
/// Equivalent to calling [`compute_stack_map`] for each method (retaining all inferred local
/// variable types verbatim without dead-local pruning), except that all methods share one
/// constant-pool lookup index (matching `javac`-like whole-class compilation) and updates are
/// committed atomically: if any method fails, `class_file` is left unchanged.
///
/// To control dead-local pruning explicitly, use [`compute_stack_maps_with_options`].
///
/// # Examples
///
/// ```
/// use ristretto_classfile::ClassFile;
/// use ristretto_classfile::verifiers::Result;
/// use ristretto_classfile::verifiers::bytecode::compute_stack_maps;
/// use ristretto_classfile::verifiers::context::VerificationContext;
///
/// fn refresh_class<C: VerificationContext>(class: &mut ClassFile<'_>, context: &C) -> Result<()> {
///     compute_stack_maps(class, context)
/// }
/// ```
///
/// # Errors
///
/// Returns the first error encountered for any method; see [`compute_stack_map`].
pub fn compute_stack_maps<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    context: &C,
) -> Result<()> {
    compute_stack_maps_with_options(class_file, context, StackMapOptions::new())
}

/// Rebuilds the `StackMapTable` for every method in `class_file` using the given
/// [`StackMapOptions`].
///
/// Behaves identically to [`compute_stack_maps`], except dead non-parameter local pruning is
/// controlled by `options.prune_dead_locals`.
///
/// # Errors
///
/// Returns the first error encountered for any method; see [`compute_stack_map`].
pub fn compute_stack_maps_with_options<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    context: &C,
    options: StackMapOptions,
) -> Result<()> {
    let mut encoder = StackMapEncoder::new(class_file)?;
    let mut updates = Vec::with_capacity(class_file.methods.len());
    for (method_index, method) in class_file.methods.iter().enumerate() {
        let Some(info) = format::verify_method_with_code_info(class_file, method)? else {
            continue;
        };
        let table =
            encoder.generate(class_file, method, info, context, options.prune_dead_locals)?;
        updates.push((method_index, table));
    }
    let pending = encoder.pending;

    for (method_index, table) in updates {
        apply_table(class_file, method_index, table);
    }
    for constant in pending {
        class_file.constant_pool.push(constant);
    }
    Ok(())
}

/// Rebuilds the `StackMapTable` for only the specified `method_indices` in `class_file`, sharing
/// a single constant-pool lookup index across all selected methods while leaving unselected
/// methods untouched.
///
/// Unlike [`compute_stack_map`] and [`compute_stack_maps`], this function enables dead
/// non-parameter local pruning (`StackMapOptions::new().with_prune_dead_locals(true)`) so
/// compiler-emitted bytecode with block-scoped temporaries encodes compact
/// `SameFrame`/`ChopFrame` deltas instead of retaining stale locals. Use
/// [`compute_stack_maps_for_methods_with_options`] to choose whether dead locals are pruned.
///
/// Duplicate indices in `method_indices` are processed only once (in first-seen order).
/// Updates are committed atomically: if any selected method fails, `class_file` is left unchanged.
///
/// # Errors
///
/// Returns an error if any index is out of bounds or any selected method fails verification or
/// stack-map generation; see [`compute_stack_map`].
pub fn compute_stack_maps_for_methods<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    method_indices: &[usize],
    context: &C,
) -> Result<()> {
    compute_stack_maps_for_methods_with_options(
        class_file,
        method_indices,
        context,
        StackMapOptions::new().with_prune_dead_locals(true),
    )
}

/// Rebuilds the `StackMapTable` for only the specified `method_indices` using `options`.
///
/// Shares a single constant-pool lookup index across all selected methods while leaving unselected
/// methods untouched. Duplicate indices in `method_indices` are processed only once (in first-seen
/// order). Updates are committed atomically: if any selected method fails, `class_file` is left
/// unchanged.
///
/// # Errors
///
/// Returns an error if any index is out of bounds or any selected method fails verification or
/// stack-map generation; see [`compute_stack_map`].
pub fn compute_stack_maps_for_methods_with_options<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    method_indices: &[usize],
    context: &C,
    options: StackMapOptions,
) -> Result<()> {
    if method_indices.is_empty() {
        return Ok(());
    }
    let method_count = class_file.methods.len();
    let mut seen = if method_indices.len() > 1 {
        vec![false; method_count]
    } else {
        Vec::new()
    };
    let mut encoder = StackMapEncoder::new(class_file)?;
    let mut updates = Vec::with_capacity(method_indices.len().min(method_count));
    for &method_index in method_indices {
        let method = class_file.methods.get(method_index).ok_or_else(|| {
            VerifyError::ClassFormatError(format!(
                "Method index {method_index} out of bounds (len {method_count})"
            ))
        })?;
        if let Some(visited) = seen.get_mut(method_index) {
            if *visited {
                continue;
            }
            *visited = true;
        }
        let Some(info) = format::verify_method_with_code_info(class_file, method)? else {
            continue;
        };
        let table =
            encoder.generate(class_file, method, info, context, options.prune_dead_locals)?;
        updates.push((method_index, table));
    }
    let pending = encoder.pending;

    for (method_index, table) in updates {
        apply_table(class_file, method_index, table);
    }
    for constant in pending {
        class_file.constant_pool.push(constant);
    }
    Ok(())
}

fn is_table_name(pool: &ConstantPool<'_>, index: u16) -> bool {
    matches!(pool.get(index), Some(Constant::Utf8(name)) if name.as_bytes() == AttributeKind::StackMapTable.name().as_bytes())
}

fn is_replaceable_table(attribute: &Attribute, pool: &ConstantPool<'_>, version: Version) -> bool {
    match attribute {
        Attribute::StackMapTable { .. } => true,
        // Older readers preserve this attribute as raw bytes until the version is raised.
        Attribute::Unknown { name_index, .. } => {
            version >= JAVA_6 && is_table_name(pool, *name_index)
        }
        _ => false,
    }
}

/// Ensure the post-update `Code.attributes` count fits in the class-file `u2` length
/// before any mutation occurs, including when replacing a table in an overfull vector.
fn validate_install_capacity(
    attributes: &[Attribute],
    has_table: bool,
    pool: &ConstantPool<'_>,
    version: Version,
) -> Result<()> {
    let retained = attributes
        .iter()
        .filter(|attribute| !is_replaceable_table(attribute, pool, version))
        .count();
    u16::try_from(retained + usize::from(has_table))?;
    Ok(())
}

/// Keep the first table's position and remove any duplicate or obsolete tables.
fn apply_table(class_file: &mut ClassFile<'_>, method_index: usize, mut table: Option<Attribute>) {
    let pool = &class_file.constant_pool;
    let version = class_file.version;
    let Some(attributes) = class_file.methods.get_mut(method_index).and_then(|method| {
        method.attributes.iter_mut().find_map(|attr| match attr {
            Attribute::Code { attributes, .. } => Some(attributes),
            _ => None,
        })
    }) else {
        return;
    };
    attributes.retain_mut(|attribute| {
        if !is_replaceable_table(attribute, pool, version) {
            return true;
        }
        if let Some(replacement) = table.take() {
            *attribute = replacement;
            true
        } else {
            false
        }
    });
    if let Some(table) = table {
        attributes.push(table);
    }
}

/// Long and double use one verification type but occupy two slots.
fn compact_slots(slots: &[VerificationType]) -> Vec<&VerificationType> {
    let mut types = Vec::with_capacity(slots.len());
    let mut slots = slots.iter().peekable();
    while let Some(ty) = slots.next() {
        types.push(ty);
        if ty.is_category2() {
            slots.next_if_eq(&&VerificationType::Top);
        }
    }
    types
}

fn compact_locals(slots: &[VerificationType]) -> Vec<&VerificationType> {
    let mut locals = compact_slots(slots);
    while locals.last() == Some(&&VerificationType::Top) {
        locals.pop();
    }
    locals
}

/// Compare inferred types before resolving any constant pool indices. New
/// constants are staged so a failed frame cannot leave partial pool updates.
struct StackMapEncoder<'a> {
    pool: &'a ConstantPool<'a>,
    header_classes: [u16; 2],
    prefix_class_slots: Range<u16>,
    suffix_class_slots: Range<u16>,
    utf8_slots: Range<u16>,
    table_name: Option<u16>,
    classes: AHashMap<Cow<'a, JavaStr>, u16>,
    utf8s: AHashMap<&'a [u8], u16>,
    name_cache: AHashMap<&'a JavaStr, ClassName>,
    pending: Vec<Constant<'static>>,
}

impl<'a> StackMapEncoder<'a> {
    fn new(class_file: &'a ClassFile<'a>) -> Result<Self> {
        let pool = &class_file.constant_pool;
        let end = u16::try_from(pool.len() + 1)?;
        let split = end.min(CLASS_PREFIX_LIMIT.saturating_add(1));
        Ok(Self {
            pool,
            header_classes: [class_file.this_class, class_file.super_class],
            prefix_class_slots: 1..split,
            suffix_class_slots: split..end,
            utf8_slots: 1..end,
            table_name: None,
            classes: AHashMap::default(),
            utf8s: AHashMap::default(),
            name_cache: AHashMap::default(),
            pending: Vec::new(),
        })
    }

    fn generate<C: VerificationContext>(
        &mut self,
        class_file: &'a ClassFile<'a>,
        method: &Method,
        info: CodeInfo,
        context: &C,
        prune_dead_locals: bool,
    ) -> Result<Option<Attribute>> {
        let Some((body, attributes)) = method.attributes.iter().find_map(|attr| match attr {
            Attribute::Code { attributes, .. } => Some((attr, attributes)),
            _ => None,
        }) else {
            return Ok(None);
        };
        if class_file.constant_pool.try_get_utf8(body.name_index())? != AttributeKind::Code.name() {
            return Err(VerifyError::ClassFormatError(
                "Attribute name index disagrees with its contents".to_string(),
            ));
        }
        format::verify_code_metadata(class_file, body, &info, false)?;
        verify_retained_code_attributes(class_file, method, attributes, info.code_length())?;
        let config = VerifierConfig::default();
        let name_cache = std::mem::take(&mut self.name_cache);
        let mut verifier = InferenceVerifier::with_code_info_and_cache(
            class_file,
            method,
            context,
            &config,
            Some(info),
            name_cache,
        )?;
        let inferred_res = if prune_dead_locals {
            verifier.infer_stack_map_frames_pruned()
        } else {
            verifier.infer_stack_map_frames()
        };
        self.name_cache = verifier.into_name_cache();
        let inferred = inferred_res?;
        let Some((initial, entries)) = inferred else {
            validate_install_capacity(
                attributes,
                false,
                &class_file.constant_pool,
                class_file.version,
            )?;
            return Ok(None);
        };
        if class_file.version < JAVA_6 {
            return Err(VerifyError::ClassFormatError(
                "StackMapTable requires Java 6 or later".to_string(),
            ));
        }
        validate_install_capacity(
            attributes,
            true,
            &class_file.constant_pool,
            class_file.version,
        )?;
        let name_index = self.table_name_index(attributes)?;
        let frames = self.encode_frames(&initial, &entries)?;
        Ok(Some(Attribute::StackMapTable { name_index, frames }))
    }

    fn table_name_index(&mut self, attributes: &[Attribute]) -> Result<u16> {
        // Prefer the method's original index. Otherwise check the fixed front window
        // (typical javac layout) and then the tail (recently appended constants).
        if let Some(index) = attributes
            .iter()
            .map(Attribute::name_index)
            .find(|&index| is_table_name(self.pool, index))
        {
            return Ok(index);
        }
        if let Some(index) = self.table_name {
            return Ok(index);
        }
        let name = AttributeKind::StackMapTable.name();
        let end = self.utf8_slots.end;
        let split = end.min(CLASS_PREFIX_LIMIT.saturating_add(1));
        if let Some(index) = (1..split)
            .chain((split..end).rev())
            .find(|&index| is_table_name(self.pool, index))
        {
            self.table_name = Some(index);
            return Ok(index);
        }
        let index = self.stage(Constant::utf8(name))?;
        self.table_name = Some(index);
        self.utf8s.insert(name.as_bytes(), index);
        Ok(index)
    }

    fn encode_frames(
        &mut self,
        initial: &Frame,
        entries: &[(u16, Frame)],
    ) -> Result<Vec<StackFrame>> {
        let mut frames = Vec::with_capacity(entries.len());
        let mut previous_locals = compact_locals(&initial.locals);
        let mut next_offset = 0;
        for (offset, frame) in entries {
            // The JVM derives flagThisUninit from the encoded locals. An operand
            // stack alias alone cannot preserve it after local 0 is invalidated.
            if frame.this_uninitialized
                && !frame.locals.contains(&VerificationType::UninitializedThis)
            {
                return Err(VerifyError::VerifyError(format!(
                    "Cannot encode uninitialized this in stack map at offset {offset}"
                )));
            }
            let locals = compact_locals(&frame.locals);
            let stack = compact_slots(&frame.stack);
            frames.push(self.encode_frame(
                offset - next_offset,
                &previous_locals,
                &locals,
                &stack,
            )?);
            previous_locals = locals;
            // Entries are strictly ordered instruction starts below code_length.
            next_offset = offset + 1;
        }

        Ok(frames)
    }

    fn inspect_class_slot(&mut self, index: u16, name: &JavaStr) -> Result<bool> {
        if let Some(Constant::Class(name_index)) = self.pool.get(index) {
            let class = self.pool.try_get_utf8(*name_index)?;
            if !self.header_classes.contains(&index) {
                self.classes.entry(Cow::Borrowed(class)).or_insert(index);
            }
            return Ok(class == name);
        }
        Ok(false)
    }

    fn class_index(&mut self, name: &JavaStr) -> Result<u16> {
        // CONSTANT_Utf8 stores the modified UTF-8 byte length in a u2.
        u16::try_from(name.as_bytes().len())?;
        // Prefer the header even if a previous lookup cached a duplicate.
        // Common references then need no index allocation.
        for index in self.header_classes {
            if self
                .pool
                .try_get_class(index)
                .is_ok_and(|class| class == name)
            {
                return Ok(index);
            }
        }
        if let Some(&index) = self.classes.get(name) {
            return Ok(index);
        }
        // Check the fixed front window first (typical javac layout), then scan
        // backwards from the tail so recently appended constants are also cheap.
        while let Some(index) = self.prefix_class_slots.next() {
            if self.inspect_class_slot(index, name)? {
                return Ok(index);
            }
        }
        while let Some(index) = self.suffix_class_slots.next_back() {
            if self.inspect_class_slot(index, name)? {
                return Ok(index);
            }
        }
        let utf8_index = self.class_name_index(name)?;
        let index = self.stage(Constant::Class(utf8_index))?;
        self.classes.insert(Cow::Owned(name.to_owned()), index);
        Ok(index)
    }

    /// Only a missing Class constant needs a separate search for its UTF-8 name.
    fn class_name_index(&mut self, name: &JavaStr) -> Result<u16> {
        if let Some(&index) = self.utf8s.get(name.as_bytes()) {
            return Ok(index);
        }
        for index in self.utf8_slots.by_ref() {
            if let Some(Constant::Utf8(value)) = self.pool.get(index) {
                self.utf8s.entry(value.as_bytes()).or_insert(index);
                if value.as_ref() == name {
                    return Ok(index);
                }
            }
        }
        self.stage(Constant::Utf8(Cow::Owned(name.to_owned())))
    }

    fn stage(&mut self, constant: Constant<'static>) -> Result<u16> {
        // Both Utf8 and Class take one slot. The count includes reserved slot 0.
        let count = u16::try_from(self.pool.len() + self.pending.len() + 2)?;
        self.pending.push(constant);
        Ok(count - 1)
    }

    fn encode_type(&mut self, ty: &VerificationType) -> Result<EncodedType> {
        Ok(match ty {
            VerificationType::Top => EncodedType::Top,
            VerificationType::Integer
            | VerificationType::Boolean
            | VerificationType::Byte
            | VerificationType::Char
            | VerificationType::Short => EncodedType::Integer,
            VerificationType::Float => EncodedType::Float,
            VerificationType::Long => EncodedType::Long,
            VerificationType::Double => EncodedType::Double,
            VerificationType::Null => EncodedType::Null,
            VerificationType::UninitializedThis => EncodedType::UninitializedThis,
            VerificationType::Uninitialized(offset) => {
                EncodedType::Uninitialized { offset: *offset }
            }
            VerificationType::Object(name) => EncodedType::Object {
                cpool_index: self.class_index(name.as_java_str())?,
            },
            VerificationType::Array(_) => {
                let descriptor = ty.to_descriptor().ok_or_else(|| {
                    VerifyError::VerifyError(format!(
                        "Cannot encode array verification type {ty} in StackMapTable"
                    ))
                })?;
                EncodedType::Object {
                    cpool_index: self.class_index(descriptor.as_java_str())?,
                }
            }
            VerificationType::ReturnAddress(_) => {
                return Err(VerifyError::VerifyError(
                    "ReturnAddress cannot be encoded in StackMapTable".to_string(),
                ));
            }
        })
    }

    fn encode_types(&mut self, types: &[&VerificationType]) -> Result<Vec<EncodedType>> {
        types.iter().map(|ty| self.encode_type(ty)).collect()
    }

    fn encode_frame(
        &mut self,
        offset_delta: u16,
        previous: &[&VerificationType],
        locals: &[&VerificationType],
        stack: &[&VerificationType],
    ) -> Result<StackFrame> {
        if locals == previous {
            if stack.is_empty() {
                return Ok(
                    if let Ok(frame_type @ 0..=63) = u8::try_from(offset_delta) {
                        StackFrame::SameFrame { frame_type }
                    } else {
                        StackFrame::SameFrameExtended {
                            frame_type: 251,
                            offset_delta,
                        }
                    },
                );
            }
            if let [item] = stack {
                let stack = [self.encode_type(item)?];
                return Ok(if let Ok(delta @ 0..=63) = u8::try_from(offset_delta) {
                    StackFrame::SameLocals1StackItemFrame {
                        frame_type: 64 + delta,
                        stack,
                    }
                } else {
                    StackFrame::SameLocals1StackItemFrameExtended {
                        frame_type: 247,
                        offset_delta,
                        stack,
                    }
                });
            }
        }

        if stack.is_empty() {
            if let Some(removed) = previous.strip_prefix(locals)
                && let Ok(count @ 1..=3) = u8::try_from(removed.len())
            {
                return Ok(StackFrame::ChopFrame {
                    frame_type: 251 - count,
                    offset_delta,
                });
            }
            if let Some(added) = locals.strip_prefix(previous)
                && let Ok(count @ 1..=3) = u8::try_from(added.len())
            {
                return Ok(StackFrame::AppendFrame {
                    frame_type: 251 + count,
                    offset_delta,
                    locals: self.encode_types(added)?,
                });
            }
        }

        Ok(StackFrame::FullFrame {
            frame_type: 255,
            offset_delta,
            locals: self.encode_types(locals)?,
            stack: self.encode_types(stack)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attributes::Instruction::{
        self, Aconst_null, Aload_0, Aload_1, Areturn, Astore_0, Astore_1, Athrow, Dconst_0, Dup,
        Fconst_0, Goto, Iconst_0, Ifeq, Ifnull, Invokespecial, Istore_1, Jsr, Lconst_0,
        Lookupswitch, Lreturn, Lstore_1, New, Newarray, Nop, Pop, Pop2, Ret, Return, Tableswitch,
    };
    use crate::attributes::{
        ArrayType, ExceptionTableEntry, LineNumber, LocalVariableTable, LookupSwitch, TableSwitch,
    };
    use crate::verifiers::bytecode::control_flow::CODE_INFO_BUILDS;
    use crate::verifiers::bytecode::handlers::test_utils::MockContext;
    use crate::verifiers::bytecode::{
        VerificationPath, compute_stack_map, compute_stack_maps, verify_class,
    };
    use crate::{CONSTRUCTOR_NAME, ClassAccessFlags, JAVA_5, JAVA_21, MethodAccessFlags};

    const CONTEXT: MockContext = MockContext::PERMISSIVE;

    fn fixture(descriptor: &str, code: Vec<Instruction>) -> ClassFile<'static> {
        let mut class = without_table(descriptor, code);
        let name_index = class.constant_pool.add_utf8("StackMapTable").unwrap();
        method_code(&mut class.methods[0])
            .attributes
            .push(Attribute::StackMapTable {
                name_index,
                frames: vec![],
            });
        class
    }

    fn without_table(descriptor: &str, code: Vec<Instruction>) -> ClassFile<'static> {
        let mut class = ClassFile {
            version: JAVA_21,
            access_flags: ClassAccessFlags::PUBLIC,
            ..ClassFile::default()
        };
        let pool = &mut class.constant_pool;
        class.this_class = pool.add_class("Generated").unwrap();
        class.super_class = pool.add_class("java/lang/Object").unwrap();
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: pool.add_utf8("run").unwrap(),
            descriptor_index: pool.add_utf8(descriptor).unwrap(),
            attributes: vec![Attribute::Code {
                name_index: pool.add_utf8("Code").unwrap(),
                max_stack: 5,
                max_locals: 5,
                code,
                exception_table: vec![],
                attributes: vec![],
            }],
        });
        class
    }

    struct MethodCode<'a> {
        code: &'a mut Vec<Instruction>,
        exception_table: &'a mut Vec<ExceptionTableEntry>,
        attributes: &'a mut Vec<Attribute>,
    }

    fn method_code(method: &mut Method) -> MethodCode<'_> {
        method
            .attributes
            .iter_mut()
            .find_map(|attr| match attr {
                Attribute::Code {
                    code,
                    exception_table,
                    attributes,
                    ..
                } => Some(MethodCode {
                    code,
                    exception_table,
                    attributes,
                }),
                _ => None,
            })
            .unwrap()
    }

    fn constructor(instructions: impl FnOnce(u16) -> Vec<Instruction>) -> ClassFile<'static> {
        let mut class = fixture("()V", vec![]);
        let init = class
            .constant_pool
            .add_method_ref(class.super_class, CONSTRUCTOR_NAME, "()V")
            .unwrap();
        let method = &mut class.methods[0];
        method.access_flags = MethodAccessFlags::PUBLIC;
        method.name_index = class.constant_pool.add_utf8(CONSTRUCTOR_NAME).unwrap();
        *method_code(method).code = instructions(init);
        class
    }

    fn catch_all(class: &mut ClassFile<'_>, range_pc: Range<u16>, handler_pc: u16) {
        method_code(&mut class.methods[0])
            .exception_table
            .push(ExceptionTableEntry {
                range_pc,
                handler_pc,
                catch_type: 0,
            });
    }

    /// Exercise the public API, the on-disk encoding, and the strict stack map verifier.
    fn round_trip(class: &mut ClassFile<'_>) -> Vec<StackFrame> {
        compute_stack_map(class, 0, &CONTEXT).unwrap();
        let mut bytes = Vec::new();
        class.to_bytes(&mut bytes).unwrap();
        let mut parsed = ClassFile::from_bytes(&bytes).unwrap();
        assert_eq!(parsed.methods, class.methods);
        let results = verify_class(&parsed, &CONTEXT, &VerifierConfig::strict()).unwrap();
        assert_eq!(results[0].path_used, VerificationPath::FastPath);
        compute_stack_map(&mut parsed, 0, &CONTEXT).unwrap();
        assert_eq!(&parsed, class);
        method_code(&mut parsed.methods[0])
            .attributes
            .iter()
            .find_map(|attr| match attr {
                Attribute::StackMapTable { frames, .. } => Some(frames.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn adds_table_to_selected_method_and_reuses_its_name() {
        let mut class = without_table("()V", vec![Goto(3), Return]);
        let first = class.methods[0].clone();
        let mut second = first.clone();
        second.name_index = class.constant_pool.add_utf8("other").unwrap();
        class.methods.push(second);
        let old_len = class.constant_pool.len();
        compute_stack_map(&mut class, 1, &CONTEXT).unwrap();
        assert_eq!(class.methods[0], first);
        let name_index = u16::try_from(old_len + 1).unwrap();
        assert_eq!(
            class.constant_pool.try_get_utf8(name_index).unwrap(),
            "StackMapTable"
        );
        let frames = vec![StackFrame::SameFrame { frame_type: 3 }];
        assert_eq!(
            method_code(&mut class.methods[1]).attributes,
            &[Attribute::StackMapTable {
                name_index,
                frames: frames.clone()
            }]
        );
        assert_eq!(round_trip(&mut class), frames);
        assert_eq!(class.constant_pool.len(), old_len + 1);
    }

    #[test]
    fn rejects_stale_line_numbers_without_installing_a_table() {
        let mut class = without_table("()V", vec![Nop, Return]);
        let lines = Attribute::LineNumberTable {
            name_index: class.constant_pool.add_utf8("LineNumberTable").unwrap(),
            line_numbers: vec![LineNumber {
                start_pc: 1,
                line_number: 42,
            }],
        };
        let body = method_code(&mut class.methods[0]);
        body.attributes.push(lines);
        body.code[0] = Goto(3);
        let before = class.clone();
        assert_eq!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::InvalidInstructionOffset(1))
        );
        assert_eq!(class, before);
        // Ordinary verification must reject the same offset with a valid map.
        method_code(&mut class.methods[0])
            .attributes
            .push(Attribute::StackMapTable {
                name_index: class.constant_pool.add_utf8("StackMapTable").unwrap(),
                frames: vec![StackFrame::SameFrame { frame_type: 3 }],
            });
        assert_eq!(
            verify_class(&class, &CONTEXT, &VerifierConfig::strict()).unwrap_err(),
            VerifyError::InvalidInstructionOffset(1)
        );
    }

    #[test]
    fn rejects_annotations_referencing_a_removed_handler() {
        use crate::attributes::{TargetType, TypeAnnotation};
        let mut class = fixture("()V", vec![Return]);
        let annotations = Attribute::RuntimeVisibleTypeAnnotations {
            name_index: class
                .constant_pool
                .add_utf8("RuntimeVisibleTypeAnnotations")
                .unwrap(),
            type_annotations: vec![TypeAnnotation {
                target_type: TargetType::Catch {
                    target_type: 0x42,
                    exception_table_index: 0,
                },
                type_index: class.constant_pool.add_utf8("LMarker;").unwrap(),
                type_path: vec![],
                elements: vec![],
            }],
        };
        method_code(&mut class.methods[0])
            .attributes
            .push(annotations);
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::VerificationError { .. })
        ));
        assert_eq!(class, before);
    }

    #[test]
    fn validates_retained_local_ranges_even_when_removing_a_table() {
        let mut class = fixture("(I)V", vec![Instruction::Sipush(0), Pop, Return]);
        let local = LocalVariableTable {
            start_pc: 0,
            length: 2,
            name_index: class.constant_pool.add_utf8("x").unwrap(),
            descriptor_index: class.constant_pool.add_utf8("I").unwrap(),
            index: 0,
        };
        let name_index = class.constant_pool.add_utf8("LocalVariableTable").unwrap();
        let attributes = method_code(&mut class.methods[0]).attributes;
        attributes.push(Attribute::LocalVariableTable {
            name_index,
            variables: vec![local.clone()],
        });
        let before = class.clone();
        assert_eq!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::InvalidInstructionOffset(2))
        );
        assert_eq!(class, before);
        // A range may end exactly at code_length.
        method_code(&mut class.methods[0]).attributes[1] = Attribute::LocalVariableTable {
            name_index,
            variables: vec![LocalVariableTable { length: 5, ..local }],
        };
        assert_eq!(round_trip(&mut class), Vec::<StackFrame>::new());
    }

    #[test]
    fn replaces_stale_tables_in_place_preserving_other_attributes() {
        let mut class = without_table("()V", vec![Goto(3), Return]);
        let deprecated = Attribute::Deprecated {
            name_index: class.constant_pool.add_utf8("Deprecated").unwrap(),
        };
        let lines = Attribute::LineNumberTable {
            name_index: class.constant_pool.add_utf8("LineNumberTable").unwrap(),
            line_numbers: vec![],
        };
        let stale = Attribute::StackMapTable {
            name_index: 0,
            frames: vec![StackFrame::SameFrame { frame_type: 42 }],
        };
        class.methods[0].attributes.insert(0, deprecated.clone());
        method_code(&mut class.methods[0]).attributes.extend([
            lines.clone(),
            stale.clone(),
            lines.clone(),
            stale,
        ]);
        let expected = vec![StackFrame::SameFrame { frame_type: 3 }];
        assert_eq!(round_trip(&mut class), expected);
        assert_eq!(class.methods[0].attributes[0], deprecated);
        let attributes = method_code(&mut class.methods[0]).attributes;
        assert_eq!(attributes.len(), 3);
        assert_eq!(attributes[0], lines);
        assert_eq!(attributes[2], lines);
    }

    #[test]
    fn replaces_or_removes_raw_stack_maps_after_a_version_upgrade() {
        for (code, expected) in [
            (
                vec![Goto(3), Return],
                vec![StackFrame::SameFrame { frame_type: 3 }],
            ),
            (vec![Return], vec![]),
        ] {
            let mut legacy = fixture("()V", code);
            legacy.version = JAVA_5;
            let custom = Attribute::Unknown {
                name_index: legacy.constant_pool.add_utf8("Custom").unwrap(),
                info: vec![1, 2, 3],
            };
            method_code(&mut legacy.methods[0])
                .attributes
                .push(custom.clone());
            let mut bytes = Vec::new();
            legacy.to_bytes(&mut bytes).unwrap();
            let mut class = ClassFile::from_bytes(&bytes).unwrap();
            let raw = &method_code(&mut class.methods[0]).attributes[0];
            assert!(matches!(raw, Attribute::Unknown { .. }));
            let name_index = raw.name_index();

            if expected.is_empty() {
                // The raw attribute is still opaque while targeting Java 5.
                let before = class.clone();
                compute_stack_map(&mut class, 0, &CONTEXT).unwrap();
                assert_eq!(class, before);
            }
            class.version = JAVA_21;
            assert_eq!(round_trip(&mut class), expected);
            assert_eq!(class.constant_pool, legacy.constant_pool);
            let mut attributes = vec![];
            if !expected.is_empty() {
                attributes.push(Attribute::StackMapTable {
                    name_index,
                    frames: expected,
                });
            }
            attributes.push(custom);
            assert_eq!(*method_code(&mut class.methods[0]).attributes, attributes);
        }
    }

    #[test]
    fn reuses_the_existing_table_name_when_the_pool_has_duplicates() {
        let mut class = fixture("()V", vec![Goto(3), Return]);
        let name_index = class.constant_pool.add_utf8("StackMapTable").unwrap();
        let frames = vec![StackFrame::SameFrame { frame_type: 3 }];
        method_code(&mut class.methods[0]).attributes[0] = Attribute::StackMapTable {
            name_index,
            frames: frames.clone(),
        };
        let before = class.clone();
        assert_eq!(round_trip(&mut class), frames);
        assert_eq!(class, before);
    }

    #[test]
    fn removes_obsolete_table_without_adding_constants() {
        let mut class = without_table("()V", vec![Return]);
        let before = class.clone();
        assert_eq!(round_trip(&mut class), Vec::<StackFrame>::new());
        assert_eq!(class, before);
        method_code(&mut class.methods[0])
            .attributes
            .push(Attribute::StackMapTable {
                name_index: 0,
                frames: vec![StackFrame::SameFrame { frame_type: 3 }],
            });
        assert_eq!(round_trip(&mut class), Vec::<StackFrame>::new());
        assert_eq!(class, before);
    }

    #[test]
    fn validates_code_count_and_skips_methods_without_bodies() {
        let mut class = fixture("()V", vec![Return]);
        let duplicate = class.methods[0].attributes[0].clone();
        class.methods[0].attributes.push(duplicate);
        let before = class.clone();
        assert!(compute_stack_map(&mut class, 0, &CONTEXT).is_err());
        assert_eq!(class, before);
        for flag in [MethodAccessFlags::NATIVE, MethodAccessFlags::ABSTRACT] {
            let mut class = fixture("()V", vec![Return]);
            class.methods[0].access_flags = MethodAccessFlags::PUBLIC | flag;
            assert!(compute_stack_map(&mut class, 0, &CONTEXT).is_err());
            class.methods[0].attributes.clear();
            let before = class.clone();
            compute_stack_map(&mut class, 0, &CONTEXT).unwrap();
            assert_eq!(class, before);
        }
    }

    #[test]
    fn rejects_invalid_invokeinterface_count_without_mutation() {
        let mut class = without_table("(Ljava/lang/Runnable;)V", vec![]);
        let runnable = class.constant_pool.add_class("java/lang/Runnable").unwrap();
        let run = class
            .constant_pool
            .add_interface_method_ref(runnable, "run", "()V")
            .unwrap();
        // Runnable.run takes only the receiver, so a count of two is invalid.
        method_code(&mut class.methods[0]).code.extend([
            Aload_0,
            Instruction::Invokeinterface(run, 2),
            Goto(3),
            Return,
        ]);
        let before = class.clone();
        let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
        assert!(error.to_string().contains("invokeinterface count"));
        assert_eq!(class, before);
    }

    #[test]
    fn rejects_conflicting_method_access_flags_without_mutation() {
        let mut class = fixture("()V", vec![Goto(3), Return]);
        class.methods[0].access_flags |= MethodAccessFlags::PRIVATE;
        let before = class.clone();
        assert_eq!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::InvalidMethodAccessFlags(
                class.methods[0].access_flags.bits()
            ))
        );
        assert_eq!(class, before);
    }

    #[test]
    fn explicit_tables_require_java_6() {
        let mut class = without_table("()V", vec![Goto(3), Return]);
        class.version = JAVA_5;
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::ClassFormatError(_))
        ));
        assert_eq!(class, before);
        class.version = JAVA_6;
        assert_eq!(
            round_trip(&mut class),
            vec![StackFrame::SameFrame { frame_type: 3 }]
        );
    }

    #[test]
    fn failed_insertion_preserves_method_and_pool() {
        let mut class = without_table("([I)V", vec![Aload_0, Goto(3), Pop, Return]);
        let lines = Attribute::LineNumberTable {
            name_index: class.constant_pool.add_utf8("LineNumberTable").unwrap(),
            line_numbers: vec![],
        };
        method_code(&mut class.methods[0])
            .attributes
            .resize(usize::from(u16::MAX), lines);
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::TryFromIntError(_))
        ));
        assert_eq!(class, before);

        method_code(&mut class.methods[0]).attributes.clear();
        // Enough space for the array type alone, but not the attribute name as well.
        while class.constant_pool.len() < usize::from(u16::MAX) - 3 {
            class.constant_pool.add(Constant::Integer(1)).unwrap();
        }
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::TryFromIntError(_))
        ));
        assert_eq!(class, before);
    }

    #[test]
    fn straight_line_and_invalid_inputs() {
        let mut class = fixture("()V", vec![Return]);
        assert_eq!(round_trip(&mut class), Vec::<StackFrame>::new());
        assert!(matches!(
            compute_stack_map(&mut class, 1, &CONTEXT),
            Err(VerifyError::ClassFormatError(_))
        ));
        class.methods[0].attributes.clear();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::ClassFormatError(_))
        ));
        let mut missing_class = fixture("()V", vec![Return]);
        missing_class.this_class = 0;
        assert!(compute_stack_map(&mut missing_class, 0, &CONTEXT).is_err());
        let mut invalid = fixture("()V", vec![Pop, Return]);
        assert!(compute_stack_map(&mut invalid, 0, &CONTEXT).is_err());
        let mut invalid_target = fixture("()V", vec![Goto(1), Return]);
        assert_eq!(
            compute_stack_map(&mut invalid_target, 0, &CONTEXT),
            Err(VerifyError::InvalidInstructionOffset(1))
        );
        let mut empty = fixture("()V", vec![]);
        assert!(compute_stack_map(&mut empty, 0, &CONTEXT).is_err());
        let mut short = fixture("(JJJ)V", vec![Return]);
        assert!(compute_stack_map(&mut short, 0, &CONTEXT).is_err());
        let mut invalid_handler = fixture("()V", vec![Return]);
        catch_all(&mut invalid_handler, 0..1, 1);
        assert!(compute_stack_map(&mut invalid_handler, 0, &CONTEXT).is_err());
    }

    #[test]
    fn straight_line_errors_preserve_the_existing_table() {
        for (code, message) in [
            (
                vec![Instruction::Sipush(1), Pop, Nop],
                "offset 4 falls off the end",
            ),
            (
                vec![Aconst_null, Athrow, Return],
                "unreachable code at offset 2",
            ),
            (vec![Iconst_0, Pop, Pop, Return], "stack underflow"),
        ] {
            let mut class = fixture("()V", code);
            let before = class.clone();
            let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
            assert_eq!(class, before);
        }
    }

    #[test]
    fn rejects_incompatible_stack_depths_at_a_branch_target() {
        // The branch reaches return with an empty stack. Fallthrough pushes another int.
        let mut class = fixture("()V", vec![Iconst_0, Ifeq(4), Iconst_0, Return]);
        let before = class.clone();
        let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
        assert!(
            error.to_string().contains("Stack depth mismatch"),
            "{error}"
        );
        assert_eq!(class, before);
    }

    #[test]
    fn backedge_widens_a_fallthrough_target_and_its_exit() {
        let mut class = fixture(
            "(Ljava/lang/String;Ljava/lang/Object;)V",
            vec![Nop, Iconst_0, Ifeq(8), Aload_1, Astore_0, Goto(-6), Return],
        );
        let object = EncodedType::Object {
            cpool_index: class.super_class,
        };
        assert_eq!(
            round_trip(&mut class),
            vec![
                StackFrame::FullFrame {
                    frame_type: 255,
                    offset_delta: 1,
                    locals: vec![object; 2],
                    stack: vec![],
                },
                StackFrame::SameFrame { frame_type: 8 },
            ]
        );
    }

    #[test]
    fn invalid_block_and_handler_inputs_leave_the_class_unchanged() {
        let mut handler = fixture("()V", vec![Iconst_0, Ifeq(4), Nop, Return]);
        // Normal flow and the handler enter the return with different stack depths.
        catch_all(&mut handler, 4..5, 5);
        for mut class in [
            handler,
            fixture("()V", vec![Iconst_0, Ifeq(7), Iconst_0, Goto(3), Return]),
            fixture("()V", vec![Goto(3), Pop, Return]),
        ] {
            let before = class.clone();
            assert!(compute_stack_map(&mut class, 0, &CONTEXT).is_err());
            assert_eq!(class, before);
        }
    }

    #[test]
    fn legacy_subroutines_are_verifiable_but_have_no_stack_map() {
        let mut class = fixture("()V", vec![Jsr(4), Return, Astore_0, Ret(0)]);
        class.version = JAVA_5;
        verify_class(&class, &CONTEXT, &VerifierConfig::strict()).unwrap();
        let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
        assert!(error.to_string().contains("jsr/ret"));
    }

    #[test]
    fn missing_required_frames_report_first_unreachable_offset() {
        for (code, offset) in [(vec![Goto(4), Nop, Return], 3), (vec![Return, Return], 1)] {
            let mut class = fixture("()V", code);
            let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("unreachable code at offset {offset}"))
            );
        }
    }

    #[test]
    fn constructor_handler_cannot_discard_initialization_flag() {
        let mut class = constructor(|init| vec![Aload_0, Invokespecial(init), Return, Athrow]);
        catch_all(&mut class, 1..4, 5);
        let before = class.constant_pool.clone();
        let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("uninitialized this in stack map at offset 5")
        );
        assert_eq!(class.constant_pool, before);
    }

    #[test]
    fn uninitialized_this_must_survive_in_a_local() {
        let mut class = constructor(|init| {
            vec![
                Aload_0,
                Aconst_null,
                Astore_0,
                Goto(3),
                Invokespecial(init),
                Return,
            ]
        });
        let error = compute_stack_map(&mut class, 0, &CONTEXT).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("uninitialized this in stack map at offset 6")
        );

        let mut valid = constructor(|init| {
            vec![
                Aload_0,
                Astore_1,
                Aload_0,
                Goto(3),
                Invokespecial(init),
                Return,
            ]
        });
        assert_eq!(
            round_trip(&mut valid),
            vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 6,
                locals: vec![EncodedType::UninitializedThis; 2],
                stack: vec![EncodedType::UninitializedThis],
            }]
        );
    }

    #[test]
    fn missing_table_name_with_a_full_pool_leaves_class_unchanged() {
        let mut class = without_table("()V", vec![Goto(3), Return]);
        while class.constant_pool.len() < usize::from(u16::MAX) - 1 {
            class.constant_pool.add(Constant::Integer(1)).unwrap();
        }
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::TryFromIntError(_))
        ));
        assert_eq!(class, before);
    }

    #[test]
    fn unchanged_parameter_needs_no_constant_even_with_a_full_pool() {
        let mut class = fixture("(Ljava/lang/String;)V", vec![Aload_0, Ifnull(3), Return]);
        while class.constant_pool.len() < usize::from(u16::MAX) - 1 {
            class.constant_pool.add(Constant::Integer(1)).unwrap();
        }
        assert_eq!(
            round_trip(&mut class),
            vec![StackFrame::SameFrame { frame_type: 4 }]
        );
        assert_eq!(class.constant_pool.len(), 65534);
    }

    fn reference_array_fixture(descriptor_bytes: usize) -> ClassFile<'static> {
        // The descriptor adds "[L" and ";". U+10400 takes six bytes in modified
        // UTF-8 but only four in UTF-8, so checking the Rust string length would fail.
        let mut name = "X".repeat(descriptor_bytes - "[L;".len() - 6);
        name.push('\u{10400}');
        let mut class = fixture("()V", vec![]);
        let component = class.constant_pool.add_class(name).unwrap();
        method_code(&mut class.methods[0]).code.extend([
            Iconst_0,
            Instruction::Anewarray(component),
            Goto(3),
            Pop,
            Return,
        ]);
        class
    }

    #[test]
    fn compute_stack_map_accepts_maximum_utf8_descriptor() {
        let limit = usize::from(u16::MAX);
        let mut class = reference_array_fixture(limit);
        let index = u16::try_from(class.constant_pool.len() + 2).unwrap();
        assert_eq!(
            round_trip(&mut class),
            vec![StackFrame::SameLocals1StackItemFrame {
                frame_type: 71,
                stack: [EncodedType::Object { cpool_index: index }],
            }]
        );
        let descriptor = class.constant_pool.try_get_class(index).unwrap();
        assert_eq!(descriptor.as_bytes().len(), limit);
    }

    #[test]
    fn compute_stack_map_rejects_oversized_utf8_descriptor_without_mutation() {
        let mut class = reference_array_fixture(usize::from(u16::MAX) + 1);
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::TryFromIntError(_))
        ));
        assert_eq!(class, before);
    }

    #[test]
    fn pool_overflow_leaves_no_partial_entries() {
        let string = "(Ljava/lang/String;)V";
        // Exhaust the pool in a single stack item, appended locals, full-frame
        // locals, and the second class reference on a full-frame stack.
        for (descriptor, code, available) in [
            ("([I)V", vec![Aload_0, Goto(3), Pop, Return], 1),
            (string, vec![Aload_0, Astore_1, Goto(3), Return], 0),
            (
                string,
                vec![Iconst_0, Istore_1, Iconst_0, Goto(3), Pop, Return],
                0,
            ),
            (
                "()V",
                vec![
                    Iconst_0,
                    Newarray(ArrayType::Int),
                    Iconst_0,
                    Newarray(ArrayType::Byte),
                    Goto(3),
                    Pop2,
                    Return,
                ],
                2,
            ),
        ] {
            let mut class = fixture(descriptor, code);
            while class.constant_pool.len() < usize::from(u16::MAX) - 1 - available {
                class.constant_pool.add(Constant::Integer(1)).unwrap();
            }
            let before = class.constant_pool.clone();
            assert!(matches!(
                compute_stack_map(&mut class, 0, &CONTEXT),
                Err(VerifyError::TryFromIntError(_))
            ));
            assert_eq!(class.constant_pool, before);
        }
    }

    #[test]
    fn invalid_pool_indices_are_rejected_before_interning() {
        let mut class = fixture("([I)V", vec![Aload_0, Goto(3), Pop, Return]);
        class.constant_pool.add(Constant::Class(0)).unwrap();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::InvalidConstantPoolIndex(0))
        ));

        // Unchecked pushes can create an oversized pool without usable u16 indices.
        while u16::try_from(class.constant_pool.len()).is_ok() {
            class.constant_pool.push(Constant::Integer(0));
        }
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::TryFromIntError(_))
        ));
    }

    #[test]
    fn class_lookups_reuse_earlier_entries_and_skip_two_slot_constants() {
        let mut class = fixture(
            "(Ljava/lang/Object;LGenerated;Ljava/lang/String;)V",
            vec![Aload_0, Aload_1, Goto(3), Pop2, Return],
        );
        class.constant_pool.add(Constant::Long(42)).unwrap();
        let string = class.constant_pool.add_class("java/lang/String").unwrap();
        let before = class.constant_pool.clone();
        let object = |cpool_index| EncodedType::Object { cpool_index };
        assert_eq!(
            round_trip(&mut class),
            vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 5,
                locals: vec![
                    object(class.super_class),
                    object(class.this_class),
                    object(string)
                ],
                stack: vec![object(class.super_class), object(class.this_class)],
            }]
        );
        assert_eq!(class.constant_pool, before);
    }

    #[test]
    fn duplicate_class_selection_survives_appending_missing_constants() {
        let mut class = without_table(
            "(Ljava/lang/Object;Ljava/lang/String;Ljava/lang/Number;)V",
            vec![Aload_0, Aload_1, Goto(3), Pop2, Return],
        );
        for n in 0..4 {
            class.constant_pool.add(Constant::Integer(n)).unwrap();
        }
        let duplicate = class.constant_pool.add_class("java/lang/Object").unwrap();
        assert_eq!(duplicate, 13);
        // The first build appends the table name and two classes. The second
        // build must still encode Object using the same constant pool index.
        let frames = round_trip(&mut class);
        assert!(class.constant_pool.len() > usize::from(duplicate));
        let object = EncodedType::Object {
            cpool_index: class.super_class,
        };
        assert!(matches!(
            frames.as_slice(),
            [StackFrame::FullFrame { locals, stack, .. }]
                if locals[0] == object && stack[0] == object
        ));
    }

    #[test]
    fn duplicate_non_header_classes_stay_stable_across_rebuilds() {
        // Within the front prefix window, the first matching Class entry wins.
        let mut prefix = without_table("(LPayload;)V", vec![Aload_0, Goto(3), Pop, Return]);
        let first = prefix.constant_pool.add_class("Payload").unwrap();
        let _second = prefix.constant_pool.add_class("Payload").unwrap();
        for _ in 1..first {
            prefix.constant_pool.add(Constant::Integer(0)).unwrap();
        }
        assert_eq!(
            round_trip(&mut prefix),
            vec![StackFrame::SameLocals1StackItemFrame {
                frame_type: 68,
                stack: [EncodedType::Object { cpool_index: first }],
            }]
        );

        // Beyond the front prefix window, the last matching Class entry wins.
        let mut suffix = without_table("(LPayload;)V", vec![Aload_0, Goto(3), Pop, Return]);
        while suffix.constant_pool.len() <= usize::from(CLASS_PREFIX_LIMIT) {
            suffix.constant_pool.add(Constant::Integer(0)).unwrap();
        }
        let _earlier = suffix.constant_pool.add_class("Payload").unwrap();
        let last = suffix.constant_pool.add_class("Payload").unwrap();
        assert_eq!(
            round_trip(&mut suffix),
            vec![StackFrame::SameLocals1StackItemFrame {
                frame_type: 68,
                stack: [EncodedType::Object { cpool_index: last }],
            }]
        );
    }

    #[test]
    fn early_non_header_class_stops_inside_prefix_window() {
        let mut class = ClassFile::default();
        let pool = &mut class.constant_pool;
        let index = pool.add_class("java/lang/String").unwrap();
        for n in 0..2_000 {
            pool.add_utf8(format!("unrelated{n}")).unwrap();
        }
        let name = class.constant_pool.try_get_class(index).unwrap();
        let mut encoder = StackMapEncoder::new(&class).unwrap();
        let suffix_before = encoder.suffix_class_slots.clone();
        assert_eq!(encoder.class_index(name).unwrap(), index);
        assert_eq!(encoder.suffix_class_slots, suffix_before);
        assert_eq!(encoder.utf8s.len(), 0);
        assert_eq!(encoder.pending.len(), 0);
    }

    #[test]
    fn compute_stack_maps_rebuilds_all_methods_atomically_and_shares_constants() {
        let mut class = without_table("(Ljava/lang/String;)V", vec![Aload_0, Goto(3), Pop, Return]);
        let descriptor = class.methods[0].descriptor_index;
        let code_name = class.methods[0].attributes[0].name_index();
        let second_name = class.constant_pool.add_utf8("second").unwrap();
        let straight_name = class.constant_pool.add_utf8("straight").unwrap();
        let abstract_name = class.constant_pool.add_utf8("abstractMethod").unwrap();
        let stale_name = class.constant_pool.add_utf8("StackMapTable").unwrap();
        for n in 0..500 {
            class.constant_pool.add_utf8(format!("pad{n}")).unwrap();
        }
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: second_name,
            descriptor_index: descriptor,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 5,
                max_locals: 5,
                code: vec![Aload_0, Goto(3), Pop, Return],
                exception_table: vec![],
                attributes: vec![],
            }],
        });
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: straight_name,
            descriptor_index: descriptor,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 5,
                max_locals: 5,
                code: vec![Return],
                exception_table: vec![],
                attributes: vec![Attribute::StackMapTable {
                    name_index: stale_name,
                    frames: vec![StackFrame::SameFrame { frame_type: 0 }],
                }],
            }],
        });
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
            name_index: abstract_name,
            descriptor_index: descriptor,
            attributes: vec![],
        });

        // A failure in a later method must leave earlier methods and the constant pool untouched.
        let mut failing = class.clone();
        let bad_name = failing.constant_pool.add_utf8("broken").unwrap();
        failing.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: bad_name,
            descriptor_index: descriptor,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 5,
                max_locals: 5,
                code: vec![Pop, Return],
                exception_table: vec![],
                attributes: vec![],
            }],
        });
        let before_fail = failing.clone();
        assert!(compute_stack_maps(&mut failing, &CONTEXT).is_err());
        assert_eq!(failing, before_fail);

        // Succeeding builds all tables once, sharing the newly added String class and table name.
        let old_pool_len = class.constant_pool.len();
        CODE_INFO_BUILDS.set(0);
        compute_stack_maps(&mut class, &CONTEXT).unwrap();
        assert_eq!(CODE_INFO_BUILDS.get(), 3);
        assert_eq!(class.constant_pool.len(), old_pool_len + 2);
        let first_attributes = method_code(&mut class.methods[0]).attributes.clone();
        assert_eq!(
            first_attributes,
            *method_code(&mut class.methods[1]).attributes
        );
        assert_eq!(method_code(&mut class.methods[2]).attributes.as_slice(), []);
        assert_eq!(class.methods[3].attributes.as_slice(), []);

        let mut bytes = Vec::new();
        class.to_bytes(&mut bytes).unwrap();
        let parsed = ClassFile::from_bytes(&bytes).unwrap();
        verify_class(&parsed, &CONTEXT, &VerifierConfig::strict()).unwrap();
    }

    #[test]
    fn compute_stack_maps_stages_missing_table_name_once_for_all_methods() {
        let mut class = without_table("()V", vec![Goto(3), Return]);
        let mut second = class.methods[0].clone();
        second.name_index = class.constant_pool.add_utf8("second").unwrap();
        class.methods.push(second);
        let old_len = class.constant_pool.len();

        compute_stack_maps(&mut class, &CONTEXT).unwrap();

        assert_eq!(class.constant_pool.len(), old_len + 1);
        let name_index = u16::try_from(old_len + 1).unwrap();
        assert_eq!(
            class.constant_pool.try_get_utf8(name_index).unwrap(),
            "StackMapTable"
        );
        let expected = vec![Attribute::StackMapTable {
            name_index,
            frames: vec![StackFrame::SameFrame { frame_type: 3 }],
        }];
        assert_eq!(*method_code(&mut class.methods[0]).attributes, expected);
        assert_eq!(*method_code(&mut class.methods[1]).attributes, expected);
        verify_class(&class, &CONTEXT, &VerifierConfig::strict()).unwrap();
    }

    #[test]
    fn compute_stack_maps_matches_per_method_with_duplicate_suffix_table_names() {
        let mut class = without_table("(Ljava/lang/String;)V", vec![Aload_0, Goto(3), Pop, Return]);
        while class.constant_pool.len() <= usize::from(CLASS_PREFIX_LIMIT) {
            class.constant_pool.add(Constant::Integer(0)).unwrap();
        }
        let _earlier_name = class.constant_pool.add_utf8("StackMapTable").unwrap();
        let last_name = class.constant_pool.add_utf8("StackMapTable").unwrap();
        let mut second = class.methods[0].clone();
        second.name_index = class.constant_pool.add_utf8("second").unwrap();
        method_code(&mut class.methods[0])
            .attributes
            .push(Attribute::StackMapTable {
                name_index: last_name,
                frames: vec![],
            });
        class.methods.push(second);

        let mut per_method = class.clone();
        for index in 0..per_method.methods.len() {
            compute_stack_map(&mut per_method, index, &CONTEXT).unwrap();
        }
        compute_stack_maps(&mut class, &CONTEXT).unwrap();
        assert_eq!(class, per_method);
        assert_eq!(
            method_code(&mut class.methods[1]).attributes[0].name_index(),
            last_name
        );

        let after_first = class.clone();
        compute_stack_maps(&mut class, &CONTEXT).unwrap();
        assert_eq!(class, after_first);
    }

    #[test]
    fn rejects_overfull_code_attributes_even_when_replacing_a_table() {
        let mut class = fixture("()V", vec![Goto(3), Return]);
        let lines = Attribute::LineNumberTable {
            name_index: class.constant_pool.add_utf8("LineNumberTable").unwrap(),
            line_numbers: vec![],
        };
        let attributes = method_code(&mut class.methods[0]).attributes;
        attributes.extend(std::iter::repeat_n(lines, usize::from(u16::MAX)));
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::TryFromIntError(_))
        ));
        assert_eq!(class, before);

        // Removing the obsolete table brings the attribute count back within u16::MAX.
        *method_code(&mut class.methods[0]).code = vec![Return];
        compute_stack_map(&mut class, 0, &CONTEXT).unwrap();
        assert_eq!(
            method_code(&mut class.methods[0]).attributes.len(),
            usize::from(u16::MAX)
        );
    }

    #[test]
    fn rejects_invalid_code_attribute_name_index_without_mutation() {
        let mut class = fixture("()V", vec![Goto(3), Return]);
        let wrong_name = class.constant_pool.add_utf8("LineNumberTable").unwrap();
        if let Attribute::Code { name_index, .. } = &mut class.methods[0].attributes[0] {
            *name_index = wrong_name;
        }
        let before = class.clone();
        assert!(matches!(
            compute_stack_map(&mut class, 0, &CONTEXT),
            Err(VerifyError::ClassFormatError(_))
        ));
        assert_eq!(class, before);
    }

    #[test]
    fn repeated_late_class_lookups_skip_unrelated_utf8_constants() {
        let mut class = ClassFile::default();
        let pool = &mut class.constant_pool;
        for n in 0..2_000 {
            pool.add_utf8(format!("unrelated{n}")).unwrap();
        }
        let index = pool.add_class("java/lang/String").unwrap();
        pool.add_utf8("trailing").unwrap();
        let name = class.constant_pool.try_get_class(index).unwrap();
        for _ in 0..3 {
            let mut encoder = StackMapEncoder::new(&class).unwrap();
            assert_eq!(encoder.class_index(name).unwrap(), index);
            assert_eq!(encoder.utf8s.len(), 0);
            assert_eq!(encoder.pending.len(), 0);
        }
    }

    #[test]
    fn methods_share_classes_added_after_unrelated_constants() {
        let mut class = fixture(
            "(Ljava/lang/String;Ljava/lang/Number;)V",
            vec![Aload_0, Aload_1, Goto(3), Pop2, Return],
        );
        let number_name = class.constant_pool.add_utf8("java/lang/Number").unwrap();
        for n in 0..2_000 {
            class.constant_pool.add_utf8(format!("other{n}")).unwrap();
        }
        let mut other = class.methods[0].clone();
        other.name_index = class.constant_pool.add_utf8("other").unwrap();
        class.methods.push(other);
        let original_len = class.constant_pool.len();
        compute_stack_map(&mut class, 0, &CONTEXT).unwrap();
        // The first method adds a name and two classes. Number already had a name.
        assert_eq!(class.constant_pool.len(), original_len + 3);
        let last = u16::try_from(class.constant_pool.len()).unwrap();
        assert_eq!(
            class.constant_pool.get(last),
            Some(&Constant::Class(number_name))
        );
        let before = class.constant_pool.clone();
        compute_stack_map(&mut class, 1, &CONTEXT).unwrap();
        assert_eq!(class.constant_pool, before);
        assert_eq!(class.methods[0].attributes, class.methods[1].attributes);
        round_trip(&mut class);
    }

    #[test]
    fn handler_reuses_existing_utf8() {
        let mut handler = fixture("()V", vec![Aconst_null, Athrow, Pop, Return]);
        catch_all(&mut handler, 0..2, 2);
        let name = handler
            .constant_pool
            .add_utf8("java/lang/Throwable")
            .unwrap();
        let exception = name + 1;
        assert_eq!(
            round_trip(&mut handler),
            vec![StackFrame::SameLocals1StackItemFrame {
                frame_type: 66,
                stack: [EncodedType::Object {
                    cpool_index: exception
                }],
            }]
        );
        assert_eq!(
            handler.constant_pool.get(exception),
            Some(&Constant::Class(name))
        );
    }

    #[test]
    fn repeated_array_references_share_one_class() {
        let mut class = fixture("([[B)V", vec![Aload_0, Dup, Goto(3), Pop2, Return]);
        let old_len = class.constant_pool.len();
        let index = u16::try_from(old_len + 2).unwrap();
        let array = EncodedType::Object { cpool_index: index };
        assert_eq!(
            round_trip(&mut class),
            vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 5,
                locals: vec![array.clone()],
                stack: vec![array; 2],
            }]
        );
        assert_eq!(class.constant_pool.len(), old_len + 2);
        assert_eq!(class.constant_pool.try_get_class(index).unwrap(), "[[B");
    }

    #[test]
    fn merged_references_reuse_the_common_superclass() {
        let mut class = fixture(
            "(Ljava/lang/String;Ljava/lang/Throwable;)Ljava/lang/Object;",
            vec![Iconst_0, Ifeq(7), Aload_0, Goto(4), Aload_1, Areturn],
        );
        let before = class.constant_pool.clone();
        assert_eq!(
            round_trip(&mut class),
            vec![
                StackFrame::SameFrame { frame_type: 8 },
                StackFrame::SameLocals1StackItemFrame {
                    frame_type: 64,
                    stack: [EncodedType::Object {
                        cpool_index: class.super_class
                    }],
                },
            ]
        );
        assert_eq!(class.constant_pool, before);
    }

    #[test]
    fn compact_and_extended_frames_meet_at_delta_64() {
        for delta in [63u16, 64] {
            let mut empty = vec![Nop; usize::from(delta) - 3];
            empty.extend([Goto(3), Return]);
            let mut single = vec![Nop; usize::from(delta) - 4];
            single.extend([Lconst_0, Goto(3), Lreturn]);
            let same = round_trip(&mut fixture("()V", empty));
            let wide = round_trip(&mut fixture("()J", single));
            let stack = [EncodedType::Long];
            if delta == 63 {
                assert_eq!(same, vec![StackFrame::SameFrame { frame_type: 63 }]);
                assert_eq!(
                    wide,
                    vec![StackFrame::SameLocals1StackItemFrame {
                        frame_type: 127,
                        stack
                    }]
                );
            } else {
                assert_eq!(
                    same,
                    vec![StackFrame::SameFrameExtended {
                        frame_type: 251,
                        offset_delta: 64
                    }]
                );
                assert_eq!(
                    wide,
                    vec![StackFrame::SameLocals1StackItemFrameExtended {
                        frame_type: 247,
                        offset_delta: 64,
                        stack,
                    }]
                );
            }
        }
    }

    #[test]
    fn append_and_chop_count_wide_locals_once_and_skip_unchanged_references() {
        let mut class = fixture(
            "(Ljava/lang/String;)V",
            vec![Iconst_0, Ifeq(9), Lconst_0, Lstore_1, Goto(3), Nop, Return],
        );
        let before = class.constant_pool.clone();
        assert_eq!(
            round_trip(&mut class),
            vec![
                StackFrame::AppendFrame {
                    frame_type: 252,
                    offset_delta: 9,
                    locals: vec![EncodedType::Long]
                },
                StackFrame::ChopFrame {
                    frame_type: 250,
                    offset_delta: 0
                },
            ]
        );
        assert_eq!(class.constant_pool, before);
    }

    #[test]
    fn changes_larger_than_three_locals_require_full_frames() {
        let mut class = fixture(
            "()V",
            vec![
                Iconst_0,
                Ifeq(9),
                Iconst_0,
                Instruction::Istore_3,
                Goto(3),
                Nop,
                Return,
            ],
        );
        let mut locals = vec![EncodedType::Top; 3];
        locals.push(EncodedType::Integer);
        assert_eq!(
            round_trip(&mut class),
            vec![
                StackFrame::FullFrame {
                    frame_type: 255,
                    offset_delta: 9,
                    locals,
                    stack: vec![]
                },
                StackFrame::FullFrame {
                    frame_type: 255,
                    offset_delta: 0,
                    locals: vec![],
                    stack: vec![]
                },
            ]
        );
    }

    #[test]
    fn internal_top_and_mixed_width_stack_entries_are_preserved() {
        let mut sparse = fixture("()V", vec![Iconst_0, Istore_1, Goto(3), Return]);
        assert_eq!(
            round_trip(&mut sparse),
            vec![StackFrame::AppendFrame {
                frame_type: 253,
                offset_delta: 5,
                locals: vec![EncodedType::Top, EncodedType::Integer],
            }]
        );

        let mut mixed = fixture(
            "()V",
            vec![
                Iconst_0,
                Fconst_0,
                Dconst_0,
                Aconst_null,
                Goto(3),
                Pop,
                Pop2,
                Pop,
                Pop,
                Return,
            ],
        );
        assert_eq!(
            round_trip(&mut mixed),
            vec![StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 7,
                locals: vec![],
                stack: vec![
                    EncodedType::Integer,
                    EncodedType::Float,
                    EncodedType::Double,
                    EncodedType::Null
                ],
            }]
        );
    }

    #[test]
    fn uninitialized_reference_uses_new_instruction_byte_offset() {
        let mut class = fixture("()V", vec![]);
        let object = class.super_class;
        let init = class
            .constant_pool
            .add_method_ref(object, CONSTRUCTOR_NAME, "()V")
            .unwrap();
        method_code(&mut class.methods[0]).code.extend([
            Instruction::Bipush(0),
            Pop,
            New(object),
            Goto(3),
            Invokespecial(init),
            Return,
        ]);
        assert_eq!(
            round_trip(&mut class),
            vec![StackFrame::SameLocals1StackItemFrame {
                frame_type: 73,
                stack: [EncodedType::Uninitialized { offset: 3 }],
            }]
        );
    }

    #[test]
    fn switch_targets_are_sorted_and_deduplicated_and_back_edges_can_target_zero() {
        let table = Tableswitch(Box::new(TableSwitch {
            default: 24,
            low: 0,
            high: 1,
            offsets: vec![23, 24],
        }));
        let lookup = Lookupswitch(Box::new(LookupSwitch {
            default: 20,
            pairs: std::iter::once((42, 19)).collect(),
        }));
        for (switch, first) in [(table, 24), (lookup, 20)] {
            let mut class = fixture("()V", vec![Iconst_0, switch, Return, Return]);
            assert_eq!(
                round_trip(&mut class),
                vec![
                    StackFrame::SameFrame { frame_type: first },
                    StackFrame::SameFrame { frame_type: 0 },
                ]
            );
        }
        let mut loop_body = fixture("()V", vec![Iconst_0, Ifeq(-1), Return]);
        assert_eq!(
            round_trip(&mut loop_body),
            vec![StackFrame::SameFrame { frame_type: 0 }]
        );
    }

    #[test]
    fn invalid_verification_types_cannot_be_serialized() {
        let class = ClassFile::default();
        let mut encoder = StackMapEncoder::new(&class).unwrap();
        for ty in [
            VerificationType::Top.make_array(),
            VerificationType::ReturnAddress(0),
        ] {
            assert!(encoder.encode_type(&ty).is_err());
        }
    }

    #[test]
    fn compute_stack_maps_for_methods_updates_only_selected_methods() {
        let mut class = without_table("()V", vec![Return]);
        let pool = &mut class.constant_pool;
        let code_name = pool.add_utf8("Code").unwrap();
        let m2_name = pool.add_utf8("branchy").unwrap();
        let m2_desc = pool.add_utf8("(I)I").unwrap();
        class.methods.push(Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index: m2_name,
            descriptor_index: m2_desc,
            attributes: vec![Attribute::Code {
                name_index: code_name,
                max_stack: 2,
                max_locals: 2,
                code: vec![
                    Instruction::Iload_0,
                    Ifeq(5),
                    Iconst_0,
                    Instruction::Ireturn,
                    Iconst_0,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        });

        compute_stack_maps_for_methods(&mut class, &[1], &CONTEXT).unwrap();
        assert!(
            !method_code(&mut class.methods[0])
                .attributes
                .iter()
                .any(|a| matches!(a, Attribute::StackMapTable { .. }))
        );
        assert!(
            method_code(&mut class.methods[1])
                .attributes
                .iter()
                .any(|a| matches!(a, Attribute::StackMapTable { .. }))
        );
        verify_class(&class, &CONTEXT, &VerifierConfig::default()).unwrap();
    }

    #[test]
    fn compute_stack_maps_for_methods_prunes_dead_non_parameter_locals() {
        // Store a temporary in slot 1 (non-parameter) that is never read after the branch;
        // pruning collapses the target frame to SameFrame instead of AppendFrame([Integer]).
        let mut class = without_table(
            "(I)I",
            vec![
                Instruction::Iconst_1,
                Istore_1,
                Instruction::Iload_0,
                Ifeq(5),
                Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        );
        compute_stack_maps_for_methods(&mut class, &[0], &CONTEXT).unwrap();
        let frames = method_code(&mut class.methods[0])
            .attributes
            .iter()
            .find_map(|a| match a {
                Attribute::StackMapTable { frames, .. } => Some(frames.clone()),
                _ => None,
            })
            .expect("StackMapTable should be emitted");
        assert_eq!(frames, vec![StackFrame::SameFrame { frame_type: 8 }]);
        verify_class(&class, &CONTEXT, &VerifierConfig::default()).unwrap();
    }

    #[test]
    fn compute_stack_maps_for_methods_avoids_full_frame_ping_pong_on_early_return() {
        // Initialize 4 non-parameter locals (slots 1..=4), branch over an early `return` target
        // to a continuation that still reads all 4 locals. Preserving matching trailing locals at
        // the early-return target avoids chopping >3 locals (FullFrame) and immediately
        // re-appending >3 locals (FullFrame) at the continuation.
        let mut class = without_table(
            "(I)I",
            vec![
                Instruction::Iconst_1,
                Istore_1,
                Instruction::Iconst_2,
                Instruction::Istore_2,
                Instruction::Iconst_3,
                Instruction::Istore_3,
                Instruction::Iconst_4,
                Instruction::Istore(4),
                Instruction::Iload_0,
                Ifeq(7),
                Instruction::Iload_0,
                Instruction::Ifgt(5),
                // Early return target: none of slots 1..=4 are read here.
                Iconst_0,
                Instruction::Ireturn,
                // Continuation target: all 4 locals are live again.
                Instruction::Iload_1,
                Instruction::Iload_2,
                Instruction::Iadd,
                Instruction::Iload_3,
                Instruction::Iadd,
                Instruction::Iload(4),
                Instruction::Iadd,
                Instruction::Ireturn,
            ],
        );
        compute_stack_maps_for_methods(&mut class, &[0], &CONTEXT).unwrap();
        let frames = method_code(&mut class.methods[0])
            .attributes
            .iter()
            .find_map(|a| match a {
                Attribute::StackMapTable { frames, .. } => Some(frames.clone()),
                _ => None,
            })
            .expect("StackMapTable should be emitted");
        assert!(
            frames
                .iter()
                .filter(|f| matches!(f, StackFrame::FullFrame { .. }))
                .count()
                <= 1,
            "expected at most 1 initial FullFrame (no FullFrame ping-pong), got: {frames:?}"
        );
        verify_class(&class, &CONTEXT, &VerifierConfig::default()).unwrap();
    }

    #[test]
    fn compute_stack_maps_for_methods_deduplicates_method_indices() {
        let mut class = without_table(
            "(I)I",
            vec![
                Instruction::Iload_0,
                Ifeq(5),
                Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        );
        let mut second = class.methods[0].clone();
        second.name_index = class.constant_pool.add_utf8("second").unwrap();
        class.methods.push(second);

        let before = class.clone();
        assert!(matches!(
            compute_stack_maps_for_methods(&mut class, &[0, 0, 99], &CONTEXT),
            Err(VerifyError::ClassFormatError(_))
        ));
        assert_eq!(class, before);

        CODE_INFO_BUILDS.set(0);
        compute_stack_maps_for_methods(&mut class, &[0, 0], &CONTEXT).unwrap();
        assert_eq!(CODE_INFO_BUILDS.get(), 1);
        assert!(
            method_code(&mut class.methods[0])
                .attributes
                .iter()
                .any(|a| matches!(a, Attribute::StackMapTable { .. }))
        );
        assert!(
            !method_code(&mut class.methods[1])
                .attributes
                .iter()
                .any(|a| matches!(a, Attribute::StackMapTable { .. }))
        );

        CODE_INFO_BUILDS.set(0);
        compute_stack_maps_for_methods(&mut class, &[1, 0, 1, 0], &CONTEXT).unwrap();
        assert_eq!(CODE_INFO_BUILDS.get(), 2);
        let first_attributes = method_code(&mut class.methods[0]).attributes.clone();
        assert_eq!(
            first_attributes,
            *method_code(&mut class.methods[1]).attributes
        );
        verify_class(&class, &CONTEXT, &VerifierConfig::strict()).unwrap();
    }

    #[test]
    fn stack_map_options_control_dead_local_pruning_consistently() {
        let template = without_table(
            "(I)I",
            vec![
                Instruction::Iconst_1,
                Istore_1,
                Instruction::Iload_0,
                Ifeq(5),
                Iconst_0,
                Instruction::Ireturn,
                Instruction::Iconst_1,
                Instruction::Ireturn,
            ],
        );
        let unpruned_expected = vec![StackFrame::AppendFrame {
            frame_type: 252,
            offset_delta: 8,
            locals: vec![EncodedType::Integer],
        }];
        let pruned_expected = vec![StackFrame::SameFrame { frame_type: 8 }];
        let extract_frames = |class: &mut ClassFile<'_>| {
            method_code(&mut class.methods[0])
                .attributes
                .iter()
                .find_map(|a| match a {
                    Attribute::StackMapTable { frames, .. } => Some(frames.clone()),
                    _ => None,
                })
                .expect("StackMapTable should be emitted")
        };

        let mut single_default = template.clone();
        compute_stack_map(&mut single_default, 0, &CONTEXT).unwrap();
        assert_eq!(extract_frames(&mut single_default), unpruned_expected);
        verify_class(&single_default, &CONTEXT, &VerifierConfig::strict()).unwrap();

        let mut single_pruned = template.clone();
        compute_stack_map_with_options(
            &mut single_pruned,
            0,
            &CONTEXT,
            StackMapOptions::new().with_prune_dead_locals(true),
        )
        .unwrap();
        assert_eq!(extract_frames(&mut single_pruned), pruned_expected);
        verify_class(&single_pruned, &CONTEXT, &VerifierConfig::strict()).unwrap();

        let mut all_default = template.clone();
        compute_stack_maps(&mut all_default, &CONTEXT).unwrap();
        assert_eq!(extract_frames(&mut all_default), unpruned_expected);

        let mut all_pruned = template.clone();
        compute_stack_maps_with_options(
            &mut all_pruned,
            &CONTEXT,
            StackMapOptions::new().with_prune_dead_locals(true),
        )
        .unwrap();
        assert_eq!(extract_frames(&mut all_pruned), pruned_expected);

        let mut selected_unpruned = template.clone();
        compute_stack_maps_for_methods_with_options(
            &mut selected_unpruned,
            &[0],
            &CONTEXT,
            StackMapOptions::new(),
        )
        .unwrap();
        assert_eq!(extract_frames(&mut selected_unpruned), unpruned_expected);
        verify_class(&selected_unpruned, &CONTEXT, &VerifierConfig::strict()).unwrap();
    }

    #[test]
    fn unreachable_trailing_code_reports_same_error_with_and_without_pruning() {
        let template = without_table("()V", vec![Iconst_0, Istore_1, Goto(3), Return, Nop]);
        let mut unpruned = template.clone();
        let unpruned_err = compute_stack_map(&mut unpruned, 0, &CONTEXT).unwrap_err();
        assert_eq!(unpruned, template);
        assert!(
            unpruned_err
                .to_string()
                .contains("unreachable code at offset 6"),
            "{unpruned_err}"
        );

        let mut pruned = template.clone();
        let pruned_err = compute_stack_maps_for_methods(&mut pruned, &[0], &CONTEXT).unwrap_err();
        assert_eq!(pruned, template);
        assert_eq!(pruned_err, unpruned_err);
    }
}
