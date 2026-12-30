//! Host-side interpreter benchmarks, reports and charts.

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod chart;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod error;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod process;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod report;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod runner;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod statistics;
#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod workloads;

#[cfg(any(target_os = "macos", target_os = "linux"))]
use error::{Error, Result};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::ffi::{OsStr, OsString};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::io::{self, Write};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::str::FromStr;

#[cfg(any(target_os = "macos", target_os = "linux"))]
const MAIN_HELP: &str = "\
Compare identical Java workloads on Ristretto and OpenJDK with -Xint

Usage: ristretto_interpreter_bench <COMMAND>

Commands:
  run     Build, validate, calibrate and measure both interpreters
  plot    Generate SVG and PNG charts from an existing summary.json
  report  Recompute a report from saved metadata.json and raw.jsonl

Options:
  -h, --help  Print help
";

#[cfg(any(target_os = "macos", target_os = "linux"))]
const RUN_HELP: &str = "\
Build, validate, calibrate and measure both interpreters

Usage: ristretto_interpreter_bench run [OPTIONS] --jdk-home <JDK_HOME>

Options:
      --jdk-home <PATH>          OpenJDK installation used by both runtimes
      --ristretto <PATH>         Path to Ristretto java executable
      --output <PATH>            Output directory for benchmark artifacts
      --forks <N>                Number of JVM forks [default: 5]
      --samples <N>              Measured samples per fork [default: 5]
      --warmups <N>              Warmup iterations per fork [default: 3]
      --target-ms <MS>           Target workload duration in milliseconds [default: 20.0]
      --timeout <SECONDS>        Per-process timeout in seconds [default: 120.0]
      --startup-runs <N>         Number of startup measurement iterations [default: 15]
      --seed <N>                 Workload input RNG seed [default: 1729]
      --order-seed <N>           Schedule shuffle RNG seed [default: 20260912]
      --benchmarks <NAMES>       Comma-separated workload names; always includes control
      --calibration-from <PATH>  Reuse exact work counts from a previous run
      --skip-build               Use an already built release Ristretto binary
      --quick                    Compatibility smoke test
  -h, --help                     Print help
";

#[cfg(any(target_os = "macos", target_os = "linux"))]
const PLOT_HELP: &str = "\
Generate SVG and PNG charts from an existing summary.json

Usage: ristretto_interpreter_bench plot [OPTIONS] <RESULTS>

Arguments:
  <RESULTS>  Directory containing summary.json

Options:
      --output <PATH>  Write charts elsewhere, preserving the original artifacts
  -h, --help           Print help
";

#[cfg(any(target_os = "macos", target_os = "linux"))]
const REPORT_HELP: &str = "\
Recompute a report from saved metadata.json and raw.jsonl

Usage: ristretto_interpreter_bench report --output <PATH> <RESULTS>

Arguments:
  <RESULTS>  Directory containing metadata.json and raw.jsonl

Options:
      --output <PATH>  Output directory (must be empty)
  -h, --help           Print help
";

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug)]
struct Cli {
    command: Action,
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Debug)]
enum Action {
    /// Build, validate, calibrate and measure both interpreters.
    Run(runner::Options),
    /// Generate SVG and PNG charts from an existing summary.json.
    Plot {
        results: PathBuf,
        output: Option<PathBuf>,
    },
    /// Recompute a report from saved metadata.json and raw.jsonl.
    Report { results: PathBuf, output: PathBuf },
    /// Print help text to stdout.
    Help(&'static str),
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    Cli::try_parse_from(std::env::args_os())?.execute().await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Cli {
    fn try_parse_from<I, T>(arguments: I) -> Result<Self>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString>,
    {
        let raw: Vec<OsString> = arguments.into_iter().map(Into::into).collect();
        let Some(subcommand) = raw.get(1) else {
            return Err(Error::msg(format!("Missing subcommand\n\n{MAIN_HELP}")));
        };
        let rest = raw.get(2..).unwrap_or_default();
        let subcommand = require_utf8(subcommand, "subcommand")?;
        let command = match subcommand {
            "-h" | "--help" | "help" => Action::Help(MAIN_HELP),
            "run" => parse_run(rest)?,
            "plot" => parse_plot(rest)?,
            "report" => parse_report(rest)?,
            other => {
                return Err(Error::msg(format!(
                    "Unknown subcommand '{other}'\n\n{MAIN_HELP}"
                )));
            }
        };
        Ok(Self { command })
    }

    async fn execute(self) -> Result<()> {
        match self.command {
            Action::Run(options) => runner::run(options).await,
            Action::Plot { results, output } => {
                chart::plot(&results, output.as_deref().unwrap_or(&results))
            }
            Action::Report { results, output } => report::replay(&results, &output),
            Action::Help(text) => {
                io::stdout().lock().write_all(text.as_bytes())?;
                Ok(())
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn require_utf8<'a>(value: &'a OsStr, context: &str) -> Result<&'a str> {
    value.to_str().ok_or_else(|| {
        Error::msg(format!(
            "Invalid UTF-8 in {context}: '{}'",
            value.to_string_lossy()
        ))
    })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn next_os<'a>(args: &'a [OsString], index: usize, flag: &str) -> Result<&'a OsStr> {
    args.get(index + 1)
        .map(OsString::as_os_str)
        .ok_or_else(|| Error::msg(format!("Option '{flag}' requires a value")))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_typed<T: FromStr>(value: &str, flag: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    value
        .parse::<T>()
        .map_err(|error| Error::msg(format!("Invalid value '{value}' for '{flag}': {error}")))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_run(args: &[OsString]) -> Result<Action> {
    let mut jdk_home: Option<PathBuf> = None;
    let mut ristretto: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut forks: usize = 5;
    let mut samples: usize = 5;
    let mut warmups: usize = 3;
    let mut target_ms: f64 = 20.0;
    let mut timeout: f64 = 120.0;
    let mut startup_runs: usize = 15;
    let mut seed: u32 = 1729;
    let mut order_seed: u64 = 20_260_912;
    let mut benchmarks: Option<String> = None;
    let mut calibration_from: Option<PathBuf> = None;
    let mut skip_build = false;
    let mut quick = false;

    let mut index = 0;
    while let Some(arg) = args.get(index) {
        let text = require_utf8(arg, "run option")?;
        if matches!(text, "-h" | "--help") {
            return Ok(Action::Help(RUN_HELP));
        }
        if text == "--skip-build" {
            skip_build = true;
            index += 1;
            continue;
        }
        if text == "--quick" {
            quick = true;
            index += 1;
            continue;
        }

        let (flag, inline_value) = match text.split_once('=') {
            Some((name, val)) => (name, Some(val)),
            None => (text, None),
        };
        let step = if inline_value.is_some() { 1 } else { 2 };

        let get_os = || -> Result<OsString> {
            match inline_value {
                Some(val) => Ok(OsString::from(val)),
                None => Ok(next_os(args, index, flag)?.to_os_string()),
            }
        };
        let get_str = || -> Result<&str> {
            match inline_value {
                Some(val) => Ok(val),
                None => require_utf8(next_os(args, index, flag)?, flag),
            }
        };

        match flag {
            "--jdk-home" => jdk_home = Some(PathBuf::from(get_os()?)),
            "--ristretto" => ristretto = Some(PathBuf::from(get_os()?)),
            "--output" => output = Some(PathBuf::from(get_os()?)),
            "--forks" => forks = parse_typed(get_str()?, flag)?,
            "--samples" => samples = parse_typed(get_str()?, flag)?,
            "--warmups" => warmups = parse_typed(get_str()?, flag)?,
            "--target-ms" => target_ms = parse_typed(get_str()?, flag)?,
            "--timeout" => timeout = parse_typed(get_str()?, flag)?,
            "--startup-runs" => startup_runs = parse_typed(get_str()?, flag)?,
            "--seed" => seed = parse_typed(get_str()?, flag)?,
            "--order-seed" => order_seed = parse_typed(get_str()?, flag)?,
            "--benchmarks" => benchmarks = Some(get_str()?.to_owned()),
            "--calibration-from" => calibration_from = Some(PathBuf::from(get_os()?)),
            other => return Err(Error::msg(format!("Unexpected argument '{other}'"))),
        }
        index += step;
    }

    let jdk_home =
        jdk_home.ok_or_else(|| Error::msg("Missing required option '--jdk-home <PATH>'"))?;
    Ok(Action::Run(runner::Options {
        jdk_home,
        ristretto,
        output,
        forks,
        samples,
        warmups,
        target_ms,
        timeout,
        startup_runs,
        seed,
        order_seed,
        benchmarks,
        calibration_from,
        skip_build,
        quick,
    }))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_plot(args: &[OsString]) -> Result<Action> {
    let (results, output, help) = parse_results_and_output(args)?;
    if help {
        return Ok(Action::Help(PLOT_HELP));
    }
    let results = results.ok_or_else(|| Error::msg("Missing required argument '<RESULTS>'"))?;
    Ok(Action::Plot { results, output })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_report(args: &[OsString]) -> Result<Action> {
    let (results, output, help) = parse_results_and_output(args)?;
    if help {
        return Ok(Action::Help(REPORT_HELP));
    }
    let results = results.ok_or_else(|| Error::msg("Missing required argument '<RESULTS>'"))?;
    let output = output.ok_or_else(|| Error::msg("Missing required option '--output <PATH>'"))?;
    Ok(Action::Report { results, output })
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn parse_results_and_output(args: &[OsString]) -> Result<(Option<PathBuf>, Option<PathBuf>, bool)> {
    let mut results: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut after_double_dash = false;
    let mut index = 0;

    while let Some(arg) = args.get(index) {
        if !after_double_dash {
            if arg == "--" {
                after_double_dash = true;
                index += 1;
                continue;
            }
            if let Some(text) = arg.to_str() {
                if matches!(text, "-h" | "--help") {
                    return Ok((None, None, true));
                }
                if text == "--output" {
                    output = Some(PathBuf::from(next_os(args, index, "--output")?));
                    index += 2;
                    continue;
                }
                if let Some(value) = text.strip_prefix("--output=") {
                    output = Some(PathBuf::from(value));
                    index += 1;
                    continue;
                }
                if text.starts_with('-') {
                    return Err(Error::msg(format!("Unexpected option '{text}'")));
                }
            }
        }

        if results.is_some() {
            return Err(Error::msg(format!(
                "Unexpected positional argument '{}'",
                arg.to_string_lossy()
            )));
        }
        results = Some(PathBuf::from(arg));
        index += 1;
    }

    Ok((results, output, false))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[expect(
    clippy::print_stderr,
    reason = "CLI reports unsupported platform on stderr"
)]
fn main() -> std::process::ExitCode {
    eprintln!("This benchmark tool supports macOS and Linux");
    std::process::ExitCode::FAILURE
}
