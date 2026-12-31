pub mod fast_code;

use crate::Result;
use fast_code::FastCode;
use ristretto_classfile::attributes::{Attribute, ExceptionTableEntry, Instruction, LineNumber};
use ristretto_classfile::{ClassFile, FieldType, JavaStr, MethodAccessFlags};
use std::fmt::{Debug, Display, Formatter};
use std::ops::Deref;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
/// Lazily populated pre-decoded interpreter bytecode cache attached to a [`Method`].
#[derive(Default)]
struct FastCodeCache(OnceLock<FastCode>);

impl Clone for FastCodeCache {
    fn clone(&self) -> Self {
        Self(OnceLock::new())
    }
}

impl Debug for FastCodeCache {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("FastCodeCache")
            .field(&self.0.get().is_some())
            .finish()
    }
}

impl PartialEq for FastCodeCache {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

/// Methods borrow immutable definitions from their class; standalone/synthetic methods own theirs.
#[derive(Clone)]
enum MethodDefinition {
    Owned(Box<ristretto_classfile::Method>),
    Shared {
        class_file: Arc<ClassFile<'static>>,
        index: usize,
    },
}

impl Deref for MethodDefinition {
    type Target = ristretto_classfile::Method;

    #[expect(
        clippy::expect_used,
        reason = "from_shared validates the index and retains an immutable classfile"
    )]
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(definition) => definition,
            Self::Shared { class_file, index } => class_file
                .methods
                .get(*index)
                .expect("validated method index"),
        }
    }
}

impl Debug for MethodDefinition {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Debug::fmt(&**self, f)
    }
}

impl PartialEq for MethodDefinition {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

/// Lazily built execution lookup tables for a method's bytecode.
#[derive(Clone, Debug, PartialEq)]
struct MethodCodeTables {
    instruction_offsets: Box<[u16]>,
    instruction_indices: Box<[u16]>,
    branch_targets: Box<[u16]>,
}

impl MethodCodeTables {
    fn build(code: &[Instruction]) -> Self {
        let mut instruction_offsets = Vec::with_capacity(code.len() + 1);
        let mut instruction_indices = Vec::with_capacity(code.len().saturating_mul(2));
        for (index, (offset, instruction)) in Instruction::with_offsets(code).enumerate() {
            let offset_u16 = u16::try_from(offset).unwrap_or(u16::MAX);
            let index_u16 = u16::try_from(index).unwrap_or(u16::MAX);
            instruction_offsets.push(offset_u16);
            instruction_indices.push(index_u16);
            instruction_indices.resize(offset + instruction.byte_len(offset), u16::MAX);
        }
        instruction_offsets.push(u16::try_from(instruction_indices.len()).unwrap_or(u16::MAX));

        // Execution-only cache. The classfile instructions retain signed byte displacements.
        let branch_targets: Vec<u16> = code
            .iter()
            .zip(&instruction_offsets)
            .map(|(instruction, &offset)| {
                instruction
                    .branch_offsets()
                    .next()
                    .and_then(|relative| {
                        usize::try_from(i64::from(offset) + i64::from(relative)).ok()
                    })
                    .and_then(|target| instruction_indices.get(target).copied())
                    .unwrap_or(u16::MAX)
            })
            .collect();

        Self {
            instruction_offsets: instruction_offsets.into_boxed_slice(),
            instruction_indices: instruction_indices.into_boxed_slice(),
            branch_targets: branch_targets.into_boxed_slice(),
        }
    }
}

#[derive(Debug)]
pub struct Method {
    definition: MethodDefinition,
    access_flags: MethodAccessFlags,
    scoped_memory_access: bool,
    name: Box<str>,
    descriptor: Box<str>,
    parsed_descriptor: OnceLock<(Vec<FieldType>, Option<FieldType>)>,
    max_stack: usize,
    max_locals: usize,
    code_attribute: Option<usize>,
    code_tables: OnceLock<MethodCodeTables>,
    fast_code: FastCodeCache,
    /// Conservative per-method bitmask hinting whether this method has entered `RegVmCache`,
    /// `tier1_in_flight`, or `fast_cache` (avoids per-call hash probes in cold-method gating).
    jit_gate_flags: AtomicU8,
    /// Per-method cold Tier-1 invocation counter (avoids global map write locks on cold calls).
    jit_invocations: AtomicU32,
}

impl Clone for Method {
    fn clone(&self) -> Self {
        let parsed_descriptor = OnceLock::new();
        if let Some(parsed) = self.parsed_descriptor.get() {
            let _ = parsed_descriptor.set(parsed.clone());
        }
        let code_tables = OnceLock::new();
        if let Some(tables) = self.code_tables.get() {
            let _ = code_tables.set(tables.clone());
        }
        Self {
            definition: self.definition.clone(),
            access_flags: self.access_flags,
            scoped_memory_access: self.scoped_memory_access,
            name: self.name.clone(),
            descriptor: self.descriptor.clone(),
            parsed_descriptor,
            max_stack: self.max_stack,
            max_locals: self.max_locals,
            code_attribute: self.code_attribute,
            code_tables,
            fast_code: FastCodeCache::default(),
            jit_gate_flags: AtomicU8::new(0),
            jit_invocations: AtomicU32::new(0),
        }
    }
}

impl PartialEq for Method {
    fn eq(&self, other: &Self) -> bool {
        self.definition == other.definition
            && self.access_flags == other.access_flags
            && self.scoped_memory_access == other.scoped_memory_access
            && self.name == other.name
            && self.descriptor == other.descriptor
            && self.max_stack == other.max_stack
            && self.max_locals == other.max_locals
            && self.code_attribute == other.code_attribute
    }
}

impl Method {
    /// Create a new class method with the given definition.
    ///
    /// # Errors
    ///
    /// if the method name cannot be read.
    pub fn from(
        class_file: &ClassFile<'static>,
        definition: &ristretto_classfile::Method,
    ) -> Result<Self> {
        let is_scoped_memory_access_class = class_file
            .class_name()
            .is_ok_and(|name| name == "jdk/internal/misc/ScopedMemoryAccess");
        Self::from_definition(
            class_file,
            definition,
            MethodDefinition::Owned(Box::new(definition.clone())),
            is_scoped_memory_access_class,
        )
    }

    pub(crate) fn from_shared(
        class_file: &Arc<ClassFile<'static>>,
        index: usize,
        is_scoped_memory_access_class: bool,
    ) -> Result<Self> {
        let definition = class_file.methods.get(index).ok_or_else(|| {
            crate::Error::InternalError("Invalid method definition index".to_owned())
        })?;
        Self::from_definition(
            class_file,
            definition,
            MethodDefinition::Shared {
                class_file: class_file.clone(),
                index,
            },
            is_scoped_memory_access_class,
        )
    }

    fn from_definition(
        class_file: &ClassFile<'static>,
        definition: &ristretto_classfile::Method,
        owner: MethodDefinition,
        is_scoped_memory_access_class: bool,
    ) -> Result<Self> {
        let constant_pool = &class_file.constant_pool;
        let name = constant_pool.try_get_utf8(definition.name_index)?;
        let descriptor = constant_pool.try_get_utf8(definition.descriptor_index)?;
        let code_attribute = definition
            .attributes
            .iter()
            .position(|attribute| matches!(attribute, Attribute::Code { .. }));
        let (max_stack, max_locals) =
            match code_attribute.and_then(|index| definition.attributes.get(index)) {
                Some(Attribute::Code {
                    max_stack,
                    max_locals,
                    ..
                }) => (usize::from(*max_stack), usize::from(*max_locals)),
                _ => (0, 0),
            };

        // Validate method descriptor grammar without allocating parameter vectors/strings;
        // `parameters()` / `return_type()` materialize the parsed representation lazily on demand.
        FieldType::validate_method_descriptor(descriptor)?;
        let scoped_memory_access = is_scoped_memory_access_class
            && definition.attributes.iter().any(|attribute| {
                let Attribute::RuntimeVisibleAnnotations { annotations, .. } = attribute else {
                    return false;
                };
                annotations.iter().any(|annotation| {
                    constant_pool
                        .try_get_utf8(annotation.type_index)
                        .is_ok_and(|name| name == "Ljdk/internal/misc/ScopedMemoryAccess$Scoped;")
                })
            });
        Ok(Self {
            definition: owner,
            access_flags: definition.access_flags,
            scoped_memory_access,
            name: name.to_rust_string().into_boxed_str(),
            descriptor: descriptor.to_rust_string().into_boxed_str(),
            parsed_descriptor: OnceLock::new(),
            max_stack,
            max_locals,
            code_attribute,
            code_tables: OnceLock::new(),
            fast_code: FastCodeCache::default(),
            jit_gate_flags: AtomicU8::new(0),
            jit_invocations: AtomicU32::new(0),
        })
    }

    /// Create a synthetic method for intrinsics that don't have class file entries. This is used
    /// for holder class methods that are dynamically generated by the JVM.
    #[must_use]
    pub fn new_synthetic(
        definition: ristretto_classfile::Method,
        name: String,
        descriptor: String,
        parameters: Vec<FieldType>,
        return_type: Option<FieldType>,
    ) -> Self {
        let access_flags = definition.access_flags;
        let parsed_descriptor = OnceLock::new();
        let _ = parsed_descriptor.set((parameters, return_type));
        Self {
            definition: MethodDefinition::Owned(Box::new(definition)),
            access_flags,
            scoped_memory_access: false,
            name: name.into_boxed_str(),
            descriptor: descriptor.into_boxed_str(),
            parsed_descriptor,
            max_stack: 0,
            max_locals: 0,
            code_attribute: None,
            code_tables: OnceLock::new(),
            fast_code: FastCodeCache::default(),
            jit_gate_flags: AtomicU8::new(0),
            jit_invocations: AtomicU32::new(0),
        }
    }

    /// Conservative `jit_gate_flags` bit set when this method is cached in `RegVmCache`.
    pub const JIT_GATE_REG_VM: u8 = 1 << 0;
    /// Conservative `jit_gate_flags` bit set while this method is queued/compiling for Tier-1 JIT.
    pub const JIT_GATE_TIER1_IN_FLIGHT: u8 = 1 << 1;
    /// Conservative `jit_gate_flags` bit set when this method has a compiled `FastFunction`.
    pub const JIT_GATE_FAST_COMPILED: u8 = 1 << 2;
    /// Conservative `jit_gate_flags` bit set when this method has a negative/rejected fast-cache
    /// entry (`function: None`), avoiding repeated threshold/bytecode rescans on rejected methods.
    pub const JIT_GATE_FAST_REJECTED: u8 = 1 << 3;

    /// Returns the conservative per-method JIT cold-gate hint flags (`0` for cold methods).
    #[inline]
    #[must_use]
    pub fn jit_gate_flags(&self) -> u8 {
        self.jit_gate_flags.load(Ordering::Acquire)
    }

    /// Sets one or more conservative `JIT_GATE_*` hint bits on this method.
    #[inline]
    pub fn set_jit_gate_flag(&self, flag: u8) {
        self.jit_gate_flags.fetch_or(flag, Ordering::Release);
    }

    /// Clears one or more conservative `JIT_GATE_*` hint bits on this method.
    #[inline]
    pub fn clear_jit_gate_flag(&self, flag: u8) {
        self.jit_gate_flags.fetch_and(!flag, Ordering::Release);
    }

    /// Increments and returns the new per-method cold Tier-1 invocation count (1-based).
    #[inline]
    pub fn increment_jit_invocations(&self) -> u32 {
        self.jit_invocations
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// Get the method definition.
    #[must_use]
    pub fn definition(&self) -> &ristretto_classfile::Method {
        &self.definition
    }

    /// Get the `ClassFile` that owns this method's bytecode and constant pool, if shared.
    #[must_use]
    pub fn class_file(&self) -> Option<&Arc<ClassFile<'static>>> {
        match &self.definition {
            MethodDefinition::Shared { class_file, .. } => Some(class_file),
            MethodDefinition::Owned(_) => None,
        }
    }

    /// Returns this method's 0-based index in its declaring `ClassFile::methods` table, if shared.
    #[inline]
    #[must_use]
    pub const fn class_file_method_index(&self) -> Option<usize> {
        match &self.definition {
            MethodDefinition::Shared { index, .. } => Some(*index),
            MethodDefinition::Owned(_) => None,
        }
    }

    /// Get the method access flags.
    #[must_use]
    pub fn access_flags(&self) -> &MethodAccessFlags {
        &self.access_flags
    }

    /// Check if the method is public.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.access_flags.contains(MethodAccessFlags::PUBLIC)
    }

    /// Check if the method is private.
    #[must_use]
    pub fn is_private(&self) -> bool {
        self.access_flags.contains(MethodAccessFlags::PRIVATE)
    }

    /// Check if the method is native.
    #[must_use]
    pub fn is_native(&self) -> bool {
        self.access_flags.contains(MethodAccessFlags::NATIVE)
    }

    /// Whether a foreign-memory session must stay accessible until this method returns.
    #[must_use]
    pub fn is_scoped_memory_access(&self) -> bool {
        self.scoped_memory_access
    }

    /// Check if the method is static.
    #[must_use]
    pub fn is_static(&self) -> bool {
        self.access_flags.contains(MethodAccessFlags::STATIC)
    }

    /// Check if the method is abstract.
    #[must_use]
    pub fn is_abstract(&self) -> bool {
        self.access_flags.contains(MethodAccessFlags::ABSTRACT)
    }

    /// Get the method name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Get the method descriptor.
    #[must_use]
    pub fn descriptor(&self) -> &str {
        &self.descriptor
    }

    fn parsed_descriptor(&self) -> &(Vec<FieldType>, Option<FieldType>) {
        self.parsed_descriptor.get_or_init(|| {
            let descriptor = JavaStr::cow_from_str(&self.descriptor);
            FieldType::parse_method_descriptor(&descriptor).unwrap_or_else(|_| (Vec::new(), None))
        })
    }

    #[inline]
    fn code_tables(&self) -> &MethodCodeTables {
        self.code_tables
            .get_or_init(|| MethodCodeTables::build(self.code()))
    }

    /// Get the method parameters.
    #[must_use]
    pub fn parameters(&self) -> &Vec<FieldType> {
        &self.parsed_descriptor().0
    }

    /// Get the method return type.
    #[must_use]
    pub fn return_type(&self) -> Option<&FieldType> {
        self.parsed_descriptor().1.as_ref()
    }

    /// Get the method signature.
    #[must_use]
    pub fn signature(&self) -> String {
        [self.name.as_ref(), self.descriptor.as_ref()].concat()
    }

    /// Get the maximum stack size.
    #[must_use]
    pub fn max_stack(&self) -> usize {
        self.max_stack
    }

    /// Get the maximum number of local variables.
    #[must_use]
    pub fn max_locals(&self) -> usize {
        self.max_locals
    }

    /// Returns `true` if this method's compact [`FastCode`] stream has already been built.
    #[inline]
    #[must_use]
    pub fn has_fast_code(&self) -> bool {
        self.fast_code.0.get().is_some()
    }

    /// Get the compact pre-decoded interpreter bytecode stream, building it lazily on first use.
    #[inline]
    #[must_use]
    pub fn fast_code(&self) -> &FastCode {
        if let Some(code) = self.fast_code.0.get() {
            return code;
        }
        self.init_fast_code()
    }

    #[cold]
    #[inline(never)]
    fn init_fast_code(&self) -> &FastCode {
        self.fast_code.0.get_or_init(|| {
            let code = self.code();
            let needs_tables = code.iter().any(|instruction| {
                matches!(
                    instruction,
                    Instruction::Ifeq(_)
                        | Instruction::Ifne(_)
                        | Instruction::Iflt(_)
                        | Instruction::Ifge(_)
                        | Instruction::Ifgt(_)
                        | Instruction::Ifle(_)
                        | Instruction::If_icmpeq(_)
                        | Instruction::If_icmpne(_)
                        | Instruction::If_icmplt(_)
                        | Instruction::If_icmpge(_)
                        | Instruction::If_icmpgt(_)
                        | Instruction::If_icmple(_)
                        | Instruction::If_acmpeq(_)
                        | Instruction::If_acmpne(_)
                        | Instruction::Goto(_)
                        | Instruction::Goto_w(_)
                        | Instruction::Ifnull(_)
                        | Instruction::Ifnonnull(_)
                        | Instruction::Tableswitch(_)
                        | Instruction::Lookupswitch(_)
                )
            });
            let (offsets, indices, targets): (&[u16], &[u16], &[u16]) = if needs_tables {
                let tables = self.code_tables();
                (
                    &tables.instruction_offsets,
                    &tables.instruction_indices,
                    &tables.branch_targets,
                )
            } else {
                (&[], &[], &[])
            };
            let (is_boolean_return, has_wide_params) = FastCode::descriptor_flags(&self.descriptor);
            let cp = self.class_file().map(|cf| &cf.constant_pool);
            FastCode::build_with_flags(
                code,
                offsets,
                indices,
                targets,
                cp,
                self.max_stack,
                self.max_locals,
                is_boolean_return,
                has_wide_params,
            )
        })
    }

    /// Get the code.
    #[must_use]
    pub fn code(&self) -> &Vec<Instruction> {
        static EMPTY: Vec<Instruction> = Vec::new();
        match self
            .code_attribute
            .and_then(|index| self.definition.attributes.get(index))
        {
            Some(Attribute::Code { code, .. }) => code,
            _ => &EMPTY,
        }
    }

    /// Locate a decoded instruction by its JVM bytecode offset.
    #[inline]
    #[must_use]
    pub fn instruction_index(&self, byte_offset: usize) -> Option<usize> {
        let index = *self.code_tables().instruction_indices.get(byte_offset)?;
        (index != u16::MAX).then_some(usize::from(index))
    }

    /// Byte offset of an instruction, or the exclusive code end at `code().len()`.
    #[inline]
    #[must_use]
    pub fn instruction_offset(&self, index: usize) -> Option<usize> {
        self.code_tables()
            .instruction_offsets
            .get(index)
            .copied()
            .map(usize::from)
    }

    /// Cached decoded destination for the instruction's first signed branch operand.
    /// This execution cache never changes the bytecode or its JVM offset representation.
    #[inline]
    #[must_use]
    pub fn branch_target_index(&self, index: usize) -> Option<usize> {
        let target = *self.code_tables().branch_targets.get(index)?;
        (target != u16::MAX).then_some(usize::from(target))
    }

    /// Get an instruction at a JVM bytecode boundary.
    #[inline]
    #[must_use]
    pub fn instruction_at(&self, byte_offset: usize) -> Option<&Instruction> {
        self.code().get(self.instruction_index(byte_offset)?)
    }

    /// Byte offset immediately after the instruction at `byte_offset`.
    #[inline]
    #[must_use]
    pub fn next_offset(&self, byte_offset: usize) -> Option<usize> {
        self.instruction_offset(self.instruction_index(byte_offset)? + 1)
    }

    /// Returns the borrowed `LineNumberTable` slice from this method's `Code` attribute, if any.
    fn line_numbers(&self) -> &[LineNumber] {
        match self
            .code_attribute
            .and_then(|index| self.definition.attributes.get(index))
        {
            Some(Attribute::Code { attributes, .. }) => attributes
                .iter()
                .find_map(|attribute| match attribute {
                    Attribute::LineNumberTable { line_numbers, .. } => {
                        Some(line_numbers.as_slice())
                    }
                    _ => None,
                })
                .unwrap_or(&[]),
            _ => &[],
        }
    }

    /// Get the line number for a given program counter.
    ///
    /// # Errors
    ///
    /// if the program counter does not index into a valid line number
    #[must_use]
    pub fn line_number(&self, program_counter: usize) -> usize {
        let line_numbers = self.line_numbers();
        let program_counter = u16::try_from(program_counter).unwrap_or(0);
        let index = line_numbers
            .binary_search_by(|line_number| line_number.start_pc.cmp(&program_counter))
            .unwrap_or_else(|index| index.saturating_sub(1));
        let line_number = line_numbers
            .get(index)
            .map_or(0, |line_number| line_number.line_number);
        usize::from(line_number)
    }

    /// Get the exception table.
    #[must_use]
    pub fn exception_table(&self) -> &Vec<ExceptionTableEntry> {
        static EMPTY: Vec<ExceptionTableEntry> = Vec::new();
        match self
            .code_attribute
            .and_then(|index| self.definition.attributes.get(index))
        {
            Some(Attribute::Code {
                exception_table, ..
            }) => exception_table,
            _ => &EMPTY,
        }
    }

    /// Returns `true` if this method is a non-native, non-abstract, non-synchronized bytecode
    /// method whose entire body is a single `return` instruction with no exception handlers
    /// (e.g., `java.lang.Object.finalize()` or `java.lang.Enum.finalize()`).
    #[must_use]
    pub fn is_empty_void_return(&self) -> bool {
        !self.is_native()
            && !self.is_abstract()
            && !self.access_flags.contains(MethodAccessFlags::SYNCHRONIZED)
            && matches!(self.code().as_slice(), [Instruction::Return])
            && self.exception_table().is_empty()
    }

    /// Get the attributes.
    #[must_use]
    pub fn attributes(&self) -> &Vec<Attribute> {
        &self.definition.attributes
    }
}

impl Display for Method {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let parameters = self
            .parameters()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<String>>()
            .join(", ");
        let return_type = match self.return_type() {
            Some(field_type) => field_type.to_string(),
            None => "void".to_string(),
        };
        write!(f, "{}({parameters}) -> {return_type}", self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classfile::ConstantPool;

    #[test]
    fn test_method() -> Result<()> {
        let mut constant_pool = ConstantPool::new();
        let name_index = constant_pool.add_utf8("test")?;
        let descriptor_index = constant_pool.add_utf8("()V")?;
        let code_attribute = Attribute::Code {
            name_index: 0,
            max_stack: 1,
            max_locals: 2,
            code: Vec::new(),
            exception_table: Vec::new(),
            attributes: Vec::new(),
        };
        let method = ristretto_classfile::Method {
            name_index,
            descriptor_index,
            attributes: vec![code_attribute],
            ..Default::default()
        };
        let class_file = ClassFile {
            constant_pool,
            methods: vec![method.clone()],
            ..Default::default()
        };
        let method = Method::from(&class_file, &method)?;
        assert_eq!(method.access_flags(), &MethodAccessFlags::empty());
        assert!(!method.is_public());
        assert!(!method.is_private());
        assert!(!method.is_native());
        assert!(!method.is_static());
        assert!(!method.is_abstract());
        assert_eq!(method.name(), "test");
        assert_eq!(method.descriptor(), "()V");
        assert_eq!(method.signature(), "test()V");
        assert_eq!(method.parameters().as_slice(), []);
        assert_eq!(method.return_type(), None);
        assert_eq!(method.max_stack, 1);
        assert_eq!(method.max_locals, 2);
        assert_eq!(method.code().as_slice(), []);
        assert_eq!(method.line_number(0), 0);
        Ok(())
    }

    #[test]
    fn test_branch_cache_preserves_signed_bytes_and_boundaries() -> Result<()> {
        let mut class_file = ClassFile::default();
        let name_index = class_file.constant_pool.add_utf8("branches")?;
        let descriptor_index = class_file.constant_pool.add_utf8("()V")?;
        for (code, expected) in [
            (
                vec![
                    Instruction::Bipush(1),
                    Instruction::Ifeq(6),
                    Instruction::Goto(-5),
                    Instruction::Return,
                ],
                vec![None, Some(3), Some(0), None],
            ),
            (
                vec![Instruction::Goto_w(5), Instruction::Goto_w(-5)],
                vec![Some(1), Some(0)],
            ),
            (vec![Instruction::Goto(1)], vec![None]),
            (vec![Instruction::Goto(-1)], vec![None]),
            (vec![Instruction::Goto(3)], vec![None]),
        ] {
            let bytes = Instruction::encode(&code)?;
            let definition = ristretto_classfile::Method {
                name_index,
                descriptor_index,
                attributes: vec![Attribute::Code {
                    name_index: 0,
                    max_stack: 1,
                    max_locals: 0,
                    code,
                    exception_table: vec![],
                    attributes: vec![],
                }],
                ..Default::default()
            };
            let method = Method::from(&class_file, &definition)?;
            assert_eq!(Instruction::encode(method.code())?, bytes);
            let Attribute::Code { code, .. } = &method.definition().attributes[0] else {
                panic!("missing code");
            };
            assert!(std::ptr::eq(code, method.code()));
            for (index, target) in expected.into_iter().enumerate() {
                assert_eq!(method.branch_target_index(index), target);
            }
        }
        Ok(())
    }

    #[test]
    fn test_to_string() {
        let method = Method {
            definition: MethodDefinition::Owned(Box::default()),
            access_flags: MethodAccessFlags::empty(),
            scoped_memory_access: false,
            name: "test".into(),
            descriptor: "()V".into(),
            parsed_descriptor: OnceLock::new(),
            max_stack: 1,
            max_locals: 2,
            code_attribute: None,
            code_tables: OnceLock::new(),
            fast_code: FastCodeCache::default(),
            jit_gate_flags: AtomicU8::new(0),
            jit_invocations: AtomicU32::new(0),
        };
        assert_eq!("test() -> void", method.to_string());
    }

    #[test]
    fn test_fast_code_cache_traits_and_lazy_init() -> Result<()> {
        let mut constant_pool = ConstantPool::default();
        let code_index = constant_pool.add_utf8("Code")?;
        let name_index = constant_pool.add_utf8("add")?;
        let descriptor_index = constant_pool.add_utf8("(II)I")?;
        let class_file = ClassFile {
            constant_pool,
            ..Default::default()
        };
        let definition = ristretto_classfile::Method {
            access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::STATIC,
            name_index,
            descriptor_index,
            attributes: vec![Attribute::Code {
                name_index: code_index,
                max_stack: 2,
                max_locals: 2,
                code: vec![
                    Instruction::Iload_0,
                    Instruction::Iload_1,
                    Instruction::Iadd,
                    Instruction::Ireturn,
                ],
                exception_table: vec![],
                attributes: vec![],
            }],
        };
        let method = Method::from(&class_file, &definition)?;
        let debug_before = format!("{method:?}");
        assert!(debug_before.contains("FastCodeCache(false)"));

        let first = method.fast_code();
        let second = method.fast_code();
        assert!(std::ptr::eq(first, second));
        let debug_after = format!("{method:?}");
        assert!(debug_after.contains("FastCodeCache(true)"));

        let cloned = method.clone();
        assert_eq!(method, cloned);
        assert!(format!("{cloned:?}").contains("FastCodeCache(false)"));
        Ok(())
    }

    #[test]
    fn test_method_clone_with_caches_next_offset_display_and_abstract_tables() -> Result<()> {
        let mut cp = ConstantPool::default();
        let code_index = cp.add_utf8("Code")?;
        let name_index = cp.add_utf8("compute")?;
        let desc_index = cp.add_utf8("(I)Ljava/lang/String;")?;
        let abs_name = cp.add_utf8("absMethod")?;
        let abs_desc = cp.add_utf8("()V")?;
        let class_file = Arc::new(ClassFile {
            constant_pool: cp,
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC,
                    name_index,
                    descriptor_index: desc_index,
                    attributes: vec![Attribute::Code {
                        name_index: code_index,
                        max_stack: 2,
                        max_locals: 2,
                        code: vec![Instruction::Aconst_null, Instruction::Areturn],
                        exception_table: vec![],
                        attributes: vec![],
                    }],
                },
                ristretto_classfile::Method {
                    access_flags: MethodAccessFlags::PUBLIC | MethodAccessFlags::ABSTRACT,
                    name_index: abs_name,
                    descriptor_index: abs_desc,
                    attributes: vec![],
                },
            ],
            ..Default::default()
        });

        // Out-of-bounds method index returns InternalError.
        assert!(Method::from_shared(&class_file, 99, false).is_err());

        let m = Method::from_shared(&class_file, 0, false)?;
        // Populate both `parsed_descriptor` and `code_tables` before cloning.
        assert_eq!(m.parameters().len(), 1);
        assert!(m.return_type().is_some());
        assert_eq!(m.next_offset(0), Some(1));
        assert_eq!(m.next_offset(99), None);
        assert!(format!("{m}").contains("compute"));
        assert!(format!("{m:?}").contains("FastCodeCache"));
        let m_clone = m.clone();
        assert_eq!(m, m_clone);

        // Abstract method (no Code attribute) returns empty line_numbers and exception_table.
        let abs_m = Method::from_shared(&class_file, 1, false)?;
        assert_eq!(abs_m.line_numbers(), &[] as &[LineNumber]);
        assert_eq!(abs_m.exception_table(), &[] as &[ExceptionTableEntry]);
        Ok(())
    }
}
