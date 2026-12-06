#![expect(unsafe_code)]

use super::{CalendarDisplayField, NumberFormatKind, StringArrayData};
use std::ptr;
use windows_sys::Win32::Foundation::LPARAM;
use windows_sys::Win32::Globalization::{
    CAL_GREGORIAN, CAL_GREGORIAN_ARABIC, CAL_GREGORIAN_ME_FRENCH, CAL_GREGORIAN_US,
    CAL_GREGORIAN_XLIT_ENGLISH, CAL_GREGORIAN_XLIT_FRENCH, CAL_HIJRI, CAL_JAPAN,
    CAL_RETURN_GENITIVE_NAMES, CAL_SABBREVDAYNAME1, CAL_SABBREVDAYNAME2, CAL_SABBREVDAYNAME3,
    CAL_SABBREVDAYNAME4, CAL_SABBREVDAYNAME5, CAL_SABBREVDAYNAME6, CAL_SABBREVDAYNAME7,
    CAL_SABBREVERASTRING, CAL_SABBREVMONTHNAME1, CAL_SABBREVMONTHNAME2, CAL_SABBREVMONTHNAME3,
    CAL_SABBREVMONTHNAME4, CAL_SABBREVMONTHNAME5, CAL_SABBREVMONTHNAME6, CAL_SABBREVMONTHNAME7,
    CAL_SABBREVMONTHNAME8, CAL_SABBREVMONTHNAME9, CAL_SABBREVMONTHNAME10, CAL_SABBREVMONTHNAME11,
    CAL_SABBREVMONTHNAME12, CAL_SABBREVMONTHNAME13, CAL_SDAYNAME1, CAL_SDAYNAME2, CAL_SDAYNAME3,
    CAL_SDAYNAME4, CAL_SDAYNAME5, CAL_SDAYNAME6, CAL_SDAYNAME7, CAL_SERASTRING, CAL_SMONTHNAME1,
    CAL_SMONTHNAME2, CAL_SMONTHNAME3, CAL_SMONTHNAME4, CAL_SMONTHNAME5, CAL_SMONTHNAME6,
    CAL_SMONTHNAME7, CAL_SMONTHNAME8, CAL_SMONTHNAME9, CAL_SMONTHNAME10, CAL_SMONTHNAME11,
    CAL_SMONTHNAME12, CAL_SMONTHNAME13, CAL_TAIWAN, CAL_THAI, CAL_UMALQURA, EnumCalendarInfoExEx,
    GetCalendarInfoEx, GetLocaleInfoEx, GetUserDefaultLocaleName, GetUserDefaultUILanguage,
    LCIDToLocaleName, LOCALE_ICALENDARTYPE, LOCALE_ICURRDIGITS, LOCALE_ICURRENCY, LOCALE_IDIGITS,
    LOCALE_IDIGITSUBSTITUTION, LOCALE_IFIRSTDAYOFWEEK, LOCALE_IFIRSTWEEKOFYEAR, LOCALE_ILZERO,
    LOCALE_INEGATIVEPERCENT, LOCALE_INEGCURR, LOCALE_INEGNUMBER, LOCALE_IPOSITIVEPERCENT,
    LOCALE_RETURN_NUMBER, LOCALE_SAM, LOCALE_SGROUPING, LOCALE_SLOCALIZEDCOUNTRYNAME,
    LOCALE_SLOCALIZEDLANGUAGENAME, LOCALE_SLONGDATE, LOCALE_SNATIVECURRNAME, LOCALE_SPM,
    LOCALE_SSHORTDATE, LOCALE_SSHORTTIME, LOCALE_STIMEFORMAT,
};
pub(super) use windows_sys::Win32::Globalization::{
    LOCALE_SCURRENCY, LOCALE_SDECIMAL, LOCALE_SINTLSYMBOL, LOCALE_SMONDECIMALSEP, LOCALE_SNAN,
    LOCALE_SNATIVEDIGITS, LOCALE_SNEGATIVESIGN, LOCALE_SPERCENT, LOCALE_SPERMILLE,
    LOCALE_SPOSINFINITY, LOCALE_STHOUSAND,
};
use windows_sys::Win32::System::SystemServices::LOCALE_NAME_MAX_LENGTH;
use windows_sys::core::{BOOL, PCWSTR};

/// Windows calendar integer selector passed to `getCalendarDataValue`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowsCalendarDataKind {
    /// First day of the week for the requested locale.
    FirstDayOfWeek,
    /// Windows first-week-of-year rule for the requested locale.
    FirstWeekOfYear,
}

impl WindowsCalendarDataKind {
    /// Converts the Java calendar data selector value into a typed Windows selector.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::FirstDayOfWeek),
            1 => Some(Self::FirstWeekOfYear),
            _ => None,
        }
    }

    /// Returns the Java calendar data selector value.
    #[must_use]
    pub(super) const fn as_i32(self) -> i32 {
        match self {
            Self::FirstDayOfWeek => 0,
            Self::FirstWeekOfYear => 1,
        }
    }
}

/// Windows calendar display style bit flags from `OpenJDK` host locale support.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowsCalendarStyleFlag {
    /// Request abbreviated display names.
    Short,
    /// Request stand-alone names instead of format/genitive names.
    StandAlone,
}

impl WindowsCalendarStyleFlag {
    /// Returns the Java style bit mask.
    #[must_use]
    pub(super) const fn mask(self) -> i32 {
        match self {
            Self::Short => 0x0000_0001,
            Self::StandAlone => 0x0000_8000,
        }
    }

    /// Returns true when this style flag is present.
    #[must_use]
    const fn is_set(self, style: i32) -> bool {
        style & self.mask() != 0
    }
}

/// Windows display-name selector passed to `getDisplayString`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WindowsDisplayNameKind {
    /// Localized native currency name for the target locale.
    CurrencyName,
    /// Currency symbol for the target locale.
    CurrencySymbol,
    /// Localized language display name.
    Language,
    /// Localized region display name.
    Region,
}

impl WindowsDisplayNameKind {
    /// Converts the Java display-name selector value into a typed Windows selector.
    #[must_use]
    const fn from_i32(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::CurrencyName),
            1 => Some(Self::CurrencySymbol),
            2 => Some(Self::Language),
            4 => Some(Self::Region),
            _ => None,
        }
    }

    /// Returns the Java display-name selector value.
    #[must_use]
    pub(super) const fn as_i32(self) -> i32 {
        match self {
            Self::CurrencyName => 0,
            Self::CurrencySymbol => 1,
            Self::Language => 2,
            Self::Region => 4,
        }
    }
}

const BUFLEN: usize = 256;
const MONTH_TYPES: [u32; 13] = [
    CAL_SMONTHNAME1,
    CAL_SMONTHNAME2,
    CAL_SMONTHNAME3,
    CAL_SMONTHNAME4,
    CAL_SMONTHNAME5,
    CAL_SMONTHNAME6,
    CAL_SMONTHNAME7,
    CAL_SMONTHNAME8,
    CAL_SMONTHNAME9,
    CAL_SMONTHNAME10,
    CAL_SMONTHNAME11,
    CAL_SMONTHNAME12,
    CAL_SMONTHNAME13,
];
const SHORT_MONTH_TYPES: [u32; 13] = [
    CAL_SABBREVMONTHNAME1,
    CAL_SABBREVMONTHNAME2,
    CAL_SABBREVMONTHNAME3,
    CAL_SABBREVMONTHNAME4,
    CAL_SABBREVMONTHNAME5,
    CAL_SABBREVMONTHNAME6,
    CAL_SABBREVMONTHNAME7,
    CAL_SABBREVMONTHNAME8,
    CAL_SABBREVMONTHNAME9,
    CAL_SABBREVMONTHNAME10,
    CAL_SABBREVMONTHNAME11,
    CAL_SABBREVMONTHNAME12,
    CAL_SABBREVMONTHNAME13,
];
const WEEKDAY_TYPES: [u32; 7] = [
    CAL_SDAYNAME7,
    CAL_SDAYNAME1,
    CAL_SDAYNAME2,
    CAL_SDAYNAME3,
    CAL_SDAYNAME4,
    CAL_SDAYNAME5,
    CAL_SDAYNAME6,
];
const SHORT_WEEKDAY_TYPES: [u32; 7] = [
    CAL_SABBREVDAYNAME7,
    CAL_SABBREVDAYNAME1,
    CAL_SABBREVDAYNAME2,
    CAL_SABBREVDAYNAME3,
    CAL_SABBREVDAYNAME4,
    CAL_SABBREVDAYNAME5,
    CAL_SABBREVDAYNAME6,
];
const AMPM_TYPES: [u32; 2] = [LOCALE_SAM, LOCALE_SPM];

const FIXES: [[[[&str; 16]; 3]; 2]; 2] = [
    [
        [
            [
                "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "",
            ],
            [
                "\u{00a4}",
                "",
                "\u{00a4} ",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
            ],
            [
                "", "", "%", "% ", "", "", "", "", "", "", "", "", "", "", "", "",
            ],
        ],
        [
            [
                "(", "-", "- ", "", "", "", "", "", "", "", "", "", "", "", "", "",
            ],
            [
                "(\u{00a4}",
                "-\u{00a4}",
                "\u{00a4}-",
                "\u{00a4}",
                "(",
                "-",
                "",
                "",
                "-",
                "-\u{00a4} ",
                "",
                "\u{00a4} ",
                "\u{00a4} -",
                "",
                "(\u{00a4} ",
                "(",
            ],
            [
                "-", "-", "-%", "%-", "%", "", "", "-% ", "", "% ", "% -", "", "", "", "", "",
            ],
        ],
    ],
    [
        [
            [
                "", "", "", "", "", "", "", "", "", "", "", "", "", "", "", "",
            ],
            [
                "",
                "\u{00a4} ",
                "",
                " \u{00a4}",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
                "",
            ],
            [
                " %", "%", "", "", "", "", "", "", "", "", "", "", "", "", "", "",
            ],
        ],
        [
            [
                ")", "", " ", "-", " -", "", "", "", "", "", "", "", "", "", "", "",
            ],
            [
                ")",
                "",
                "",
                "-",
                "\u{00a4})",
                "\u{00a4}",
                "-\u{00a4}",
                "\u{00a4}-",
                " \u{00a4}",
                "",
                " \u{00a4}-",
                "-",
                "",
                "- \u{00a4}",
                ")",
                " \u{00a4})",
            ],
            [
                " %", "%", "", "", "-", "-%", "%-", "", " %-", "-", "", "- %", "", "", "", "",
            ],
        ],
    ],
];

pub(super) fn default_locale(cat: i32) -> String {
    let locale = if cat == 0 {
        // SAFETY: `GetUserDefaultUILanguage` takes no parameters and returns the current UI
        // language identifier.
        unsafe {
            let langid = u32::from(GetUserDefaultUILanguage());
            locale_name_from_lcid(langid)
        }
    } else {
        user_default_locale_name()
    }
    .or_else(user_default_locale_name)
    .unwrap_or_else(|| "en".to_string());
    locale.replace('-', "_")
}

pub(super) fn locale_info_string(tag: &str, r#type: u32) -> Option<String> {
    let locale = locale_name(tag);
    let mut buffer = [0u16; BUFLEN];
    // SAFETY: `locale` is NUL-terminated UTF-16 and `buffer` has writable capacity equal to
    // `buffer.len()`.
    let written = unsafe {
        GetLocaleInfoEx(
            locale.as_ptr(),
            r#type,
            buffer.as_mut_ptr(),
            i32::try_from(buffer.len()).ok()?,
        )
    };
    string_from_buffer(&buffer, written)
}

pub(super) fn locale_info_char(tag: &str, r#type: u32) -> Option<i32> {
    let value = locale_info_string(tag, r#type)?;
    value.encode_utf16().next().map(i32::from)
}

pub(super) fn calendar_data_value(tag: &str, r#type: i32) -> i32 {
    let r#type = match WindowsCalendarDataKind::from_i32(r#type) {
        Some(WindowsCalendarDataKind::FirstDayOfWeek) => LOCALE_IFIRSTDAYOFWEEK,
        Some(WindowsCalendarDataKind::FirstWeekOfYear) => LOCALE_IFIRSTWEEKOFYEAR,
        None => return -1,
    };
    locale_info_number(tag, r#type)
        .and_then(|value| i32::try_from(value).ok())
        .unwrap_or(-1)
}

pub(super) fn calendar_id(tag: &str) -> i32 {
    let Some(r#type) = locale_info_number(tag, LOCALE_ICALENDARTYPE) else {
        return -1;
    };
    match r#type {
        CAL_GREGORIAN
        | CAL_GREGORIAN_US
        | CAL_JAPAN
        | CAL_TAIWAN
        | CAL_HIJRI
        | CAL_THAI
        | CAL_GREGORIAN_ME_FRENCH
        | CAL_GREGORIAN_ARABIC
        | CAL_GREGORIAN_XLIT_ENGLISH
        | CAL_GREGORIAN_XLIT_FRENCH
        | CAL_UMALQURA => i32::try_from(r#type).unwrap_or(-1),
        _ => -1,
    }
}

pub(super) fn am_pm_strings(tag: &str) -> Option<StringArrayData> {
    replace_calendar_array_elements(tag, -1, &AMPM_TYPES, 0, 0, false)
}

pub(super) fn eras(tag: &str, calid: i32, style: i32) -> Option<StringArrayData> {
    eras_impl(tag, calid, style)
}

pub(super) fn months(tag: &str) -> Option<StringArrayData> {
    replace_calendar_array_elements(tag, -1, &MONTH_TYPES, 0, 0, true)
}

pub(super) fn short_months(tag: &str) -> Option<StringArrayData> {
    replace_calendar_array_elements(tag, -1, &SHORT_MONTH_TYPES, 0, 0, true)
}

pub(super) fn weekdays(tag: &str) -> Option<StringArrayData> {
    replace_calendar_array_elements(tag, -1, &WEEKDAY_TYPES, 1, 0, true)
}

pub(super) fn short_weekdays(tag: &str) -> Option<StringArrayData> {
    replace_calendar_array_elements(tag, -1, &SHORT_WEEKDAY_TYPES, 1, 0, true)
}

pub(super) fn calendar_display_strings(
    tag: &str,
    calid: i32,
    field: i32,
    style: i32,
) -> Option<StringArrayData> {
    match CalendarDisplayField::from_i32(field) {
        Some(CalendarDisplayField::Era) => eras_impl(tag, calid, style),
        Some(CalendarDisplayField::AmPm) => {
            replace_calendar_array_elements(tag, calid, &AMPM_TYPES, 0, style, false)
        }
        Some(CalendarDisplayField::DayOfWeek) => {
            let types = if WindowsCalendarStyleFlag::Short.is_set(style) {
                &SHORT_WEEKDAY_TYPES
            } else {
                &WEEKDAY_TYPES
            };
            replace_calendar_array_elements(tag, calid, types, 0, style, true)
        }
        Some(CalendarDisplayField::Month) => {
            let types = if WindowsCalendarStyleFlag::Short.is_set(style) {
                &SHORT_MONTH_TYPES
            } else {
                &MONTH_TYPES
            };
            replace_calendar_array_elements(tag, calid, types, 0, style, true)
        }
        None => None,
    }
}

pub(super) fn date_time_pattern(tag: &str, date_style: i32, time_style: i32) -> Option<String> {
    let r#type = if date_style == 0 || date_style == 1 {
        Some(LOCALE_SLONGDATE)
    } else if date_style == 2 || date_style == 3 {
        Some(LOCALE_SSHORTDATE)
    } else if time_style == 0 || time_style == 1 {
        Some(LOCALE_STIMEFORMAT)
    } else if time_style == 2 || time_style == 3 {
        Some(LOCALE_SSHORTTIME)
    } else {
        None
    }?;
    locale_info_string(tag, r#type)
}

pub(super) fn number_pattern(tag: &str, style: i32) -> String {
    let mut pattern = String::new();
    pattern.push_str(&fix_part(tag, style, true, true));
    let number = number_part(tag, style);
    pattern.push_str(&number);
    pattern.push_str(&fix_part(tag, style, true, false));
    pattern.push(';');
    pattern.push_str(&fix_part(tag, style, false, true));
    pattern.push_str(&number);
    pattern.push_str(&fix_part(tag, style, false, false));
    pattern
}

pub(super) fn display_string(tag: &str, r#type: i32, value: &str) -> Option<String> {
    let (locale_type, query) = match WindowsDisplayNameKind::from_i32(r#type) {
        Some(WindowsDisplayNameKind::CurrencyName) => (LOCALE_SNATIVECURRNAME, tag),
        Some(WindowsDisplayNameKind::CurrencySymbol) => (LOCALE_SCURRENCY, tag),
        Some(WindowsDisplayNameKind::Language) => (LOCALE_SLOCALIZEDLANGUAGENAME, value),
        Some(WindowsDisplayNameKind::Region) => (LOCALE_SLOCALIZEDCOUNTRYNAME, value),
        None => return None,
    };
    locale_info_string(query, locale_type)
}

pub(super) fn is_native_digit(tag: &str) -> bool {
    locale_info_number(tag, LOCALE_IDIGITSUBSTITUTION).is_some_and(|value| value == 2)
}

fn locale_info_number(tag: &str, r#type: u32) -> Option<u32> {
    let locale = locale_name(tag);
    let mut number = 0u32;
    // SAFETY: `locale` is NUL-terminated UTF-16 and `number` provides writable `u32` storage
    // for `LOCALE_RETURN_NUMBER`.
    let got = unsafe {
        GetLocaleInfoEx(
            locale.as_ptr(),
            r#type | LOCALE_RETURN_NUMBER,
            (&raw mut number).cast::<u16>(),
            i32::try_from(size_of::<u32>()).ok()?,
        )
    };
    if got == 0 { None } else { Some(number) }
}

fn calendar_info_string(tag: &str, calid: i32, r#type: u32) -> Option<String> {
    let locale = locale_name(tag);
    let mut buffer = [0u16; BUFLEN];
    // SAFETY: `locale` is NUL-terminated UTF-16 and `buffer` has writable capacity equal to
    // `buffer.len()`.
    let got = unsafe {
        GetCalendarInfoEx(
            locale.as_ptr(),
            u32::try_from(calid).ok()?,
            ptr::null(),
            r#type,
            buffer.as_mut_ptr(),
            i32::try_from(buffer.len()).ok()?,
            ptr::null_mut(),
        )
    };
    string_from_buffer(&buffer, got)
}

fn replace_calendar_array_elements(
    tag: &str,
    mut calid: i32,
    types: &[u32],
    offset: usize,
    style: i32,
    calendar_lookup: bool,
) -> Option<StringArrayData> {
    if calid < 0 {
        calid = calendar_id(tag);
    }
    if calid == -1 {
        return None;
    }
    let genitive = if WindowsCalendarStyleFlag::StandAlone.is_set(style) {
        0
    } else {
        CAL_RETURN_GENITIVE_NAMES
    };
    let mut replacements = Vec::with_capacity(types.len());
    for (index, calendar_type) in types.iter().enumerate() {
        let calendar_type = *calendar_type | genitive;
        let value = if calendar_lookup {
            calendar_info_string(tag, calid, calendar_type)
                .or_else(|| locale_info_string(tag, calendar_type))
        } else {
            locale_info_string(tag, calendar_type)
        };
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            replacements.push((index + offset, value));
        }
    }
    Some(StringArrayData {
        len: offset + types.len(),
        replacements,
    })
}

fn eras_impl(tag: &str, mut calid: i32, style: i32) -> Option<StringArrayData> {
    if calid < 0 {
        calid = calendar_id(tag);
    }
    if calid == -1 {
        return None;
    }
    let r#type = if WindowsCalendarStyleFlag::Short.is_set(style) {
        CAL_SABBREVERASTRING
    } else {
        CAL_SERASTRING
    };
    let eras = enum_calendar_info(tag, calid, r#type)?;
    let era_count = eras.len();
    let mut replacements = Vec::with_capacity(era_count + 1);
    let array_len = era_count + 1;
    for (era_index, era) in eras.into_iter().enumerate() {
        let index = era_count.saturating_sub(era_index);
        if index < array_len && !era.is_empty() {
            replacements.push((index, era));
        }
    }
    if calid == i32::try_from(CAL_JAPAN).ok()?
        && let Some(mut gregorian) =
            enum_calendar_info(tag, i32::try_from(CAL_GREGORIAN).ok()?, r#type)
        && let Some(first) = gregorian.pop()
    {
        replacements.push((0, first));
    }
    Some(StringArrayData {
        len: array_len,
        replacements,
    })
}

fn enum_calendar_info(tag: &str, calid: i32, r#type: u32) -> Option<Vec<String>> {
    let locale = locale_name(tag);
    let mut buffer = Vec::<u16>::new();
    let lparam = LPARAM::try_from((&raw mut buffer).addr()).ok()?;
    // SAFETY: `locale` is NUL-terminated UTF-16 and `lparam` encodes the address of `buffer`,
    // which stays alive for the synchronous `EnumCalendarInfoExEx` callback.
    let got = unsafe {
        EnumCalendarInfoExEx(
            Some(enum_calendar_info_proc),
            locale.as_ptr(),
            u32::try_from(calid).ok()?,
            ptr::null(),
            r#type,
            lparam,
        )
    };
    if got == 0 || buffer.is_empty() {
        return None;
    }
    Some(
        String::from_utf16_lossy(&buffer)
            .split(',')
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

unsafe extern "system" fn enum_calendar_info_proc(
    info: PCWSTR,
    _calid: u32,
    _reserved: PCWSTR,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `enum_calendar_info` passes the address of a live `Vec<u16>` via `lparam`.
    let buffer = unsafe { (lparam as *mut Vec<u16>).as_mut() };
    let Some(buffer) = buffer else {
        return 0;
    };
    let mut current = info;
    while !current.is_null() {
        // SAFETY: Windows passes `info` as a NUL-terminated UTF-16 string and `current` has
        // not passed the NUL terminator.
        let unit = unsafe { *current };
        if unit == 0 {
            break;
        }
        buffer.push(unit);
        // SAFETY: `unit` was non-zero, so advancing by one `u16` stays within the
        // NUL-terminated UTF-16 string.
        current = unsafe { current.add(1) };
    }
    buffer.push(u16::from(b','));
    1
}

fn number_part(tag: &str, style: i32) -> String {
    let digits = match NumberFormatKind::from_i32(style) {
        Some(NumberFormatKind::Currency) => {
            locale_info_number(tag, LOCALE_ICURRDIGITS).unwrap_or(0)
        }
        Some(NumberFormatKind::Integer) => 0,
        Some(NumberFormatKind::Decimal | NumberFormatKind::Percent) | None => {
            locale_info_number(tag, LOCALE_IDIGITS).unwrap_or(0)
        }
    };
    let leading_zero = locale_info_number(tag, LOCALE_ILZERO).unwrap_or(0);
    let grouping = locale_info_string(tag, LOCALE_SGROUPING).unwrap_or_default();
    let mut integer = String::new();
    for ch in grouping.chars().rev() {
        if ch == ';' {
            continue;
        }
        let repnum = ch.to_digit(10).unwrap_or(0);
        if repnum > 0 {
            integer.push('#');
            integer.push(',');
            for _ in 1..repnum {
                integer.push('#');
            }
        }
    }
    integer.push(if leading_zero == 0 { '#' } else { '0' });
    if digits > 0 {
        integer.push('.');
        for _ in 0..digits {
            integer.push('#');
        }
    }
    integer
}

fn fix_part(tag: &str, style: i32, positive: bool, prefix: bool) -> String {
    let number_format_kind = NumberFormatKind::from_i32(style).unwrap_or(NumberFormatKind::Decimal);
    let pattern = if positive {
        match number_format_kind {
            NumberFormatKind::Currency => locale_info_number(tag, LOCALE_ICURRENCY).unwrap_or(0),
            NumberFormatKind::Percent => {
                locale_info_number(tag, LOCALE_IPOSITIVEPERCENT).unwrap_or(0)
            }
            _ => 0,
        }
    } else {
        match number_format_kind {
            NumberFormatKind::Currency => locale_info_number(tag, LOCALE_INEGCURR).unwrap_or(0),
            NumberFormatKind::Percent => {
                locale_info_number(tag, LOCALE_INEGATIVEPERCENT).unwrap_or(0)
            }
            _ => locale_info_number(tag, LOCALE_INEGNUMBER).unwrap_or(0),
        }
    };
    let prefix_index = usize::from(!prefix);
    let positive_index = usize::from(!positive);
    let style_index = number_format_kind.windows_fix_index();
    let pattern_index = usize::try_from(pattern).unwrap_or(0);
    FIXES
        .get(prefix_index)
        .and_then(|values| values.get(positive_index))
        .and_then(|values| values.get(style_index))
        .and_then(|values| values.get(pattern_index))
        .copied()
        .unwrap_or("")
        .to_string()
}

fn locale_name(tag: &str) -> Vec<u16> {
    if tag == "und" {
        wide_null("en")
    } else {
        wide_null(tag)
    }
}

fn wide_null(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

fn string_from_buffer(buffer: &[u16], written: i32) -> Option<String> {
    if written <= 0 {
        return None;
    }
    let len = usize::try_from(written).ok()?.saturating_sub(1);
    let value = String::from_utf16(buffer.get(..len)?).ok()?;
    if value.is_empty() { None } else { Some(value) }
}

fn user_default_locale_name() -> Option<String> {
    let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
    // SAFETY: `buffer` is a writable UTF-16 buffer whose exact `u16` capacity is passed to
    // `GetUserDefaultLocaleName`.
    let written =
        unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), i32::try_from(buffer.len()).ok()?) };
    string_from_buffer(&buffer, written)
}

fn locale_name_from_lcid(lcid: u32) -> Option<String> {
    let mut buffer = [0u16; LOCALE_NAME_MAX_LENGTH as usize];
    // SAFETY: `buffer` is a writable UTF-16 buffer whose exact `u16` capacity is passed to
    // `LCIDToLocaleName`.
    let written = unsafe {
        LCIDToLocaleName(
            lcid,
            buffer.as_mut_ptr(),
            i32::try_from(buffer.len()).ok()?,
            0,
        )
    };
    string_from_buffer(&buffer, written)
}
