//! Java Object Serialization Specification §4.6 compliant `serialver` library and `OpenJDK` 25
//! compatible CLI.
//!
//! `ristretto_serialver` parses Java `.class` files via [`ristretto_classfile`], inspects
//! `java.io.Serializable` hierarchies, handles `enum`, `record`, nested classes, array descriptors,
//! and explicit `serialVersionUID` declarations, and computes SHA-1 default `serialVersionUID`
//! hashes matching `OpenJDK` 25 `ObjectStreamClass.computeDefaultSUID`.
//!
//! When built with `default-features = false`, the library has zero filesystem or archive
//! dependencies and compiles cleanly for `wasm32-unknown-unknown` and `wasm32-wasip3`.
//!
//! # Examples
//!
//! Computing a `serialVersionUID` directly from `.class` bytes:
//!
//! ```rust,no_run
//! use ristretto_serialver::{format_output, serial_version_uid_from_bytes};
//!
//! let bytes = std::fs::read("Customer.class")?;
//! let uid = serial_version_uid_from_bytes(&bytes)?;
//! println!("{}", format_output("com.example.Customer", uid));
//! # Ok::<(), ristretto_serialver::Error>(())
//! ```
//!
//! Verifying `java.io.Serializable` conformance across an in-memory class hierarchy:
//!
//! ```rust
//! use ristretto_classfile::{ClassAccessFlags, ClassFile, ConstantPool, JAVA_21};
//! use ristretto_serialver::{InMemoryClassProvider, SerialVerResolver};
//!
//! let mut cp = ConstantPool::default();
//! let this_class = cp.add_class("com/example/Item")?;
//! let super_class = cp.add_class("java/lang/Object")?;
//! let serializable = cp.add_class("java/io/Serializable")?;
//! let class_file = ClassFile {
//!     version: JAVA_21,
//!     access_flags: ClassAccessFlags::PUBLIC,
//!     constant_pool: cp,
//!     this_class,
//!     super_class,
//!     interfaces: vec![serializable],
//!     ..Default::default()
//! };
//! let mut bytes = Vec::new();
//! class_file.to_bytes(&mut bytes)?;
//!
//! let mut provider = InMemoryClassProvider::new();
//! provider.insert("com.example.Item", bytes);
//! let resolver = SerialVerResolver::new(provider);
//! let info = resolver.resolve("com.example.Item")?;
//! assert_eq!(info.class_name, "com.example.Item");
//! # Ok::<(), ristretto_serialver::Error>(())
//! ```

#![forbid(unsafe_code)]

#[cfg(feature = "cli")]
pub mod cli;
mod clinit;
mod error;
mod resolver;
mod suid;

pub use error::{Error, Result};
pub use resolver::{
    ClassProvider, InMemoryClassProvider, SerialVerResolver, SerialVersionInfo, SerialVersionSource,
};
pub use suid::{
    compute_array_serial_version_uid, compute_default_serial_version_uid,
    effective_class_modifiers, explicit_serial_version_uid, format_declaration, format_output,
    is_enum_class, is_record_class, serial_version_uid, serial_version_uid_from_bytes,
};
