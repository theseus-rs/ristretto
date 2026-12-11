use super::{Attribute, AttributeKind, AttributeLocation, ModuleAttribute};
use crate::attributes::{
    Annotation, AnnotationElement, BootstrapMethod, ExceptionTableEntry, Exports, InnerClass,
    Instruction, LineNumber, LocalVariableTable, LocalVariableTypeTable, MethodParameter,
    ModuleAccessFlags, Opens, ParameterAnnotation, Provides, Record, Requires, StackFrame,
    TypeAnnotation,
};
use crate::byte_reader::ByteReader;
use crate::constant::Constant;
use crate::constant_pool::ConstantPool;
use crate::error::Error::{InvalidAttributeLength, InvalidAttributeNameIndex};
use crate::error::Result;
use crate::{JAVA_6, mutf8};
use byteorder::{BigEndian, WriteBytesExt};

/// Compact O(1) bytecode instruction boundary set; avoids heap allocation for methods <= 512 bytes.
enum BoundaryBitset {
    Inline([u64; 8]),
    Heap(Vec<u64>),
}

impl BoundaryBitset {
    fn build(code_length: usize, instructions: &[Instruction]) -> Self {
        let words = code_length.div_ceil(64);
        if words <= 8 {
            let mut bits = [0u64; 8];
            for (offset, _) in Instruction::with_offsets(instructions) {
                if let Some(word) = bits.get_mut(offset >> 6) {
                    *word |= 1u64 << (offset & 63);
                }
            }
            Self::Inline(bits)
        } else {
            let mut bits = vec![0u64; words];
            for (offset, _) in Instruction::with_offsets(instructions) {
                if let Some(word) = bits.get_mut(offset >> 6) {
                    *word |= 1u64 << (offset & 63);
                }
            }
            Self::Heap(bits)
        }
    }

    #[inline]
    fn contains(&self, pc: u16) -> bool {
        let offset = usize::from(pc);
        let slice: &[u64] = match self {
            Self::Inline(bits) => bits,
            Self::Heap(bits) => bits,
        };
        slice
            .get(offset >> 6)
            .is_some_and(|&word| (word & (1u64 << (offset & 63))) != 0)
    }
}

impl Attribute {
    /// Deserializes an Attribute from bytes.
    ///
    /// This method reads an attribute from the provided byte reader, using the constant pool to
    /// resolve attribute names.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::attributes::Attribute;
    /// use ristretto_classfile::ConstantPool;
    /// use ristretto_classfile::byte_reader::ByteReader;
    /// use byteorder::{BigEndian, WriteBytesExt};
    ///
    /// // Create a constant pool with the necessary entries
    /// let mut constant_pool = ConstantPool::new();
    /// let name_index = constant_pool.add_utf8("SourceFile")?;
    /// let source_file_index = constant_pool.add_utf8("MyClass.java")?;
    ///
    /// // Create bytes representing a SourceFile attribute
    /// let mut bytes = Vec::new();
    /// bytes.write_u16::<BigEndian>(name_index)?;        // name_index
    /// bytes.write_u32::<BigEndian>(2)?;                 // attribute_length
    /// bytes.write_u16::<BigEndian>(source_file_index)?; // source_file_index
    ///
    /// // Deserialize the attribute
    /// let mut reader = ByteReader::new(&bytes);
    /// let attribute = Attribute::from_bytes(&constant_pool, &mut reader)?;
    ///
    /// // Verify the deserialized attribute
    /// if let Attribute::SourceFile { name_index: attr_name_idx, source_file_index: attr_source_idx } = attribute {
    ///     assert_eq!(attr_name_idx, name_index);
    ///     assert_eq!(attr_source_idx, source_file_index);
    /// } else {
    ///     panic!("Expected SourceFile attribute");
    /// }
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// - Returns `InvalidAttributeNameIndex` if the name index is invalid in the constant pool.
    /// - Returns `InvalidAttributeLength` if the attribute length doesn't match the expected length.
    /// - Returns other errors if deserialization of specific attribute types fails.
    pub fn from_bytes(
        constant_pool: &ConstantPool<'_>,
        bytes: &mut ByteReader<'_>,
    ) -> Result<Self> {
        Self::from_bytes_in(constant_pool, bytes, AttributeLocation::Any)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "dispatch over class-file attribute formats"
    )]
    pub(crate) fn from_bytes_in(
        constant_pool: &ConstantPool<'_>,
        bytes: &mut ByteReader<'_>,
        location: AttributeLocation,
    ) -> Result<Self> {
        let name_index = bytes.read_u16()?;
        let Some(Constant::Utf8(attribute_name)) = constant_pool.get_unchecked(name_index) else {
            return Err(InvalidAttributeNameIndex(name_index));
        };

        let info_length = bytes.read_u32()?;
        let mut info = bytes.read_nested(info_length as usize)?;
        let bytes = &mut info;
        let kind = AttributeKind::from_name(attribute_name.as_bytes())
            .filter(|kind| {
                location.recognizes(*kind)
                    && bytes.class_major_version >= kind.minimum_major_version()
            })
            .unwrap_or(AttributeKind::Unknown);
        let attribute = match kind {
            AttributeKind::ConstantValue => {
                if info_length != 2 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::ConstantValue {
                    name_index,
                    constant_value_index: bytes.read_u16()?,
                }
            }
            AttributeKind::Code => {
                let max_stack = bytes.read_u16()?;
                let max_locals = bytes.read_u16()?;

                let code_length = bytes.read_u32()?;
                if !(1..=65535).contains(&code_length) {
                    return Err(InvalidAttributeLength(code_length));
                }
                let code_slice = bytes.read_bytes(code_length as usize)?;
                let instructions = Instruction::decode(code_slice)?;
                let exception_length = bytes.read_u16()?;
                let mut exception_table =
                    Vec::with_capacity((exception_length as usize).min(bytes.remaining()));
                // Most methods have no metadata that refers to bytecode boundaries, and 99% of
                // methods that do are <= 512 bytes and fit inside a stack-allocated 64-byte bitset
                // with O(1) boundary lookups and zero heap allocation.
                let boundaries = std::cell::OnceCell::new();
                let boundary = |pc: u16| {
                    boundaries
                        .get_or_init(|| BoundaryBitset::build(code_length as usize, &instructions))
                        .contains(pc)
                };
                for _ in 0..exception_length {
                    let entry = ExceptionTableEntry::from_bytes(bytes)?;
                    for pc in [entry.range_pc.start, entry.handler_pc] {
                        if !boundary(pc) {
                            return Err(crate::Error::InvalidInstructionOffset(u32::from(pc)));
                        }
                    }
                    if (u32::from(entry.range_pc.end) != code_length
                        && !boundary(entry.range_pc.end))
                        || entry.range_pc.start >= entry.range_pc.end
                    {
                        return Err(crate::Error::InvalidInstructionOffset(u32::from(
                            entry.range_pc.end,
                        )));
                    }
                    exception_table.push(entry);
                }
                let attributes = Self::from_bytes_code_attributes(constant_pool, bytes)?;
                for attribute in &attributes {
                    // Frame encodings were parsed above. Java 6 frame offsets may
                    // be stale and must reach type checking before inference fallback.
                    if bytes.class_major_version == JAVA_6.major()
                        && matches!(attribute, Self::StackMapTable { .. })
                    {
                        continue;
                    }
                    crate::attributes::code_metadata::validate(
                        attribute,
                        u16::try_from(code_length)?,
                        boundary,
                    )?;
                }
                Self::Code {
                    name_index,
                    max_stack,
                    max_locals,
                    code: instructions,
                    exception_table,
                    attributes,
                }
            }
            AttributeKind::StackMapTable => {
                let frames_count = bytes.read_u16()?;
                let mut frames = Vec::with_capacity((frames_count as usize).min(bytes.remaining()));
                for _ in 0..frames_count {
                    let stack_frame = StackFrame::from_bytes(bytes)?;
                    frames.push(stack_frame);
                }
                Self::StackMapTable { name_index, frames }
            }
            AttributeKind::Exceptions => {
                let exception_indexes_count = bytes.read_u16()?;
                let mut exception_indexes =
                    Vec::with_capacity((exception_indexes_count as usize).min(bytes.remaining()));
                for _ in 0..exception_indexes_count {
                    exception_indexes.push(bytes.read_u16()?);
                }
                Self::Exceptions {
                    name_index,
                    exception_indexes,
                }
            }
            AttributeKind::InnerClasses => {
                let classes_count = bytes.read_u16()?;
                let mut classes =
                    Vec::with_capacity((classes_count as usize).min(bytes.remaining()));
                for _ in 0..classes_count {
                    let inner_class = InnerClass::from_bytes(bytes)?;
                    classes.push(inner_class);
                }
                Self::InnerClasses {
                    name_index,
                    classes,
                }
            }
            AttributeKind::EnclosingMethod => {
                if info_length != 4 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::EnclosingMethod {
                    name_index,
                    class_index: bytes.read_u16()?,
                    method_index: bytes.read_u16()?,
                }
            }
            AttributeKind::Synthetic => {
                if info_length != 0 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::Synthetic { name_index }
            }
            AttributeKind::Signature => {
                if info_length != 2 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::Signature {
                    name_index,
                    signature_index: bytes.read_u16()?,
                }
            }
            AttributeKind::SourceFile => {
                if info_length != 2 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::SourceFile {
                    name_index,
                    source_file_index: bytes.read_u16()?,
                }
            }
            AttributeKind::SourceDebugExtension => {
                let debug_extension_bytes = bytes.read_bytes(info_length as usize)?;
                let debug_extension = mutf8::from_bytes(debug_extension_bytes)?;
                if mutf8::to_bytes(&debug_extension)? == debug_extension_bytes {
                    Self::SourceDebugExtension {
                        name_index,
                        debug_extension,
                    }
                } else {
                    // Rust String cannot represent isolated UTF-16 surrogates. Preserve the bytes.
                    Self::Unknown {
                        name_index,
                        info: debug_extension_bytes.to_vec(),
                    }
                }
            }
            AttributeKind::LineNumberTable => {
                let line_number_table_count = bytes.read_u16()?;
                let mut line_numbers =
                    Vec::with_capacity((line_number_table_count as usize).min(bytes.remaining()));
                for _ in 0..line_number_table_count {
                    line_numbers.push(LineNumber::from_bytes(bytes)?);
                }
                Self::LineNumberTable {
                    name_index,
                    line_numbers,
                }
            }
            AttributeKind::LocalVariableTable => {
                let variables_count = bytes.read_u16()?;
                let mut variables =
                    Vec::with_capacity((variables_count as usize).min(bytes.remaining()));
                for _ in 0..variables_count {
                    variables.push(LocalVariableTable::from_bytes(bytes)?);
                }
                Self::LocalVariableTable {
                    name_index,
                    variables,
                }
            }
            AttributeKind::LocalVariableTypeTable => {
                let variable_types_count = bytes.read_u16()?;
                let mut variable_types =
                    Vec::with_capacity((variable_types_count as usize).min(bytes.remaining()));
                for _ in 0..variable_types_count {
                    variable_types.push(LocalVariableTypeTable::from_bytes(bytes)?);
                }
                Self::LocalVariableTypeTable {
                    name_index,
                    variable_types,
                }
            }
            AttributeKind::Deprecated => {
                if info_length != 0 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::Deprecated { name_index }
            }
            AttributeKind::RuntimeVisibleAnnotations => {
                let annotations_count = bytes.read_u16()?;
                let mut annotations =
                    Vec::with_capacity((annotations_count as usize).min(bytes.remaining()));
                for _ in 0..annotations_count {
                    let annotation = Annotation::from_bytes(bytes)?;
                    annotations.push(annotation);
                }
                Self::RuntimeVisibleAnnotations {
                    name_index,
                    annotations,
                }
            }
            AttributeKind::RuntimeInvisibleAnnotations => {
                let annotations_count = bytes.read_u16()?;
                let mut annotations =
                    Vec::with_capacity((annotations_count as usize).min(bytes.remaining()));
                for _ in 0..annotations_count {
                    let annotation = Annotation::from_bytes(bytes)?;
                    annotations.push(annotation);
                }
                Self::RuntimeInvisibleAnnotations {
                    name_index,
                    annotations,
                }
            }
            AttributeKind::RuntimeVisibleParameterAnnotations => {
                let parameter_annotations_count = bytes.read_u8()?;
                let mut parameter_annotations = Vec::with_capacity(
                    (parameter_annotations_count as usize).min(bytes.remaining()),
                );
                for _ in 0..parameter_annotations_count {
                    let parameter_annotation = ParameterAnnotation::from_bytes(bytes)?;
                    parameter_annotations.push(parameter_annotation);
                }
                Self::RuntimeVisibleParameterAnnotations {
                    name_index,
                    parameter_annotations,
                }
            }
            AttributeKind::RuntimeInvisibleParameterAnnotations => {
                let parameter_annotations_count = bytes.read_u8()?;
                let mut parameter_annotations = Vec::with_capacity(
                    (parameter_annotations_count as usize).min(bytes.remaining()),
                );
                for _ in 0..parameter_annotations_count {
                    let parameter_annotation = ParameterAnnotation::from_bytes(bytes)?;
                    parameter_annotations.push(parameter_annotation);
                }
                Self::RuntimeInvisibleParameterAnnotations {
                    name_index,
                    parameter_annotations,
                }
            }
            AttributeKind::RuntimeVisibleTypeAnnotations => {
                let type_annotations_count = bytes.read_u16()?;
                let mut type_annotations =
                    Vec::with_capacity((type_annotations_count as usize).min(bytes.remaining()));
                for _ in 0..type_annotations_count {
                    let type_annotation = TypeAnnotation::from_bytes(bytes)?;
                    type_annotations.push(type_annotation);
                }
                Self::RuntimeVisibleTypeAnnotations {
                    name_index,
                    type_annotations,
                }
            }
            AttributeKind::RuntimeInvisibleTypeAnnotations => {
                let type_annotations_count = bytes.read_u16()?;
                let mut type_annotations =
                    Vec::with_capacity((type_annotations_count as usize).min(bytes.remaining()));
                for _ in 0..type_annotations_count {
                    let type_annotation = TypeAnnotation::from_bytes(bytes)?;
                    type_annotations.push(type_annotation);
                }
                Self::RuntimeInvisibleTypeAnnotations {
                    name_index,
                    type_annotations,
                }
            }
            AttributeKind::AnnotationDefault => {
                let element = AnnotationElement::from_bytes(bytes)?;
                Self::AnnotationDefault {
                    name_index,
                    element,
                }
            }
            AttributeKind::BootstrapMethods => {
                let bootstrap_methods_count = bytes.read_u16()?;
                let mut methods =
                    Vec::with_capacity((bootstrap_methods_count as usize).min(bytes.remaining()));
                for _ in 0..bootstrap_methods_count {
                    let bootstrap_method = BootstrapMethod::from_bytes(bytes)?;
                    methods.push(bootstrap_method);
                }
                Self::BootstrapMethods {
                    name_index,
                    methods,
                }
            }
            AttributeKind::MethodParameters => {
                let parameters_count = bytes.read_u8()?;
                let mut parameters =
                    Vec::with_capacity((parameters_count as usize).min(bytes.remaining()));
                for _ in 0..parameters_count {
                    let method_parameters = MethodParameter::from_bytes(bytes)?;
                    parameters.push(method_parameters);
                }
                Self::MethodParameters {
                    name_index,
                    parameters,
                }
            }
            AttributeKind::Module => {
                let module_name_index = bytes.read_u16()?;
                let flags = ModuleAccessFlags::from_bytes(bytes)?;
                let version_index = bytes.read_u16()?;
                let requires_count = bytes.read_u16()?;
                let mut requires =
                    Vec::with_capacity((requires_count as usize).min(bytes.remaining()));
                for _ in 0..requires_count {
                    let require = Requires::from_bytes(bytes)?;
                    requires.push(require);
                }
                let exports_count = bytes.read_u16()?;
                let mut exports =
                    Vec::with_capacity((exports_count as usize).min(bytes.remaining()));
                for _ in 0..exports_count {
                    let export = Exports::from_bytes(bytes)?;
                    exports.push(export);
                }
                let opens_count = bytes.read_u16()?;
                let mut opens = Vec::with_capacity((opens_count as usize).min(bytes.remaining()));
                for _ in 0..opens_count {
                    let open = Opens::from_bytes(bytes)?;
                    opens.push(open);
                }
                let uses_count = bytes.read_u16()?;
                let mut uses = Vec::with_capacity((uses_count as usize).min(bytes.remaining()));
                for _ in 0..uses_count {
                    uses.push(bytes.read_u16()?);
                }
                let provides_count = bytes.read_u16()?;
                let mut provides =
                    Vec::with_capacity((provides_count as usize).min(bytes.remaining()));
                for _ in 0..provides_count {
                    let provide = Provides::from_bytes(bytes)?;
                    provides.push(provide);
                }
                Self::Module {
                    name_index,
                    module: Box::new(ModuleAttribute {
                        module_name_index,
                        flags,
                        version_index,
                        requires,
                        exports,
                        opens,
                        uses,
                        provides,
                    }),
                }
            }
            AttributeKind::ModulePackages => {
                let package_indexes_count = bytes.read_u16()?;
                let mut package_indexes =
                    Vec::with_capacity((package_indexes_count as usize).min(bytes.remaining()));
                for _ in 0..package_indexes_count {
                    package_indexes.push(bytes.read_u16()?);
                }
                Self::ModulePackages {
                    name_index,
                    package_indexes,
                }
            }
            AttributeKind::ModuleMainClass => {
                if info_length != 2 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::ModuleMainClass {
                    name_index,
                    main_class_index: bytes.read_u16()?,
                }
            }
            AttributeKind::NestHost => {
                if info_length != 2 {
                    return Err(InvalidAttributeLength(info_length));
                }
                Self::NestHost {
                    name_index,
                    host_class_index: bytes.read_u16()?,
                }
            }
            AttributeKind::NestMembers => {
                let class_indexes_count = bytes.read_u16()?;
                let mut class_indexes =
                    Vec::with_capacity((class_indexes_count as usize).min(bytes.remaining()));
                for _ in 0..class_indexes_count {
                    class_indexes.push(bytes.read_u16()?);
                }
                Self::NestMembers {
                    name_index,
                    class_indexes,
                }
            }
            AttributeKind::Record => {
                let record_count = bytes.read_u16()?;
                let mut records =
                    Vec::with_capacity((record_count as usize).min(bytes.remaining()));
                for _ in 0..record_count {
                    let record = Record::from_bytes(constant_pool, bytes)?;
                    records.push(record);
                }
                Self::Record {
                    name_index,
                    records,
                }
            }
            AttributeKind::PermittedSubclasses => {
                let class_indexes_count = bytes.read_u16()?;
                let mut class_indexes =
                    Vec::with_capacity((class_indexes_count as usize).min(bytes.remaining()));
                for _ in 0..class_indexes_count {
                    class_indexes.push(bytes.read_u16()?);
                }
                Self::PermittedSubclasses {
                    name_index,
                    class_indexes,
                }
            }
            AttributeKind::Unknown => {
                let info = bytes.read_bytes(info_length as usize)?.to_vec();
                Self::Unknown { name_index, info }
            }
        };
        if bytes.remaining() != 0 {
            return Err(InvalidAttributeLength(info_length));
        }
        Ok(attribute)
    }

    fn from_bytes_code_attributes(
        constant_pool: &ConstantPool<'_>,
        bytes: &mut ByteReader<'_>,
    ) -> Result<Vec<Self>> {
        let count = bytes.read_u16()?;
        std::iter::repeat_with(|| {
            Self::from_bytes_in(constant_pool, bytes, AttributeLocation::Code)
        })
        .take(usize::from(count))
        .collect()
    }

    /// Serialize the Attribute to bytes.
    ///
    /// This method writes the attribute to the provided byte vector in the format expected by the
    /// JVM specification.
    ///
    /// # Errors
    ///
    /// - Returns an error if serialization of any part of the attribute fails.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::attributes::Attribute;
    /// use ristretto_classfile::Result;
    ///
    /// let source_file = Attribute::SourceFile {
    ///     name_index: 1,
    ///     source_file_index: 2,
    /// };
    ///
    /// let mut bytes = Vec::new();
    /// source_file.to_bytes(&mut bytes)?;
    ///
    /// assert_eq!(bytes, vec![0, 1, 0, 0, 0, 2, 0, 2]);
    /// # Ok::<(), ristretto_classfile::Error>(())
    /// ```
    pub fn to_bytes(&self, bytes: &mut Vec<u8>) -> Result<()> {
        let start = bytes.len();
        let result = self.write_bytes(bytes);
        if result.is_err() {
            bytes.truncate(start);
        }
        result
    }

    #[expect(clippy::too_many_lines)]
    #[expect(clippy::match_same_arms)]
    fn write_bytes(&self, bytes: &mut Vec<u8>) -> Result<()> {
        bytes.write_u16::<BigEndian>(self.name_index())?;
        let length_offset = bytes.len();
        bytes.write_u32::<BigEndian>(0)?;
        let payload_start = bytes.len();
        match self {
            Self::ConstantValue {
                constant_value_index,
                ..
            } => bytes.write_u16::<BigEndian>(*constant_value_index)?,
            Self::Code {
                max_stack,
                max_locals,
                code,
                exception_table,
                attributes,
                ..
            } => {
                bytes.write_u16::<BigEndian>(*max_stack)?;
                bytes.write_u16::<BigEndian>(*max_locals)?;

                let code_bytes = Instruction::encode(code)?;
                let code_length = u32::try_from(code_bytes.len())?;
                if !(1..=65535).contains(&code_length) {
                    return Err(InvalidAttributeLength(code_length));
                }
                bytes.write_u32::<BigEndian>(code_length)?;
                bytes.extend_from_slice(code_bytes.as_slice());

                let exceptions_length = u16::try_from(exception_table.len())?;
                bytes.write_u16::<BigEndian>(exceptions_length)?;
                for exception in exception_table {
                    exception.to_bytes(bytes)?;
                }
                bytes.write_u16::<BigEndian>(u16::try_from(attributes.len())?)?;
                for attribute in attributes {
                    attribute.to_bytes(bytes)?;
                }
            }
            Self::StackMapTable { frames, .. } => {
                let frames_length = u16::try_from(frames.len())?;
                bytes.write_u16::<BigEndian>(frames_length)?;
                for frame in frames {
                    frame.to_bytes(bytes)?;
                }
            }
            Self::Exceptions {
                exception_indexes, ..
            } => {
                let exception_indexes_length = u16::try_from(exception_indexes.len())?;
                bytes.write_u16::<BigEndian>(exception_indexes_length)?;
                for exception_index in exception_indexes {
                    bytes.write_u16::<BigEndian>(*exception_index)?;
                }
            }
            Self::InnerClasses { classes, .. } => {
                let classes_length = u16::try_from(classes.len())?;
                bytes.write_u16::<BigEndian>(classes_length)?;
                for inner_class in classes {
                    inner_class.to_bytes(bytes)?;
                }
            }
            Self::EnclosingMethod {
                class_index,
                method_index,
                ..
            } => {
                bytes.write_u16::<BigEndian>(*class_index)?;
                bytes.write_u16::<BigEndian>(*method_index)?;
            }
            Self::Synthetic { .. } => {}
            Self::Signature {
                signature_index, ..
            } => bytes.write_u16::<BigEndian>(*signature_index)?,
            Self::SourceFile {
                source_file_index, ..
            } => bytes.write_u16::<BigEndian>(*source_file_index)?,
            Self::SourceDebugExtension {
                debug_extension, ..
            } => {
                bytes.extend_from_slice(&mutf8::to_bytes(debug_extension)?);
            }
            Self::LineNumberTable { line_numbers, .. } => {
                let line_numbers_length = u16::try_from(line_numbers.len())?;
                bytes.write_u16::<BigEndian>(line_numbers_length)?;
                for line_number in line_numbers {
                    line_number.to_bytes(bytes)?;
                }
            }
            Self::LocalVariableTable { variables, .. } => {
                let variables_length = u16::try_from(variables.len())?;
                bytes.write_u16::<BigEndian>(variables_length)?;
                for variable in variables {
                    variable.to_bytes(bytes)?;
                }
            }
            Self::LocalVariableTypeTable { variable_types, .. } => {
                let variable_types_length = u16::try_from(variable_types.len())?;
                bytes.write_u16::<BigEndian>(variable_types_length)?;
                for variable_type in variable_types {
                    variable_type.to_bytes(bytes)?;
                }
            }
            Self::Deprecated { .. } => {}
            Self::RuntimeVisibleAnnotations { annotations, .. } => {
                let annotations_length = u16::try_from(annotations.len())?;
                bytes.write_u16::<BigEndian>(annotations_length)?;
                for annotation in annotations {
                    annotation.to_bytes(bytes)?;
                }
            }
            Self::RuntimeInvisibleAnnotations { annotations, .. } => {
                let annotations_length = u16::try_from(annotations.len())?;
                bytes.write_u16::<BigEndian>(annotations_length)?;
                for annotation in annotations {
                    annotation.to_bytes(bytes)?;
                }
            }
            Self::RuntimeVisibleParameterAnnotations {
                parameter_annotations,
                ..
            } => {
                let parameter_annotations_length = u8::try_from(parameter_annotations.len())?;
                bytes.write_u8(parameter_annotations_length)?;
                for parameter_annotation in parameter_annotations {
                    parameter_annotation.to_bytes(bytes)?;
                }
            }
            Self::RuntimeInvisibleParameterAnnotations {
                parameter_annotations,
                ..
            } => {
                let parameter_annotations_length = u8::try_from(parameter_annotations.len())?;
                bytes.write_u8(parameter_annotations_length)?;
                for parameter_annotation in parameter_annotations {
                    parameter_annotation.to_bytes(bytes)?;
                }
            }
            Self::RuntimeVisibleTypeAnnotations {
                type_annotations, ..
            } => {
                let type_annotations_length = u16::try_from(type_annotations.len())?;
                bytes.write_u16::<BigEndian>(type_annotations_length)?;
                for type_annotation in type_annotations {
                    type_annotation.to_bytes(bytes)?;
                }
            }
            Self::RuntimeInvisibleTypeAnnotations {
                type_annotations, ..
            } => {
                let type_annotations_length = u16::try_from(type_annotations.len())?;
                bytes.write_u16::<BigEndian>(type_annotations_length)?;
                for type_annotation in type_annotations {
                    type_annotation.to_bytes(bytes)?;
                }
            }
            Self::AnnotationDefault { element, .. } => {
                element.to_bytes(bytes)?;
            }
            Self::BootstrapMethods { methods, .. } => {
                let methods_length = u16::try_from(methods.len())?;
                bytes.write_u16::<BigEndian>(methods_length)?;
                for method in methods {
                    method.to_bytes(bytes)?;
                }
            }
            Self::MethodParameters { parameters, .. } => {
                let parameters_length = u8::try_from(parameters.len())?;
                bytes.write_u8(parameters_length)?;
                for parameter in parameters {
                    parameter.to_bytes(bytes)?;
                }
            }
            Self::Module { module, .. } => {
                let ModuleAttribute {
                    module_name_index,
                    flags,
                    version_index,
                    requires,
                    exports,
                    opens,
                    uses,
                    provides,
                } = module.as_ref();
                bytes.write_u16::<BigEndian>(*module_name_index)?;
                flags.to_bytes(bytes)?;
                bytes.write_u16::<BigEndian>(*version_index)?;

                let requires_length = u16::try_from(requires.len())?;
                bytes.write_u16::<BigEndian>(requires_length)?;
                for require in requires {
                    require.to_bytes(bytes)?;
                }

                let exports_length = u16::try_from(exports.len())?;
                bytes.write_u16::<BigEndian>(exports_length)?;
                for export in exports {
                    export.to_bytes(bytes)?;
                }

                let opens_length = u16::try_from(opens.len())?;
                bytes.write_u16::<BigEndian>(opens_length)?;
                for open in opens {
                    open.to_bytes(bytes)?;
                }

                let use_index_length = u16::try_from(uses.len())?;
                bytes.write_u16::<BigEndian>(use_index_length)?;
                for use_index in uses {
                    bytes.write_u16::<BigEndian>(*use_index)?;
                }

                let provides_length = u16::try_from(provides.len())?;
                bytes.write_u16::<BigEndian>(provides_length)?;
                for provide in provides {
                    provide.to_bytes(bytes)?;
                }
            }
            Self::ModulePackages {
                package_indexes, ..
            } => {
                let package_indexes_length = u16::try_from(package_indexes.len())?;
                bytes.write_u16::<BigEndian>(package_indexes_length)?;
                for package_index in package_indexes {
                    bytes.write_u16::<BigEndian>(*package_index)?;
                }
            }
            Self::ModuleMainClass {
                main_class_index, ..
            } => bytes.write_u16::<BigEndian>(*main_class_index)?,
            Self::NestHost {
                host_class_index, ..
            } => bytes.write_u16::<BigEndian>(*host_class_index)?,
            Self::NestMembers { class_indexes, .. } => {
                let class_indexes_length = u16::try_from(class_indexes.len())?;
                bytes.write_u16::<BigEndian>(class_indexes_length)?;
                for class_index in class_indexes {
                    bytes.write_u16::<BigEndian>(*class_index)?;
                }
            }
            Self::Record { records, .. } => {
                let records_length = u16::try_from(records.len())?;
                bytes.write_u16::<BigEndian>(records_length)?;
                for record in records {
                    record.to_bytes(bytes)?;
                }
            }
            Self::PermittedSubclasses { class_indexes, .. } => {
                let class_indexes_length = u16::try_from(class_indexes.len())?;
                bytes.write_u16::<BigEndian>(class_indexes_length)?;
                for class_index in class_indexes {
                    bytes.write_u16::<BigEndian>(*class_index)?;
                }
            }
            Self::Unknown { info, .. } => bytes.extend_from_slice(info),
        }

        let length = u32::try_from(bytes.len() - payload_start)?;
        let Some(slot) = bytes.get_mut(length_offset..payload_start) else {
            return Err(InvalidAttributeLength(length));
        };
        slot.copy_from_slice(&length.to_be_bytes());
        Ok(())
    }
}
