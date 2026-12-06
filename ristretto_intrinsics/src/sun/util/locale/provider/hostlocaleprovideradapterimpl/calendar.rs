#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use super::StringArrayData;
#[cfg(target_os = "macos")]
use super::macos;
use super::update_or_create_string_array;
#[cfg(target_os = "windows")]
use super::windows;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use super::{java_string, new_string_array_from_data};
#[cfg(target_os = "windows")]
use ristretto_classfile::JAVA_11;
#[cfg(target_os = "macos")]
use ristretto_classfile::JAVA_17;
use ristretto_classfile::VersionSpecification::Any;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_classfile::VersionSpecification::GreaterThanOrEqual;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use ristretto_types::JavaObject;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getAmPmStrings(Ljava/lang/String;[Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn get_am_pm_strings<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_array = parameters.pop()?;
    let tag = parameters.pop()?;
    #[cfg(target_os = "macos")]
    let data = {
        let _tag = java_string(&tag);
        macos::am_pm_strings(0)
    };
    #[cfg(target_os = "windows")]
    let data = java_string(&tag).and_then(|tag| windows::am_pm_strings(&tag));
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let data: Option<StringArrayData> = {
        let _ = &tag;
        None
    };
    let result = match data {
        Some(data) => update_or_create_string_array(&thread, default_array, data).await?,
        None => default_array,
    };
    Ok(Some(result))
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCalendarDisplayStrings(Ljava/lang/String;II)[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_17)
)]
pub async fn get_calendar_display_strings<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let style = parameters.pop_int()?;
    let field = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let _tag = java_string(&tag);
    let data = macos::calendar_display_strings(field, style);
    match data {
        Some(data) => Ok(Some(new_string_array_from_data(&thread, data).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCalendarID(Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_calendar_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let _tag = java_string(&tag);
    match macos::calendar_id() {
        Some(calendar_id) => Ok(Some(calendar_id.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCalendarInt(Ljava/lang/String;I)I",
    Any
)]
pub fn get_calendar_int<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let r#type = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let _tag = java_string(&tag);
    let value = macos::calendar_int(r#type);
    Ok(Some(Value::Int(value)))
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getDateTimePatternNative(IILjava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_date_time_pattern_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let time_style = parameters.pop_int()?;
    let date_style = parameters.pop_int()?;
    let _tag = java_string(&tag);
    match macos::date_time_pattern(date_style, time_style) {
        Some(pattern) => Ok(Some(pattern.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getEras(Ljava/lang/String;[Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn get_eras<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_array = parameters.pop()?;
    let tag = parameters.pop()?;
    let data = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::eras(0)
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag).and_then(|tag| windows::eras(&tag, -1, 0))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<StringArrayData>::None
        }
    };
    let result = match data {
        Some(data) => update_or_create_string_array(&thread, default_array, data).await?,
        None => default_array,
    };
    Ok(Some(result))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getMonths(Ljava/lang/String;[Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn get_months<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_array = parameters.pop()?;
    let tag = parameters.pop()?;
    let data = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::months()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag).and_then(|tag| windows::months(&tag))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<StringArrayData>::None
        }
    };
    let result = match data {
        Some(data) => update_or_create_string_array(&thread, default_array, data).await?,
        None => default_array,
    };
    Ok(Some(result))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getShortMonths(Ljava/lang/String;[Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn get_short_months<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_array = parameters.pop()?;
    let tag = parameters.pop()?;
    let data = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::short_months()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag).and_then(|tag| windows::short_months(&tag))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<StringArrayData>::None
        }
    };
    let result = match data {
        Some(data) => update_or_create_string_array(&thread, default_array, data).await?,
        None => default_array,
    };
    Ok(Some(result))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getShortWeekdays(Ljava/lang/String;[Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn get_short_weekdays<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_array = parameters.pop()?;
    let tag = parameters.pop()?;
    let data = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::short_weekdays()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag).and_then(|tag| windows::short_weekdays(&tag))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<StringArrayData>::None
        }
    };
    let result = match data {
        Some(data) => update_or_create_string_array(&thread, default_array, data).await?,
        None => default_array,
    };
    Ok(Some(result))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getWeekdays(Ljava/lang/String;[Ljava/lang/String;)[Ljava/lang/String;",
    Any
)]
pub async fn get_weekdays<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_array = parameters.pop()?;
    let tag = parameters.pop()?;
    let data = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::weekdays()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag).and_then(|tag| windows::weekdays(&tag))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<StringArrayData>::None
        }
    };
    let result = match data {
        Some(data) => update_or_create_string_array(&thread, default_array, data).await?,
        None => default_array,
    };
    Ok(Some(result))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCalendarDataValue(Ljava/lang/String;I)I",
    Any
)]
pub fn get_calendar_data_value<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let r#type = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = java_string(&tag).map_or(-1, |tag| windows::calendar_data_value(&tag, r#type));
    Ok(Some(Value::Int(value)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCalendarDisplayStrings(Ljava/lang/String;III)[Ljava/lang/String;",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn get_calendar_display_strings_windows<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let style = parameters.pop_int()?;
    let field = parameters.pop_int()?;
    let calid = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let data = java_string(&tag)
        .and_then(|tag| windows::calendar_display_strings(&tag, calid, field, style));
    match data {
        Some(data) => Ok(Some(new_string_array_from_data(&thread, data).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCalendarID(Ljava/lang/String;)I",
    Any
)]
pub fn get_calendar_id_windows<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let value = java_string(&tag).map_or(0, |tag| windows::calendar_id(&tag));
    Ok(Some(Value::Int(value)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getDateTimePattern(IILjava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_date_time_pattern<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let time_style = parameters.pop_int()?;
    let date_style = parameters.pop_int()?;
    let pattern =
        java_string(&tag).and_then(|tag| windows::date_time_pattern(&tag, date_style, time_style));
    match pattern {
        Some(pattern) => Ok(Some(pattern.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}
