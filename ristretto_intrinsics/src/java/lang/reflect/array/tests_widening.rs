use super::*;
use ristretto_classloader::{Reference, Value};
use ristretto_types::{Parameters, Thread, VM};

#[tokio::test]
async fn test_get_short_from_byte_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i8]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_short(thread, params)?.expect("value");
    assert_eq!(result.as_i16()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_int_from_byte_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i8]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_int(thread, params)?.expect("value");
    assert_eq!(result.as_i32()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_int_from_short_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i16]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_int(thread, params)?.expect("value");
    assert_eq!(result.as_i32()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_int_from_char_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42 as char]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_int(thread, params)?.expect("value");
    assert_eq!(result.as_i32()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_long_from_byte_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i8]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_long_from_short_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i16]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_long_from_char_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42 as char]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_long_from_int_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_get_float_from_byte_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i8]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_float_from_short_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i16]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_float_from_char_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42 as char]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_float_from_int_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_float_from_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i64]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_double_from_byte_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i8]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_double_from_short_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i16]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_double_from_char_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42 as char]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_double_from_int_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_double_from_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42i64]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_double_from_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![42.0f32]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_byte_into_short_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i16]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_byte(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_short(thread, params)?.expect("value");
    assert_eq!(result.as_i16()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_set_byte_into_int_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_byte(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_int(thread, params)?.expect("value");
    assert_eq!(result.as_i32()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_set_byte_into_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_byte(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_set_byte_into_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_byte(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_byte_into_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_byte(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_char_into_int_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(65)]);
    set_char(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_int(thread, params)?.expect("value");
    assert_eq!(result.as_i32()?, 65);
    Ok(())
}

#[tokio::test]
async fn test_set_char_into_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(65)]);
    set_char(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 65);
    Ok(())
}

#[tokio::test]
async fn test_set_char_into_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(65)]);
    set_char(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 65.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_char_into_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(65)]);
    set_char(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 65.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_short_into_int_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_short(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_int(thread, params)?.expect("value");
    assert_eq!(result.as_i32()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_set_short_into_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_short(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_set_short_into_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_short(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_short_into_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_short(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_int_into_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_int(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 42);
    Ok(())
}

#[tokio::test]
async fn test_set_int_into_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_int(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_int_into_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Int(42)]);
    set_int(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_long_into_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Long(42)]);
    set_long(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - 42.0;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_long_into_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Long(42)]);
    set_long(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_float_into_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Float(42.0)]);
    set_float(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - 42.0;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}
