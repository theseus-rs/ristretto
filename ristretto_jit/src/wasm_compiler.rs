use crate::{Function, Result};
use ristretto_classfile::{ClassFile, Method};

/// Java Virtual Machine (JVM) fallback compiler.
///
/// This is a no-op compiler that does not actually compile any code.
#[derive(Clone, Debug)]
pub struct Compiler;

impl Compiler {
    /// Creates a new instance of the compiler for the host machine.
    ///
    /// # Errors
    ///
    /// This function currently never returns an error, but the signature is kept consistent
    /// with the native compiler implementation.
    pub fn new() -> Result<Self> {
        Ok(Self)
    }

    /// Returns whether the method can potentially be JIT compiled.
    ///
    /// Always returns `false` since native JIT is not supported.
    #[must_use]
    pub fn can_compile(_method: &Method) -> bool {
        false
    }

    /// Cooperative targets execute Java in the interpreter.
    #[must_use]
    pub fn can_compile_in(_class: &ClassFile<'_>, method: &Method) -> bool {
        Self::can_compile(method)
    }

    /// Report the native compiler's absence to the VM profiler.
    #[must_use]
    pub fn rejection_in(
        _class: &ClassFile<'_>,
        method: &Method,
    ) -> Option<crate::CompilationRejection> {
        Self::rejection_reason(method).map(|reason| crate::CompilationRejection {
            reason,
            bytecode: None,
        })
    }

    /// Reports that this target has no production native compiler.
    #[must_use]
    pub fn rejection_reason(_method: &Method) -> Option<&'static str> {
        Some("unsupported_target")
    }

    /// Native code generation is unavailable, independently of method bytecode.
    #[must_use]
    pub fn rejected_bytecode(_method: &Method) -> Option<(usize, u8)> {
        None
    }

    /// Experimental native preparation is also unavailable on this target.
    #[cfg(feature = "experimental-reference-dispatch")]
    #[must_use]
    pub fn experimental_rejection_reason(
        _class: &ClassFile<'_>,
        _method: &Method,
    ) -> Option<&'static str> {
        Some("unsupported_target")
    }

    /// Request-only native preparation is unavailable on this target.
    #[cfg(feature = "experimental-reference-dispatch")]
    #[must_use]
    pub fn request_rejection_reason(
        _class: &ClassFile<'_>,
        _method: &Method,
    ) -> Option<&'static str> {
        Some("unsupported_target")
    }

    /// Compiles the given bytecode into native code.
    ///
    /// # Errors
    ///
    /// Always returns an error as this is a no-op compiler.
    pub fn compile(
        &self,
        _class_file: &ClassFile<'_>,
        _method: &Method,
        _symbols: &[(&str, *const u8)],
    ) -> Result<Function> {
        Err(crate::Error::InternalError("Not implemented".to_string()))
    }

    /// Request-only native code is unavailable on this target.
    /// # Errors
    /// Always returns an unsupported-target error.
    #[cfg(feature = "experimental-reference-dispatch")]
    pub fn compile_requests(
        &self,
        _class_file: &ClassFile<'_>,
        _method: &Method,
        _symbols: &[(&str, *const u8)],
    ) -> Result<Function> {
        Err(crate::Error::UnsupportedMethod(
            "unsupported_target".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compiler_new() {
        let result = Compiler::new();
        assert!(result.is_ok());
    }

    #[test]
    fn test_can_compile() {
        let method = Method::default();
        assert!(!Compiler::can_compile(&method));
    }
}
