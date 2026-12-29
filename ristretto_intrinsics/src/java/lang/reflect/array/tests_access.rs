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

#[tokio::test]
async fn test_get_all_primitive_types_and_object_array() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();

    let bool_arr = Value::new_object(gc, Reference::from(vec![true]));
    let v = get(
        thread.clone(),
        Parameters::new(vec![bool_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed bool");
    assert!(v.as_bool()?);

    let byte_arr = Value::new_object(gc, Reference::from(vec![7i8]));
    let v = get(
        thread.clone(),
        Parameters::new(vec![byte_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed byte");
    assert_eq!(v.as_i8()?, 7);

    let char_arr = Value::new_object(gc, Reference::from(vec!['Z']));
    let v = get(
        thread.clone(),
        Parameters::new(vec![char_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed char");
    assert_eq!(v.as_char()?, 'Z');

    let short_arr = Value::new_object(gc, Reference::from(vec![12i16]));
    let v = get(
        thread.clone(),
        Parameters::new(vec![short_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed short");
    assert_eq!(v.as_i16()?, 12);

    let long_arr = Value::new_object(gc, Reference::from(vec![99i64]));
    let v = get(
        thread.clone(),
        Parameters::new(vec![long_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed long");
    assert_eq!(v.as_i64()?, 99);

    let float_arr = Value::new_object(gc, Reference::from(vec![1.5f32]));
    let v = get(
        thread.clone(),
        Parameters::new(vec![float_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed float");
    assert_eq!(v.as_f32()?.to_bits(), 1.5f32.to_bits());

    let double_arr = Value::new_object(gc, Reference::from(vec![2.5f64]));
    let v = get(
        thread.clone(),
        Parameters::new(vec![double_arr, Value::Int(0)]),
    )
    .await?
    .expect("boxed double");
    assert_eq!(v.as_f64()?.to_bits(), 2.5f64.to_bits());

    // Reference array valid + OOB + negative index
    let obj_class = thread.class("[Ljava/lang/Object;").await?;
    let elem = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    let obj_arr = Value::new_object(gc, Reference::try_from((obj_class, vec![elem]))?);
    let got = get(
        thread.clone(),
        Parameters::new(vec![obj_arr.clone(), Value::Int(0)]),
    )
    .await?
    .expect("elem");
    assert!(!got.is_null());
    assert!(
        get(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Int(5)])
        )
        .await
        .is_err()
    );
    assert!(
        get(thread, Parameters::new(vec![obj_arr, Value::Int(-1)]))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn test_get_non_array_object_errors() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let obj = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    let p = || Parameters::new(vec![obj.clone(), Value::Int(0)]);
    assert!(get(thread.clone(), p()).await.is_err());
    assert!(get_boolean(thread.clone(), p()).is_err());
    assert!(get_byte(thread.clone(), p()).is_err());
    assert!(get_char(thread.clone(), p()).is_err());
    assert!(get_double(thread.clone(), p()).is_err());
    assert!(get_float(thread.clone(), p()).is_err());
    assert!(get_int(thread.clone(), p()).is_err());
    assert!(get_length(thread.clone(), Parameters::new(vec![obj.clone()])).is_err());
    assert!(get_long(thread.clone(), p()).is_err());
    assert!(get_short(thread, p()).is_err());
    Ok(())
}

#[tokio::test]
async fn test_set_non_array_object_errors() -> Result<()> {
    let (_vm, thread) = crate::test::thread().await?;
    let obj = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    let pi = || Parameters::new(vec![obj.clone(), Value::Int(0), Value::Int(1)]);
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![obj.clone(), Value::Int(0), Value::Object(None)])
        )
        .is_err()
    );
    assert!(set_boolean(thread.clone(), pi()).is_err());
    assert!(set_byte(thread.clone(), pi()).is_err());
    assert!(set_char(thread.clone(), pi()).is_err());
    assert!(
        set_double(
            thread.clone(),
            Parameters::new(vec![obj.clone(), Value::Int(0), Value::Double(1.0)])
        )
        .is_err()
    );
    assert!(
        set_float(
            thread.clone(),
            Parameters::new(vec![obj.clone(), Value::Int(0), Value::Float(1.0)])
        )
        .is_err()
    );
    assert!(set_int(thread.clone(), pi()).is_err());
    assert!(
        set_long(
            thread.clone(),
            Parameters::new(vec![obj.clone(), Value::Int(0), Value::Long(1)])
        )
        .is_err()
    );
    assert!(set_short(thread, pi()).is_err());
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_set_boxed_wrappers_subword_and_object_array() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let b_bool = thread
        .try_invoke(
            "java.lang.Boolean",
            "valueOf(Z)Ljava/lang/Boolean;",
            &[Value::Int(1)],
        )
        .await?;
    let b_byte = thread
        .try_invoke(
            "java.lang.Byte",
            "valueOf(B)Ljava/lang/Byte;",
            &[Value::Int(5)],
        )
        .await?;
    let b_char = thread
        .try_invoke(
            "java.lang.Character",
            "valueOf(C)Ljava/lang/Character;",
            &[Value::Int(65)],
        )
        .await?;
    let b_short = thread
        .try_invoke(
            "java.lang.Short",
            "valueOf(S)Ljava/lang/Short;",
            &[Value::Int(11)],
        )
        .await?;
    let non_wrapper = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;

    let bool_arr = Value::new_object(gc, Reference::from(vec![false]));
    set(
        thread.clone(),
        Parameters::new(vec![bool_arr.clone(), Value::Int(0), b_bool.clone()]),
    )?;
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![bool_arr.clone(), Value::Int(0), b_byte.clone()])
        )
        .is_err()
    );
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![bool_arr.clone(), Value::Int(0), non_wrapper])
        )
        .is_err()
    );
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![bool_arr, Value::Int(0), Value::Object(None)])
        )
        .is_err()
    );

    let byte_arr = Value::new_object(gc, Reference::from(vec![0i8]));
    set(
        thread.clone(),
        Parameters::new(vec![byte_arr.clone(), Value::Int(0), b_byte.clone()]),
    )?;
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![byte_arr, Value::Int(0), b_bool])
        )
        .is_err()
    );

    let char_arr = Value::new_object(gc, Reference::from(vec!['a']));
    set(
        thread.clone(),
        Parameters::new(vec![char_arr.clone(), Value::Int(0), b_char.clone()]),
    )?;
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![char_arr, Value::Int(0), b_byte.clone()])
        )
        .is_err()
    );

    let short_arr = Value::new_object(gc, Reference::from(vec![0i16]));
    set(
        thread.clone(),
        Parameters::new(vec![short_arr.clone(), Value::Int(0), b_byte]),
    )?;
    set(
        thread.clone(),
        Parameters::new(vec![short_arr.clone(), Value::Int(0), b_short]),
    )?;
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![short_arr, Value::Int(0), b_char])
        )
        .is_err()
    );

    let obj_class = thread.class("[Ljava/lang/Object;").await?;
    let elem = thread
        .object("java/lang/Object", "", &[] as &[Value])
        .await?;
    let obj_arr = Value::new_object(
        gc,
        Reference::try_from((obj_class, vec![Value::Object(None)]))?,
    );
    set(
        thread.clone(),
        Parameters::new(vec![obj_arr.clone(), Value::Int(0), elem.clone()]),
    )?;
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![obj_arr.clone(), Value::Int(0), Value::Int(1)])
        )
        .is_err()
    );
    assert!(set(thread, Parameters::new(vec![obj_arr, Value::Int(5), elem])).is_err());
    Ok(())
}

#[tokio::test]
#[expect(clippy::too_many_lines)]
async fn test_set_boxed_wrappers_wide_numeric_arrays() -> Result<()> {
    let (vm, thread) = crate::test::thread().await?;
    let gc = vm.garbage_collector();
    let b_bool = thread
        .try_invoke(
            "java.lang.Boolean",
            "valueOf(Z)Ljava/lang/Boolean;",
            &[Value::Int(1)],
        )
        .await?;
    let b_byte = thread
        .try_invoke(
            "java.lang.Byte",
            "valueOf(B)Ljava/lang/Byte;",
            &[Value::Int(5)],
        )
        .await?;
    let b_char = thread
        .try_invoke(
            "java.lang.Character",
            "valueOf(C)Ljava/lang/Character;",
            &[Value::Int(65)],
        )
        .await?;
    let b_short = thread
        .try_invoke(
            "java.lang.Short",
            "valueOf(S)Ljava/lang/Short;",
            &[Value::Int(11)],
        )
        .await?;
    let b_int = thread
        .try_invoke(
            "java.lang.Integer",
            "valueOf(I)Ljava/lang/Integer;",
            &[Value::Int(22)],
        )
        .await?;
    let b_long = thread
        .try_invoke(
            "java.lang.Long",
            "valueOf(J)Ljava/lang/Long;",
            &[Value::Long(33)],
        )
        .await?;
    let b_float = thread
        .try_invoke(
            "java.lang.Float",
            "valueOf(F)Ljava/lang/Float;",
            &[Value::Float(1.5)],
        )
        .await?;
    let b_double = thread
        .try_invoke(
            "java.lang.Double",
            "valueOf(D)Ljava/lang/Double;",
            &[Value::Double(2.5)],
        )
        .await?;

    let int_arr = Value::new_object(gc, Reference::from(vec![0i32]));
    for val in [&b_byte, &b_char, &b_short, &b_int] {
        set(
            thread.clone(),
            Parameters::new(vec![int_arr.clone(), Value::Int(0), val.clone()]),
        )?;
    }
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![int_arr, Value::Int(0), b_long.clone()])
        )
        .is_err()
    );

    let long_arr = Value::new_object(gc, Reference::from(vec![0i64]));
    for val in [&b_byte, &b_char, &b_short, &b_int, &b_long] {
        set(
            thread.clone(),
            Parameters::new(vec![long_arr.clone(), Value::Int(0), val.clone()]),
        )?;
    }
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![long_arr, Value::Int(0), b_float.clone()])
        )
        .is_err()
    );

    let float_arr = Value::new_object(gc, Reference::from(vec![0f32]));
    for val in [&b_byte, &b_char, &b_short, &b_int, &b_long, &b_float] {
        set(
            thread.clone(),
            Parameters::new(vec![float_arr.clone(), Value::Int(0), val.clone()]),
        )?;
    }
    assert!(
        set(
            thread.clone(),
            Parameters::new(vec![float_arr, Value::Int(0), b_double.clone()])
        )
        .is_err()
    );

    let double_arr = Value::new_object(gc, Reference::from(vec![0.0f64]));
    for val in [
        &b_byte, &b_char, &b_short, &b_int, &b_long, &b_float, &b_double,
    ] {
        set(
            thread.clone(),
            Parameters::new(vec![double_arr.clone(), Value::Int(0), val.clone()]),
        )?;
    }
    assert!(
        set(
            thread,
            Parameters::new(vec![double_arr, Value::Int(0), b_bool])
        )
        .is_err()
    );
    Ok(())
}
