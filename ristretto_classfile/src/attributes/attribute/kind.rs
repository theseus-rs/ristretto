use super::Attribute;
use crate::version::Version;
use crate::{JAVA_1_0_2, JAVA_5, JAVA_6, JAVA_7, JAVA_8, JAVA_9, JAVA_11, JAVA_16, JAVA_17};

pub(super) const VERSION_45_3: Version = Version::Java1_0_2 { minor: 3 };
pub(super) const VERSION_49_0: Version = JAVA_5;
pub(super) const VERSION_50_0: Version = JAVA_6;
pub(super) const VERSION_51_0: Version = JAVA_7;
pub(super) const VERSION_52_0: Version = JAVA_8;
pub(super) const VERSION_53_0: Version = JAVA_9;
pub(super) const VERSION_55_0: Version = JAVA_11;
pub(super) const VERSION_60_0: Version = JAVA_16;
pub(super) const VERSION_61_0: Version = JAVA_17;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AttributeLocation {
    Any,
    Class,
    Field,
    Method,
    Code,
    RecordComponent,
}

impl AttributeLocation {
    pub(crate) fn recognizes(self, kind: AttributeKind) -> bool {
        use AttributeLocation::{Any, Class, Code, Field, Method, RecordComponent};
        if self == Any {
            return true;
        }
        match kind {
            AttributeKind::ConstantValue => self == Field,
            AttributeKind::Code
            | AttributeKind::Exceptions
            | AttributeKind::RuntimeVisibleParameterAnnotations
            | AttributeKind::RuntimeInvisibleParameterAnnotations
            | AttributeKind::AnnotationDefault
            | AttributeKind::MethodParameters => self == Method,
            AttributeKind::StackMapTable
            | AttributeKind::LineNumberTable
            | AttributeKind::LocalVariableTable
            | AttributeKind::LocalVariableTypeTable => self == Code,
            AttributeKind::InnerClasses
            | AttributeKind::EnclosingMethod
            | AttributeKind::SourceFile
            | AttributeKind::SourceDebugExtension
            | AttributeKind::BootstrapMethods
            | AttributeKind::Module
            | AttributeKind::ModulePackages
            | AttributeKind::ModuleMainClass
            | AttributeKind::NestHost
            | AttributeKind::NestMembers
            | AttributeKind::Record
            | AttributeKind::PermittedSubclasses => self == Class,
            AttributeKind::Synthetic | AttributeKind::Deprecated => {
                matches!(self, Class | Field | Method)
            }
            AttributeKind::Signature
            | AttributeKind::RuntimeVisibleAnnotations
            | AttributeKind::RuntimeInvisibleAnnotations => {
                matches!(self, Class | Field | Method | RecordComponent)
            }
            _ => true,
        }
    }
}

/// Identifies an attribute format independently of its payload.
///
/// Resolve the constant-pool name with [`Self::from_name`] when a raw
/// [`Attribute::Unknown`] may contain a predefined attribute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttributeKind {
    ConstantValue,
    Code,
    StackMapTable,
    Exceptions,
    InnerClasses,
    EnclosingMethod,
    Synthetic,
    Signature,
    SourceFile,
    SourceDebugExtension,
    LineNumberTable,
    LocalVariableTable,
    LocalVariableTypeTable,
    Deprecated,
    RuntimeVisibleAnnotations,
    RuntimeInvisibleAnnotations,
    RuntimeVisibleParameterAnnotations,
    RuntimeInvisibleParameterAnnotations,
    RuntimeVisibleTypeAnnotations,
    RuntimeInvisibleTypeAnnotations,
    AnnotationDefault,
    BootstrapMethods,
    MethodParameters,
    Module,
    ModulePackages,
    ModuleMainClass,
    NestHost,
    NestMembers,
    Record,
    PermittedSubclasses,
    Unknown,
}

impl AttributeKind {
    /// Resolves a predefined JVM attribute name, regardless of location
    /// or class-file version. Vendor-defined names return `None`.
    #[must_use]
    pub fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"ConstantValue" => Some(Self::ConstantValue),
            b"Code" => Some(Self::Code),
            b"StackMapTable" => Some(Self::StackMapTable),
            b"Exceptions" => Some(Self::Exceptions),
            b"InnerClasses" => Some(Self::InnerClasses),
            b"EnclosingMethod" => Some(Self::EnclosingMethod),
            b"Synthetic" => Some(Self::Synthetic),
            b"Signature" => Some(Self::Signature),
            b"SourceFile" => Some(Self::SourceFile),
            b"SourceDebugExtension" => Some(Self::SourceDebugExtension),
            b"LineNumberTable" => Some(Self::LineNumberTable),
            b"LocalVariableTable" => Some(Self::LocalVariableTable),
            b"LocalVariableTypeTable" => Some(Self::LocalVariableTypeTable),
            b"Deprecated" => Some(Self::Deprecated),
            b"RuntimeVisibleAnnotations" => Some(Self::RuntimeVisibleAnnotations),
            b"RuntimeInvisibleAnnotations" => Some(Self::RuntimeInvisibleAnnotations),
            b"RuntimeVisibleParameterAnnotations" => Some(Self::RuntimeVisibleParameterAnnotations),
            b"RuntimeInvisibleParameterAnnotations" => {
                Some(Self::RuntimeInvisibleParameterAnnotations)
            }
            b"RuntimeVisibleTypeAnnotations" => Some(Self::RuntimeVisibleTypeAnnotations),
            b"RuntimeInvisibleTypeAnnotations" => Some(Self::RuntimeInvisibleTypeAnnotations),
            b"AnnotationDefault" => Some(Self::AnnotationDefault),
            b"BootstrapMethods" => Some(Self::BootstrapMethods),
            b"MethodParameters" => Some(Self::MethodParameters),
            b"Module" => Some(Self::Module),
            b"ModulePackages" => Some(Self::ModulePackages),
            b"ModuleMainClass" => Some(Self::ModuleMainClass),
            b"NestHost" => Some(Self::NestHost),
            b"NestMembers" => Some(Self::NestMembers),
            b"Record" => Some(Self::Record),
            b"PermittedSubclasses" => Some(Self::PermittedSubclasses),
            _ => None,
        }
    }

    /// Returns the standard name, or `"Unknown"` for a raw attribute.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::ConstantValue => "ConstantValue",
            Self::Code => "Code",
            Self::StackMapTable => "StackMapTable",
            Self::Exceptions => "Exceptions",
            Self::InnerClasses => "InnerClasses",
            Self::EnclosingMethod => "EnclosingMethod",
            Self::Synthetic => "Synthetic",
            Self::Signature => "Signature",
            Self::SourceFile => "SourceFile",
            Self::SourceDebugExtension => "SourceDebugExtension",
            Self::LineNumberTable => "LineNumberTable",
            Self::LocalVariableTable => "LocalVariableTable",
            Self::LocalVariableTypeTable => "LocalVariableTypeTable",
            Self::Deprecated => "Deprecated",
            Self::RuntimeVisibleAnnotations => "RuntimeVisibleAnnotations",
            Self::RuntimeInvisibleAnnotations => "RuntimeInvisibleAnnotations",
            Self::RuntimeVisibleParameterAnnotations => "RuntimeVisibleParameterAnnotations",
            Self::RuntimeInvisibleParameterAnnotations => "RuntimeInvisibleParameterAnnotations",
            Self::RuntimeVisibleTypeAnnotations => "RuntimeVisibleTypeAnnotations",
            Self::RuntimeInvisibleTypeAnnotations => "RuntimeInvisibleTypeAnnotations",
            Self::AnnotationDefault => "AnnotationDefault",
            Self::BootstrapMethods => "BootstrapMethods",
            Self::MethodParameters => "MethodParameters",
            Self::Module => "Module",
            Self::ModulePackages => "ModulePackages",
            Self::ModuleMainClass => "ModuleMainClass",
            Self::NestHost => "NestHost",
            Self::NestMembers => "NestMembers",
            Self::Record => "Record",
            Self::PermittedSubclasses => "PermittedSubclasses",
            Self::Unknown => "Unknown",
        }
    }

    /// Whether this predefined attribute is permitted on an `ACC_MODULE` class
    /// by JVMS §4.1. Vendor attributes are handled separately by name resolution.
    pub(crate) fn allowed_on_module(self) -> bool {
        matches!(
            self,
            Self::Module
                | Self::ModulePackages
                | Self::ModuleMainClass
                | Self::InnerClasses
                | Self::SourceFile
                | Self::SourceDebugExtension
                | Self::RuntimeVisibleAnnotations
                | Self::RuntimeInvisibleAnnotations
        )
    }

    pub(super) fn minimum_major_version(self) -> u16 {
        match self {
            Self::EnclosingMethod
            | Self::Signature
            | Self::SourceDebugExtension
            | Self::LocalVariableTypeTable
            | Self::RuntimeVisibleAnnotations
            | Self::RuntimeInvisibleAnnotations
            | Self::RuntimeVisibleParameterAnnotations
            | Self::RuntimeInvisibleParameterAnnotations
            | Self::AnnotationDefault => JAVA_5.major(),
            Self::StackMapTable => JAVA_6.major(),
            Self::BootstrapMethods => JAVA_7.major(),
            Self::RuntimeVisibleTypeAnnotations
            | Self::RuntimeInvisibleTypeAnnotations
            | Self::MethodParameters => JAVA_8.major(),
            Self::Module | Self::ModulePackages | Self::ModuleMainClass => JAVA_9.major(),
            Self::NestHost | Self::NestMembers => JAVA_11.major(),
            Self::Record => JAVA_16.major(),
            Self::PermittedSubclasses => JAVA_17.major(),
            _ => JAVA_1_0_2.major(),
        }
    }
}

impl Attribute {
    /// Returns the kind of the parsed payload. Raw attributes return
    /// [`AttributeKind::Unknown`], even if their constant-pool name is predefined.
    #[must_use]
    pub fn kind(&self) -> AttributeKind {
        match self {
            Self::ConstantValue { .. } => AttributeKind::ConstantValue,
            Self::Code { .. } => AttributeKind::Code,
            Self::StackMapTable { .. } => AttributeKind::StackMapTable,
            Self::Exceptions { .. } => AttributeKind::Exceptions,
            Self::InnerClasses { .. } => AttributeKind::InnerClasses,
            Self::EnclosingMethod { .. } => AttributeKind::EnclosingMethod,
            Self::Synthetic { .. } => AttributeKind::Synthetic,
            Self::Signature { .. } => AttributeKind::Signature,
            Self::SourceFile { .. } => AttributeKind::SourceFile,
            Self::SourceDebugExtension { .. } => AttributeKind::SourceDebugExtension,
            Self::LineNumberTable { .. } => AttributeKind::LineNumberTable,
            Self::LocalVariableTable { .. } => AttributeKind::LocalVariableTable,
            Self::LocalVariableTypeTable { .. } => AttributeKind::LocalVariableTypeTable,
            Self::Deprecated { .. } => AttributeKind::Deprecated,
            Self::RuntimeVisibleAnnotations { .. } => AttributeKind::RuntimeVisibleAnnotations,
            Self::RuntimeInvisibleAnnotations { .. } => AttributeKind::RuntimeInvisibleAnnotations,
            Self::RuntimeVisibleParameterAnnotations { .. } => {
                AttributeKind::RuntimeVisibleParameterAnnotations
            }
            Self::RuntimeInvisibleParameterAnnotations { .. } => {
                AttributeKind::RuntimeInvisibleParameterAnnotations
            }
            Self::RuntimeVisibleTypeAnnotations { .. } => {
                AttributeKind::RuntimeVisibleTypeAnnotations
            }
            Self::RuntimeInvisibleTypeAnnotations { .. } => {
                AttributeKind::RuntimeInvisibleTypeAnnotations
            }
            Self::AnnotationDefault { .. } => AttributeKind::AnnotationDefault,
            Self::BootstrapMethods { .. } => AttributeKind::BootstrapMethods,
            Self::MethodParameters { .. } => AttributeKind::MethodParameters,
            Self::Module { .. } => AttributeKind::Module,
            Self::ModulePackages { .. } => AttributeKind::ModulePackages,
            Self::ModuleMainClass { .. } => AttributeKind::ModuleMainClass,
            Self::NestHost { .. } => AttributeKind::NestHost,
            Self::NestMembers { .. } => AttributeKind::NestMembers,
            Self::Record { .. } => AttributeKind::Record,
            Self::PermittedSubclasses { .. } => AttributeKind::PermittedSubclasses,
            Self::Unknown { .. } => AttributeKind::Unknown,
        }
    }

    /// Returns the constant pool index of this attribute's name.
    #[must_use]
    pub fn name_index(&self) -> u16 {
        match self {
            Self::ConstantValue { name_index, .. }
            | Self::Code { name_index, .. }
            | Self::StackMapTable { name_index, .. }
            | Self::Exceptions { name_index, .. }
            | Self::InnerClasses { name_index, .. }
            | Self::EnclosingMethod { name_index, .. }
            | Self::Synthetic { name_index }
            | Self::Signature { name_index, .. }
            | Self::SourceFile { name_index, .. }
            | Self::SourceDebugExtension { name_index, .. }
            | Self::LineNumberTable { name_index, .. }
            | Self::LocalVariableTable { name_index, .. }
            | Self::LocalVariableTypeTable { name_index, .. }
            | Self::Deprecated { name_index }
            | Self::RuntimeVisibleAnnotations { name_index, .. }
            | Self::RuntimeInvisibleAnnotations { name_index, .. }
            | Self::RuntimeVisibleParameterAnnotations { name_index, .. }
            | Self::RuntimeInvisibleParameterAnnotations { name_index, .. }
            | Self::RuntimeVisibleTypeAnnotations { name_index, .. }
            | Self::RuntimeInvisibleTypeAnnotations { name_index, .. }
            | Self::AnnotationDefault { name_index, .. }
            | Self::BootstrapMethods { name_index, .. }
            | Self::MethodParameters { name_index, .. }
            | Self::Module { name_index, .. }
            | Self::ModulePackages { name_index, .. }
            | Self::ModuleMainClass { name_index, .. }
            | Self::NestHost { name_index, .. }
            | Self::NestMembers { name_index, .. }
            | Self::Record { name_index, .. }
            | Self::PermittedSubclasses { name_index, .. }
            | Self::Unknown { name_index, .. } => *name_index,
        }
    }

    /// Returns the name of the Attribute as a static string.
    ///
    /// This method returns the standard name of the attribute type
    /// regardless of the actual name used in the class file.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::attributes::Attribute;
    ///
    /// let attr = Attribute::SourceFile {
    ///     name_index: 1,
    ///     source_file_index: 2,
    /// };
    ///
    /// assert_eq!(attr.name(), "SourceFile");
    /// ```
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.kind().name()
    }

    /// Checks if the Attribute is valid for the given Java version.
    ///
    /// Each attribute type was introduced in a specific Java version. This method checks if the
    /// attribute is supported in the specified version.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::attributes::Attribute;
    /// use ristretto_classfile::{Version, JAVA_8};
    ///
    /// let attr = Attribute::SourceFile {
    ///     name_index: 1,
    ///     source_file_index: 2,
    /// };
    ///
    /// // SourceFile was introduced early and is supported in Java 8
    /// assert!(attr.valid_for_version(&JAVA_8));
    ///
    /// // NestMembers was introduced in Java 11 and wouldn't be valid in Java 8
    /// let nest_members = Attribute::NestMembers {
    ///     name_index: 1,
    ///     class_indexes: vec![2],
    /// };
    /// assert!(!nest_members.valid_for_version(&JAVA_8));
    /// ```
    #[expect(clippy::match_same_arms)]
    #[must_use]
    pub fn valid_for_version(&self, version: &Version) -> bool {
        match self {
            Self::ConstantValue { .. } => *version >= VERSION_45_3,
            Self::Code { .. } => *version >= VERSION_45_3,
            Self::StackMapTable { .. } => *version >= VERSION_50_0,
            Self::Exceptions { .. } => *version >= VERSION_45_3,
            Self::InnerClasses { .. } => *version >= VERSION_45_3,
            Self::EnclosingMethod { .. } => *version >= VERSION_49_0,
            Self::Synthetic { .. } => *version >= VERSION_45_3,
            Self::Signature { .. } => *version >= VERSION_49_0,
            Self::SourceFile { .. } => *version >= VERSION_45_3,
            Self::SourceDebugExtension { .. } => *version >= VERSION_49_0,
            Self::LineNumberTable { .. } => *version >= VERSION_45_3,
            Self::LocalVariableTable { .. } => *version >= VERSION_45_3,
            Self::LocalVariableTypeTable { .. } => *version >= VERSION_49_0,
            Self::Deprecated { .. } => *version >= VERSION_45_3,
            Self::RuntimeVisibleAnnotations { .. } => *version >= VERSION_49_0,
            Self::RuntimeInvisibleAnnotations { .. } => *version >= VERSION_49_0,
            Self::RuntimeVisibleParameterAnnotations { .. } => *version >= VERSION_49_0,
            Self::RuntimeInvisibleParameterAnnotations { .. } => *version >= VERSION_49_0,
            Self::RuntimeVisibleTypeAnnotations { .. } => *version >= VERSION_52_0,
            Self::RuntimeInvisibleTypeAnnotations { .. } => *version >= VERSION_52_0,
            Self::AnnotationDefault { .. } => *version >= VERSION_49_0,
            Self::BootstrapMethods { .. } => *version >= VERSION_51_0,
            Self::MethodParameters { .. } => *version >= VERSION_52_0,
            Self::Module { .. } => *version >= VERSION_53_0,
            Self::ModulePackages { .. } => *version >= VERSION_53_0,
            Self::ModuleMainClass { .. } => *version >= VERSION_53_0,
            Self::NestHost { .. } => *version >= VERSION_55_0,
            Self::NestMembers { .. } => *version >= VERSION_55_0,
            Self::Record { .. } => *version >= VERSION_60_0,
            Self::PermittedSubclasses { .. } => *version >= VERSION_61_0,
            Self::Unknown { .. } => *version >= VERSION_45_3,
        }
    }
}
