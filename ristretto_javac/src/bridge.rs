#[cfg(feature = "openjdk")]
use crate::CompiledClasses;
use crate::{Error, JavaSource, Result};
#[cfg(feature = "openjdk")]
use ristretto_classfile::ClassFile;
#[cfg(feature = "openjdk")]
use ristretto_vm::{Class, Error as VmError, VM, Value};
#[cfg(feature = "openjdk")]
use std::collections::BTreeMap;
use std::ffi::OsStr;
#[cfg(feature = "openjdk")]
use std::sync::Arc;

#[cfg(feature = "openjdk")]
pub(crate) const BRIDGE_CLASS: &str = "org.ristretto.compiler.CompilerBridge";
#[cfg(feature = "openjdk")]
pub(crate) const BRIDGE_COMPILE_METHOD: &str = concat!(
    "compile([Ljava/lang/String;[Ljava/lang/String;[Ljava/lang/String;)",
    "[Ljava/lang/Object;"
);

#[cfg(feature = "openjdk")]
const BRIDGE_CLASSES: &[&[u8]] = &[
    include_bytes!("bridge/classes/org/ristretto/compiler/CompilerBridge.class"),
    include_bytes!("bridge/classes/org/ristretto/compiler/CompilerBridge$MemoryFileManager.class"),
    include_bytes!("bridge/classes/org/ristretto/compiler/CompilerBridge$MemoryOutput.class"),
    include_bytes!("bridge/classes/org/ristretto/compiler/CompilerBridge$Source.class"),
];

pub(crate) fn validate_memory_arguments<O>(sources: &[JavaSource], options: &[O]) -> Result<()>
where
    O: AsRef<OsStr>,
{
    if sources.is_empty()
        || sources
            .iter()
            .any(|source| source.class_name.trim().is_empty())
    {
        return Err(Error::InvalidArguments);
    }

    if options.iter().any(|option| {
        let option = option.as_ref();
        option == "-d" || option == "-s" || option == "-h" || option == "-Xstdout"
    }) {
        return Err(Error::InvalidArguments);
    }
    Ok(())
}

#[cfg(feature = "openjdk")]
pub(crate) fn parse_bridge_result(result: &Value) -> Result<CompiledClasses> {
    let (_, values) = result.as_class_vec_ref().map_err(VmError::from)?;
    let Some(status) = values.first() else {
        return Err(
            VmError::InternalError("compiler bridge returned no status".to_string()).into(),
        );
    };
    let status = status.as_i32().map_err(VmError::from)?;
    Error::from_exit_code(status)?;
    if values.len() % 2 == 0 {
        return Err(VmError::InternalError(
            "compiler bridge returned malformed output".to_string(),
        )
        .into());
    }

    let entries = values.get(1..).ok_or_else(|| {
        VmError::InternalError("compiler bridge returned malformed output".to_string())
    })?;
    let mut classes = BTreeMap::new();
    for [class_name, bytecode] in entries.as_chunks::<2>().0 {
        let class_name = class_name.as_string().map_err(VmError::from)?;
        let bytecode = bytecode
            .as_byte_vec_ref()
            .map_err(VmError::from)?
            .iter()
            .map(|byte| u8::from_ne_bytes(byte.to_ne_bytes()))
            .collect();
        classes.insert(class_name, bytecode);
    }
    Ok(CompiledClasses(classes))
}

#[cfg(feature = "openjdk")]
pub(crate) async fn register_bridge_classes(vm: &Arc<VM>) -> ristretto_vm::Result<()> {
    let class_loader_lock = vm.class_loader();
    let class_loader = class_loader_lock.read().await;
    for bytecode in BRIDGE_CLASSES {
        let class_file = ClassFile::from_bytes(bytecode)?;
        let class =
            Class::from(Some(Arc::downgrade(&class_loader)), class_file).map_err(VmError::from)?;
        class_loader.register(class).await.map_err(VmError::from)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "openjdk")]
    #[test]
    fn embedded_bridge_classes_are_valid() {
        for bytecode in BRIDGE_CLASSES {
            let class_file = ClassFile::from_bytes(bytecode).expect("valid compiler bridge class");
            assert!(
                class_file
                    .class_name()
                    .expect("compiler bridge class name")
                    .to_rust_string()
                    .starts_with("org/ristretto/compiler/CompilerBridge")
            );
        }
    }

    #[test]
    fn validate_memory_output_options() {
        let sources = [JavaSource::new("Test", "class Test {}")];
        assert!(validate_memory_arguments(&sources, &[] as &[&str]).is_ok());
        assert!(matches!(
            validate_memory_arguments(&[], &[] as &[&str]),
            Err(Error::InvalidArguments)
        ));
        let blank = [JavaSource::new("   ", "class Test {}")];
        assert!(matches!(
            validate_memory_arguments(&blank, &[] as &[&str]),
            Err(Error::InvalidArguments)
        ));
        for option in ["-d", "-s", "-h", "-Xstdout"] {
            let result = validate_memory_arguments(&sources, &[option]);
            assert!(matches!(result, Err(Error::InvalidArguments)));
        }
    }

    #[cfg(all(feature = "openjdk", not(target_family = "wasm")))]
    #[tokio::test(flavor = "current_thread")]
    async fn parse_bridge_result_validates_array_shape_and_status() {
        use ristretto_classloader::{ObjectArray, Reference};
        use ristretto_vm::ConfigurationBuilder;

        let config = ConfigurationBuilder::new()
            .interpreted(true)
            .build()
            .expect("config");
        let vm = VM::new(config).await.expect("vm");
        let gc = vm.garbage_collector();
        let array_class = vm.class("[Ljava/lang/Object;").await.expect("Object[]");

        let make_array = |elements: Vec<Value>| {
            Value::try_new_object(
                gc,
                Reference::Array(ObjectArray {
                    class: array_class.clone(),
                    elements,
                }),
            )
            .expect("object array")
        };

        // Empty array -> missing status
        let empty = make_array(Vec::new());
        let err = parse_bridge_result(&empty).unwrap_err();
        assert!(err.to_string().contains("no status"), "{err}");

        // Even-length array -> malformed (status + odd trailing element)
        let zero = vm
            .object("java/lang/Integer", "I", &[0i32])
            .await
            .expect("0");
        let name = vm.to_object("Demo").await.expect("string");
        let even = make_array(vec![zero.clone(), name]);
        let err = parse_bridge_result(&even).unwrap_err();
        assert!(err.to_string().contains("malformed output"), "{err}");

        // Status-only success array -> empty CompiledClasses
        let ok = parse_bridge_result(&make_array(vec![zero])).expect("empty compiled classes");
        assert_eq!(ok.len(), 0);

        // Non-zero exit code -> CompilationFailed
        let one = vm
            .object("java/lang/Integer", "I", &[1i32])
            .await
            .expect("1");
        let err = parse_bridge_result(&make_array(vec![one])).unwrap_err();
        assert!(matches!(err, Error::CompilationFailed), "{err:?}");
    }
}
