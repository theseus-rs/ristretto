use crate::java::lang::class::get_class_no_init;
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classfile::{JAVA_17, JAVA_25};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::NullPointerException;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

/// Returns the maximum 128-bit SIMD lane count for the given primitive element `Class<?>`.
///
/// Matches the 128-bit SIMD register width supported by Cranelift (`NEON` on `aarch64`,
/// `SSE` on `x86_64`, and 128-bit fallback on other architectures), so `VectorShape.preferredShape()`
/// resolves to `S_128_BIT` and `S_Max_BIT.vectorBitSize()` is `128`.
#[intrinsic_method(
    "jdk/internal/vm/vector/VectorSupport.getMaxLaneCount(Ljava/lang/Class;)I",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_max_lane_count<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let Some(etype_obj) = parameters.pop_reference()? else {
        return Err(NullPointerException(None).into());
    };
    let class = get_class_no_init(&thread, &Value::Object(Some(etype_obj))).await?;
    if !class.is_primitive() {
        return Ok(Some(Value::Int(-1)));
    }
    let lanes = match class.name() {
        "byte" | "boolean" => 16,
        "short" | "char" => 8,
        "int" | "float" => 4,
        "long" | "double" => 2,
        "void" => 0,
        _ => -1,
    };
    Ok(Some(Value::Int(lanes)))
}

#[intrinsic_method(
    "jdk/internal/vm/vector/VectorSupport.registerNatives()I",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn register_natives<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(0)))
}

/// Returns the comma-separated lowercase CPU feature tokens parsed by `jdk.incubator.vector.CPUFeatures`.
///
/// On `x86_64`, intentionally omits `avx`/`avx2`/`avx512f` so `CPUFeatures$X64` assertions remain
/// consistent with the 128-bit vector bit-size reported by `getMaxLaneCount`.
fn host_cpu_features() -> String {
    #[cfg(target_arch = "aarch64")]
    {
        "fp, asimd".to_string()
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut features = vec!["sse", "sse2"];
        if std::arch::is_x86_feature_detected!("sse3") {
            features.push("sse3");
        }
        if std::arch::is_x86_feature_detected!("ssse3") {
            features.push("ssse3");
        }
        if std::arch::is_x86_feature_detected!("sse4.1") {
            features.push("sse4.1");
        }
        if std::arch::is_x86_feature_detected!("sse4.2") {
            features.push("sse4.2");
        }
        features.join(", ")
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        String::new()
    }
}

#[intrinsic_method(
    "jdk/internal/vm/vector/VectorSupport.getCPUFeatures()Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_25)
)]
pub async fn get_cpu_features<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let value = host_cpu_features().to_object(&thread).await?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::java::lang::class::get_primitive_class;

    #[tokio::test]
    async fn test_get_max_lane_count_primitives_and_errors() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let cases = [
            ("byte", 16),
            ("boolean", 16),
            ("short", 8),
            ("char", 8),
            ("int", 4),
            ("float", 4),
            ("long", 2),
            ("double", 2),
            ("void", 0),
        ];
        for (name, expected) in cases {
            let cls = get_primitive_class(
                Arc::clone(&thread),
                Parameters::new(vec![name.to_object(&thread).await?]),
            )
            .await?
            .expect("primitive class");
            let actual = get_max_lane_count(Arc::clone(&thread), Parameters::new(vec![cls]))
                .await?
                .expect("lane count")
                .as_i32()?;
            assert_eq!(expected, actual, "unexpected lane count for {name}");
        }

        let object_class = thread.class("java.lang.Object").await?;
        let object_mirror = object_class.to_object(&thread).await?;
        let non_prim =
            get_max_lane_count(Arc::clone(&thread), Parameters::new(vec![object_mirror]))
                .await?
                .expect("non-primitive lane count")
                .as_i32()?;
        assert_eq!(-1, non_prim);

        let null_err = get_max_lane_count(thread, Parameters::new(vec![Value::Object(None)])).await;
        assert!(null_err.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn test_register_natives() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = register_natives(thread, Parameters::default())?;
        assert_eq!(Some(Value::Int(0)), result);
        Ok(())
    }

    #[tokio::test]
    async fn test_get_cpu_features_format() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = get_cpu_features(thread, Parameters::default())
            .await?
            .expect("features string");
        let text = result.as_string()?;
        if !text.is_empty() {
            let mut seen = std::collections::HashSet::new();
            for token in text.split(", ") {
                assert!(
                    !token.is_empty()
                        && token
                            .bytes()
                            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_')),
                    "invalid feature token: {token}"
                );
                assert!(seen.insert(token), "duplicate feature token: {token}");
            }
            assert!(!seen.contains("avx"));
            assert!(!seen.contains("avx2"));
            assert!(!seen.contains("avx512f"));
        }
        Ok(())
    }
}
