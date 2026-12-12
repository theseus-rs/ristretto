//! Java Native Interface (JNI 1.1 through JNI 24) runtime engine and Invocation API.
//!
//! Provides complete JNI support across Java 8, 11, 17, 21, and 25 LTS releases on native targets
//! (`x86_64` Linux/macOS/Windows and `aarch64` Linux/macOS/Windows), including:
//! - All 236 `JNINativeInterface_` function table slots (including `GetModule`, `IsVirtualThread`,
//!   and `GetStringUTFLengthAsLong`),
//! - Pure-Rust variadic (`...`), `va_list` (`V`), and `jvalue*` (`A`) method invocation,
//! - Dynamic and statically linked (`JNI_OnLoad_<L>`) library loading with `JNI_OnLoad` /
//!   `JNI_OnUnload`, short and overloaded long JNI symbol mangling, and `RegisterNatives` /
//!   `UnregisterNatives`,
//! - Scoped local reference frames, global references, and GC-integrated weak global references,
//! - `-Xcheck:jni` validation mode via an alternate checked dispatch table,
//! - Unified `JavaVM` serving both `JNI_VERSION_*` and `JVMTI_VERSION_*` through `GetEnv`,
//! - Invocation API functions ([`create_java_vm`], [`get_created_java_vms`],
//!   [`get_default_java_vm_init_args`]) plus optional `#[unsafe(no_mangle)]` C symbol exports
//!   under the `jni-c-api` feature.

#[cfg(not(target_family = "wasm"))]
pub(crate) mod dispatch;
#[cfg(not(target_family = "wasm"))]
mod env;
#[cfg(not(target_family = "wasm"))]
mod ids;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod invocation;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod mangling;
#[cfg(not(target_family = "wasm"))]
mod references;
#[cfg(not(target_family = "wasm"))]
pub(crate) mod state;
#[cfg(not(target_family = "wasm"))]
pub mod types;

#[cfg(all(not(target_family = "wasm"), feature = "jni-c-api"))]
pub use invocation::{JNI_CreateJavaVM, JNI_GetCreatedJavaVMs, JNI_GetDefaultJavaVMInitArgs};
#[cfg(not(target_family = "wasm"))]
pub use invocation::{create_java_vm, get_created_java_vms, get_default_java_vm_init_args};
#[cfg(not(target_family = "wasm"))]
pub(crate) use state::JniRuntime;
#[cfg(not(target_family = "wasm"))]
pub use types::{
    JNI_ABORT, JNI_COMMIT, JNI_EDETACHED, JNI_EEXIST, JNI_EINVAL, JNI_ENOMEM, JNI_ERR,
    JNI_EVERSION, JNI_FALSE, JNI_OK, JNI_TRUE, JNI_VERSION_1_1, JNI_VERSION_1_2, JNI_VERSION_1_4,
    JNI_VERSION_1_6, JNI_VERSION_1_8, JNI_VERSION_9, JNI_VERSION_10, JNI_VERSION_19,
    JNI_VERSION_20, JNI_VERSION_21, JNI_VERSION_24, JNIEnv, JObjectRefType, JValue, JavaVM,
    JavaVmAttachArgs, JavaVmInitArgs, JavaVmOption, JniInvokeInterface, JniNativeInterface,
    JniNativeMethod, jint, jsize,
};

/// Internal fuzzing entry points for JNI parsing, mangling, MUTF-8 conversion, and handle tables.
#[doc(hidden)]
#[cfg(not(target_family = "wasm"))]
pub mod fuzz {
    /// Decodes Modified UTF-8 bytes into UTF-16 code units.
    #[must_use]
    pub fn decode_mutf8_to_utf16(bytes: &[u8]) -> Vec<u16> {
        super::env::strings::decode_mutf8_to_utf16(bytes)
    }

    /// Encodes UTF-16 code units into Modified UTF-8 bytes.
    #[must_use]
    pub fn encode_utf16_to_mutf8(units: &[u16], with_nul: bool) -> Vec<u8> {
        super::env::strings::encode_utf16_to_mutf8(units, with_nul)
    }

    /// Computes the Modified UTF-8 byte length for a slice of UTF-16 code units.
    #[must_use]
    pub fn mutf8_byte_len(units: &[u16]) -> usize {
        usize::try_from(super::env::strings::mutf8_byte_len(units)).unwrap_or(usize::MAX)
    }

    /// Escapes a JNI identifier component according to the JNI Specification.
    #[must_use]
    pub fn escape_jni_component(input: &str) -> String {
        super::mangling::escape_jni_component(input)
    }

    /// Computes the JNI short symbol name (`Java_<pkg>_<cls>_<method>`).
    #[must_use]
    pub fn short_symbol_name(class_name: &str, method_name: &str) -> String {
        super::mangling::short_symbol_name(class_name, method_name)
    }

    /// Computes the JNI overloaded long symbol name (`Java_<pkg>_<cls>_<method>__<params>`).
    #[must_use]
    pub fn long_symbol_name(class_name: &str, method_name: &str, descriptor: &str) -> String {
        super::mangling::long_symbol_name(class_name, method_name, descriptor)
    }

    /// Returns candidate JNI symbol names in resolution order.
    #[must_use]
    pub fn candidate_symbol_names(
        class_name: &str,
        method_name: &str,
        descriptor: &str,
    ) -> Vec<String> {
        super::mangling::candidate_symbol_names(class_name, method_name, descriptor)
    }

    /// Fuzzes JNI local/global reference handle tables and frame operations.
    #[must_use]
    pub fn fuzz_reference_handles(data: &[u8]) -> bool {
        super::references::fuzz_reference_handles(data)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn fuzz_entry_points_exercise_strings_mangling_and_handles() {
            let units = decode_mutf8_to_utf16(b"hello\xc0\x80world");
            let encoded = encode_utf16_to_mutf8(&units, true);
            assert_eq!(mutf8_byte_len(&units) + 1, encoded.len());

            assert_eq!(escape_jni_component("a_b"), "a_1b");
            assert_eq!(short_symbol_name("pkg/Foo", "bar"), "Java_pkg_Foo_bar");
            assert_eq!(
                long_symbol_name("pkg/Foo", "bar", "(I)V"),
                "Java_pkg_Foo_bar__I"
            );
            assert_eq!(candidate_symbol_names("pkg/Foo", "bar", "(I)V").len(), 2);

            // Exercise all 8 opcode arms of `fuzz_reference_handles` (0..=7).
            let mut ops = vec![0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
            ops.extend_from_slice(&[1, 8, 2, 3, 16, 4, 5, 6, 7]);
            assert!(fuzz_reference_handles(&ops));
        }
    }
}
