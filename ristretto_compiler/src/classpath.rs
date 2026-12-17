//! Fast lazy class-path, module-path, `JImage` (`lib/modules`), Java 8 `rt.jar`, and `ct.sym` loader.

pub mod class_reader;
mod index;
pub mod signature;

pub use class_reader::{
    BinaryAnnotation, BinaryAnnotationValue, BinaryClassInfo, BinaryConstValue, BinaryFieldInfo,
    BinaryInnerClass, BinaryMethodInfo, BinaryModuleExport, BinaryModuleInfo, BinaryModuleRequire,
    BinaryRecordComponent,
};
pub(crate) use index::ClassModule;
pub use index::{ClassPathIndex, discover_default_java_home};
