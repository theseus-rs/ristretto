use crate::attributes::{
    Annotation, AnnotationElement, BootstrapMethod, ExceptionTableEntry, Exports, InnerClass,
    Instruction, LineNumber, LocalVariableTable, LocalVariableTypeTable, MethodParameter,
    ModuleAccessFlags, Opens, ParameterAnnotation, Provides, Record, Requires, StackFrame,
    TypeAnnotation,
};

mod codec;
mod display;
mod kind;
#[cfg(test)]
mod tests;

pub use kind::AttributeKind;
pub(crate) use kind::AttributeLocation;

/// Module descriptor payload, boxed so its five tables do not enlarge every [`Attribute`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleAttribute {
    /// Constant-pool index of the module name.
    pub module_name_index: u16,
    /// Module access flags.
    pub flags: ModuleAccessFlags,
    /// Optional constant-pool index of the module version (zero when absent).
    pub version_index: u16,
    /// Required modules.
    pub requires: Vec<Requires>,
    /// Exported packages.
    pub exports: Vec<Exports>,
    /// Opened packages.
    pub opens: Vec<Opens>,
    /// Service interfaces used by this module.
    pub uses: Vec<u16>,
    /// Service implementations provided by this module.
    pub provides: Vec<Provides>,
}

/// Represents a class file attribute as defined in the Java Virtual Machine Specification.
///
/// Attributes are used to provide additional information about class files, fields, methods, and code.
/// Each attribute has a name and specific data related to its purpose. The JVM specification defines
/// standard attributes, but custom attributes can also be created.
///
/// # Examples
///
/// Creating a `SourceFile` attribute:
///
/// ```
/// use ristretto_classfile::attributes::Attribute;
/// use ristretto_classfile::ConstantPool;
///
/// // Assuming we have a constant pool with a UTF8 entry for "SourceFile" at index 1
/// // and a UTF8 entry for the source file name at index 2
/// let source_file_attr = Attribute::SourceFile {
///     name_index: 1,
///     source_file_index: 2,
/// };
/// ```
///
/// Serializing an attribute to bytes:
///
/// ```
/// use ristretto_classfile::attributes::Attribute;
/// use ristretto_classfile::Result;
///
/// let source_file_attr = Attribute::SourceFile {
///     name_index: 1,
///     source_file_index: 2,
/// };
///
/// let mut bytes = Vec::new();
/// source_file_attr.to_bytes(&mut bytes)?;
/// # Ok::<(), ristretto_classfile::Error>(())
/// ```
///
/// # References
///
/// - [JVMS §4.7](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7)
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Attribute {
    /// Represents a constant value for a field.
    ///
    /// This attribute is used for fields that have a constant value. The `constant_value_index`
    /// points to the constant pool entry containing the value.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.2](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.2)
    ConstantValue {
        name_index: u16,
        constant_value_index: u16,
    },

    /// Contains the bytecode and auxiliary information for a method implementation.
    ///
    /// The Code attribute contains the instructions, exception handlers, and additional attributes
    /// needed to execute a method. It also specifies the maximum stack size and local variable
    /// count.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.3](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.3)
    Code {
        name_index: u16,
        max_stack: u16,
        max_locals: u16,
        code: Vec<Instruction>,
        exception_table: Vec<ExceptionTableEntry>,
        attributes: Vec<Self>,
    },

    /// Represents a stack map table for type checking during bytecode verification.
    ///
    /// The `StackMapTable` attribute is used by the Java Virtual Machine's bytecode verifier to
    /// type check code without requiring the loading of referenced classes. It contains information
    /// about the state of the operand stack and local variables at specific offsets in the code.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.4](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.4)
    StackMapTable {
        name_index: u16,
        frames: Vec<StackFrame>,
    },

    /// Lists the checked exceptions that a method may throw.
    ///
    /// The Exceptions attribute indicates which checked exceptions a method can throw. Each entry
    /// in the `exception_indexes` list points to a `CONSTANT_Class_info` structure representing a
    /// class type that this method is declared to throw.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.5](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.5)
    Exceptions {
        name_index: u16,
        exception_indexes: Vec<u16>,
    },

    /// Records the inner classes and interfaces of a class or interface.
    ///
    /// This attribute provides information about the inner classes and interfaces declared within a
    /// class. For each inner class or interface, it specifies the class name, enclosing class,
    /// inner name, and access flags.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.6](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.6)
    InnerClasses {
        name_index: u16,
        classes: Vec<InnerClass>,
    },

    /// Indicates that a class is a local or anonymous class.
    ///
    /// The `EnclosingMethod` attribute provides information about the enclosing context of a local
    /// or anonymous class. It identifies the class within which the local or anonymous class is
    /// declared, and may optionally specify the method within that class.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.7](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.7)
    EnclosingMethod {
        name_index: u16,
        class_index: u16,
        method_index: u16,
    },

    /// Indicates that a class, field, or method was generated by the compiler and does not appear
    /// in source code.
    ///
    /// The `Synthetic` attribute marks a class member that does not have a corresponding construct
    /// in the source code. It is used to denote members that were introduced by the compiler during
    /// compilation.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.8](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.8)
    Synthetic { name_index: u16 },

    /// Stores generic signature information for a class, field, or method.
    ///
    /// The Signature attribute records generic signature information for a class, interface,
    /// constructor, method, or field declaration when that signature includes type variables or
    /// parameterized types.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.9](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.9)
    Signature {
        name_index: u16,
        signature_index: u16,
    },

    /// Indicates the source file from which a class file was compiled.
    ///
    /// The `SourceFile` attribute points to a `CONSTANT_Utf8_info` structure in the constant pool
    /// that contains the name of the source file from which this class file was compiled.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.10](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.10)
    SourceFile {
        name_index: u16,
        source_file_index: u16,
    },

    /// Provides additional debugging information not included in the standard source file.
    ///
    /// The `SourceDebugExtension` attribute is an optional attribute that contains additional
    /// debugging information which tools can use to implement source-level debugging. The attribute
    /// typically stores information for non-Java source files.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.11](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.11)
    SourceDebugExtension {
        name_index: u16,
        debug_extension: String,
    },

    /// Maps bytecode instruction offsets to source code line numbers.
    ///
    /// The `LineNumberTable` attribute maps bytecode instruction offsets to line numbers in the
    /// original source file. This attribute is used by debuggers to determine which line of source
    /// is being executed and by exception handlers to display line numbers.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.12](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.12)
    LineNumberTable {
        name_index: u16,
        line_numbers: Vec<LineNumber>,
    },

    /// Maps ranges of bytecode to information about local variables.
    ///
    /// The `LocalVariableTable` attribute records information about the local variables in a
    /// method, allowing debuggers to determine the value of a given local variable during
    /// execution. Each entry maps a range of bytecode to a specific local variable.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.13](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.13)
    LocalVariableTable {
        name_index: u16,
        variables: Vec<LocalVariableTable>,
    },

    /// Provides type information for generic local variables.
    ///
    /// The `LocalVariableTypeTable` attribute records signature information for local variables in
    /// generic code, allowing debuggers to display and interact with generic types. It complements
    /// the `LocalVariableTable` by providing generic type information.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.14](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.14)
    LocalVariableTypeTable {
        name_index: u16,
        variable_types: Vec<LocalVariableTypeTable>,
    },

    /// Indicates that a class, field, or method is deprecated.
    ///
    /// The Deprecated attribute indicates that a class, interface, method, or field is deprecated
    /// and should no longer be used. It corresponds to the @Deprecated annotation in Java source
    /// code.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.15](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.15)
    Deprecated { name_index: u16 },

    /// Stores annotations that are visible at runtime.
    ///
    /// The `RuntimeVisibleAnnotations` attribute records the annotations on a program element that
    /// are visible to the reflection API at runtime. These correspond to annotations without a
    /// `RetentionPolicy.SOURCE` or `RetentionPolicy.CLASS`.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.16](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.16)
    RuntimeVisibleAnnotations {
        name_index: u16,
        annotations: Vec<Annotation>,
    },

    /// Stores annotations that are not visible at runtime.
    ///
    /// The `RuntimeInvisibleAnnotations` attribute records the annotations on a program element
    /// that are not visible to the reflection API at runtime. These correspond to annotations with
    /// `RetentionPolicy.CLASS`.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.17](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.17)
    RuntimeInvisibleAnnotations {
        name_index: u16,
        annotations: Vec<Annotation>,
    },

    /// Stores runtime-visible annotations on method parameters.
    ///
    /// The `RuntimeVisibleParameterAnnotations` attribute records annotations on method parameters
    /// that are visible to the reflection API at runtime. Each parameter can have multiple
    /// annotations.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.18](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.18)
    RuntimeVisibleParameterAnnotations {
        name_index: u16,
        parameter_annotations: Vec<ParameterAnnotation>,
    },

    /// Stores runtime-invisible annotations on method parameters.
    ///
    /// The `RuntimeInvisibleParameterAnnotations` attribute records annotations on method
    /// parameters that are not visible to the reflection API at runtime. These correspond to
    /// annotations with `RetentionPolicy.CLASS`.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.19](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.19)
    RuntimeInvisibleParameterAnnotations {
        name_index: u16,
        parameter_annotations: Vec<ParameterAnnotation>,
    },

    /// Stores runtime-visible type annotations.
    ///
    /// The `RuntimeVisibleTypeAnnotations` attribute records type annotations that are visible to
    /// the reflection API at runtime. Type annotations can target a wider range of program elements
    /// than traditional annotations, including type uses and type declarations.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.20](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.20)
    RuntimeVisibleTypeAnnotations {
        name_index: u16,
        type_annotations: Vec<TypeAnnotation>,
    },

    /// Stores runtime-invisible type annotations.
    ///
    /// The `RuntimeInvisibleTypeAnnotations` attribute records type annotations that are not
    /// visible to the reflection API at runtime. These correspond to type annotations with
    /// `RetentionPolicy.CLASS`.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.21](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.21)
    RuntimeInvisibleTypeAnnotations {
        name_index: u16,
        type_annotations: Vec<TypeAnnotation>,
    },

    /// Specifies the default value for an annotation type element.
    ///
    /// The `AnnotationDefault` attribute defines the default value for an element in an annotation
    /// type. It appears in methods of annotation interfaces that provide default values.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.22](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.22)
    AnnotationDefault {
        name_index: u16,
        element: AnnotationElement,
    },

    /// Stores bootstrap method references used by invokedynamic instructions.
    ///
    /// The `BootstrapMethods` attribute records bootstrap methods referenced by invokedynamic
    /// instructions. Each method entry contains a reference to the bootstrap method and its
    /// static arguments, which are used for dynamic method invocation.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.23](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.23)
    BootstrapMethods {
        name_index: u16,
        methods: Vec<BootstrapMethod>,
    },

    /// Provides information about method parameters, including names and access flags.
    ///
    /// The `MethodParameters` attribute records information about the formal parameters of a
    /// method, including names and access flags. This allows for reflection on method parameter
    /// names and modifiers (such as final or synthetic parameters).
    ///
    /// # References
    ///
    /// - [JVMS §4.7.24](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.24)
    MethodParameters {
        name_index: u16,
        parameters: Vec<MethodParameter>,
    },

    /// Defines a module, its dependencies, exports, and services.
    ///
    /// The Module attribute describes a module, including its name, requirements (dependencies),
    /// exports, opens, uses, and provides declarations. It appears in module-info class files
    /// and is part of the Java Platform Module System.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.25](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.25)
    Module {
        name_index: u16,
        module: Box<ModuleAttribute>,
    },

    /// Lists all packages exported or opened by a module.
    ///
    /// The `ModulePackages` attribute records all packages that are exported or opened by a module.
    /// This information is used by various tools and APIs that need to know the complete set of
    /// packages belonging to a module.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.26](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.26)
    ModulePackages {
        name_index: u16,
        package_indexes: Vec<u16>,
    },

    /// Specifies the main class of a module.
    ///
    /// The `ModuleMainClass` attribute indicates the main class of a module, which is the class
    /// containing the main method that should be executed when the module is run directly.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.27](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.27)
    ModuleMainClass {
        name_index: u16,
        main_class_index: u16,
    },

    /// Identifies the host class of a nested class.
    ///
    /// The `NestHost` attribute records the top-level class that serves as the nest host for a nest
    /// member class. This attribute helps implement the new nesting-based access control in Java,
    /// which allows nested classes to access each other's private members.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.28](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.28)
    NestHost {
        name_index: u16,
        host_class_index: u16,
    },

    /// Lists the member classes of a nest.
    ///
    /// The `NestMembers` attribute appears in the nest host class and records all the classes that
    /// are members of the nest. This attribute works with `NestHost` to implement nesting-based
    /// access control in Java.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.29](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.29)
    NestMembers {
        name_index: u16,
        class_indexes: Vec<u16>,
    },

    /// Describes the components of a record class.
    ///
    /// The Record attribute stores information about the components of a record class, including
    /// their names, descriptors, and attributes. This attribute is used to implement the record
    /// feature introduced in Java 16.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.30](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.30)
    Record {
        name_index: u16,
        records: Vec<Record>,
    },

    /// Lists the permitted direct subclasses of a sealed class.
    ///
    /// The `PermittedSubclasses` attribute records the classes that are permitted to extend a
    /// sealed class or implement a sealed interface. It is used to implement the sealed classes
    /// feature introduced in Java 17.
    ///
    /// # References
    ///
    /// - [JVMS §4.7.31](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html#jvms-4.7.31)
    PermittedSubclasses {
        name_index: u16,
        class_indexes: Vec<u16>,
    },

    /// Used to support reading future classes where the structure is not known beforehand.
    ///
    /// This variant allows the parser to handle unknown attribute types gracefully by storing the
    /// raw bytes of the attribute.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use ristretto_classfile::attributes::Attribute;
    ///
    /// let unknown_attr = Attribute::Unknown {
    ///     name_index: 1,  // Index in constant pool pointing to the attribute name
    ///     info: vec![0, 1, 2, 3],  // Raw attribute data
    /// };
    /// ```
    Unknown { name_index: u16, info: Vec<u8> },
}
