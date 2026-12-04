//! # Stack Map Table Decoder and Generator
//!
//! This module provides efficient decoding, caching, and generation of `StackMapTable` attributes.
//! The decoded frames are stored in a compact representation for fast lookup during the
//! verification pass, and [`compute_stack_map`] computes `StackMapTable` frames for a method body
//! using type-inference dataflow analysis.
//!
//! # Architecture
//!
//! The decoder converts the delta-encoded `StackMapTable` into absolute offsets and canonical frame
//! representations, supporting O(1) lookup by bytecode offset. The generator performs the inverse
//! transformation, compacting inferred frames into the minimal JVMS §4.7.4 frame representations.
//!
//! # References
//!
//! - [JVMS §4.7.4 - The StackMapTable Attribute](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.4)

use std::borrow::Cow;

use ahash::{AHashMap, RandomState};

use crate::attributes::{self, Attribute, StackFrame};
use crate::class_file::ClassFile;
use crate::constant::Constant;
use crate::constant_pool::ConstantPool;
use crate::method::Method;
use crate::verifiers::bytecode::config::VerifierConfig;
use crate::verifiers::bytecode::control_flow::{CodeInfo, compute_successors};
use crate::verifiers::bytecode::frame::Frame;
use crate::verifiers::bytecode::inference::InferenceVerifier;
use crate::verifiers::bytecode::type_system::VerificationType;
use crate::verifiers::context::VerificationContext;
use crate::verifiers::error::{Result, VerifyError};
use crate::{JavaStr, JavaString};

/// Decoded stack map table with efficient lookup by bytecode offset.
///
/// This struct caches the decoded `StackMapTable` for a method, providing:
/// - O(1) lookup of frames by bytecode offset
/// - Pre-validated frame data
/// - Canonical internal type representation
#[derive(Debug)]
pub struct DecodedStackMapTable {
    /// Frames indexed by bytecode offset.
    frames: AHashMap<u16, DecodedFrame>,

    /// Sorted list of frame offsets for iteration.
    offsets: Vec<u16>,

    /// Whether the table is empty.
    is_empty: bool,
}

/// A decoded frame from the `StackMapTable`.
///
/// Contains the local variable types and stack types at a specific
/// bytecode offset, in canonical internal representation.
#[derive(Debug, Clone)]
pub struct DecodedFrame {
    /// Bytecode offset of this frame.
    pub offset: u16,

    /// Local variable types.
    pub locals: Vec<VerificationType>,

    /// Operand stack types.
    pub stack: Vec<VerificationType>,

    /// The original frame type for debugging.
    pub frame_type: FrameType,
}

/// The type of stack map frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameType {
    /// Same locals as previous, empty stack.
    Same,
    /// Same locals as previous, one stack item.
    SameLocals1StackItem,
    /// Remove k locals, empty stack.
    Chop(u8),
    /// Add new locals, empty stack.
    Append,
    /// Full frame specification.
    Full,
}

impl DecodedStackMapTable {
    /// Creates a new empty decoded stack map table.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            frames: AHashMap::default(),
            offsets: Vec::new(),
            is_empty: true,
        }
    }

    /// Decodes a `StackMapTable` from the class file format.
    ///
    /// # Arguments
    ///
    /// * `stack_frames` - The stack frames from the `StackMapTable` attribute
    /// * `initial_frame` - The initial frame at method entry
    /// * `class_file` - The class file (for constant pool lookups)
    /// * `max_stack` - Maximum operand stack depth
    ///
    /// # Errors
    ///
    /// Returns an error if the `StackMapTable` is malformed.
    pub fn decode(
        stack_frames: &[StackFrame],
        initial_frame: &Frame,
        class_file: &ClassFile<'_>,
        max_stack: u16,
    ) -> Result<Self> {
        if stack_frames.is_empty() {
            return Ok(Self::empty());
        }

        let mut frames = AHashMap::with_capacity_and_hasher(stack_frames.len(), RandomState::new());
        let mut offsets = Vec::with_capacity(stack_frames.len());

        let mut current_locals = initial_frame.locals.clone();
        while current_locals.last() == Some(&VerificationType::Top)
            && !current_locals
                .iter()
                .rev()
                .nth(1)
                .is_some_and(VerificationType::is_category2)
        {
            current_locals.pop();
        }
        let mut prev_offset: Option<u16> = None;

        for stack_frame in stack_frames {
            validate_frame_kind(stack_frame)?;
            let offset_delta = get_offset_delta(stack_frame);

            // Calculate actual offset
            let offset = if let Some(prev) = prev_offset {
                prev.checked_add(offset_delta)
                    .and_then(|o| o.checked_add(1))
                    .ok_or_else(|| {
                        VerifyError::VerifyError("StackMapTable offset overflow".to_string())
                    })?
            } else {
                offset_delta
            };

            // Decode the frame
            let (decoded, new_locals) =
                decode_frame(offset, stack_frame, &current_locals, class_file, max_stack)?;
            if decoded.locals.len() > initial_frame.locals.len()
                || decoded.stack.len() > usize::from(max_stack)
            {
                return Err(VerifyError::ClassFormatError(
                    "StackMapTable exceeds max_locals or max_stack".to_string(),
                ));
            }

            frames.insert(offset, decoded);
            offsets.push(offset);
            current_locals = new_locals;
            prev_offset = Some(offset);
        }

        // Sort offsets for ordered iteration
        offsets.sort_unstable();

        Ok(Self {
            frames,
            offsets,
            is_empty: false,
        })
    }

    /// Gets the frame at the specified bytecode offset.
    #[must_use]
    pub fn get(&self, offset: u16) -> Option<&DecodedFrame> {
        self.frames.get(&offset)
    }

    /// Checks if there is a frame at the specified offset.
    #[must_use]
    pub fn has_frame_at(&self, offset: u16) -> bool {
        self.frames.contains_key(&offset)
    }

    /// Returns true if the table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.is_empty
    }

    /// Returns the number of frames in the table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Returns an iterator over all frame offsets in order.
    pub fn offsets(&self) -> impl Iterator<Item = u16> + '_ {
        self.offsets.iter().copied()
    }

    /// Returns an iterator over all frames in offset order.
    pub fn frames(&self) -> impl Iterator<Item = &DecodedFrame> + '_ {
        self.offsets.iter().filter_map(|o| self.frames.get(o))
    }

    /// Converts a decoded frame to a Frame for verification.
    #[expect(clippy::unused_self)]
    #[must_use]
    pub fn to_frame(&self, decoded: &DecodedFrame, max_locals: u16, max_stack: u16) -> Frame {
        let mut frame = Frame::new(max_locals as usize, max_stack as usize);
        frame.this_uninitialized = decoded
            .locals
            .iter()
            .chain(&decoded.stack)
            .any(|ty| *ty == VerificationType::UninitializedThis);

        // Copy locals, padding with Top if needed
        for (i, ty) in decoded.locals.iter().enumerate() {
            if let Some(local) = frame.locals.get_mut(i) {
                *local = ty.clone();
            }
        }

        // Copy stack
        for ty in &decoded.stack {
            // Ignore potential overflow; should have been validated during decode
            let _ = frame.push(ty.clone());
        }

        frame
    }

    /// Validates that all frame offsets are valid instruction boundaries.
    ///
    /// # Arguments
    ///
    /// * `valid_offsets` - Set of valid instruction boundary offsets
    ///
    /// # Errors
    ///
    /// Returns an error if any frame offset is not a valid instruction boundary.
    pub fn validate_offsets<F>(&self, is_valid: F) -> Result<()>
    where
        F: Fn(u16) -> bool,
    {
        for &offset in &self.offsets {
            if !is_valid(offset) {
                return Err(VerifyError::VerifyError(format!(
                    "StackMapTable frame at offset {offset} is not at an instruction boundary"
                )));
            }
        }
        Ok(())
    }

    /// Check that each uninitialized value refers to an allocation instruction.
    ///
    /// # Errors
    /// Returns an error if an uninitialized offset does not identify `new`.
    pub fn validate_uninitialized_offsets(&self, is_new: impl Fn(u16) -> bool) -> Result<()> {
        for frame in self.frames() {
            for ty in frame.locals.iter().chain(&frame.stack) {
                if let VerificationType::Uninitialized(offset) = ty
                    && !is_new(*offset)
                {
                    return Err(VerifyError::ClassFormatError(
                        "Stack map uninitialized type must refer to new".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// Validate frame encodings and constant-pool types before allowing inference fallback.
pub(super) fn validate_format(frames: &[StackFrame], class_file: &ClassFile<'_>) -> Result<()> {
    for frame in frames {
        frame.validate()?;
        let (locals, stack): (&[_], &[_]) = match frame {
            StackFrame::FullFrame { locals, stack, .. } => (locals, stack),
            StackFrame::AppendFrame { locals, .. } => (locals, &[]),
            StackFrame::SameLocals1StackItemFrame { stack, .. }
            | StackFrame::SameLocals1StackItemFrameExtended { stack, .. } => (&[], stack),
            _ => (&[], &[]),
        };
        for ty in locals.iter().chain(stack) {
            // Invalid constant-pool references are malformed encodings, not
            // stale type information that Java 6 inference can recover from.
            if matches!(ty, attributes::VerificationType::Object { .. }) {
                convert_single_type(ty, class_file)?;
            }
        }
    }
    Ok(())
}

/// Decodes a single stack map frame.
fn decode_frame(
    offset: u16,
    stack_frame: &StackFrame,
    current_locals: &[VerificationType],
    class_file: &ClassFile<'_>,
    _max_stack: u16,
) -> Result<(DecodedFrame, Vec<VerificationType>)> {
    let (frame_type, locals, stack) = match stack_frame {
        StackFrame::SameFrame { .. } | StackFrame::SameFrameExtended { .. } => {
            (FrameType::Same, current_locals.to_vec(), Vec::new())
        }

        StackFrame::SameLocals1StackItemFrame { stack, .. }
        | StackFrame::SameLocals1StackItemFrameExtended { stack, .. } => {
            let stack_types = expand_locals(stack, class_file)?;
            (
                FrameType::SameLocals1StackItem,
                current_locals.to_vec(),
                stack_types,
            )
        }

        StackFrame::ChopFrame { frame_type, .. } => {
            let k = (251 - frame_type) as usize;
            let mut new_locals = current_locals.to_vec();

            // Remove k locals from the end, accounting for category 2 types
            let mut removed = 0;
            while removed < k {
                let last = new_locals.pop().ok_or_else(|| {
                    VerifyError::ClassFormatError("Chop frame removes too many locals".to_string())
                })?;
                if last == VerificationType::Top
                    && new_locals
                        .last()
                        .is_some_and(VerificationType::is_category2)
                {
                    new_locals.pop();
                }
                removed += 1;
            }

            (FrameType::Chop(u8::try_from(k)?), new_locals, Vec::new())
        }

        StackFrame::AppendFrame { locals, .. } => {
            let mut new_locals = current_locals.to_vec();
            let additional = convert_verification_types(locals, class_file)?;

            for ty in &additional {
                new_locals.push(ty.clone());
                // Category 2 types occupy two slots
                if ty.is_category2() {
                    new_locals.push(VerificationType::Top);
                }
            }

            (FrameType::Append, new_locals, Vec::new())
        }

        StackFrame::FullFrame { locals, stack, .. } => {
            let new_locals = expand_locals(locals, class_file)?;
            let stack_types = expand_locals(stack, class_file)?;
            (FrameType::Full, new_locals, stack_types)
        }
    };

    let decoded = DecodedFrame {
        offset,
        locals: locals.clone(),
        stack,
        frame_type,
    };

    Ok((decoded, locals))
}

/// Expands locals from `StackMapTable` format to full locals array.
///
/// In `StackMapTable`, category 2 types are represented as single entries,
/// but in the actual frame they occupy two slots.
fn expand_locals(
    locals: &[attributes::VerificationType],
    class_file: &ClassFile<'_>,
) -> Result<Vec<VerificationType>> {
    let mut result = Vec::with_capacity(locals.len() * 2);

    for local in locals {
        let ty = convert_single_type(local, class_file)?;
        result.push(ty.clone());

        // Category 2 types occupy an additional slot
        if ty.is_category2() {
            result.push(VerificationType::Top);
        }
    }

    Ok(result)
}

/// Converts a slice of class file verification types to internal types.
fn convert_verification_types(
    types: &[attributes::VerificationType],
    class_file: &ClassFile<'_>,
) -> Result<Vec<VerificationType>> {
    types
        .iter()
        .map(|t| convert_single_type(t, class_file))
        .collect()
}

/// Converts a single class file verification type to internal type.
fn convert_single_type(
    v_type: &attributes::VerificationType,
    class_file: &ClassFile<'_>,
) -> Result<VerificationType> {
    match v_type {
        attributes::VerificationType::Top => Ok(VerificationType::Top),
        attributes::VerificationType::Integer => Ok(VerificationType::Integer),
        attributes::VerificationType::Float => Ok(VerificationType::Float),
        attributes::VerificationType::Long => Ok(VerificationType::Long),
        attributes::VerificationType::Double => Ok(VerificationType::Double),
        attributes::VerificationType::Null => Ok(VerificationType::Null),
        attributes::VerificationType::UninitializedThis => Ok(VerificationType::UninitializedThis),
        attributes::VerificationType::Object { cpool_index } => {
            let name = class_file
                .constant_pool
                .try_get_class(*cpool_index)
                .map_err(|error| VerifyError::ClassFormatError(error.to_string()))?;
            // Stack maps encode array references as Object entries; decode their component types.
            if name.as_bytes().first() == Some(&b'[') {
                Ok(VerificationType::from_field_type(
                    &crate::FieldType::parse_java_str(name)?,
                ))
            } else {
                Ok(VerificationType::Object(JavaString::from(name)))
            }
        }
        attributes::VerificationType::Uninitialized { offset } => {
            Ok(VerificationType::Uninitialized(*offset))
        }
    }
}

/// Extracts the offset delta from a stack frame.
fn get_offset_delta(frame: &StackFrame) -> u16 {
    match frame {
        StackFrame::SameFrame { frame_type } => u16::from(*frame_type),
        StackFrame::SameLocals1StackItemFrame { frame_type, .. } => {
            u16::from(*frame_type).saturating_sub(64)
        }
        StackFrame::SameLocals1StackItemFrameExtended { offset_delta, .. }
        | StackFrame::ChopFrame { offset_delta, .. }
        | StackFrame::SameFrameExtended { offset_delta, .. }
        | StackFrame::AppendFrame { offset_delta, .. }
        | StackFrame::FullFrame { offset_delta, .. } => *offset_delta,
    }
}

fn validate_frame_kind(frame: &StackFrame) -> Result<()> {
    let valid = match frame {
        StackFrame::SameFrame { frame_type: 0..=63 }
        | StackFrame::SameFrameExtended {
            frame_type: 251, ..
        }
        | StackFrame::ChopFrame {
            frame_type: 248..=250,
            ..
        }
        | StackFrame::FullFrame {
            frame_type: 255, ..
        } => true,
        StackFrame::SameLocals1StackItemFrame {
            frame_type: 64..=127,
            stack,
        }
        | StackFrame::SameLocals1StackItemFrameExtended {
            frame_type: 247,
            stack,
            ..
        } => stack.len() == 1,
        StackFrame::AppendFrame {
            frame_type: 252..=254,
            locals,
            ..
        } => locals.len() == usize::from(frame.frame_type() - 251),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(VerifyError::ClassFormatError(
            "Invalid StackMapTable frame encoding".to_string(),
        ))
    }
}

/// Computes `StackMapTable` frames for a method in a class file.
///
/// Runs type-inference dataflow analysis on the method's bytecode and encodes
/// the resulting frames at all required control-flow targets (branch targets,
/// exception handler entries, and instructions immediately following
/// unconditional control transfers) using compact JVMS §4.7.4 frame encodings.
///
/// Any `Object` or array verification types whose class names are not already
/// present as `Constant::Class` entries in `class_file.constant_pool` are added
/// to the constant pool.
///
/// Straight-line methods without branches or exception handlers return an empty
/// `Vec`.
///
/// # Errors
///
/// Returns an error if `method_index` is out of bounds, the method has no `Code`
/// attribute, the bytecode fails type inference, the method contains legacy
/// `jsr`/`ret` subroutines, or the constant pool cannot hold additional class
/// entries.
pub fn compute_stack_map<C: VerificationContext>(
    class_file: &mut ClassFile<'_>,
    method_index: usize,
    context: &C,
) -> Result<Vec<StackFrame>> {
    let config = VerifierConfig::default();

    let (initial_frame, inferred_frames, code_info, target_indices) = {
        let class_ref: &ClassFile<'_> = class_file;
        let method = class_ref.methods.get(method_index).ok_or_else(|| {
            VerifyError::ClassFormatError(format!(
                "Method index {method_index} out of bounds (len {})",
                class_ref.methods.len()
            ))
        })?;

        let mut verifier =
            InferenceVerifier::with_code_info(class_ref, method, context, &config, None)?;
        let (initial_frame, inferred_frames) = verifier.infer_frames()?;
        let code_info = verifier.into_code_info();
        let target_indices = collect_stack_map_targets(method, &code_info)?;
        (initial_frame, inferred_frames, code_info, target_indices)
    };

    if target_indices.is_empty() {
        return Ok(Vec::new());
    }

    let mut pool_cache = ClassPoolCache::from_pool(&class_file.constant_pool)?;
    let mut prev_locals = encode_locals(
        &initial_frame.locals,
        &mut class_file.constant_pool,
        &mut pool_cache,
    )?;
    let mut prev_offset: Option<u16> = None;
    let mut stack_frames = Vec::with_capacity(target_indices.len());

    for index in target_indices {
        let Some(frame) = inferred_frames.get(index).and_then(Option::as_ref) else {
            continue;
        };
        let offset = code_info.offset_at(index).ok_or_else(|| {
            VerifyError::VerifyError(format!("Invalid instruction index {index}"))
        })?;
        let offset_delta = match prev_offset {
            None => offset,
            Some(prev) => offset
                .checked_sub(prev)
                .and_then(|diff| diff.checked_sub(1))
                .ok_or_else(|| {
                    VerifyError::VerifyError(
                        "StackMapTable frame offsets must be strictly increasing".to_string(),
                    )
                })?,
        };

        let curr_locals = encode_locals(
            &frame.locals,
            &mut class_file.constant_pool,
            &mut pool_cache,
        )?;
        let curr_stack =
            encode_stack(&frame.stack, &mut class_file.constant_pool, &mut pool_cache)?;

        let stack_frame =
            encode_stack_frame(offset_delta, &prev_locals, &curr_locals, &curr_stack)?;
        stack_frames.push(stack_frame);
        prev_locals = curr_locals;
        prev_offset = Some(offset);
    }

    Ok(stack_frames)
}

#[derive(Debug)]
struct ClassPoolCache {
    classes: AHashMap<JavaString, u16>,
    utf8s: AHashMap<JavaString, u16>,
}

impl ClassPoolCache {
    fn from_pool(constant_pool: &ConstantPool<'_>) -> Result<Self> {
        let mut classes = AHashMap::default();
        let mut utf8s = AHashMap::default();
        let len = u16::try_from(constant_pool.len())?;

        for index in 1..=len {
            match constant_pool.get(index) {
                Some(Constant::Utf8(value)) => {
                    utf8s.entry(value.as_ref().to_owned()).or_insert(index);
                }
                Some(Constant::Class(_)) => {
                    if let Ok(name) = constant_pool.try_get_class(index) {
                        classes.entry(name.to_owned()).or_insert(index);
                    }
                }
                _ => {}
            }
        }

        Ok(Self { classes, utf8s })
    }

    fn get_or_add_class(
        &mut self,
        constant_pool: &mut ConstantPool<'_>,
        name: &JavaStr,
    ) -> Result<u16> {
        if let Some(&index) = self.classes.get(name) {
            return Ok(index);
        }
        let utf8_index = if let Some(&index) = self.utf8s.get(name) {
            index
        } else {
            let index = constant_pool.add(Constant::Utf8(Cow::Owned(name.to_owned())))?;
            self.utf8s.insert(name.to_owned(), index);
            index
        };
        let class_index = constant_pool.add(Constant::Class(utf8_index))?;
        self.classes.insert(name.to_owned(), class_index);
        Ok(class_index)
    }
}

fn collect_stack_map_targets(method: &Method, code_info: &CodeInfo) -> Result<Vec<usize>> {
    let (code, exception_table) = method
        .attributes
        .iter()
        .find_map(|attr| match attr {
            Attribute::Code {
                code,
                exception_table,
                ..
            } => Some((code, exception_table)),
            _ => None,
        })
        .ok_or_else(|| VerifyError::ClassFormatError("Method has no Code attribute".to_string()))?;

    let mut is_target = vec![false; code_info.instruction_count()];

    for handler in exception_table {
        if let Some(index) = code_info.index_at(handler.handler_pc)
            && let Some(slot) = is_target.get_mut(index)
        {
            *slot = true;
        }
    }

    let code_length = code_info.code_length();
    for (index, instruction) in code.iter().enumerate() {
        let offset = code_info.offset_at(index).unwrap_or(0);
        let next_offset = code_info.offset_at(index + 1).unwrap_or(code_length);

        if let Ok((successors, falls_through)) =
            compute_successors(offset, instruction, next_offset, code_info)
        {
            let explicit_count = successors.len().saturating_sub(usize::from(falls_through));
            for target_offset in successors.into_iter().take(explicit_count) {
                if let Some(target_index) = code_info.index_at(target_offset)
                    && let Some(slot) = is_target.get_mut(target_index)
                {
                    *slot = true;
                }
            }
            if !falls_through && let Some(slot) = is_target.get_mut(index + 1) {
                *slot = true;
            }
        }
    }

    Ok(is_target
        .into_iter()
        .enumerate()
        .filter_map(|(index, marked)| marked.then_some(index))
        .collect())
}

fn encode_locals(
    slots: &[VerificationType],
    constant_pool: &mut ConstantPool<'_>,
    pool_cache: &mut ClassPoolCache,
) -> Result<Vec<attributes::VerificationType>> {
    let mut encoded = encode_slot_list(slots, constant_pool, pool_cache)?;
    while encoded.last() == Some(&attributes::VerificationType::Top) {
        encoded.pop();
    }
    Ok(encoded)
}

fn encode_stack(
    slots: &[VerificationType],
    constant_pool: &mut ConstantPool<'_>,
    pool_cache: &mut ClassPoolCache,
) -> Result<Vec<attributes::VerificationType>> {
    encode_slot_list(slots, constant_pool, pool_cache)
}

fn encode_slot_list(
    slots: &[VerificationType],
    constant_pool: &mut ConstantPool<'_>,
    pool_cache: &mut ClassPoolCache,
) -> Result<Vec<attributes::VerificationType>> {
    let mut encoded = Vec::with_capacity(slots.len());
    let mut index = 0;
    while let Some(ty) = slots.get(index) {
        encoded.push(encode_single_type(ty, constant_pool, pool_cache)?);
        if ty.is_category2() && slots.get(index + 1) == Some(&VerificationType::Top) {
            index += 2;
        } else {
            index += 1;
        }
    }
    Ok(encoded)
}

fn encode_single_type(
    ty: &VerificationType,
    constant_pool: &mut ConstantPool<'_>,
    pool_cache: &mut ClassPoolCache,
) -> Result<attributes::VerificationType> {
    match ty {
        VerificationType::Top => Ok(attributes::VerificationType::Top),
        VerificationType::Integer
        | VerificationType::Boolean
        | VerificationType::Byte
        | VerificationType::Char
        | VerificationType::Short => Ok(attributes::VerificationType::Integer),
        VerificationType::Float => Ok(attributes::VerificationType::Float),
        VerificationType::Long => Ok(attributes::VerificationType::Long),
        VerificationType::Double => Ok(attributes::VerificationType::Double),
        VerificationType::Null => Ok(attributes::VerificationType::Null),
        VerificationType::UninitializedThis => Ok(attributes::VerificationType::UninitializedThis),
        VerificationType::Uninitialized(offset) => {
            Ok(attributes::VerificationType::Uninitialized { offset: *offset })
        }
        VerificationType::Object(name) => {
            let cpool_index = pool_cache.get_or_add_class(constant_pool, name.as_java_str())?;
            Ok(attributes::VerificationType::Object { cpool_index })
        }
        VerificationType::Array(_) => {
            let descriptor = ty.to_descriptor().ok_or_else(|| {
                VerifyError::VerifyError(format!(
                    "Cannot encode array verification type {ty} in StackMapTable"
                ))
            })?;
            let cpool_index =
                pool_cache.get_or_add_class(constant_pool, descriptor.as_java_str())?;
            Ok(attributes::VerificationType::Object { cpool_index })
        }
        VerificationType::ReturnAddress(_) => Err(VerifyError::VerifyError(
            "ReturnAddress verification type cannot be encoded in StackMapTable".to_string(),
        )),
    }
}

fn encode_stack_frame(
    offset_delta: u16,
    prev_locals: &[attributes::VerificationType],
    curr_locals: &[attributes::VerificationType],
    curr_stack: &[attributes::VerificationType],
) -> Result<StackFrame> {
    if curr_locals == prev_locals {
        if curr_stack.is_empty() {
            return Ok(
                if let Ok(delta) = u8::try_from(offset_delta)
                    && delta <= 63
                {
                    StackFrame::SameFrame { frame_type: delta }
                } else {
                    StackFrame::SameFrameExtended {
                        frame_type: 251,
                        offset_delta,
                    }
                },
            );
        }
        if let [single_stack] = curr_stack {
            return Ok(
                if let Ok(delta) = u8::try_from(offset_delta)
                    && delta <= 63
                {
                    StackFrame::SameLocals1StackItemFrame {
                        frame_type: 64 + delta,
                        stack: [single_stack.clone()],
                    }
                } else {
                    StackFrame::SameLocals1StackItemFrameExtended {
                        frame_type: 247,
                        offset_delta,
                        stack: [single_stack.clone()],
                    }
                },
            );
        }
    }

    if curr_stack.is_empty() {
        if prev_locals.starts_with(curr_locals) {
            let chop_count = prev_locals.len() - curr_locals.len();
            if (1..=3).contains(&chop_count) {
                let frame_type = 251 - u8::try_from(chop_count)?;
                return Ok(StackFrame::ChopFrame {
                    frame_type,
                    offset_delta,
                });
            }
        } else if curr_locals.starts_with(prev_locals) {
            let added = curr_locals.get(prev_locals.len()..).unwrap_or_default();
            if (1..=3).contains(&added.len()) {
                let frame_type = 251 + u8::try_from(added.len())?;
                return Ok(StackFrame::AppendFrame {
                    frame_type,
                    offset_delta,
                    locals: added.to_vec(),
                });
            }
        }
    }

    Ok(StackFrame::FullFrame {
        frame_type: 255,
        offset_delta,
        locals: curr_locals.to_vec(),
        stack: curr_stack.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Version;

    fn create_test_class_file() -> ClassFile<'static> {
        let mut constant_pool = ConstantPool::default();
        constant_pool.add(Constant::utf8("TestClass")).unwrap();
        constant_pool.add(Constant::Class(1)).unwrap();

        ClassFile {
            version: Version::Java8 { minor: 0 },
            constant_pool,
            access_flags: crate::ClassAccessFlags::PUBLIC,
            this_class: 2,
            super_class: 0,
            interfaces: vec![],
            fields: vec![],
            methods: vec![],
            attributes: vec![],
            code_source_url: None,
        }
    }

    #[test]
    fn test_empty_stack_map_table() {
        let table = DecodedStackMapTable::empty();
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(0, 0);
        let decoded = DecodedStackMapTable::decode(&[], &initial_frame, &class_file, 0).unwrap();
        assert!(table.is_empty());
        assert!(decoded.is_empty());
        assert_eq!(table.len(), 0);
        assert!(table.get(0).is_none());
        assert_eq!(table.offsets().collect::<Vec<_>>(), Vec::<u16>::new());
        assert_eq!(table.frames().count(), 0);
        assert!(table.validate_offsets(|_| false).is_ok());
    }

    #[test]
    fn test_reject_invalid_frame_encodings_before_decoding_or_writing() {
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(4, 4);
        let invalid_frames = [
            StackFrame::SameFrame { frame_type: 64 },
            StackFrame::SameLocals1StackItemFrame {
                frame_type: 63,
                stack: [attributes::VerificationType::Integer],
            },
            StackFrame::SameLocals1StackItemFrame {
                frame_type: 128,
                stack: [attributes::VerificationType::Integer],
            },
            StackFrame::SameLocals1StackItemFrameExtended {
                frame_type: 246,
                offset_delta: 0,
                stack: [attributes::VerificationType::Integer],
            },
            StackFrame::ChopFrame {
                frame_type: 251,
                offset_delta: 0,
            },
            StackFrame::SameFrameExtended {
                frame_type: 250,
                offset_delta: 0,
            },
            StackFrame::AppendFrame {
                frame_type: 251,
                offset_delta: 0,
                locals: vec![],
            },
            StackFrame::AppendFrame {
                frame_type: 252,
                offset_delta: 0,
                locals: vec![],
            },
            StackFrame::AppendFrame {
                frame_type: 254,
                offset_delta: 0,
                locals: vec![attributes::VerificationType::Integer; 4],
            },
            StackFrame::FullFrame {
                frame_type: 254,
                offset_delta: 0,
                locals: vec![],
                stack: vec![],
            },
        ];

        for stack_frame in invalid_frames {
            let mut bytes = vec![42];
            assert!(matches!(
                stack_frame.to_bytes(&mut bytes),
                Err(crate::Error::InvalidStackFrameType(tag)) if tag == stack_frame.frame_type()
            ));
            assert_eq!(
                bytes,
                [42],
                "invalid frames must not write a partial encoding"
            );
            assert!(matches!(
                DecodedStackMapTable::decode(&[stack_frame], &initial_frame, &class_file, 4),
                Err(VerifyError::ClassFormatError(message))
                    if message == "Invalid StackMapTable frame encoding"
            ));
        }
    }

    #[test]
    fn test_decode_rejects_frames_exceeding_slot_limits() {
        let class_file = create_test_class_file();
        for (locals, stack, max_locals, max_stack) in [
            (vec![attributes::VerificationType::Integer], vec![], 0, 0),
            (vec![attributes::VerificationType::Long], vec![], 1, 0),
            (vec![], vec![attributes::VerificationType::Integer], 0, 0),
            (vec![], vec![attributes::VerificationType::Double], 0, 1),
        ] {
            let initial_frame = Frame::new(max_locals, usize::from(max_stack));
            let stack_frames = [StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 0,
                locals,
                stack,
            }];
            assert!(matches!(
                DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, max_stack),
                Err(VerifyError::ClassFormatError(message))
                    if message == "StackMapTable exceeds max_locals or max_stack"
            ));
        }
    }

    #[test]
    fn test_decode_same_frame() {
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(2, 4);

        let stack_frames = vec![StackFrame::SameFrame { frame_type: 10 }];

        let table =
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 4).unwrap();

        assert!(!table.is_empty());
        assert_eq!(table.len(), 1);

        let frame = table.get(10).unwrap();
        assert_eq!(frame.offset, 10);
        assert_eq!(frame.frame_type, FrameType::Same);
        assert_eq!(frame.stack, [] as [VerificationType; 0]);
    }

    #[test]
    fn test_decode_chop_frame() {
        let class_file = create_test_class_file();
        let mut initial_frame = Frame::new(4, 4);
        initial_frame.locals[0] = VerificationType::Integer;
        initial_frame.locals[1] = VerificationType::Integer;
        initial_frame.locals[2] = VerificationType::Integer;

        let stack_frames = vec![StackFrame::ChopFrame {
            frame_type: 250, // Chop 1 local
            offset_delta: 5,
        }];

        let table =
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 4).unwrap();

        let frame = table.get(5).unwrap();
        assert_eq!(frame.frame_type, FrameType::Chop(1));
        // Should have removed one local
        assert_eq!(frame.locals.len(), 2);
    }

    #[test]
    fn test_decode_chop_frame_rejects_excessive_removal() {
        let class_file = create_test_class_file();
        for (locals, frame_type) in [
            (vec![], 250),
            (vec![VerificationType::Integer], 249),
            (vec![VerificationType::Long, VerificationType::Top], 249),
            (
                vec![
                    VerificationType::Integer,
                    VerificationType::Double,
                    VerificationType::Top,
                ],
                248,
            ),
        ] {
            let mut initial_frame = Frame::new(locals.len(), 0);
            initial_frame.locals = locals;
            let stack_frames = [StackFrame::ChopFrame {
                frame_type,
                offset_delta: 0,
            }];

            assert!(matches!(
                DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 0),
                Err(VerifyError::ClassFormatError(message))
                    if message == "Chop frame removes too many locals"
            ));
        }
    }

    #[test]
    fn test_decode_multiple_frames() {
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(2, 4);

        let stack_frames = vec![
            StackFrame::SameFrame { frame_type: 5 },
            StackFrame::SameFrame { frame_type: 10 },
        ];

        let table =
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 4).unwrap();

        assert_eq!(table.len(), 2);

        // First frame at offset 5
        assert!(table.has_frame_at(5));

        // Second frame at offset 5 + 10 + 1 = 16
        assert!(table.has_frame_at(16));
    }

    #[test]
    fn test_decode_all_frame_types_and_type_conversions() {
        let class_file = create_test_class_file();
        let mut initial_frame = Frame::new(12, 4);
        initial_frame.locals[0] = VerificationType::Integer;

        let stack_frames = vec![
            StackFrame::SameLocals1StackItemFrame {
                frame_type: 64,
                stack: [attributes::VerificationType::Object { cpool_index: 2 }],
            },
            StackFrame::SameLocals1StackItemFrameExtended {
                frame_type: 247,
                offset_delta: 0,
                stack: [attributes::VerificationType::Uninitialized { offset: 3 }],
            },
            StackFrame::AppendFrame {
                frame_type: 253,
                offset_delta: 0,
                locals: vec![
                    attributes::VerificationType::Long,
                    attributes::VerificationType::Double,
                ],
            },
            StackFrame::FullFrame {
                frame_type: 255,
                offset_delta: 0,
                locals: vec![
                    attributes::VerificationType::Top,
                    attributes::VerificationType::Integer,
                    attributes::VerificationType::Float,
                    attributes::VerificationType::Long,
                    attributes::VerificationType::Double,
                    attributes::VerificationType::Null,
                    attributes::VerificationType::UninitializedThis,
                    attributes::VerificationType::Object { cpool_index: 2 },
                    attributes::VerificationType::Uninitialized { offset: 7 },
                ],
                stack: vec![attributes::VerificationType::Integer],
            },
        ];

        let table =
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 8).unwrap();
        assert_eq!(table.offsets().collect::<Vec<_>>(), vec![0, 1, 2, 3]);

        let first = table.get(0).unwrap();
        assert_eq!(first.frame_type, FrameType::SameLocals1StackItem);
        assert_eq!(
            first.stack,
            vec![VerificationType::Object(JavaString::from("TestClass"))]
        );

        let second = table.get(1).unwrap();
        assert_eq!(second.stack, vec![VerificationType::Uninitialized(3)]);

        let appended = table.get(2).unwrap();
        assert_eq!(appended.frame_type, FrameType::Append);
        assert!(appended.locals.contains(&VerificationType::Long));
        assert!(appended.locals.contains(&VerificationType::Double));

        let full = table.get(3).unwrap();
        assert_eq!(full.frame_type, FrameType::Full);
        assert_eq!(full.stack, vec![VerificationType::Integer]);
        assert!(full.locals.contains(&VerificationType::Float));
        assert!(full.locals.contains(&VerificationType::Null));
        assert!(full.locals.contains(&VerificationType::UninitializedThis));
        assert!(full.locals.contains(&VerificationType::Uninitialized(7)));

        let frame = table.to_frame(full, 20, 4);
        assert_eq!(frame.stack, vec![VerificationType::Integer]);
        assert_eq!(
            frame.locals[9],
            VerificationType::Object(JavaString::from("TestClass"))
        );
        assert_eq!(frame.locals[10], VerificationType::Uninitialized(7));
        assert_eq!(table.frames().count(), 4);
        assert!(table.validate_offsets(|offset| offset <= 3).is_ok());
        assert!(table.validate_offsets(|offset| offset != 2).is_err());
    }

    #[test]
    fn test_decode_rejects_invalid_object_stack_class_index() {
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(0, 1);
        let stack_frames = vec![StackFrame::SameLocals1StackItemFrame {
            frame_type: 64,
            stack: [attributes::VerificationType::Object { cpool_index: 99 }],
        }];

        assert!(matches!(
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 1),
            Err(VerifyError::ClassFormatError(_))
        ));
    }

    #[test]
    fn test_decode_rejects_invalid_object_local_class_index() {
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(1, 0);
        let stack_frames = vec![StackFrame::FullFrame {
            frame_type: 255,
            offset_delta: 0,
            locals: vec![attributes::VerificationType::Object { cpool_index: 99 }],
            stack: vec![],
        }];

        assert!(matches!(
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 0),
            Err(VerifyError::ClassFormatError(_))
        ));
    }

    #[test]
    fn test_decode_stack_map_table_overflow() {
        let class_file = create_test_class_file();
        let initial_frame = Frame::new(0, 0);
        let stack_frames = vec![
            StackFrame::SameFrameExtended {
                frame_type: 251,
                offset_delta: u16::MAX,
            },
            StackFrame::SameFrameExtended {
                frame_type: 251,
                offset_delta: 0,
            },
        ];

        assert!(
            DecodedStackMapTable::decode(&stack_frames, &initial_frame, &class_file, 0).is_err()
        );
    }
}
