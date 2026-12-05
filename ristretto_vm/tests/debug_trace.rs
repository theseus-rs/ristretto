//! Interpreter diagnostics captured with a process-wide tracing subscriber.
#![cfg(not(target_family = "wasm"))]

use ristretto_vm::{ClassPath, ConfigurationBuilder, VM, Value};
use std::{path::Path, sync::Arc};

#[tokio::test]
#[expect(
    clippy::panic_in_result_fn,
    reason = "assert captured diagnostics and propagate VM and I/O errors"
)]
async fn debug_trace_preserves_multibyte_results_and_interpreter_locations()
-> ristretto_vm::Result<()> {
    let classes = Path::new(env!("CARGO_MANIFEST_DIR")).join("../classes");
    let configuration = ConfigurationBuilder::new()
        .class_path(ClassPath::from(&[classes]))
        .interpreted(true)
        .build()?;
    let vm = VM::new(configuration).await?;
    vm.class("Simple").await?;
    let message = "東京都の天気".repeat(20);
    let value = vm.to_object(message.as_str()).await?;
    let log = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter("ristretto_vm::frame=debug,ristretto_vm::thread::execution=debug")
        .with_ansi(false)
        .without_time()
        .with_writer(Arc::new(log.reopen()?))
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .expect("only subscriber in this test binary");
    let answer = vm
        .try_invoke("Simple", "getAnswer()I", &[] as &[Value])
        .await?;
    let returned = vm
        .try_invoke("java/lang/String", "toString()Ljava/lang/String;", &[value])
        .await?;
    assert_eq!(answer, Value::Int(42));
    assert_eq!(returned.as_string()?, message);
    let output = std::fs::read_to_string(log.path())?;
    for text in [
        "Simple.getAnswer()I",
        "Simple.java:",
        "locals:",
        "stack:",
        "instruction: getstatic",
        "result: Simple.getAnswer()I: int(42)",
    ] {
        assert!(output.contains(text), "missing {text} in {output}");
    }
    let prefix = "result: java/lang/String.toString()Ljava/lang/String;: ";
    let result = output
        .lines()
        .find_map(|line| line.split_once(prefix).map(|(_, text)| text))
        .expect("string result");
    assert!(result.contains("東京都"));
    assert!(result.ends_with("...") && result.len() <= 100, "{result}");
    Ok(())
}
