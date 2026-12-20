use ristretto_classfile::VerifyMode;
use ristretto_classloader::{
    ClassPath, DEFAULT_JAVA_VERSION, JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION,
    JAVA_21_VERSION, JAVA_25_VERSION,
};
use ristretto_gc::GarbageCollector;
use ristretto_vm::{ConfigurationBuilder, Thread, VM};
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) type StdioBuffers = (Arc<Mutex<Vec<u8>>>, Arc<Mutex<Vec<u8>>>);

/// Create a VM and thread configured for the default Java version.
pub(crate) async fn thread() -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    version_thread(DEFAULT_JAVA_VERSION).await
}

/// Create a VM and thread configured for Java 25.
pub(crate) async fn java25_thread() -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    version_thread(JAVA_25_VERSION).await
}

/// Create a VM and thread configured for Java 21.
pub(crate) async fn java21_thread() -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    version_thread(JAVA_21_VERSION).await
}

/// Create a VM and thread configured for Java 17.
pub(crate) async fn java17_thread() -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    version_thread(JAVA_17_VERSION).await
}

/// Create a VM and thread configured for Java 11.
pub(crate) async fn java11_thread() -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    version_thread(JAVA_11_VERSION).await
}

/// Create a VM and thread configured for Java 8.
pub(crate) async fn java8_thread() -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    version_thread(JAVA_8_VERSION).await
}

/// Create a VM and thread configured for the specified Java version.
pub(crate) async fn version_thread(
    version: &str,
) -> ristretto_types::Result<(Arc<VM>, Arc<Thread>)> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_path = cargo_manifest.join("..").join("classes");
    let class_path = ClassPath::from(&[classes_path]);
    let gc_config = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
    let garbage_collector = GarbageCollector::with_config(gc_config);
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path.clone())
        .java_version(version)
        .add_system_property("java.awt.headless", "true")
        .verify_mode(VerifyMode::None)
        .garbage_collector(garbage_collector)
        .batch_compilation(false)
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = if let Some(handle) = ristretto_types::VM::thread_handles(vm.as_ref())
        .get(&1)
        .await
    {
        handle.thread.clone()
    } else {
        let weak_vm = Arc::downgrade(&vm);
        Thread::new(&weak_vm, 3)
    };
    Ok((vm, thread))
}

/// Create a VM and thread for the specified Java version with redirected standard streams.
pub(crate) async fn version_thread_with_stdio(
    version: &str,
    stdin_bytes: Vec<u8>,
) -> ristretto_types::Result<(Arc<VM>, Arc<Thread>, StdioBuffers)> {
    let cargo_manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let classes_path = cargo_manifest.join("..").join("classes");
    let class_path = ClassPath::from(&[classes_path]);
    let gc_config = ristretto_gc::ConfigurationBuilder::new().threads(1).build();
    let garbage_collector = GarbageCollector::with_config(gc_config);
    let stdin = Arc::new(Mutex::new(Cursor::new(stdin_bytes)));
    let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
    let stderr = Arc::new(Mutex::new(Vec::<u8>::new()));
    let configuration = ConfigurationBuilder::new()
        .class_path(class_path)
        .java_version(version)
        .add_system_property("java.awt.headless", "true")
        .verify_mode(VerifyMode::None)
        .garbage_collector(garbage_collector)
        .batch_compilation(false)
        .stdin(stdin)
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .build()?;
    let vm = VM::new(configuration).await?;
    let thread = if let Some(handle) = ristretto_types::VM::thread_handles(vm.as_ref())
        .get(&1)
        .await
    {
        handle.thread.clone()
    } else {
        let weak_vm = Arc::downgrade(&vm);
        Thread::new(&weak_vm, 3)
    };
    Ok((vm, thread, (stdout, stderr)))
}

/// Unsupported standard stream operations must reach the stream and report
/// an `IOException` instead of failing descriptor lookup.
pub(crate) fn assert_stdio_io_exception(
    name: &str,
    result: ristretto_types::Result<Option<ristretto_classloader::Value>>,
) {
    let Err(ristretto_types::Error::JavaError(ristretto_types::JavaError::IoException(message))) =
        result
    else {
        panic!("{name} expected IOException, got {result:?}");
    };
    assert!(
        !message.contains("bad fd") && !message.contains("File handle not found"),
        "{name} reported a missing descriptor: {message}"
    );
}
