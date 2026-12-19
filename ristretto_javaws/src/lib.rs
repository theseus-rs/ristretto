//! Java Web Start (JSR-56 / JNLP) runtime, cache, `javax.jnlp.*` services, and CLI for Ristretto.

#![forbid(unsafe_code)]

pub mod cache;
pub mod error;
pub mod jnlp;
pub mod runtime;

pub use cache::{JnlpCache, resolve_url};
pub use error::{JavaWsError, Result};
pub use jnlp::{
    JnlpAssociation, JnlpDescription, JnlpDescriptor, JnlpExtension, JnlpIcon, JnlpInformation,
    JnlpJar, JnlpJvmSpec, JnlpLaunchDesc, JnlpNativeLib, JnlpPackage, JnlpResources, JnlpSecurity,
    JnlpShortcut, JnlpUpdate, PlatformFilter, parse_jnlp, parse_jnlp_file,
};
pub use runtime::{
    JavaWebStart, JavaWsLaunchOptions, JavaWsSession, TrustPromptFn, TrustRequest,
    compile_jnlp_runtime_classes,
};
