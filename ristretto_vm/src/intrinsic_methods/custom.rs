//! Custom runtime-registered intrinsic handlers and signature validation.

use crate::Error::{ConfigurationError, InternalError};
use crate::intrinsic_methods::{AsyncIntrinsicMethod, IntrinsicMethod, SyncIntrinsicMethod};
use crate::thread::Thread;
use crate::{Parameters, Result};
use ristretto_classfile::{BaseType, FieldType, JavaStr};
use ristretto_classloader::{Class, Method, Value};
use ristretto_types::BoxFuture;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

/// Thread-safe synchronous custom intrinsic handler.
pub(crate) type SyncCustomHandler =
    Arc<dyn Fn(Arc<Thread>, Parameters) -> Result<Option<Value>> + Send + Sync>;

/// Thread-safe asynchronous custom intrinsic handler.
pub(crate) type AsyncCustomHandler =
    Arc<dyn Fn(Arc<Thread>, Parameters) -> BoxFuture<'static, Result<Option<Value>>> + Send + Sync>;

/// Internal representation of a [`CustomIntrinsic`].
#[derive(Clone)]
pub(crate) enum CustomIntrinsicKind {
    /// Executes synchronously without allocating a future.
    Sync(SyncCustomHandler),
    /// Executes asynchronously, returning a boxed future.
    Async(AsyncCustomHandler),
}

/// A user-supplied native method implementation registered at VM configuration time.
///
/// `CustomIntrinsic` supports both synchronous and asynchronous handlers, and accepts either plain
/// Rust functions or capturing closures (for example, capturing shared host application state such
/// as a hardware simulator or database pool).
///
/// Custom intrinsics may only bind to Java methods declared `native` and cannot reimplement
/// built-in intrinsics already provided by Ristretto for the active Java version.
///
/// A successful handler must return `None` for `void` or a value matching the method descriptor.
/// Use [`Value::Int`] for `boolean`, `byte`, `char`, `short`, and `int`, and [`Value::null`] for
/// a null reference. A mismatch results in [`InternalError`].
///
/// # Examples
///
/// ```rust
/// use ristretto_vm::{CustomIntrinsic, Parameters, Thread, Value};
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicI32, Ordering};
///
/// // Stateless synchronous function
/// let sync_fn = CustomIntrinsic::sync(|_thread: Arc<Thread>, mut params: Parameters| {
///     let x = params.pop_int()?;
///     Ok(Some(Value::Int(x * 2)))
/// });
///
/// // Stateful capturing closure
/// let counter = Arc::new(AtomicI32::new(0));
/// let stateful = CustomIntrinsic::sync(move |_thread, _params| {
///     let next = counter.fetch_add(1, Ordering::SeqCst) + 1;
///     Ok(Some(Value::Int(next)))
/// });
///
/// // Asynchronous handler without manual `Box::pin`
/// let async_handler = CustomIntrinsic::from_async(|_thread, mut params| async move {
///     let x = params.pop_int()?;
///     Ok(Some(Value::Int(x + 1)))
/// });
/// # assert!(sync_fn.is_sync());
/// # assert!(stateful.is_sync());
/// # assert!(async_handler.is_async());
/// ```
#[derive(Clone)]
pub struct CustomIntrinsic {
    kind: CustomIntrinsicKind,
}

impl CustomIntrinsic {
    /// Creates a synchronous custom intrinsic from a function or closure.
    ///
    /// Synchronous handlers run directly without allocating a future. Primitive and void returns
    /// are eligible for Fast-JIT trampoline dispatch.
    #[must_use]
    pub fn sync<F>(handler: F) -> Self
    where
        F: Fn(Arc<Thread>, Parameters) -> Result<Option<Value>> + Send + Sync + 'static,
    {
        Self {
            kind: CustomIntrinsicKind::Sync(Arc::new(handler)),
        }
    }

    /// Creates an asynchronous custom intrinsic from an `async fn` or async closure.
    ///
    /// This wraps the returned future automatically so callers do not need to write `Box::pin(...)`
    /// or manage platform-specific `Send` bounds between native and WebAssembly targets.
    #[cfg(not(target_family = "wasm"))]
    #[must_use]
    pub fn from_async<F, Fut>(handler: F) -> Self
    where
        F: Fn(Arc<Thread>, Parameters) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<Value>>> + Send + 'static,
    {
        Self {
            kind: CustomIntrinsicKind::Async(Arc::new(move |thread, parameters| {
                Box::pin(handler(thread, parameters))
            })),
        }
    }

    /// Creates an asynchronous custom intrinsic from an `async fn` or async closure.
    ///
    /// On WebAssembly targets, the returned future does not need to be `Send`.
    #[cfg(target_family = "wasm")]
    #[must_use]
    pub fn from_async<F, Fut>(handler: F) -> Self
    where
        F: Fn(Arc<Thread>, Parameters) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<Value>>> + 'static,
    {
        Self {
            kind: CustomIntrinsicKind::Async(Arc::new(move |thread, parameters| {
                Box::pin(handler(thread, parameters))
            })),
        }
    }

    /// Returns `true` if this handler executes synchronously.
    #[must_use]
    pub fn is_sync(&self) -> bool {
        matches!(self.kind, CustomIntrinsicKind::Sync(_))
    }

    /// Returns `true` if this handler executes asynchronously.
    #[must_use]
    pub fn is_async(&self) -> bool {
        matches!(self.kind, CustomIntrinsicKind::Async(_))
    }

    /// Returns the underlying handler kind for VM dispatch.
    #[must_use]
    pub(crate) fn kind(&self) -> &CustomIntrinsicKind {
        &self.kind
    }
}

impl From<SyncIntrinsicMethod> for CustomIntrinsic {
    fn from(handler: SyncIntrinsicMethod) -> Self {
        Self::sync(handler)
    }
}

impl From<AsyncIntrinsicMethod> for CustomIntrinsic {
    fn from(handler: AsyncIntrinsicMethod) -> Self {
        Self {
            kind: CustomIntrinsicKind::Async(Arc::new(handler)),
        }
    }
}

impl fmt::Debug for CustomIntrinsic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            CustomIntrinsicKind::Sync(_) => f.write_str("CustomIntrinsic::Sync(..)"),
            CustomIntrinsicKind::Async(_) => f.write_str("CustomIntrinsic::Async(..)"),
        }
    }
}

/// Lightweight `Copy` handle representing a bound intrinsic inside VM caches and dispatch paths.
///
/// Built-in intrinsics continue to store their zero-overhead [`IntrinsicMethod`] function pointers
/// inline, while custom intrinsics store a compact index into `MethodRegistry`'s immutable custom
/// handler table.
#[derive(Clone, Copy)]
pub(crate) enum BoundIntrinsic {
    /// Built-in compile-time intrinsic from `ristretto_intrinsics` or VM telemetry overrides.
    Builtin(IntrinsicMethod),
    /// Synchronous custom intrinsic stored at the given index in `MethodRegistry`.
    CustomSync(u32),
    /// Asynchronous custom intrinsic stored at the given index in `MethodRegistry`.
    CustomAsync(u32),
}

impl fmt::Debug for BoundIntrinsic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Builtin(IntrinsicMethod::Sync(_)) => f.write_str("Builtin(Sync(..))"),
            Self::Builtin(IntrinsicMethod::SyncFast { .. }) => f.write_str("Builtin(SyncFast(..))"),
            Self::Builtin(IntrinsicMethod::AsyncFast { .. }) => {
                f.write_str("Builtin(AsyncFast(..))")
            }
            Self::Builtin(IntrinsicMethod::Async(_)) => f.write_str("Builtin(Async(..))"),
            Self::CustomSync(id) => write!(f, "CustomSync({id})"),
            Self::CustomAsync(id) => write!(f, "CustomAsync({id})"),
        }
    }
}

/// Check the JVM value kind before returning to the interpreter or encoding raw JIT bits.
pub(crate) fn validate_custom_return_kind(
    expected: Option<&FieldType>,
    value: Option<Value>,
) -> Result<Option<Value>> {
    match (expected, &value) {
        (None, None)
        | (
            Some(FieldType::Base(
                BaseType::Boolean
                | BaseType::Byte
                | BaseType::Char
                | BaseType::Short
                | BaseType::Int,
            )),
            Some(Value::Int(_)),
        )
        | (Some(FieldType::Base(BaseType::Long)), Some(Value::Long(_)))
        | (Some(FieldType::Base(BaseType::Float)), Some(Value::Float(_)))
        | (Some(FieldType::Base(BaseType::Double)), Some(Value::Double(_)))
        | (Some(FieldType::Object(_) | FieldType::Array(_)), Some(Value::Object(_))) => Ok(value),
        _ => {
            let expected = expected.map_or_else(|| "void".to_owned(), ToString::to_string);
            let actual = match value {
                None => "void",
                Some(Value::Int(_)) => "int",
                Some(Value::Long(_)) => "long",
                Some(Value::Float(_)) => "float",
                Some(Value::Double(_)) => "double",
                Some(Value::Object(_)) => "reference",
                Some(Value::Unused) => "unused",
            };
            Err(InternalError(format!(
                "Invalid custom intrinsic return type: expected {expected}, got {actual}"
            )))
        }
    }
}

/// Resolve reference returns in the declaring class's loader and accept subtypes and null.
pub(crate) async fn validate_custom_return(
    thread: &Thread,
    class: &Arc<Class>,
    method: &Method,
    result: Result<Option<Value>>,
) -> Result<Option<Value>> {
    let expected = method.return_type();
    let value = validate_custom_return_kind(expected, result?)?;
    if let (Some(ty), Some(Value::Object(Some(object)))) = (expected, &value) {
        let name = ty.class_name();
        let target = thread
            .load_referenced_class(class, &JavaStr::cow_from_str(&name))
            .await?;
        if !crate::instruction::is_instance_of(thread, object, &target).await? {
            return Err(InternalError(format!(
                "Invalid custom intrinsic return type: expected {ty}, got {}",
                object.class_name()?
            )));
        }
    }
    Ok(value)
}

/// Validates a custom intrinsic JVM method signature of the form
/// `"pkg/Class.methodName(Args)Ret"` and returns `(class_name, method_name, descriptor)`.
///
/// Rejects malformed class names, invalid method names (including `<init>` and `<clinit>`, which
/// cannot be declared `native` per JVMS §4.6), and invalid method descriptors.
///
/// # Errors
///
/// Returns [`ConfigurationError`] if `signature` is not a valid custom intrinsic signature.
pub(crate) fn validate_custom_intrinsic_signature(signature: &str) -> Result<(&str, &str, &str)> {
    let Some(paren_index) = signature.find('(') else {
        return Err(ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': missing method descriptor"
        )));
    };
    let (owner, descriptor) = signature.split_at(paren_index);
    let Some((class_name, method_name)) = owner.rsplit_once('.') else {
        return Err(ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': expected 'pkg/Class.method(Args)Ret'"
        )));
    };
    if class_name.contains('.') {
        return Err(ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': use '/' instead of '.' in class name '{class_name}'"
        )));
    }
    if class_name.is_empty()
        || class_name.split('/').any(str::is_empty)
        || class_name.contains([';', '['])
        || class_name.chars().any(char::is_whitespace)
    {
        return Err(ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': invalid class name '{class_name}'"
        )));
    }
    if method_name == "<init>" || method_name == "<clinit>" {
        return Err(ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': '{method_name}' cannot be native"
        )));
    }
    if method_name.is_empty()
        || method_name.contains(['/', '.', ';', '[', '<', '>'])
        || method_name.chars().any(char::is_whitespace)
    {
        return Err(ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': invalid method name '{method_name}'"
        )));
    }
    let java_descriptor = JavaStr::cow_from_str(descriptor);
    FieldType::parse_method_descriptor(&java_descriptor).map_err(|error| {
        ConfigurationError(format!(
            "Invalid custom intrinsic signature '{signature}': invalid method descriptor '{descriptor}': {error}"
        ))
    })?;
    Ok((class_name, method_name, descriptor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_custom_return_kinds() -> Result<()> {
        assert_eq!(validate_custom_return_kind(None, None)?, None);
        assert!(validate_custom_return_kind(None, Some(Value::null())).is_err());
        for (descriptor, valid, invalid) in [
            ("Z", Value::Int(1), Value::Long(1)),
            ("B", Value::Int(2), Value::Float(2.0)),
            ("C", Value::Int(3), Value::Double(3.0)),
            ("S", Value::Int(4), Value::Unused),
            ("I", Value::Int(5), Value::Long(5)),
            ("J", Value::Long(6), Value::Int(6)),
            ("F", Value::Float(7.0), Value::Int(7)),
            ("D", Value::Double(8.0), Value::Float(8.0)),
            ("Ljava/lang/String;", Value::null(), Value::Int(0)),
            ("[I", Value::null(), Value::Unused),
        ] {
            let ty = FieldType::parse(descriptor)?;
            let expected = Some(&ty);
            assert_eq!(
                validate_custom_return_kind(expected, Some(valid.clone()))?,
                Some(valid)
            );
            assert!(validate_custom_return_kind(expected, None).is_err());
            assert!(validate_custom_return_kind(expected, Some(invalid)).is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_custom_reference_assignability() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let class = thread.class("java/lang/String").await?;
        let sequence = class.try_get_method("subSequence", "(II)Ljava/lang/CharSequence;")?;
        let array = class.try_get_method("getBytes", "()[B")?;
        let string = vm.to_object(&"text").await?;
        let bytes =
            Value::try_new_object(vm.garbage_collector(), crate::Reference::ByteArray(vec![1]))?;
        for (method, valid, invalid) in [
            (&sequence, string.clone(), bytes.clone()),
            (&array, bytes, string),
        ] {
            assert!(
                validate_custom_return(&thread, &class, method, Ok(Some(valid)))
                    .await
                    .is_ok()
            );
            assert!(
                validate_custom_return(&thread, &class, method, Ok(Some(Value::null())))
                    .await
                    .is_ok()
            );
            assert!(matches!(
                validate_custom_return(&thread, &class, method, Ok(Some(invalid))).await,
                Err(InternalError(_))
            ));
        }
        Ok(())
    }

    #[test]
    fn test_validate_valid_signatures() -> Result<()> {
        assert_eq!(
            validate_custom_intrinsic_signature("dev/example/Example.method(II)V")?,
            ("dev/example/Example", "method", "(II)V")
        );
        assert_eq!(
            validate_custom_intrinsic_signature(
                "Simple.compute([Ljava/lang/String;J)Ljava/lang/Object;"
            )?,
            (
                "Simple",
                "compute",
                "([Ljava/lang/String;J)Ljava/lang/Object;"
            )
        );
        assert_eq!(
            validate_custom_intrinsic_signature("pkg/Outer$Inner.native$Call()Z")?,
            ("pkg/Outer$Inner", "native$Call", "()Z")
        );
        Ok(())
    }

    #[test]
    fn test_validate_rejects_invalid_signatures() {
        let invalid_cases = [
            "",
            "noDescriptor",
            "method()V",
            ".method()V",
            "pkg/.method()V",
            "/pkg/Class.method()V",
            "pkg//Class.method()V",
            "pkg.Class.method()V",
            "pkg/Class;.method()V",
            "[Lpkg/Class;.method()V",
            "pkg/Class.()V",
            "pkg/Class.<init>()V",
            "pkg/Class.<clinit>()V",
            "pkg/Class.bad<name>()V",
            "pkg/Class.bad>name()V",
            "pkg/Class.bad;name()V",
            "pkg/Class.bad[name()V",
            "pkg/Class.method(Q)V",
            "pkg/Class.method()II",
            "pkg/Class.method(",
            "pkg/Class .method()V",
            "pkg/Class.meth od()V",
        ];
        for signature in invalid_cases {
            let err = validate_custom_intrinsic_signature(signature)
                .expect_err(&format!("expected '{signature}' to be rejected"));
            assert!(
                matches!(err, ConfigurationError(_)),
                "expected ConfigurationError for '{signature}', got {err:?}"
            );
        }
    }

    #[test]
    fn test_custom_intrinsic_constructors_and_debug() {
        let sync = CustomIntrinsic::sync(|_, _| Ok(None));
        assert!(sync.is_sync());
        assert!(!sync.is_async());
        assert_eq!(format!("{sync:?}"), "CustomIntrinsic::Sync(..)");

        let async_handler = CustomIntrinsic::from_async(|_, _| async { Ok(None) });
        assert!(!async_handler.is_sync());
        assert!(async_handler.is_async());
        assert_eq!(format!("{async_handler:?}"), "CustomIntrinsic::Async(..)");

        let sync_fn: SyncIntrinsicMethod = |_, _| Ok(None);
        let blocking_handler = CustomIntrinsic::from(sync_fn);
        assert!(blocking_handler.is_sync());

        let async_fn: AsyncIntrinsicMethod = |_, _| Box::pin(async { Ok(None) });
        let suspending_handler = CustomIntrinsic::from(async_fn);
        assert!(suspending_handler.is_async());
    }

    #[test]
    fn test_bound_intrinsic_debug_formatting() {
        let sync_fn: SyncIntrinsicMethod = |_, _| Ok(None);
        let async_fn: AsyncIntrinsicMethod = |_, _| Box::pin(async { Ok(None) });
        let fast_fn: ristretto_types::FastIntrinsicMethod<Thread> = |_, _| Ok(None);

        assert_eq!(
            format!(
                "{:?}",
                BoundIntrinsic::Builtin(IntrinsicMethod::Sync(sync_fn))
            ),
            "Builtin(Sync(..))"
        );
        assert_eq!(
            format!(
                "{:?}",
                BoundIntrinsic::Builtin(IntrinsicMethod::SyncFast {
                    try_fast: fast_fn,
                    fallback: sync_fn,
                })
            ),
            "Builtin(SyncFast(..))"
        );
        assert_eq!(
            format!(
                "{:?}",
                BoundIntrinsic::Builtin(IntrinsicMethod::AsyncFast {
                    try_fast: fast_fn,
                    async_fallback: async_fn,
                })
            ),
            "Builtin(AsyncFast(..))"
        );
        assert_eq!(
            format!(
                "{:?}",
                BoundIntrinsic::Builtin(IntrinsicMethod::Async(async_fn))
            ),
            "Builtin(Async(..))"
        );
        assert_eq!(
            format!("{:?}", BoundIntrinsic::CustomSync(3)),
            "CustomSync(3)"
        );
        assert_eq!(
            format!("{:?}", BoundIntrinsic::CustomAsync(7)),
            "CustomAsync(7)"
        );
    }
}
