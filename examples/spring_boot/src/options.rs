//! Command-line options for the Spring Boot showcase.

use std::collections::VecDeque;
use std::env;
use std::path::PathBuf;

/// Parsed command-line options for the showcase runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) port: Option<u16>,
    pub(crate) cache_dir: PathBuf,
    pub(crate) local_m2: bool,
    pub(crate) offline: bool,
    pub(crate) interpreted: bool,
}

/// Action returned when parsing command-line arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParseOutcome {
    Run(Options),
    Help,
}

impl Options {
    /// Returns the default persistent cache directory for Maven artifacts.
    #[must_use]
    pub(crate) fn default_cache_dir() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(env::temp_dir)
            .join("ristretto")
            .join("spring_boot")
    }

    /// Parses command-line options from process arguments.
    ///
    /// # Errors
    ///
    /// Returns an error message if an argument is unknown or missing a required value.
    pub(crate) fn parse_env() -> Result<ParseOutcome, String> {
        Self::parse_from(env::args().skip(1))
    }

    /// Parses command-line options from an iterator of argument strings.
    ///
    /// # Errors
    ///
    /// Returns an error message if an argument is unknown or has an invalid value.
    pub(crate) fn parse_from<I, S>(arguments: I) -> Result<ParseOutcome, String>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut options = Self {
            port: None,
            cache_dir: Self::default_cache_dir(),
            local_m2: false,
            offline: false,
            interpreted: false,
        };
        let mut remaining = arguments
            .into_iter()
            .map(Into::into)
            .collect::<VecDeque<_>>();

        while let Some(argument) = remaining.pop_front() {
            match argument.as_str() {
                "--port" => {
                    let value = remaining
                        .pop_front()
                        .ok_or_else(|| "--port requires a numeric port value".to_string())?;
                    let port = value
                        .parse::<u16>()
                        .map_err(|_| format!("invalid --port value '{value}'"))?;
                    options.port = Some(port);
                }
                "--cache-dir" => {
                    let value = remaining
                        .pop_front()
                        .ok_or_else(|| "--cache-dir requires a directory path".to_string())?;
                    options.cache_dir = PathBuf::from(value);
                }
                "--local-m2" => options.local_m2 = true,
                "--offline" => options.offline = true,
                "--interpreted" => options.interpreted = true,
                "-h" | "--help" => return Ok(ParseOutcome::Help),
                _ => {
                    return Err(format!(
                        "unknown argument '{argument}'; pass --help for usage"
                    ));
                }
            }
        }

        Ok(ParseOutcome::Run(options))
    }

    /// Formats the command-line usage message.
    #[must_use]
    pub(crate) fn usage() -> &'static str {
        "Usage: spring_boot [OPTIONS]\n\
         \n\
         Options:\n\
           --port <PORT>            HTTP port for Spring Boot (default: auto-selected free port)\n\
           --cache-dir <DIRECTORY>  Persistent Maven artifact cache directory\n\
           --local-m2               Prefer ~/.m2/repository before Maven Central\n\
           --offline                Resolve Maven dependencies offline from local caches only\n\
           --interpreted            Run Ristretto VMs in interpreted mode instead of JIT\n\
           -h, --help               Print this help"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_defaults() {
        let outcome = Options::parse_from(Vec::<&str>::new());
        assert_eq!(
            outcome,
            Ok(ParseOutcome::Run(Options {
                port: None,
                cache_dir: Options::default_cache_dir(),
                local_m2: false,
                offline: false,
                interpreted: false,
            }))
        );
    }

    #[test]
    fn test_parse_all_flags() {
        let outcome = Options::parse_from([
            "--port",
            "8081",
            "--cache-dir",
            "/tmp/custom-cache",
            "--local-m2",
            "--offline",
            "--interpreted",
        ]);
        assert_eq!(
            outcome,
            Ok(ParseOutcome::Run(Options {
                port: Some(8081),
                cache_dir: PathBuf::from("/tmp/custom-cache"),
                local_m2: true,
                offline: true,
                interpreted: true,
            }))
        );
    }

    #[test]
    fn test_parse_help() {
        assert_eq!(Options::parse_from(["--help"]), Ok(ParseOutcome::Help));
        assert_eq!(Options::parse_from(["-h"]), Ok(ParseOutcome::Help));
    }

    #[test]
    fn test_parse_errors() {
        assert!(Options::parse_from(["--port"]).is_err());
        assert!(Options::parse_from(["--port", "not-a-number"]).is_err());
        assert!(Options::parse_from(["--cache-dir"]).is_err());
        assert!(Options::parse_from(["--unknown"]).is_err());
    }
}
