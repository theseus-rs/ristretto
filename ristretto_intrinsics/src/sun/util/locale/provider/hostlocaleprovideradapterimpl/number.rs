#[cfg(any(target_os = "macos", target_os = "windows"))]
use super::java_string;
#[cfg(target_os = "macos")]
use super::macos;
#[cfg(target_os = "windows")]
use super::windows;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getCurrencySymbol(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_currency_symbol<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_symbol = parameters.pop()?;
    let tag = parameters.pop()?;
    let symbol = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::currency_symbol()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_string(&tag, windows::LOCALE_SCURRENCY))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<String>::None
        }
    };
    match symbol {
        Some(symbol) => Ok(Some(symbol.to_object(&thread).await?)),
        None => Ok(Some(default_symbol)),
    }
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getDecimalSeparator(Ljava/lang/String;C)C",
    Any
)]
pub fn get_decimal_separator<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::decimal_separator()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_SDECIMAL))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getExponentSeparator(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_exponent_separator<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_separator = parameters.pop()?;
    let tag = parameters.pop()?;
    let _tag = java_string(&tag);
    match macos::exponent_separator() {
        Some(separator) => Ok(Some(separator.to_object(&thread).await?)),
        None => Ok(Some(default_separator)),
    }
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getGroupingSeparator(Ljava/lang/String;C)C",
    Any
)]
pub fn get_grouping_separator<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::grouping_separator()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_STHOUSAND))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getInfinity(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_infinity<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_string = parameters.pop()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::infinity()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_string(&tag, windows::LOCALE_SPOSINFINITY))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<String>::None
        }
    };
    match value {
        Some(value) => Ok(Some(value.to_object(&thread).await?)),
        None => Ok(Some(default_string)),
    }
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getInternationalCurrencySymbol(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_international_currency_symbol<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_symbol = parameters.pop()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::international_currency_symbol()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_string(&tag, windows::LOCALE_SINTLSYMBOL))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<String>::None
        }
    };
    match value {
        Some(value) => Ok(Some(value.to_object(&thread).await?)),
        None => Ok(Some(default_symbol)),
    }
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getMinusSign(Ljava/lang/String;C)C",
    Any
)]
pub fn get_minus_sign<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::minus_sign()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_SNEGATIVESIGN))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getMonetaryDecimalSeparator(Ljava/lang/String;C)C",
    Any
)]
pub fn get_monetary_decimal_separator<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::monetary_decimal_separator()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_SMONDECIMALSEP))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getNaN(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_nan<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_string = parameters.pop()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::nan()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_string(&tag, windows::LOCALE_SNAN))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<String>::None
        }
    };
    match value {
        Some(value) => Ok(Some(value.to_object(&thread).await?)),
        None => Ok(Some(default_string)),
    }
}

#[cfg(target_os = "macos")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getNumberPatternNative(ILjava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_number_pattern_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let style = parameters.pop_int()?;
    let _tag = java_string(&tag);
    match macos::number_pattern(style) {
        Some(pattern) => Ok(Some(pattern.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getPerMill(Ljava/lang/String;C)C",
    Any
)]
pub fn get_per_mill<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::per_mill()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_SPERMILLE))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getPercent(Ljava/lang/String;C)C",
    Any
)]
pub fn get_percent<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::percent()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_SPERCENT))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getZeroDigit(Ljava/lang/String;C)C",
    Any
)]
pub fn get_zero_digit<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let default_char = parameters.pop_int()?;
    let tag = parameters.pop()?;
    let value = {
        #[cfg(target_os = "macos")]
        {
            let _tag = java_string(&tag);
            macos::zero_digit()
        }
        #[cfg(target_os = "windows")]
        {
            java_string(&tag)
                .and_then(|tag| windows::locale_info_char(&tag, windows::LOCALE_SNATIVEDIGITS))
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            let _ = &tag;
            Option::<i32>::None
        }
    }
    .unwrap_or(default_char);
    Ok(Some(Value::Int(value)))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.getNumberPattern(ILjava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_number_pattern<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let number_style = parameters.pop_int()?;
    let Some(tag) = java_string(&tag) else {
        return Ok(Some(Value::Object(None)));
    };
    let pattern = windows::number_pattern(&tag, number_style);
    Ok(Some(pattern.to_object(&thread).await?))
}

#[cfg(target_os = "windows")]
#[intrinsic_method(
    "sun/util/locale/provider/HostLocaleProviderAdapterImpl.isNativeDigit(Ljava/lang/String;)Z",
    Any
)]
pub fn is_native_digit<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let tag = parameters.pop()?;
    let value = java_string(&tag).is_some_and(|tag| windows::is_native_digit(&tag));
    Ok(Some(Value::from(value)))
}
