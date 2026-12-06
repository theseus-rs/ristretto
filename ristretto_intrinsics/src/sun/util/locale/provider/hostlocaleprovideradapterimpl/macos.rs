#![expect(unsafe_code)]

use super::{CalendarDisplayField, NumberFormatKind, StringArrayData};
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation_sys::base::{
    Boolean, CFIndex, CFRange, CFRelease, CFTypeRef, kCFAllocatorDefault,
};
use core_foundation_sys::calendar::{
    CFCalendarCopyCurrent, CFCalendarGetFirstWeekday, CFCalendarGetMinimumDaysInFirstWeek,
};
use core_foundation_sys::date_formatter::{
    CFDateFormatterCopyProperty, CFDateFormatterCreate, CFDateFormatterGetFormat,
    CFDateFormatterKey, CFDateFormatterStyle, kCFDateFormatterAMSymbol, kCFDateFormatterEraSymbols,
    kCFDateFormatterFullStyle, kCFDateFormatterLongStyle, kCFDateFormatterMediumStyle,
    kCFDateFormatterMonthSymbols, kCFDateFormatterNoStyle, kCFDateFormatterPMSymbol,
    kCFDateFormatterShortMonthSymbols, kCFDateFormatterShortStyle,
    kCFDateFormatterShortWeekdaySymbols, kCFDateFormatterWeekdaySymbols,
};
use core_foundation_sys::locale::{
    CFLocaleCopyCurrent, CFLocaleCopyDisplayNameForPropertyValue, CFLocaleCreate, CFLocaleGetValue,
    kCFJapaneseCalendar, kCFLocaleCalendarIdentifier, kCFLocaleCountryCode, kCFLocaleCurrencyCode,
    kCFLocaleCurrencySymbol, kCFLocaleLanguageCode, kCFLocaleScriptCode, kCFLocaleVariantCode,
};
use core_foundation_sys::number::kCFNumberIntType;
use core_foundation_sys::number_formatter::{
    CFNumberFormatterCopyProperty, CFNumberFormatterCreate, CFNumberFormatterCreateStringWithValue,
    CFNumberFormatterGetFormat, CFNumberFormatterKey, CFNumberFormatterStyle,
    kCFNumberFormatterCurrencyDecimalSeparator, kCFNumberFormatterCurrencyStyle,
    kCFNumberFormatterCurrencySymbol, kCFNumberFormatterDecimalSeparator,
    kCFNumberFormatterDecimalStyle, kCFNumberFormatterExponentSymbol,
    kCFNumberFormatterGroupingSeparator, kCFNumberFormatterInfinitySymbol,
    kCFNumberFormatterInternationalCurrencySymbol, kCFNumberFormatterMinusSign,
    kCFNumberFormatterNaNSymbol, kCFNumberFormatterNoStyle, kCFNumberFormatterPerMillSymbol,
    kCFNumberFormatterPercentStyle, kCFNumberFormatterPercentSymbol,
};
use core_foundation_sys::string::{
    CFStringCreateWithBytes, CFStringGetBytes, CFStringGetCharacterAtIndex, CFStringGetLength,
    CFStringRef, kCFStringEncodingUTF8,
};
use core_foundation_sys::timezone::{
    CFTimeZoneCopyLocalizedName, CFTimeZoneCreateWithName, kCFTimeZoneNameStyleDaylightSaving,
    kCFTimeZoneNameStyleShortDaylightSaving, kCFTimeZoneNameStyleShortStandard,
    kCFTimeZoneNameStyleStandard,
};
use std::ffi::c_void;
use std::ptr;

const JAPANESE_MEIJI_INDEX: usize = 232;

/// macOS calendar integer selector passed to `getCalendarInt`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MacCalendarDataKind {
    /// First day of the week for the current calendar.
    FirstDayOfWeek,
    /// Minimum days required in the first week of a year.
    MinimalDaysInFirstWeek,
}

impl MacCalendarDataKind {
    /// Converts the Java calendar data selector value into a typed macOS selector.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::FirstDayOfWeek),
            1 => Some(Self::MinimalDaysInFirstWeek),
            _ => None,
        }
    }

    /// Returns the Java calendar data selector value.
    #[must_use]
    pub(super) const fn as_i32(self) -> i32 {
        match self {
            Self::FirstDayOfWeek => 0,
            Self::MinimalDaysInFirstWeek => 1,
        }
    }
}

/// macOS display-name selector passed to `getDisplayString`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MacDisplayNameKind {
    /// Localized language display name.
    Language,
    /// Localized script display name.
    Script,
    /// Localized region display name.
    Region,
    /// Localized variant display name.
    Variant,
    /// ISO currency code.
    CurrencyCode,
    /// Localized currency symbol.
    CurrencySymbol,
}

impl MacDisplayNameKind {
    /// Converts the Java display-name selector value into a typed macOS selector.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Language),
            1 => Some(Self::Script),
            2 => Some(Self::Region),
            3 => Some(Self::Variant),
            4 => Some(Self::CurrencyCode),
            5 => Some(Self::CurrencySymbol),
            _ => None,
        }
    }

    /// Returns the Java display-name selector value.
    #[must_use]
    pub(super) const fn as_i32(self) -> i32 {
        match self {
            Self::Language => 0,
            Self::Script => 1,
            Self::Region => 2,
            Self::Variant => 3,
            Self::CurrencyCode => 4,
            Self::CurrencySymbol => 5,
        }
    }
}

/// macOS localized time-zone display-name selector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum MacTimeZoneNameKind {
    /// Short standard-time name.
    ShortStandard,
    /// Short daylight-saving-time name.
    ShortDaylightSaving,
    /// Long standard-time name.
    LongStandard,
    /// Long daylight-saving-time name.
    LongDaylightSaving,
}

impl MacTimeZoneNameKind {
    /// Converts the Java time-zone display-name selector into a typed macOS selector.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::ShortStandard),
            1 => Some(Self::ShortDaylightSaving),
            2 => Some(Self::LongStandard),
            3 => Some(Self::LongDaylightSaving),
            _ => None,
        }
    }

    /// Returns the Java time-zone display-name selector value.
    #[must_use]
    pub(super) const fn as_i32(self) -> i32 {
        match self {
            Self::ShortStandard => 0,
            Self::ShortDaylightSaving => 1,
            Self::LongStandard => 2,
            Self::LongDaylightSaving => 3,
        }
    }
}

fn convert_date_formatter_style(style: i32) -> CFDateFormatterStyle {
    match style {
        0 => kCFDateFormatterFullStyle,
        1 => kCFDateFormatterLongStyle,
        2 => kCFDateFormatterMediumStyle,
        3 => kCFDateFormatterShortStyle,
        _ => kCFDateFormatterNoStyle,
    }
}

fn convert_number_formatter_style(style: i32) -> CFNumberFormatterStyle {
    match NumberFormatKind::from_i32(style) {
        Some(NumberFormatKind::Currency) => kCFNumberFormatterCurrencyStyle,
        Some(NumberFormatKind::Integer | NumberFormatKind::Decimal) => {
            kCFNumberFormatterDecimalStyle
        }
        Some(NumberFormatKind::Percent) => kCFNumberFormatterPercentStyle,
        None => kCFNumberFormatterNoStyle,
    }
}

pub(super) fn date_time_pattern(date_style: i32, time_style: i32) -> Option<String> {
    // SAFETY: Core Foundation objects returned by `CFLocaleCopyCurrent` and
    // `CFDateFormatterCreate` are null-checked before use and released before returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let formatter = CFDateFormatterCreate(
            kCFAllocatorDefault,
            locale,
            convert_date_formatter_style(date_style),
            convert_date_formatter_style(time_style),
        );
        let result = if formatter.is_null() {
            None
        } else {
            let format = CFDateFormatterGetFormat(formatter);
            let result = cfstring_to_string(format);
            release(formatter.cast::<c_void>());
            result
        };
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn calendar_id() -> Option<String> {
    // SAFETY: `locale` is null-checked before reading `kCFLocaleCalendarIdentifier` and
    // released before returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let calendar = CFLocaleGetValue(locale, kCFLocaleCalendarIdentifier).cast();
        let result = cfstring_to_string(calendar);
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn calendar_int(r#type: i32) -> i32 {
    // SAFETY: `calendar` is null-checked before querying calendar properties and released
    // before returning.
    unsafe {
        let calendar = CFCalendarCopyCurrent();
        if calendar.is_null() {
            return 0;
        }
        let calendar_identifier = calendar.cast_const().cast();
        let value = match MacCalendarDataKind::from_i32(r#type) {
            Some(MacCalendarDataKind::FirstDayOfWeek) => {
                CFCalendarGetFirstWeekday(calendar_identifier)
            }
            Some(MacCalendarDataKind::MinimalDaysInFirstWeek) => {
                CFCalendarGetMinimumDaysInFirstWeek(calendar_identifier)
            }
            None => 0,
        };
        release(calendar.cast::<c_void>());
        i32::try_from(value).unwrap_or(0)
    }
}

pub(super) fn number_pattern(style: i32) -> Option<String> {
    // SAFETY: `locale` and `formatter` are null-checked before use and released before
    // returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let formatter = CFNumberFormatterCreate(
            kCFAllocatorDefault,
            locale,
            convert_number_formatter_style(style),
        );
        let result = if formatter.is_null() {
            None
        } else {
            let format = CFNumberFormatterGetFormat(formatter);
            let result = cfstring_to_string(format);
            release(formatter.cast::<c_void>());
            result
        };
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn number_symbol_string(r#type: CFNumberFormatterKey) -> Option<String> {
    // SAFETY: `locale`, `formatter`, and the copied property string are null-checked before
    // use and released before returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let formatter =
            CFNumberFormatterCreate(kCFAllocatorDefault, locale, kCFNumberFormatterNoStyle);
        let result = if formatter.is_null() {
            None
        } else {
            let string = CFNumberFormatterCopyProperty(formatter, r#type).cast();
            let result = cfstring_to_string(string);
            release_opt(string.cast::<c_void>());
            release(formatter.cast::<c_void>());
            result
        };
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn number_symbol_char(r#type: CFNumberFormatterKey) -> Option<i32> {
    // SAFETY: `locale`, `formatter`, and the copied property string are null-checked before
    // use and released before returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let formatter =
            CFNumberFormatterCreate(kCFAllocatorDefault, locale, kCFNumberFormatterNoStyle);
        let result = if formatter.is_null() {
            None
        } else {
            let string = CFNumberFormatterCopyProperty(formatter, r#type).cast();
            let result = cfstring_first_char(string);
            release_opt(string.cast::<c_void>());
            release(formatter.cast::<c_void>());
            result
        };
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn zero_digit() -> Option<i32> {
    // SAFETY: `locale` and `formatter` are null-checked, `&raw const zero` points to an `i32`
    // matching `kCFNumberIntType`, and all owned CF objects are released before returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return None;
        }
        let formatter =
            CFNumberFormatterCreate(kCFAllocatorDefault, locale, kCFNumberFormatterNoStyle);
        let result = if formatter.is_null() {
            None
        } else {
            let zero = 0i32;
            let string = CFNumberFormatterCreateStringWithValue(
                kCFAllocatorDefault,
                formatter,
                kCFNumberIntType,
                (&raw const zero).cast::<c_void>(),
            );
            let result = cfstring_first_char(string);
            release_opt(string.cast::<c_void>());
            release(formatter.cast::<c_void>());
            result
        };
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn currency_symbol() -> Option<String> {
    // SAFETY: `kCFNumberFormatterCurrencySymbol` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterCurrencySymbol };
    number_symbol_string(key)
}

pub(super) fn decimal_separator() -> Option<i32> {
    // SAFETY: `kCFNumberFormatterDecimalSeparator` is an immutable Core Foundation key
    // constant.
    let key = unsafe { kCFNumberFormatterDecimalSeparator };
    number_symbol_char(key)
}

pub(super) fn grouping_separator() -> Option<i32> {
    // SAFETY: `kCFNumberFormatterGroupingSeparator` is an immutable Core Foundation key
    // constant.
    let key = unsafe { kCFNumberFormatterGroupingSeparator };
    number_symbol_char(key)
}

pub(super) fn infinity() -> Option<String> {
    // SAFETY: `kCFNumberFormatterInfinitySymbol` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterInfinitySymbol };
    number_symbol_string(key)
}

pub(super) fn international_currency_symbol() -> Option<String> {
    // SAFETY: `kCFNumberFormatterInternationalCurrencySymbol` is an immutable Core Foundation
    // key constant.
    let key = unsafe { kCFNumberFormatterInternationalCurrencySymbol };
    number_symbol_string(key)
}

pub(super) fn minus_sign() -> Option<i32> {
    // SAFETY: `kCFNumberFormatterMinusSign` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterMinusSign };
    number_symbol_char(key)
}

pub(super) fn monetary_decimal_separator() -> Option<i32> {
    // SAFETY: `kCFNumberFormatterCurrencyDecimalSeparator` is an immutable Core Foundation key
    // constant.
    let key = unsafe { kCFNumberFormatterCurrencyDecimalSeparator };
    number_symbol_char(key)
}

pub(super) fn nan() -> Option<String> {
    // SAFETY: `kCFNumberFormatterNaNSymbol` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterNaNSymbol };
    number_symbol_string(key)
}

pub(super) fn percent() -> Option<i32> {
    // SAFETY: `kCFNumberFormatterPercentSymbol` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterPercentSymbol };
    number_symbol_char(key)
}

pub(super) fn per_mill() -> Option<i32> {
    // SAFETY: `kCFNumberFormatterPerMillSymbol` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterPerMillSymbol };
    number_symbol_char(key)
}

pub(super) fn exponent_separator() -> Option<String> {
    // SAFETY: `kCFNumberFormatterExponentSymbol` is an immutable Core Foundation key constant.
    let key = unsafe { kCFNumberFormatterExponentSymbol };
    number_symbol_string(key)
}

pub(super) fn am_pm_strings(style: i32) -> Option<StringArrayData> {
    let mut replacements = Vec::with_capacity(2);
    // SAFETY: `formatter` is a non-null `CFDateFormatterRef` owned by this scope; copied AM/PM
    // strings and `formatter` are released before returning.
    unsafe {
        let formatter = current_date_formatter(style, style)?;
        let am = CFDateFormatterCopyProperty(formatter, kCFDateFormatterAMSymbol).cast();
        if let Some(value) = cfstring_to_string(am) {
            replacements.push((0, value));
        }
        release_opt(am.cast::<c_void>());
        let pm = CFDateFormatterCopyProperty(formatter, kCFDateFormatterPMSymbol).cast();
        if let Some(value) = cfstring_to_string(pm) {
            replacements.push((1, value));
        }
        release_opt(pm.cast::<c_void>());
        release(formatter.cast::<c_void>());
    }
    Some(StringArrayData {
        len: 2,
        replacements,
    })
}

pub(super) fn eras(style: i32) -> Option<StringArrayData> {
    // SAFETY: `formatter` and `eras` are null-checked before querying array elements and
    // released before returning.
    unsafe {
        let formatter = current_date_formatter(style, style)?;
        let eras: CFArrayRef =
            CFDateFormatterCopyProperty(formatter, kCFDateFormatterEraSymbols).cast();
        if eras.is_null() {
            release(formatter.cast::<c_void>());
            return None;
        }
        let era_count = usize::try_from(CFArrayGetCount(eras)).ok()?;
        let japanese = current_calendar_is_japanese();
        let source_index = if japanese && era_count > JAPANESE_MEIJI_INDEX {
            JAPANESE_MEIJI_INDEX
        } else {
            0
        };
        let dest_index = usize::from(source_index == JAPANESE_MEIJI_INDEX);
        let replacements = copy_array_elements(
            eras,
            source_index,
            dest_index,
            era_count.saturating_sub(source_index),
        );
        let len = if source_index == JAPANESE_MEIJI_INDEX {
            replacements.len() + 1
        } else {
            era_count
        };
        release_opt(eras.cast::<c_void>());
        release(formatter.cast::<c_void>());
        Some(StringArrayData { len, replacements })
    }
}

pub(super) fn months() -> Option<StringArrayData> {
    // SAFETY: `kCFDateFormatterMonthSymbols` is an immutable Core Foundation key constant.
    let key = unsafe { kCFDateFormatterMonthSymbols };
    date_array(key, 0, 0)
}

pub(super) fn short_months() -> Option<StringArrayData> {
    // SAFETY: `kCFDateFormatterShortMonthSymbols` is an immutable Core Foundation key
    // constant.
    let key = unsafe { kCFDateFormatterShortMonthSymbols };
    date_array(key, 0, 0)
}

pub(super) fn weekdays() -> Option<StringArrayData> {
    // SAFETY: `kCFDateFormatterWeekdaySymbols` is an immutable Core Foundation key constant.
    let key = unsafe { kCFDateFormatterWeekdaySymbols };
    date_array(key, 0, 1)
}

pub(super) fn short_weekdays() -> Option<StringArrayData> {
    // SAFETY: `kCFDateFormatterShortWeekdaySymbols` is an immutable Core Foundation key
    // constant.
    let key = unsafe { kCFDateFormatterShortWeekdaySymbols };
    date_array(key, 0, 1)
}

pub(super) fn calendar_display_strings(field: i32, style: i32) -> Option<StringArrayData> {
    match CalendarDisplayField::from_i32(field) {
        Some(CalendarDisplayField::Era) => eras(style),
        Some(CalendarDisplayField::DayOfWeek) => weekdays_for_style(style),
        Some(CalendarDisplayField::AmPm) => am_pm_strings(style),
        None => None,
    }
}

pub(super) fn display_string(tag: &str, r#type: i32, value: &str) -> Option<String> {
    // SAFETY: All created `CFStringRef` and `CFLocaleRef` handles are null-checked before use
    // and released before returning.
    unsafe {
        let tag = cfstring_create(tag)?;
        let locale = CFLocaleCreate(kCFAllocatorDefault, tag);
        release(tag.cast::<c_void>());
        if locale.is_null() {
            return None;
        }
        let value = cfstring_create(value)?;
        let key = match MacDisplayNameKind::from_i32(r#type) {
            Some(MacDisplayNameKind::Language) => kCFLocaleLanguageCode,
            Some(MacDisplayNameKind::Script) => kCFLocaleScriptCode,
            Some(MacDisplayNameKind::Region) => kCFLocaleCountryCode,
            Some(MacDisplayNameKind::Variant) => kCFLocaleVariantCode,
            Some(MacDisplayNameKind::CurrencyCode) => kCFLocaleCurrencyCode,
            Some(MacDisplayNameKind::CurrencySymbol) => kCFLocaleCurrencySymbol,
            None => {
                release(value.cast::<c_void>());
                release(locale.cast::<c_void>());
                return None;
            }
        };
        let display = CFLocaleCopyDisplayNameForPropertyValue(locale, key, value);
        let result = cfstring_to_string(display);
        release_opt(display.cast::<c_void>());
        release(value.cast::<c_void>());
        release(locale.cast::<c_void>());
        result
    }
}

pub(super) fn time_zone_display_string(tag: &str, r#type: i32, timezone: &str) -> Option<String> {
    // SAFETY: All created `CFStringRef`, `CFLocaleRef`, and `CFTimeZoneRef` handles are
    // null-checked before use and released before returning.
    unsafe {
        let tag = cfstring_create(tag)?;
        let locale = CFLocaleCreate(kCFAllocatorDefault, tag);
        release(tag.cast::<c_void>());
        if locale.is_null() {
            return None;
        }
        let timezone_name = cfstring_create(timezone)?;
        let timezone =
            CFTimeZoneCreateWithName(kCFAllocatorDefault, timezone_name, Boolean::from(false));
        release(timezone_name.cast::<c_void>());
        if timezone.is_null() {
            release(locale.cast::<c_void>());
            return None;
        }
        let style = match MacTimeZoneNameKind::from_i32(r#type) {
            Some(MacTimeZoneNameKind::ShortStandard) => kCFTimeZoneNameStyleShortStandard,
            Some(MacTimeZoneNameKind::ShortDaylightSaving) => {
                kCFTimeZoneNameStyleShortDaylightSaving
            }
            Some(MacTimeZoneNameKind::LongStandard) => kCFTimeZoneNameStyleStandard,
            Some(MacTimeZoneNameKind::LongDaylightSaving) => kCFTimeZoneNameStyleDaylightSaving,
            None => {
                release(timezone.cast::<c_void>());
                release(locale.cast::<c_void>());
                return None;
            }
        };
        let display = CFTimeZoneCopyLocalizedName(timezone, style, locale);
        let result = cfstring_to_string(display);
        release_opt(display.cast::<c_void>());
        release(timezone.cast::<c_void>());
        release(locale.cast::<c_void>());
        result
    }
}

fn date_array(
    key: CFDateFormatterKey,
    source_index: usize,
    dest_index: usize,
) -> Option<StringArrayData> {
    // SAFETY: `formatter` and `array` are null-checked before reading elements and released
    // before returning.
    unsafe {
        let formatter = current_date_formatter(0, 0)?;
        let array: CFArrayRef = CFDateFormatterCopyProperty(formatter, key).cast();
        if array.is_null() {
            release(formatter.cast::<c_void>());
            return None;
        }
        let count = usize::try_from(CFArrayGetCount(array)).ok()?;
        let replacements = copy_array_elements(array, source_index, dest_index, count);
        release_opt(array.cast::<c_void>());
        release(formatter.cast::<c_void>());
        Some(StringArrayData {
            len: dest_index + count,
            replacements,
        })
    }
}

fn weekdays_for_style(style: i32) -> Option<StringArrayData> {
    // SAFETY: `formatter` and `array` are null-checked before reading elements and released
    // before returning.
    unsafe {
        let formatter = current_date_formatter(style, style)?;
        let array: CFArrayRef =
            CFDateFormatterCopyProperty(formatter, kCFDateFormatterWeekdaySymbols).cast();
        if array.is_null() {
            release(formatter.cast::<c_void>());
            return None;
        }
        let count = usize::try_from(CFArrayGetCount(array)).ok()?;
        let replacements = copy_array_elements(array, 0, 1, count);
        release_opt(array.cast::<c_void>());
        release(formatter.cast::<c_void>());
        Some(StringArrayData {
            len: count + 1,
            replacements,
        })
    }
}

unsafe fn current_date_formatter(
    date_style: i32,
    time_style: i32,
) -> Option<core_foundation_sys::date_formatter::CFDateFormatterRef> {
    // SAFETY: `CFLocaleCopyCurrent` takes no pointers and returns a retained `CFLocaleRef` or
    // null.
    let locale = unsafe { CFLocaleCopyCurrent() };
    if locale.is_null() {
        return None;
    }
    // SAFETY: `locale` was checked non-null and remains alive during `CFDateFormatterCreate`.
    let formatter = unsafe {
        CFDateFormatterCreate(
            kCFAllocatorDefault,
            locale,
            convert_date_formatter_style(date_style),
            convert_date_formatter_style(time_style),
        )
    };
    // SAFETY: `locale` is a non-null retained Core Foundation object owned by this function.
    unsafe {
        release(locale.cast::<c_void>());
    }
    if formatter.is_null() {
        None
    } else {
        Some(formatter)
    }
}

fn current_calendar_is_japanese() -> bool {
    // SAFETY: `locale` is null-checked before reading `kCFLocaleCalendarIdentifier`,
    // `kCFJapaneseCalendar` is a valid CF constant, and `locale` is released before returning.
    unsafe {
        let locale = CFLocaleCopyCurrent();
        if locale.is_null() {
            return false;
        }
        let calendar = CFLocaleGetValue(locale, kCFLocaleCalendarIdentifier).cast();
        let current = cfstring_to_string(calendar);
        let japanese = cfstring_to_string(kCFJapaneseCalendar);
        release(locale.cast::<c_void>());
        current.is_some_and(|current| japanese.is_some_and(|japanese| current == japanese))
    }
}

unsafe fn cfstring_create(value: &str) -> Option<CFStringRef> {
    let len = CFIndex::try_from(value.len()).ok()?;
    // SAFETY: `value.as_ptr()` is valid for `len` UTF-8 bytes converted from `value.len()`.
    let string = unsafe {
        CFStringCreateWithBytes(
            kCFAllocatorDefault,
            value.as_ptr(),
            len,
            kCFStringEncodingUTF8,
            Boolean::from(false),
        )
    };
    if string.is_null() { None } else { Some(string) }
}

unsafe fn cfstring_to_string(string: CFStringRef) -> Option<String> {
    if string.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `string` is a valid non-null `CFStringRef`.
    let length = unsafe { CFStringGetLength(string) };
    if length <= 0 {
        return Some(String::new());
    }
    let range = CFRange {
        location: 0,
        length,
    };
    let mut needed: CFIndex = 0;
    // SAFETY: `string` is a valid `CFStringRef`, `range` covers its length, and `needed` is a
    // valid out-pointer.
    let converted = unsafe {
        CFStringGetBytes(
            string,
            range,
            kCFStringEncodingUTF8,
            0,
            Boolean::from(false),
            ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    if converted == 0 || needed <= 0 {
        return None;
    }
    let mut buffer = vec![0u8; usize::try_from(needed).ok()?];
    // SAFETY: `buffer` has capacity for `needed` writable bytes as reported above.
    let written = unsafe {
        CFStringGetBytes(
            string,
            range,
            kCFStringEncodingUTF8,
            0,
            Boolean::from(false),
            buffer.as_mut_ptr(),
            needed,
            ptr::null_mut(),
        )
    };
    if written == 0 {
        return None;
    }
    String::from_utf8(buffer).ok()
}

unsafe fn cfstring_first_char(string: CFStringRef) -> Option<i32> {
    if string.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `string` is a valid non-null `CFStringRef`.
    let length = unsafe { CFStringGetLength(string) };
    if length <= 0 {
        return None;
    }
    // SAFETY: `string` is a valid `CFStringRef` with length > 0, so index 0 is in bounds.
    let ch = unsafe { CFStringGetCharacterAtIndex(string, 0) };
    Some(i32::from(ch))
}

unsafe fn copy_array_elements(
    array: CFArrayRef,
    source_index: usize,
    dest_index: usize,
    count: usize,
) -> Vec<(usize, String)> {
    if array.is_null() {
        return Vec::new();
    }
    let mut replacements = Vec::with_capacity(count);
    for index in 0..count {
        let Some(source) = source_index.checked_add(index) else {
            break;
        };
        let Ok(source) = CFIndex::try_from(source) else {
            break;
        };
        // SAFETY: Caller guarantees `array` is a valid `CFArrayRef` of `CFStringRef` items and
        // `source` is in bounds.
        let string = unsafe { CFArrayGetValueAtIndex(array, source) }.cast();
        // SAFETY: `string` is borrowed from `array` and `cfstring_to_string` handles nulls.
        let value = unsafe { cfstring_to_string(string) };
        if let Some(value) = value {
            replacements.push((dest_index + index, value));
        }
    }
    replacements
}

unsafe fn release(pointer: *const c_void) {
    // SAFETY: Caller guarantees `pointer` is a valid, non-null retained `CFTypeRef`.
    unsafe {
        CFRelease(pointer as CFTypeRef);
    }
}

unsafe fn release_opt(pointer: *const c_void) {
    if !pointer.is_null() {
        // SAFETY: `pointer` is non-null and caller guarantees it is a retained `CFTypeRef`.
        unsafe {
            release(pointer);
        }
    }
}
