//! Reproducible JAR entry timestamps (`--date=<ISO-8601>`) and verbose listing date formatting.

use crate::error::{Error, Result};
use jiff::Timestamp;
use jiff::civil::DateTime as CivilDateTime;
use jiff::tz::TimeZone;

/// Minimum year representable in standard ZIP/DOS timestamps (`1980-01-01T00:00:00Z`).
const MIN_DOS_YEAR: i16 = 1980;
/// Maximum year representable in `OpenJDK` `jar --date` (`2099-12-31T23:59:59Z`).
const MAX_DOS_YEAR: i16 = 2099;

/// A timestamp applied to JAR archive entries.
///
/// Supports reproducible builds via `--date=<ISO-8601>` (e.g. `2022-02-12T12:30:00-05:00`,
/// `2022-02-12T12:30:00Z`, or `2022-02-12T12:30:00+02:00[Europe/Paris]`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JarTimestamp {
    /// Underlying UTC instant.
    instant: Timestamp,
    /// UTC civil date-time stored in the ZIP local/central directory DOS timestamp fields.
    zip_datetime: zip::DateTime,
}

impl JarTimestamp {
    /// Parse an ISO-8601 extended offset date-time with optional time-zone matching `OpenJDK`
    /// `jar --date`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidDate`] if `input` is not a valid ISO-8601 extended offset
    /// date-time or falls outside the valid ZIP timestamp range (`1980-01-01T00:00:00Z` through
    /// `2099-12-31T23:59:59Z`).
    pub fn parse_iso8601(input: &str) -> Result<Self> {
        let instant = if input.contains('[') {
            input
                .parse::<jiff::ZonedDateTime>()
                .map(|zoned| zoned.timestamp())
                .map_err(|_| invalid_date_error(input))?
        } else {
            input
                .parse::<Timestamp>()
                .map_err(|_| invalid_date_error(input))?
        };

        let utc = instant.to_zoned_datetime(TimeZone::UTC).datetime();
        if utc.year() < MIN_DOS_YEAR || utc.year() > MAX_DOS_YEAR {
            return Err(Error::InvalidDate(format!(
                "date {input} is not within the valid range 1980-01-01T00:00:02Z to 2099-12-31T23:59:59Z"
            )));
        }

        let zip_datetime = civil_to_zip_datetime(utc).ok_or_else(|| invalid_date_error(input))?;
        Ok(Self {
            instant,
            zip_datetime,
        })
    }

    /// Capture the current system wall-clock timestamp.
    #[must_use]
    pub fn now() -> Self {
        let instant = Timestamp::now();
        let local = instant.to_zoned_datetime(TimeZone::system()).datetime();
        let zip_datetime = civil_to_zip_datetime(local).unwrap_or_default();
        Self {
            instant,
            zip_datetime,
        }
    }

    /// Construct from a `std::time::SystemTime`.
    #[must_use]
    pub fn from_system_time(time: std::time::SystemTime) -> Self {
        let instant = Timestamp::try_from(time).unwrap_or_else(|_| Timestamp::now());
        let local = instant.to_zoned_datetime(TimeZone::system()).datetime();
        let zip_datetime = civil_to_zip_datetime(local).unwrap_or_default();
        Self {
            instant,
            zip_datetime,
        }
    }

    /// Construct from a [`zip::DateTime`] (using UTC as the instant basis).
    #[must_use]
    pub fn from_zip_datetime(zip_datetime: zip::DateTime) -> Self {
        let instant = zip_datetime_to_civil(zip_datetime)
            .and_then(|civil| civil.to_zoned_datetime(TimeZone::UTC).ok())
            .map_or(Timestamp::UNIX_EPOCH, |zoned| zoned.timestamp());
        Self {
            instant,
            zip_datetime,
        }
    }

    /// Return the underlying [`jiff::Timestamp`].
    #[must_use]
    pub fn instant(&self) -> Timestamp {
        self.instant
    }

    /// Return the ZIP DOS [`zip::DateTime`].
    #[must_use]
    pub fn to_zip_datetime(&self) -> zip::DateTime {
        self.zip_datetime
    }

    /// Format this timestamp in `OpenJDK` `jar -tvf` style (e.g. `Sat Feb 12 12:30:00 MST 2022`).
    #[must_use]
    pub fn format_verbose(&self) -> String {
        format_zip_datetime_verbose(self.zip_datetime)
    }
}

fn invalid_date_error(input: &str) -> Error {
    Error::InvalidDate(format!(
        "date {input} is not a valid ISO-8601 extended offset date-time with optional time-zone"
    ))
}

fn civil_to_zip_datetime(dt: CivilDateTime) -> Option<zip::DateTime> {
    let year = u16::try_from(dt.year()).ok()?;
    let month = u8::try_from(dt.month()).ok()?;
    let day = u8::try_from(dt.day()).ok()?;
    let hour = u8::try_from(dt.hour()).ok()?;
    let minute = u8::try_from(dt.minute()).ok()?;
    let second = u8::try_from(dt.second()).ok()?;
    zip::DateTime::from_date_and_time(year, month, day, hour, minute, second).ok()
}

fn zip_datetime_to_civil(dt: zip::DateTime) -> Option<CivilDateTime> {
    let year = i16::try_from(dt.year()).ok()?;
    let month = i8::try_from(dt.month()).ok()?;
    let day = i8::try_from(dt.day()).ok()?;
    let hour = i8::try_from(dt.hour()).ok()?;
    let minute = i8::try_from(dt.minute()).ok()?;
    let second = i8::try_from(dt.second()).ok()?;
    CivilDateTime::new(year, month, day, hour, minute, second, 0).ok()
}

/// Format a ZIP entry's [`zip::DateTime`] in `OpenJDK` `jar -tvf` style:
/// `Day Mon DD HH:MM:SS TZ YYYY` (e.g. `Fri Dec 04 09:52:50 MST 2026`).
#[must_use]
pub fn format_zip_datetime_verbose(dt: zip::DateTime) -> String {
    let Some(civil) = zip_datetime_to_civil(dt) else {
        return "Thu Jan 01 00:00:00 UTC 1970".to_string();
    };
    let tz = TimeZone::system();
    let zoned = civil
        .to_zoned_datetime(tz)
        .or_else(|_| civil.to_zoned_datetime(TimeZone::UTC));
    match zoned {
        Ok(z) => z.strftime("%a %b %d %H:%M:%S %Z %Y").to_string(),
        Err(_) => format!(
            "Thu Jan {:02} {:02}:{:02}:{:02} UTC {:04}",
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.year()
        ),
    }
}

#[cfg(test)]
#[expect(
    clippy::panic_in_result_fn,
    reason = "unit tests assert expected timestamp parsing behavior"
)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_iso8601_variants() -> Result<()> {
        let ts_utc = JarTimestamp::parse_iso8601("2022-02-12T12:30:00Z")?;
        let dt = ts_utc.to_zip_datetime();
        assert_eq!(dt.year(), 2022);
        assert_eq!(dt.month(), 2);
        assert_eq!(dt.day(), 12);
        assert_eq!(dt.hour(), 12);
        assert_eq!(dt.minute(), 30);
        assert_eq!(dt.second(), 0);

        // Offset converted to UTC civil date-time matching OpenJDK ZipEntry.setTimeLocal
        let ts_offset = JarTimestamp::parse_iso8601("2022-02-12T12:30:00-05:00")?;
        assert_eq!(ts_offset.to_zip_datetime().hour(), 17);

        let ts_zoned = JarTimestamp::parse_iso8601("2022-02-12T12:30:00-05:00[America/New_York]")?;
        assert_eq!(ts_zoned.to_zip_datetime().hour(), 17);
        Ok(())
    }

    #[test]
    fn test_parse_invalid_and_out_of_range_dates() {
        assert!(JarTimestamp::parse_iso8601("not-a-date").is_err());
        assert!(JarTimestamp::parse_iso8601("2022-02-12").is_err());
        assert!(JarTimestamp::parse_iso8601("1970-01-01T00:00:00Z").is_err());
        assert!(JarTimestamp::parse_iso8601("2105-01-01T00:00:00Z").is_err());
        assert!(JarTimestamp::parse_iso8601("2022-02-12T12:30:00Z[Invalid/Zone]").is_err());
        assert!(JarTimestamp::parse_iso8601("not-a-date[UTC]").is_err());
    }

    #[test]
    fn test_instant_format_verbose_and_from_zip_datetime() -> Result<()> {
        let ts = JarTimestamp::parse_iso8601("2022-02-12T12:30:00Z")?;
        let expected_instant: Timestamp = "2022-02-12T12:30:00Z"
            .parse()
            .map_err(|_| Error::InvalidDate("test instant".to_string()))?;
        assert_eq!(ts.instant(), expected_instant);

        let verbose = ts.format_verbose();
        assert_eq!(verbose, format_zip_datetime_verbose(ts.to_zip_datetime()));
        assert!(verbose.contains("2022"));
        assert!(verbose.contains("Feb 12"));

        let roundtrip = JarTimestamp::from_zip_datetime(ts.to_zip_datetime());
        assert_eq!(roundtrip.to_zip_datetime(), ts.to_zip_datetime());
        assert_eq!(roundtrip.instant(), expected_instant);
        Ok(())
    }
}
