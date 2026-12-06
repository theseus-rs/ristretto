#[cfg(not(target_os = "linux"))]
pub(crate) mod calendar;
#[cfg(not(target_os = "linux"))]
pub(crate) mod locale;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "linux"))]
pub(crate) mod number;
#[cfg(all(test, not(target_os = "linux"), not(target_family = "wasm")))]
mod tests;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(not(target_os = "linux"))]
pub use calendar::*;
#[cfg(not(target_os = "linux"))]
pub use locale::*;
#[cfg(not(target_os = "linux"))]
pub use number::*;

#[cfg(not(target_os = "linux"))]
use ristretto_classloader::{Reference, Value};
#[cfg(not(target_os = "linux"))]
use ristretto_types::{JavaObject, Result, Thread, VM};
#[cfg(not(target_os = "linux"))]
use std::sync::Arc;

/// Java number format selector passed to `getNumberPatternNative`.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NumberFormatKind {
    /// Decimal number pattern.
    Decimal,
    /// Currency pattern.
    Currency,
    /// Percent pattern.
    Percent,
    /// Integer-only decimal pattern.
    Integer,
}

#[cfg(not(target_os = "linux"))]
impl NumberFormatKind {
    /// Converts the Java `NumberFormat` selector value into a typed style.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Decimal),
            1 => Some(Self::Currency),
            2 => Some(Self::Percent),
            3 => Some(Self::Integer),
            _ => None,
        }
    }

    /// Returns the Java `NumberFormat` selector value.
    #[must_use]
    const fn as_i32(self) -> i32 {
        match self {
            Self::Decimal => 0,
            Self::Currency => 1,
            Self::Percent => 2,
            Self::Integer => 3,
        }
    }

    /// Returns the Windows number-format fix table index.
    #[cfg(target_os = "windows")]
    #[must_use]
    const fn windows_fix_index(self) -> usize {
        match self {
            Self::Decimal | Self::Integer => 0,
            Self::Currency => 1,
            Self::Percent => 2,
        }
    }
}

/// Java `Calendar` field selector used for localized display-name arrays.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CalendarDisplayField {
    /// Era display names.
    Era,
    /// Month display names.
    #[cfg(target_os = "windows")]
    Month,
    /// Day-of-week display names.
    DayOfWeek,
    /// AM/PM display names.
    AmPm,
}

#[cfg(not(target_os = "linux"))]
impl CalendarDisplayField {
    /// Converts the Java `Calendar` field value into a display-name field.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Era),
            #[cfg(target_os = "windows")]
            2 => Some(Self::Month),
            7 => Some(Self::DayOfWeek),
            9 => Some(Self::AmPm),
            _ => None,
        }
    }

    /// Returns the Java `Calendar` field value.
    #[must_use]
    const fn as_i32(self) -> i32 {
        match self {
            Self::Era => 0,
            #[cfg(target_os = "windows")]
            Self::Month => 2,
            Self::DayOfWeek => 7,
            Self::AmPm => 9,
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn default_date_pattern(style: i32) -> Option<&'static str> {
    match style {
        0 => Some("EEEE, MMMM d, yyyy"),
        1 => Some("MMMM d, yyyy"),
        2 => Some("MMM d, yyyy"),
        3 => Some("M/d/yy"),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
fn default_time_pattern(style: i32) -> Option<&'static str> {
    match style {
        0 => Some("h:mm:ss a zzzz"),
        1 => Some("h:mm:ss a z"),
        2 => Some("h:mm:ss a"),
        3 => Some("h:mm a"),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
fn default_date_time_pattern(date_style: i32, time_style: i32) -> String {
    match (
        default_date_pattern(date_style),
        default_time_pattern(time_style),
    ) {
        (Some(date), Some(time)) => [date, " ", time].concat(),
        (Some(date), None) => date.to_string(),
        (None, Some(time)) => time.to_string(),
        (None, None) => String::new(),
    }
}

#[cfg(not(target_os = "linux"))]
fn default_number_pattern(style: i32) -> &'static str {
    match NumberFormatKind::from_i32(style) {
        Some(NumberFormatKind::Currency) => "\u{00a4}#,##0.00",
        Some(NumberFormatKind::Percent) => "#,##0%",
        Some(NumberFormatKind::Integer) => "#,##0",
        _ => "#,##0.###",
    }
}

#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
struct StringArrayData {
    len: usize,
    replacements: Vec<(usize, String)>,
}

#[cfg(not(target_os = "linux"))]
fn java_string(value: &Value) -> Option<String> {
    value.as_string().ok()
}

#[cfg(not(target_os = "linux"))]
async fn java_string_value<T: Thread + 'static>(thread: &Arc<T>, value: &str) -> Result<Value> {
    value.to_object(thread).await
}

#[cfg(not(target_os = "linux"))]
async fn new_string_array<T: Thread + 'static>(thread: &Arc<T>, len: usize) -> Result<Value> {
    let class = thread.class("[Ljava/lang/String;").await?;
    let vm = thread.vm()?;
    let elements = vec![Value::Object(None); len];
    let reference = Reference::try_from((class, elements))?;
    Ok(Value::try_new_object_async(vm.garbage_collector(), reference).await?)
}

#[cfg(not(target_os = "linux"))]
async fn new_string_array_from_data<T: Thread + 'static>(
    thread: &Arc<T>,
    data: StringArrayData,
) -> Result<Value> {
    let array = new_string_array(thread, data.len).await?;
    set_string_array_replacements(thread, array, data.replacements).await
}

#[cfg(not(target_os = "linux"))]
async fn set_string_array_replacements<T: Thread + 'static>(
    thread: &Arc<T>,
    array: Value,
    replacements: Vec<(usize, String)>,
) -> Result<Value> {
    let mut values = Vec::with_capacity(replacements.len());
    for (index, string) in replacements {
        values.push((index, java_string_value(thread, &string).await?));
    }

    {
        let (_class, mut elements) = array.as_class_vec_mut()?;
        for (index, value) in values {
            if let Some(element) = elements.get_mut(index) {
                *element = value;
            }
        }
    }

    Ok(array)
}

#[cfg(not(target_os = "linux"))]
async fn update_or_create_string_array<T: Thread + 'static>(
    thread: &Arc<T>,
    array: Value,
    data: StringArrayData,
) -> Result<Value> {
    let array = if matches!(array, Value::Object(None)) {
        new_string_array(thread, data.len).await?
    } else {
        array
    };
    set_string_array_replacements(thread, array, data.replacements).await
}
