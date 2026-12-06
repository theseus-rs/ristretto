#[cfg(target_os = "macos")]
use super::macos::{MacCalendarDataKind, MacDisplayNameKind, MacTimeZoneNameKind};
#[cfg(target_os = "windows")]
use super::windows::{WindowsCalendarDataKind, WindowsCalendarStyleFlag, WindowsDisplayNameKind};
use super::*;
use ristretto_types::Parameters;

#[cfg(target_os = "macos")]
const DISPLAY_LANGUAGE_TYPE: MacDisplayNameKind = MacDisplayNameKind::Language;
#[cfg(target_os = "windows")]
const DISPLAY_LANGUAGE_TYPE: WindowsDisplayNameKind = WindowsDisplayNameKind::Language;

async fn tag<T: Thread + 'static>(thread: &Arc<T>) -> Value {
    "en-US".to_object(thread).await.expect("tag")
}

async fn string_array<T: Thread + 'static>(thread: &Arc<T>, values: &[&str]) -> Value {
    let replacements = values
        .iter()
        .enumerate()
        .map(|(index, value)| (index, (*value).to_string()))
        .collect();
    new_string_array_from_data(
        thread,
        StringArrayData {
            len: values.len(),
            replacements,
        },
    )
    .await
    .expect("string array")
}

fn value(result: Result<Option<Value>>) -> Value {
    result.expect("result").expect("value")
}

fn default_object_parameters(tag: Value, default: Value) -> Parameters {
    Parameters::new(vec![tag, default])
}

fn default_char_parameters(tag: Value, default: char) -> Parameters {
    Parameters::new(vec![tag, Value::from(default)])
}

fn display_parameters(tag: Value, r#type: i32, value: Value) -> Parameters {
    Parameters::new(vec![tag, Value::Int(r#type), value])
}

fn assert_string_array(value: &Value, min_len: usize, min_strings: usize) {
    let (_class, elements) = value.as_class_vec_ref().expect("array");
    assert!(elements.len() >= min_len);
    let string_count = elements
        .iter()
        .filter(|value| matches!(value, Value::Object(Some(_))))
        .count();
    assert!(string_count >= min_strings);
}

fn assert_non_empty_string(value: &Value) {
    assert_ne!(value.as_string().expect("string"), "");
}

#[test]
fn test_default_date_time_pattern() {
    assert_eq!("M/d/yy", default_date_time_pattern(3, -1));
    assert_eq!("h:mm a", default_date_time_pattern(-1, 3));
    assert_eq!("MMM d, yyyy h:mm:ss a", default_date_time_pattern(2, 2));
    assert_eq!("", default_date_time_pattern(-1, -1));
}

#[test]
fn test_default_number_pattern() {
    assert_eq!("#,##0.###", default_number_pattern(0));
    assert_eq!(
        "\u{00a4}#,##0.00",
        default_number_pattern(NumberFormatKind::Currency.as_i32())
    );
    assert_eq!(
        "#,##0%",
        default_number_pattern(NumberFormatKind::Percent.as_i32())
    );
    assert_eq!(
        "#,##0",
        default_number_pattern(NumberFormatKind::Integer.as_i32())
    );
}

#[tokio::test]
async fn test_get_am_pm_strings() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_am_pm_strings(
            thread.clone(),
            default_object_parameters(tag(&thread).await, Value::Object(None)),
        )
        .await,
    );
    assert_string_array(&result, 2, 2);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_calendar_display_strings() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_calendar_display_strings(
            thread.clone(),
            Parameters::new(vec![
                tag(&thread).await,
                Value::Int(CalendarDisplayField::DayOfWeek.as_i32()),
                Value::Int(0),
            ]),
        )
        .await,
    );
    assert_string_array(&result, 7, 7);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_calendar_id() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result =
        value(get_calendar_id(thread.clone(), Parameters::new(vec![tag(&thread).await])).await);
    assert_non_empty_string(&result);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_calendar_int() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_calendar_int(
        thread.clone(),
        Parameters::new(vec![
            tag(&thread).await,
            Value::Int(MacCalendarDataKind::FirstDayOfWeek.as_i32()),
        ]),
    ));
    assert!(result.as_i32().expect("int") > 0);
}

#[tokio::test]
async fn test_get_currency_symbol() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = "USD".to_object(&thread).await.expect("string");
    let result = value(
        get_currency_symbol(
            thread.clone(),
            default_object_parameters(tag(&thread).await, default),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_date_time_pattern_native() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_date_time_pattern_native(
            thread.clone(),
            Parameters::new(vec![Value::Int(3), Value::Int(-1), tag(&thread).await]),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_decimal_separator() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_decimal_separator(
        thread.clone(),
        default_char_parameters(tag(&thread).await, '.'),
    ));
    assert_eq!(Value::from('.'), result);
}

#[tokio::test]
async fn test_get_default_locale() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_default_locale(thread, Parameters::new(vec![Value::Int(0)])).await);
    assert_ne!(result.as_string().expect("string"), "");
}

#[tokio::test]
async fn test_get_display_string() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let value_string = "en".to_object(&thread).await.expect("string");
    let result = value(
        get_display_string(
            thread.clone(),
            display_parameters(
                tag(&thread).await,
                DISPLAY_LANGUAGE_TYPE.as_i32(),
                value_string,
            ),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_eras() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = string_array(&thread, &["BC", "AD"]).await;
    let result = value(
        get_eras(
            thread.clone(),
            default_object_parameters(tag(&thread).await, default),
        )
        .await,
    );
    assert_string_array(&result, 2, 2);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_exponent_separator() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = "E".to_object(&thread).await.expect("string");
    let result = value(
        get_exponent_separator(
            thread.clone(),
            default_object_parameters(tag(&thread).await, default),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_grouping_separator() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_grouping_separator(
        thread.clone(),
        default_char_parameters(tag(&thread).await, ','),
    ));
    assert_eq!(Value::from(','), result);
}

#[tokio::test]
async fn test_get_infinity() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = "Infinity".to_object(&thread).await.expect("string");
    let result = value(
        get_infinity(
            thread.clone(),
            default_object_parameters(tag(&thread).await, default),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_international_currency_symbol() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = "USD".to_object(&thread).await.expect("string");
    let result = value(
        get_international_currency_symbol(
            thread.clone(),
            default_object_parameters(tag(&thread).await, default),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_minus_sign() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_minus_sign(
        thread.clone(),
        default_char_parameters(tag(&thread).await, '-'),
    ));
    assert_eq!(Value::from('-'), result);
}

#[tokio::test]
async fn test_get_monetary_decimal_separator() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_monetary_decimal_separator(
        thread.clone(),
        default_char_parameters(tag(&thread).await, '.'),
    ));
    assert_eq!(Value::from('.'), result);
}

#[tokio::test]
async fn test_get_months() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_months(
            thread.clone(),
            default_object_parameters(tag(&thread).await, Value::Object(None)),
        )
        .await,
    );
    assert_string_array(&result, 12, 12);
}

#[tokio::test]
async fn test_get_nan() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = "NaN".to_object(&thread).await.expect("string");
    let result = value(
        get_nan(
            thread.clone(),
            default_object_parameters(tag(&thread).await, default),
        )
        .await,
    );
    assert_eq!("NaN", result.as_string().expect("string"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_number_pattern_native() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_number_pattern_native(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(NumberFormatKind::Currency.as_i32()),
                tag(&thread).await,
            ]),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_per_mill() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_per_mill(
        thread.clone(),
        default_char_parameters(tag(&thread).await, '\u{2030}'),
    ));
    assert!(matches!(result, Value::Int(_)));
}

#[tokio::test]
async fn test_get_percent() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_percent(
        thread.clone(),
        default_char_parameters(tag(&thread).await, '%'),
    ));
    assert_eq!(Value::from('%'), result);
}

#[tokio::test]
async fn test_get_short_months() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_short_months(
            thread.clone(),
            default_object_parameters(tag(&thread).await, Value::Object(None)),
        )
        .await,
    );
    assert_string_array(&result, 12, 12);
}

#[tokio::test]
async fn test_get_short_weekdays() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_short_weekdays(
            thread.clone(),
            default_object_parameters(tag(&thread).await, Value::Object(None)),
        )
        .await,
    );
    assert_string_array(&result, 7, 7);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn test_get_time_zone_display_string() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let default = "America/Denver".to_object(&thread).await.expect("string");
    let result = value(
        get_time_zone_display_string(
            thread.clone(),
            display_parameters(
                tag(&thread).await,
                MacTimeZoneNameKind::ShortStandard.as_i32(),
                default,
            ),
        )
        .await,
    );
    assert_non_empty_string(&result);
}

#[tokio::test]
async fn test_get_weekdays() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(
        get_weekdays(
            thread.clone(),
            default_object_parameters(tag(&thread).await, Value::Object(None)),
        )
        .await,
    );
    assert_string_array(&result, 7, 7);
}

#[tokio::test]
async fn test_get_zero_digit() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = value(get_zero_digit(
        thread.clone(),
        default_char_parameters(tag(&thread).await, '0'),
    ));
    assert_eq!(Value::from('0'), result);
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_get_calendar_data_value() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_calendar_data_value(
        thread.clone(),
        Parameters::new(vec![
            tag(&thread).await,
            Value::Int(WindowsCalendarDataKind::FirstDayOfWeek.as_i32()),
        ]),
    );
    assert!(matches!(value(result), Value::Int(_)));
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_get_calendar_display_strings_windows() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_calendar_display_strings_windows(
        thread.clone(),
        Parameters::new(vec![
            tag(&thread).await,
            Value::Int(0),
            Value::Int(CalendarDisplayField::DayOfWeek.as_i32()),
            Value::Int(WindowsCalendarStyleFlag::Short.mask()),
        ]),
    )
    .await;
    assert_string_array(&value(result), 7, 7);
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_get_calendar_id_windows() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_calendar_id_windows(thread.clone(), Parameters::new(vec![tag(&thread).await]));
    assert!(matches!(value(result), Value::Int(_)));
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_get_date_time_pattern() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_date_time_pattern(
        thread.clone(),
        Parameters::new(vec![Value::Int(0), Value::Int(0), tag(&thread).await]),
    )
    .await;
    assert_non_empty_string(&value(result));
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_get_number_pattern() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = get_number_pattern(
        thread.clone(),
        Parameters::new(vec![Value::Int(0), tag(&thread).await]),
    )
    .await;
    assert_non_empty_string(&value(result));
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_initialize() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = initialize(thread, Parameters::default());
    assert_eq!(Value::from(true), value(result));
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn test_is_native_digit() {
    let (_vm, thread) = crate::test::thread().await.expect("thread");
    let result = is_native_digit(thread.clone(), Parameters::new(vec![tag(&thread).await]));
    assert!(matches!(value(result), Value::Int(_)));
}
