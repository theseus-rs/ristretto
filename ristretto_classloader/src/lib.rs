//! # Ristretto `ClassLoader`
//!
//! Implementation of a [JVM Class Loader](https://docs.oracle.com/javase/specs/jvms/se25/html/jvms-4.html)
//! backed by flat Immix-allocated JVM objects and arrays.

#![deny(unsafe_code)]
#![cfg_attr(
    test,
    expect(
        clippy::indexing_slicing,
        clippy::panic_in_result_fn,
        reason = "unit tests use direct fixture indexing and assertions with Result-returning tests"
    )
)]

mod class;
mod class_loader;
mod class_loader_type;
mod class_path;
mod class_path_entry;
mod error;
mod field;
pub mod gc_object;
mod loading_constraints;
mod method;
pub mod module;
mod object;
mod reference;
pub mod runtime;
#[cfg(not(target_family = "wasm"))]
mod tls;
mod value;

pub use class::{
    Class, FlatFieldKind, InitializationAction, InitializationState, InstanceLayout,
    JavaReferenceField, MethodResolutionError, POLYMORPHIC_METHODS, ResolvedMethod,
    StaticFieldReadGuard, StaticFieldStorage, StaticFieldWriteGuard,
};
pub use class_loader::ClassLoader;
pub use class_loader_type::ClassLoaderType;
pub use class_path::ClassPath;
pub use class_path_entry::{ClassPathEntry, Manifest, Memory, manifest};
pub use error::{Error, Result};
pub use field::Field;
pub use gc_object::{
    FastArrayAccess, FastRefStore, FlatGuard, FlatObjectArray, FlatObjectView,
    FlatRefArrayWriteGuard, FlatReference, FlatReferenceMut, FlatSliceMut, FlatSliceRef, GcObject,
    GcObjectWeak, RawFieldValue, flat_array_alloc_size, flat_array_length_raw, flat_header_class,
    flat_header_class_ref, flat_heap_ref_class_name, flat_read_byte_elem_raw, flat_read_field_raw,
    flat_read_prim_elem_raw, flat_read_ref_elem, flat_read_ref_elem_checked,
    flat_try_write_ref_elem_fast, flat_write_byte_elem_raw, flat_write_field_raw,
    flat_write_prim_elem_raw, flat_write_ref_elem, primitive_array_class_name,
    primitive_array_element_size, primitive_array_type_info,
};
pub use method::Method;
pub use object::Object;
pub use reference::{ObjectArray, Reference};
pub use ristretto_classfile::{BaseType, FieldAccessFlags, FieldType, JavaStr, MethodAccessFlags};
pub use runtime::{
    ALL_LTS_VERSIONS, DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION,
    JAVA_21_VERSION, JAVA_25_VERSION,
};
pub use value::{ReferenceReadProjection, ReferenceWriteProjection, Value};
