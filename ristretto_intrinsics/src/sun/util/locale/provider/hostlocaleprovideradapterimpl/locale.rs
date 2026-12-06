use super::java_string;
#[cfg(target_os = "macos")]
use super::macos;
#[cfg(target_os = "windows")]
use super::windows;
#[cfg(not(target_os = "windows"))]
use crate::locale::detect_default_locale;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getDefaultLocale(I)Ljava/lang/String;",
    Any
)]
pub async fn get_default_locale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    #[cfg(target_os = "windows")]
    let cat = parameters.pop_int()?;
    #[cfg(not(target_os = "windows"))]
    let _ = parameters.pop_int()?;
    let locale = {
        #[cfg(target_os = "windows")]
        {
            windows::default_locale(cat)
        }
        #[cfg(not(target_os = "windows"))]
        {
            let (language, country) = detect_default_locale();
            match country {
                Some(country) if !country.is_empty() => [&language, "_", &country].concat(),
                _ => language,
            }
        }
    };
    Ok(Some(locale.to_object(&thread).await?))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getDisplayString(Ljava/lang/String;ILjava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_display_string<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let r#type = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let Some(tag) = java_string(&tag) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(value) = java_string(&value) else {
        return Ok(Some(Value::Object(None)));
    };
    let display = {
        #[cfg(target_os = "macos")]
        {
            macos::display_string(&tag, r#type, &value)
        }
        #[cfg(target_os = "windows")]
        {
            windows::display_string(&tag, r#type, &value)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = (&tag, r#type, &value);
            Option::<String>::None
        }
    };
    match display {
        Some(display) => Ok(Some(display.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getTimeZoneDisplayString(Ljava/lang/String;ILjava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_time_zone_display_string<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let r#type = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let Some(tag) = java_string(&tag) else {
        return Ok(Some(Value::Object(None)));
    };
    let Some(value) = java_string(&value) else {
        return Ok(Some(Value::Object(None)));
    };
    match macos::time_zone_display_string(&tag, r#type, &value) {
        Some(display) => Ok(Some(display.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.initialize()Z",
    Any
)]
pub fn initialize<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::from(true)))
}
