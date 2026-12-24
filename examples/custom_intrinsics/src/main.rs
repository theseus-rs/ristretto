//! Register custom synchronous and asynchronous native method implementations at VM
//! configuration time using [`ConfigurationBuilder`] and
//! [`ristretto_vm::ResourceManager`].
//!
//! Compiles an inline `RobotDemo.java` class in memory with `ristretto_javac`, wires its `native`
//! methods to an in-Rust simulated hardware controller (both via closure capture and via
//! pre-registered VM resources), and runs `RobotDemo.main`.
//!
//! ```text
//! cargo run --release -p custom_intrinsics
//! ```

#![forbid(unsafe_code)]

use ristretto_javac::{CompiledClasses, Compiler};
use ristretto_vm::{
    ConfigurationBuilder, JavaObject, Parameters, Result as VmResult, Thread, VM, Value,
};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};

/// Convenience result alias used by this example.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Binary name of the Java class compiled and executed in memory.
const CLASS_NAME: &str = "RobotDemo";

/// Simulated host-side hardware state stored in the VM's [`ristretto_vm::ResourceManager`].
#[derive(Debug, Default)]
struct RobotState {
    motor_power: Mutex<f64>,
}

/// WebAssembly entry point using a single-threaded Tokio runtime.
#[cfg(target_family = "wasm")]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    common_main().await
}

/// Native entry point using the default multi-threaded Tokio runtime.
#[cfg(not(target_family = "wasm"))]
#[tokio::main]
async fn main() -> Result<()> {
    common_main().await
}

/// Shared entry point that compiles and runs `RobotDemo` with the default VM configuration.
async fn common_main() -> Result<()> {
    let _final_power = Box::pin(compile_and_run(ConfigurationBuilder::new())).await?;
    Ok(())
}

/// Returns the inline Java source code compiled by this example.
fn source() -> &'static str {
    r#"
        public class RobotDemo {
            private static native void setMotorPower(double power);
            private static native double getMotorPower();
            private static native int nextSequenceId();
            private static native String formatTelemetryAsync(String sensor, double value);

            public static void main(String[] args) {
                setMotorPower(0.75);
                double power = getMotorPower();
                int seq1 = nextSequenceId();
                int seq2 = nextSequenceId();
                String line = formatTelemetryAsync("drive-motor", power);
                System.out.println("seq=" + seq1 + "," + seq2 + " " + line);
            }
        }
    "#
}

/// Compiles [`source`] in memory using [`Compiler::default`] and returns all generated class files.
async fn compile_classes() -> Result<CompiledClasses> {
    let compiler = Compiler::default().await?;
    Ok(compiler.compile_source(CLASS_NAME, source()).await?)
}

/// Asynchronous custom intrinsic formatting a telemetry message and returning a Java `String`.
async fn format_telemetry_async(
    thread: Arc<Thread>,
    mut parameters: Parameters,
) -> VmResult<Option<Value>> {
    let value = parameters.pop_double()?;
    let sensor = parameters.pop()?.as_string()?;
    let formatted = format!("sensor={sensor} power={value:.2}");
    let java_string = formatted.to_object(&thread).await?;
    Ok(Some(java_string))
}

/// Compiles `RobotDemo`, registers custom native intrinsics and a pre-populated [`RobotState`]
/// resource on the VM, executes `RobotDemo.main`, and returns the final motor power observed by
/// the Rust host.
async fn compile_and_run(configuration_builder: ConfigurationBuilder) -> Result<f64> {
    let compiled_classes = compile_classes().await?;
    let class_path = compiled_classes.to_class_path("custom-intrinsics").await?;

    let sequence = AtomicI32::new(0);

    let configuration = configuration_builder
        .main_class(CLASS_NAME)
        .class_path(class_path)
        // Attach shared typed host state accessible from any custom intrinsic via
        // `thread.vm()?.resource_manager().get::<RobotState>()`.
        .add_resource(RobotState::default())
        .add_sync_intrinsic("RobotDemo.setMotorPower(D)V", |thread, mut params| {
            let power = params.pop_double()?;
            let vm = thread.vm()?;
            if let Some(state) = vm.resource_manager().get::<RobotState>()
                && let Ok(mut guard) = state.motor_power.lock()
            {
                *guard = power;
            }
            Ok(None)
        })
        .add_sync_intrinsic("RobotDemo.getMotorPower()D", |thread, _params| {
            let vm = thread.vm()?;
            let power = vm
                .resource_manager()
                .get::<RobotState>()
                .and_then(|state| state.motor_power.lock().ok().map(|guard| *guard))
                .unwrap_or_default();
            Ok(Some(Value::Double(power)))
        })
        .add_sync_intrinsic("RobotDemo.nextSequenceId()I", move |_thread, _params| {
            let next = sequence.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(Some(Value::Int(next)))
        })
        .add_async_intrinsic(
            "RobotDemo.formatTelemetryAsync(Ljava/lang/String;D)Ljava/lang/String;",
            format_telemetry_async,
        )
        .build()?;

    let vm = VM::new(configuration).await?;
    let parameters = Vec::<&str>::new();
    let _ = vm.invoke_main(&parameters).await?;

    let final_power = vm
        .resource_manager()
        .get::<RobotState>()
        .and_then(|state| state.motor_power.lock().ok().map(|guard| *guard))
        .unwrap_or_default();
    Ok(final_power)
}

#[cfg(all(test, not(target_family = "wasm")))]
mod test {
    use super::*;
    use std::io::Cursor;
    use tokio::sync::Mutex as AsyncMutex;

    #[tokio::test(flavor = "current_thread")]
    async fn test_compile_and_run() {
        let stdout = Arc::new(AsyncMutex::new(Cursor::new(Vec::<u8>::new())));
        let configuration_builder = ConfigurationBuilder::new().stdout(stdout.clone());

        let final_power = match Box::pin(compile_and_run(configuration_builder)).await {
            Ok(power) => power,
            Err(error) => panic!("failed to compile and run custom_intrinsics example: {error:?}"),
        };

        assert!((final_power - 0.75).abs() < f64::EPSILON);
        let stdout = stdout.lock().await;
        let output = String::from_utf8_lossy(stdout.get_ref());
        assert_eq!("seq=1,2 sensor=drive-motor power=0.75", output.trim());
    }
}
