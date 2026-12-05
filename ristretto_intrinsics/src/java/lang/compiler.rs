use ristretto_classfile::JAVA_8;
use ristretto_classfile::VersionSpecification::LessThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Per-VM state for the legacy Java 8 `java.lang.Compiler` API.
struct CompilerState {
    enabled: AtomicBool,
}

impl CompilerState {
    fn for_vm<V: VM>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(|| Self {
            enabled: AtomicBool::new(true),
        })
    }
}

#[intrinsic_method(
    "java/lang/Compiler.command(Ljava/lang/Object;)Ljava/lang/Object;",
    LessThanOrEqual(JAVA_8)
)]
pub fn command<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _any = parameters.pop().ok();
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "java/lang/Compiler.compileClass(Ljava/lang/Class;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn compile_class<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _clazz = parameters.pop().ok();
    let vm = thread.vm()?;
    let _enabled = CompilerState::for_vm(&*vm)?.enabled.load(Ordering::Acquire);
    // Matches HotSpot JDK 8 behavior when no external java.lang.Compiler plugin is installed.
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "java/lang/Compiler.compileClasses(Ljava/lang/String;)Z",
    LessThanOrEqual(JAVA_8)
)]
pub fn compile_classes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _name = parameters.pop().ok();
    let vm = thread.vm()?;
    let _enabled = CompilerState::for_vm(&*vm)?.enabled.load(Ordering::Acquire);
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("java/lang/Compiler.disable()V", LessThanOrEqual(JAVA_8))]
pub fn disable<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    CompilerState::for_vm(&*vm)?
        .enabled
        .store(false, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("java/lang/Compiler.enable()V", LessThanOrEqual(JAVA_8))]
pub fn enable<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    CompilerState::for_vm(&*vm)?
        .enabled
        .store(true, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("java/lang/Compiler.initialize()V", LessThanOrEqual(JAVA_8))]
pub fn initialize<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = CompilerState::for_vm(&*vm)?;
    Ok(None)
}

#[intrinsic_method("java/lang/Compiler.registerNatives()V", LessThanOrEqual(JAVA_8))]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_command() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = command(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(Some(Value::Object(None)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_compile_class() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = compile_class(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(Some(Value::from(false)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_compile_classes() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = compile_classes(thread, Parameters::new(vec![Value::Object(None)]))?;
        assert_eq!(Some(Value::from(false)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_disable_and_enable() -> Result<()> {
        let (vm, thread) = crate::test::java8_thread().await?;
        assert_eq!(None, disable(thread.clone(), Parameters::default())?);
        assert!(!CompilerState::for_vm(&*vm)?.enabled.load(Ordering::Acquire));
        assert_eq!(None, enable(thread, Parameters::default())?);
        assert!(CompilerState::for_vm(&*vm)?.enabled.load(Ordering::Acquire));
        Ok(())
    }

    #[tokio::test]
    async fn test_initialize() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = initialize(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }
}
