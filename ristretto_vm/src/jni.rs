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
