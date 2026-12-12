//! Bidirectional `jni-rs` example with an embedded Ristretto JVM:
//!
//! 1. **Rust -> Ristretto** via `jni::JavaVM::from_raw(vm.java_vm_ptr().cast())`: attaches the
//!    current thread and a secondary OS thread, constructs a compiled Java object, reads/mutates
//!    its fields, and invokes Java methods using `jni-rs`.
//! 2. **Java -> Rust `cdylib`** via `System.load(...)`: invokes native methods implemented with
//!    `jni-rs` inside the companion `jni_native` shared library.
//!
//! ```text
//! cargo run --release -p jni_rs
//! ```

#![cfg_attr(
    not(target_family = "wasm"),
    expect(
        clippy::print_stdout,
        reason = "Example binary prints JNI interop results to stdout"
    )
)]

#[cfg(target_family = "wasm")]
fn main() {}

#[cfg(not(target_family = "wasm"))]
mod native_app {
    use jni::objects::{JString, JValue};
    use jni::{JavaVM, jni_sig, jni_str};
    use ristretto_javac::Compiler;
    use ristretto_vm::{ClassPath, ConfigurationBuilder, VM};
    use std::error::Error;
    use std::ffi::OsString;
    use std::path::PathBuf;

    /// Convenience result type for this example.
    pub(crate) type ExampleResult<T = ()> = Result<T, Box<dyn Error + Send + Sync>>;

    /// Structured results from both JNI directions so unit tests can assert exact outputs.
    #[derive(Debug)]
    pub(crate) struct DemoSummary {
        pub(crate) vm_name: String,
        pub(crate) transformed_value: i32,
        pub(crate) background_thread_name: String,
    }

    /// Locates the Cargo-built `jni_native` shared library across both classic (`target/<profile>/`)
    /// and fine-grained (`target/<profile>/build/jni_native/<hash>/out/`) Cargo target layouts.
    fn find_jni_native_library() -> ExampleResult<PathBuf> {
        let filename = jni_native::library_filename();
        let current_exe = std::env::current_exe()?;
        let exe_dir = current_exe
            .parent()
            .ok_or("unable to resolve executable directory")?;

        let mut searched = Vec::new();
        for ancestor in exe_dir.ancestors().take(4) {
            // Do not escape out of the Cargo target directory into the workspace or parent tree.
            if ancestor.join("Cargo.toml").is_file() || ancestor.join(".git").exists() {
                break;
            }
            for direct in [
                ancestor.join(&filename),
                ancestor.join("deps").join(&filename),
            ] {
                if direct.is_file() {
                    return Ok(direct);
                }
                searched.push(direct);
            }

            for base in [
                ancestor.join("jni_native"),
                ancestor.join("build").join("jni_native"),
            ] {
                if let Ok(entries) = std::fs::read_dir(&base) {
                    let mut matches: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
                    for entry in entries.flatten() {
                        let candidate = entry.path().join("out").join(&filename);
                        if candidate.is_file() {
                            let modified = candidate
                                .metadata()
                                .and_then(|m| m.modified())
                                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
                            matches.push((modified, candidate));
                        }
                    }
                    matches.sort_by_key(|a| std::cmp::Reverse(a.0));
                    if let Some((_, newest)) = matches.into_iter().next() {
                        return Ok(newest);
                    }
                }
                searched.push(base);
            }
        }

        Err(format!(
            "Could not locate {filename}; searched: {}",
            searched
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into())
    }

    /// Compiles `JniDemo.java`, boots Ristretto, and exercises both Rust -> JVM (`jni-rs`) and
    /// JVM -> Rust (`jni_native` cdylib) JNI directions.
    pub(crate) async fn run_demo(
        configuration_builder: ConfigurationBuilder,
    ) -> ExampleResult<DemoSummary> {
        let example_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let source_file = example_dir.join("JniDemo.java");
        let classes_dir = tempfile::tempdir()?;

        let compiler = Compiler::default().await?;
        let javac_args = vec![
            OsString::from("-d"),
            classes_dir.path().as_os_str().to_owned(),
            source_file.as_os_str().to_owned(),
        ];
        compiler.compile(&javac_args).await?;
        compiler.shutdown().await?;

        let native_lib_path = find_jni_native_library()?;

        let class_path = ClassPath::from(&[classes_dir.path()]);
        let configuration = configuration_builder
            .class_path(class_path)
            .add_runtime_argument("--enable-native-access=ALL-UNNAMED")
            .main_class("JniDemo")
            .build()?;
        let vm = VM::new(configuration).await?;

        // Direction 1: Rust -> Ristretto using `jni::JavaVM::from_raw`.
        #[expect(
            unsafe_code,
            reason = "Wrapping Ristretto's C-ABI JavaVM* pointer in jni::JavaVM::from_raw"
        )]
        // SAFETY: `vm.java_vm_ptr()` returns a valid C-ABI `JavaVM*` that stays alive until `vm`
        // is dropped at the end of this function, and all threads detach before `vm` drops.
        let jvm = unsafe { JavaVM::from_raw(vm.java_vm_ptr().cast()) };

        let (vm_name, transformed_value) =
            jvm.attach_current_thread_for_scope(|env| -> jni::errors::Result<(String, i32)> {
                let prop_key = JString::from_str(env, "java.vm.name")?;
                let vm_name_obj = env
                    .call_static_method(
                        jni_str!("java/lang/System"),
                        jni_str!("getProperty"),
                        jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                        &[JValue::Object(&prop_key)],
                    )?
                    .l()?;
                let vm_name = JString::cast_local(env, vm_name_obj)?.try_to_string(env)?;

                let label = JString::from_str(env, "from-rust")?;
                let demo_obj = env.new_object(
                    jni_str!("JniDemo"),
                    jni_sig!("(Ljava/lang/String;I)V"),
                    &[JValue::Object(&label), JValue::Int(5)],
                )?;

                let initial_count = env
                    .get_field(&demo_obj, jni_str!("count"), jni_sig!("I"))?
                    .i()?;
                env.set_field(
                    &demo_obj,
                    jni_str!("count"),
                    jni_sig!("I"),
                    JValue::Int(initial_count + 3),
                )?;

                let transformed = env
                    .call_method(
                        &demo_obj,
                        jni_str!("transform"),
                        jni_sig!("(I)I"),
                        &[JValue::Int(10)],
                    )?
                    .i()?;
                Ok((vm_name, transformed))
            })?;

        println!("[rust->jvm] java.vm.name = {vm_name}");
        println!("[rust->jvm] JniDemo.transform(10) after count update = {transformed_value}");

        // Attach a separate native OS thread via `jni-rs` and invoke a static Java method.
        let jvm_bg = jvm.clone();
        let background_thread_name = std::thread::spawn(move || -> jni::errors::Result<String> {
            jvm_bg.attach_current_thread_for_scope(|env| {
                let name_obj = env
                    .call_static_method(
                        jni_str!("JniDemo"),
                        jni_str!("describeThread"),
                        jni_sig!("()Ljava/lang/String;"),
                        &[],
                    )?
                    .l()?;
                JString::cast_local(env, name_obj)?.try_to_string(env)
            })
        })
        .join()
        .map_err(|_| "background JNI thread panicked")??;
        println!("[rust->jvm] background thread = {background_thread_name}");

        // Direction 2: Java -> Rust `jni_native` cdylib via `System.load(...)`.
        let lib_arg = native_lib_path.to_string_lossy().into_owned();
        let parameters = vec![lib_arg];
        let _ = vm.invoke_main(&parameters).await?;

        Ok(DemoSummary {
            vm_name,
            transformed_value,
            background_thread_name,
        })
    }
}

#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn main() -> native_app::ExampleResult {
    let _summary = Box::pin(native_app::run_demo(
        ristretto_vm::ConfigurationBuilder::new(),
    ))
    .await?;
    Ok(())
}

// Java-to-Rust calls in this example require the VM's native downcall trampoline.
#[cfg(all(
    test,
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
mod tests {
    use super::native_app::run_demo;
    use ristretto_vm::ConfigurationBuilder;
    use std::io::Cursor;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    #[tokio::test]
    async fn test_bidirectional_jni_rs_interop() {
        let stdout = Arc::new(Mutex::new(Cursor::new(Vec::<u8>::new())));
        let builder = ConfigurationBuilder::new().stdout(stdout.clone());

        let summary = match Box::pin(run_demo(builder)).await {
            Ok(summary) => summary,
            Err(error) => panic!("jni_rs example failed: {error}"),
        };

        assert!(
            summary.vm_name.to_ascii_lowercase().contains("ristretto"),
            "unexpected java.vm.name: {}",
            summary.vm_name
        );
        assert_eq!(summary.transformed_value, 38);
        assert_ne!(summary.background_thread_name, "");

        let captured = stdout.lock().await;
        let output = String::from_utf8_lossy(captured.get_ref());
        assert!(
            output.contains("GREET:Hello from Rust jni-rs cdylib, Ristretto!"),
            "missing GREET output:\n{output}"
        );
        assert!(output.contains("SUM:30"), "missing SUM output:\n{output}");
        assert!(
            output.contains("CALLBACK:40"),
            "missing CALLBACK output:\n{output}"
        );
        assert!(
            output.contains("POSITIVE:42"),
            "missing POSITIVE output:\n{output}"
        );
        assert!(
            output.contains("NEGATIVE:negative value: -5"),
            "missing NEGATIVE output:\n{output}"
        );
    }
}
