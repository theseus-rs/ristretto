use super::*;
use ristretto_classloader::{Reference, Value};
use ristretto_types::{Parameters, Thread, VM};

#[tokio::test]
async fn test_get_and_set() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let index = Value::Int(0);
    let expected = 42i32;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get(thread, parameters).await?.expect("value");
    let value = result.as_i32()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_boolean() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let index = Value::Int(0);
    let expected = true;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_boolean(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_boolean(thread, parameters)?.expect("value");
    let value = result.as_bool()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_byte() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(thread.vm()?.garbage_collector(), Reference::from(vec![0i8]));
    let index = Value::Int(0);
    let expected = 42i8;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_byte(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_byte(thread, parameters)?.expect("value");
    let value = result.as_i8()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_char() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0 as char]),
    );
    let index = Value::Int(0);
    let expected = 42u16;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_char(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_char(thread, parameters)?.expect("value");
    let value = result.as_u16()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_double() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let index = Value::Int(0);
    let expected = 42.0f64;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_double(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_double(thread, parameters)?.expect("value");
    let value = result.as_f64()?;
    let value = value - expected;
    assert!(value.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_float() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let index = Value::Int(0);
    let expected = 42f32;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_float(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_float(thread, parameters)?.expect("value");
    let value = result.as_f32()?;
    let value = value - expected;
    assert!(value.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_int() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let index = Value::Int(0);
    let expected = 42i32;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_int(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_int(thread, parameters)?.expect("value");
    let value = result.as_i32()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_length() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![1, 2, 3]),
    );
    let parameters = Parameters::new(vec![array]);
    let result = get_length(thread, parameters)?.expect("Array length");
    let length = result.as_i32()?;
    assert_eq!(length, 3);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_long() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let index = Value::Int(0);
    let expected = 42i64;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_long(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_long(thread, parameters)?.expect("value");
    let value = result.as_i64()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_and_set_short() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i16]),
    );
    let index = Value::Int(0);
    let expected = 42i16;
    let parameters = Parameters::new(vec![array.clone(), index.clone(), Value::from(expected)]);
    let _ = set_short(thread.clone(), parameters)?;
    let parameters = Parameters::new(vec![array, index]);
    let result = get_short(thread, parameters)?.expect("value");
    let value = result.as_i16()?;
    assert_eq!(value, expected);
    Ok(())
}

#[tokio::test]
async fn test_get_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get(thread, params).await.is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_boolean_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_boolean(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_byte_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_byte(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_char_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_char(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_double_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_double(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_float_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_float(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_int_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_long_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_long(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_short_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0)]);
    assert!(get_short(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_length_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None)]);
    assert!(get_length(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(1)]);
    assert!(set(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_boolean_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(1)]);
    assert!(set_boolean(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_byte_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(1)]);
    assert!(set_byte(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_char_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(1)]);
    assert!(set_char(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_double_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Double(1.0)]);
    assert!(set_double(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_float_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Float(1.0)]);
    assert!(set_float(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_int_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(1)]);
    assert!(set_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_long_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Long(1)]);
    assert!(set_long(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_short_null_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let params = Parameters::new(vec![Value::Object(None), Value::Int(0), Value::Int(1)]);
    assert!(set_short(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_boolean_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_boolean(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_byte_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(thread.vm()?.garbage_collector(), Reference::from(vec![0i8]));
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_byte(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_char_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0 as char]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_char(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_double_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_double(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_float_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_float(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_int_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_long_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_long(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_short_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i16]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get_short(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_int_negative_index() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(-1)]);
    assert!(get_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_int_negative_index() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(-1), Value::Int(1)]);
    assert!(set_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_boolean_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Int(1)]);
    assert!(set_boolean(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_byte_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(thread.vm()?.garbage_collector(), Reference::from(vec![0i8]));
    let params = Parameters::new(vec![array, Value::Int(5), Value::Int(1)]);
    assert!(set_byte(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_char_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0 as char]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Int(1)]);
    assert!(set_char(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_double_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Double(1.0)]);
    assert!(set_double(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_float_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Float(1.0)]);
    assert!(set_float(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_int_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Int(1)]);
    assert!(set_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_long_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Long(1)]);
    assert!(set_long(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_short_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i16]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Int(1)]);
    assert!(set_short(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_boolean_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_boolean(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_byte_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_byte(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_char_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_char(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_short_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_short(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_int_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_long_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_long(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_float_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_float(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_double_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0)]);
    assert!(get_double(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_boolean_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Int(1)]);
    assert!(set_boolean(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_byte_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Int(1)]);
    assert!(set_byte(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_char_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Int(1)]);
    assert!(set_char(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_short_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Int(1)]);
    assert!(set_short(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_int_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Int(1)]);
    assert!(set_int(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_long_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Long(1)]);
    assert!(set_long(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_float_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Float(1.0)]);
    assert!(set_float(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_double_type_mismatch() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    let params = Parameters::new(vec![array, Value::Int(0), Value::Double(1.0)]);
    assert!(set_double(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_length_boolean_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false, true]),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 2);
    Ok(())
}

#[tokio::test]
async fn test_get_length_byte_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![1i8, 2i8, 3i8]),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 3);
    Ok(())
}

#[tokio::test]
async fn test_get_length_char_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec!['a', 'b']),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 2);
    Ok(())
}

#[tokio::test]
async fn test_get_length_short_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![1i16]),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 1);
    Ok(())
}

#[tokio::test]
async fn test_get_length_long_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![1i64, 2i64, 3i64, 4i64]),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 4);
    Ok(())
}

#[tokio::test]
async fn test_get_length_float_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![1.0f32, 2.0f32]),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 2);
    Ok(())
}

#[tokio::test]
async fn test_get_length_double_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![1.0f64]),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 1);
    Ok(())
}

#[tokio::test]
async fn test_get_length_empty_array() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(Vec::<i32>::new()),
    );
    let params = Parameters::new(vec![array]);
    let result = get_length(thread, params)?.expect("length");
    assert_eq!(result.as_i32()?, 0);
    Ok(())
}

#[tokio::test]
async fn test_set_boolean_array_via_generic_set() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![false]),
    );
    // Value::Int(1) is unboxed as PrimitiveValue::Int, not Boolean,
    // so setting into a BooleanArray via generic set should fail
    let params = Parameters::new(vec![array, Value::Int(0), Value::Int(1)]);
    assert!(set(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_long_array_via_generic_set() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i64]),
    );
    let params = Parameters::new(vec![array.clone(), Value::Int(0), Value::Long(99)]);
    set(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_long(thread, params)?.expect("value");
    assert_eq!(result.as_i64()?, 99);
    Ok(())
}

#[tokio::test]
async fn test_set_float_array_via_generic_set() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0f32]),
    );
    let params = Parameters::new(vec![
        array.clone(),
        Value::Int(0),
        Value::Float(std::f32::consts::PI),
    ]);
    set(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_float(thread, params)?.expect("value");
    let diff = result.as_f32()? - std::f32::consts::PI;
    assert!(diff.abs() < f32::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_double_array_via_generic_set() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0.0f64]),
    );
    let params = Parameters::new(vec![
        array.clone(),
        Value::Int(0),
        Value::Double(std::f64::consts::E),
    ]);
    set(thread.clone(), params)?;
    let params = Parameters::new(vec![array, Value::Int(0)]);
    let result = get_double(thread, params)?.expect("value");
    let diff = result.as_f64()? - std::f64::consts::E;
    assert!(diff.abs() < f64::EPSILON);
    Ok(())
}

#[tokio::test]
async fn test_set_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(5), Value::Int(1)]);
    assert!(set(thread, params).is_err());
    Ok(())
}

#[tokio::test]
async fn test_get_index_out_of_bounds() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let array = Value::new_object(
        thread.vm()?.garbage_collector(),
        Reference::from(vec![0i32]),
    );
    let params = Parameters::new(vec![array, Value::Int(5)]);
    assert!(get(thread, params).await.is_err());
    Ok(())
}
