//! Command-line option parsing for the Ristretto Minecraft example.

use ristretto_vm::parse_memory_size;
use std::env;
use std::path::PathBuf;

/// Default pinned Minecraft Java Edition release.
pub(crate) const DEFAULT_MINECRAFT_VERSION: &str = "1.21.11";
/// Default maximum JVM heap size (`2G`, matching the official Minecraft launcher).
pub(crate) const DEFAULT_MEMORY_SIZE: usize = 2 * 1024 * 1024 * 1024;
/// Environment variable overriding the default game/cache directory (`~/.ristretto/minecraft`).
pub(crate) const MINECRAFT_DIR_ENV: &str = "RISTRETTO_MINECRAFT_DIR";
/// Environment variable supplying an Azure AD application client ID for Microsoft device-code login.
pub(crate) const MSA_CLIENT_ID_ENV: &str = "RISTRETTO_MC_CLIENT_ID";

/// Quick-play launch target supported by modern Minecraft versions (`1.20+`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum QuickPlay {
    /// Load a singleplayer world folder name directly on startup.
    Singleplayer(String),
    /// Connect directly to a multiplayer server (`host` or `host:port`) on startup.
    Multiplayer(String),
}

/// Action selected from CLI flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParseOutcome {
    /// Print CLI help and exit cleanly.
    Help,
    /// Clear cached Microsoft/Minecraft credentials and exit.
    Logout { game_dir: PathBuf },
    /// Download and/or launch Minecraft with the parsed options.
    Run(Options),
}

/// Runtime options for `examples/minecraft`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "CLI launcher exposes independent boolean switches"
)]
pub(crate) struct Options {
    pub(crate) version: String,
    pub(crate) game_dir: PathBuf,
    pub(crate) memory_bytes: usize,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) demo: bool,
    pub(crate) login: bool,
    pub(crate) msa_client_id: Option<String>,
    pub(crate) quick_play: Option<QuickPlay>,
    pub(crate) download_only: bool,
    pub(crate) offline: bool,
    pub(crate) interpreted: bool,
    pub(crate) check_jni: bool,
}

impl Options {
    /// Returns the default directory (`$RISTRETTO_MINECRAFT_DIR` or `~/.ristretto/minecraft`).
    pub(crate) fn default_game_dir() -> Result<PathBuf, String> {
        if let Ok(override_dir) = env::var(MINECRAFT_DIR_ENV) {
            let trimmed = override_dir.trim();
            if !trimmed.is_empty() {
                return Ok(PathBuf::from(trimmed));
            }
        }
        let home = dirs::home_dir()
            .ok_or_else(|| "could not determine home directory (set RISTRETTO_MINECRAFT_DIR or pass --game-dir)".to_string())?;
        Ok(home.join(".ristretto").join("minecraft"))
    }

    /// Returns CLI usage text.
    pub(crate) fn usage() -> &'static str {
        "Usage: minecraft [OPTIONS]\n\n\
         Downloads and runs official Minecraft Java Edition on the embedded Ristretto JVM.\n\
         Runs in official --demo mode by default (no account required).\n\n\
         Options:\n\
           --version <ID>                     Minecraft release version (default: 1.21.11)\n\
           --game-dir <DIR>                   Cache & game directory (default: ~/.ristretto/minecraft or $RISTRETTO_MINECRAFT_DIR)\n\
           --memory <SIZE>                    Maximum JVM heap size, e.g. 2G, 4096M (default: 2G)\n\
           --width <PX>                       Initial window width in pixels\n\
           --height <PX>                      Initial window height in pixels\n\
           --demo                             Force official Minecraft demo mode (default when not logged in)\n\
           --login                            Sign in with a Microsoft account (device-code OAuth) for full play\n\
           --logout                           Delete cached Microsoft/Minecraft credentials and exit\n\
           --msa-client-id <ID>               Azure AD app client ID for --login (or set $RISTRETTO_MC_CLIENT_ID)\n\
           --quick-play-singleplayer <WORLD>  Load a singleplayer world immediately on startup\n\
           --quick-play-multiplayer <ADDR>    Join a multiplayer server (host[:port]) immediately on startup\n\
           --download-only                    Download and verify game files without launching\n\
           --offline                          Launch from local cache without network requests\n\
           --interpreted                      Run the Ristretto VM in interpreted mode instead of JIT\n\
           --check-jni                        Enable -Xcheck:jni validation\n\
           -h, --help                         Print this help message"
    }

    /// Parses options from `std::env::args()`.
    pub(crate) fn parse_env() -> Result<ParseOutcome, String> {
        let env_client_id = env::var(MSA_CLIENT_ID_ENV)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self::parse_args(env::args().skip(1), Self::default_game_dir, env_client_id)
    }

    /// Parses options from an iterator of CLI arguments.
    #[expect(
        clippy::too_many_lines,
        reason = "CLI argument parser handles all launcher options cleanly in one loop"
    )]
    pub(crate) fn parse_args<I, S, F>(
        args: I,
        default_game_dir: F,
        default_msa_client_id: Option<String>,
    ) -> Result<ParseOutcome, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
        F: FnOnce() -> Result<PathBuf, String>,
    {
        let mut version = DEFAULT_MINECRAFT_VERSION.to_string();
        let mut explicit_game_dir: Option<PathBuf> = None;
        let mut memory_bytes = DEFAULT_MEMORY_SIZE;
        let mut width = None;
        let mut height = None;
        let mut demo = false;
        let mut login = false;
        let mut msa_client_id = default_msa_client_id;
        let mut quick_play = None;
        let mut download_only = false;
        let mut offline = false;
        let mut interpreted = false;
        let mut check_jni = false;
        let mut logout = false;

        let mut iter = args.into_iter().map(|arg| arg.as_ref().to_string());
        while let Some(arg) = iter.next() {
            match arg.as_str() {
                "-h" | "--help" => return Ok(ParseOutcome::Help),
                "--demo" => demo = true,
                "--login" => login = true,
                "--logout" => logout = true,
                "--download-only" => download_only = true,
                "--offline" => offline = true,
                "--interpreted" => interpreted = true,
                "--check-jni" => check_jni = true,
                "--version" => {
                    let value = next_value(&mut iter, "--version")?;
                    if value.trim().is_empty() {
                        return Err("--version must not be empty".to_string());
                    }
                    version = value;
                }
                "--game-dir" => {
                    let value = next_value(&mut iter, "--game-dir")?;
                    if value.trim().is_empty() {
                        return Err("--game-dir must not be empty".to_string());
                    }
                    explicit_game_dir = Some(PathBuf::from(value));
                }
                "--memory" => {
                    let value = next_value(&mut iter, "--memory")?;
                    let bytes = parse_memory_size(&value)
                        .map_err(|error| format!("invalid --memory '{value}': {error}"))?;
                    if bytes == 0 {
                        return Err("--memory must be greater than zero".to_string());
                    }
                    memory_bytes = bytes;
                }
                "--width" => {
                    let value = next_value(&mut iter, "--width")?;
                    let px = value
                        .parse::<u32>()
                        .map_err(|error| format!("invalid --width '{value}': {error}"))?;
                    if px == 0 {
                        return Err("--width must be greater than zero".to_string());
                    }
                    width = Some(px);
                }
                "--height" => {
                    let value = next_value(&mut iter, "--height")?;
                    let px = value
                        .parse::<u32>()
                        .map_err(|error| format!("invalid --height '{value}': {error}"))?;
                    if px == 0 {
                        return Err("--height must be greater than zero".to_string());
                    }
                    height = Some(px);
                }
                "--msa-client-id" => {
                    let value = next_value(&mut iter, "--msa-client-id")?;
                    if value.trim().is_empty() {
                        return Err("--msa-client-id must not be empty".to_string());
                    }
                    msa_client_id = Some(value);
                }
                "--quick-play-singleplayer" => {
                    let value = next_value(&mut iter, "--quick-play-singleplayer")?;
                    if quick_play.is_some() {
                        return Err(
                            "--quick-play-singleplayer and --quick-play-multiplayer are mutually exclusive"
                                .to_string(),
                        );
                    }
                    quick_play = Some(QuickPlay::Singleplayer(value));
                }
                "--quick-play-multiplayer" => {
                    let value = next_value(&mut iter, "--quick-play-multiplayer")?;
                    if quick_play.is_some() {
                        return Err(
                            "--quick-play-singleplayer and --quick-play-multiplayer are mutually exclusive"
                                .to_string(),
                        );
                    }
                    quick_play = Some(QuickPlay::Multiplayer(value));
                }
                other => return Err(format!("unrecognized argument: {other}")),
            }
        }

        let game_dir = match explicit_game_dir {
            Some(dir) => dir,
            None => default_game_dir()?,
        };

        if logout {
            return Ok(ParseOutcome::Logout { game_dir });
        }
        if offline && download_only {
            return Err("--offline and --download-only cannot be combined".to_string());
        }
        if offline && login {
            return Err("--offline and --login cannot be combined".to_string());
        }
        if demo && login {
            return Err("--demo and --login cannot be combined".to_string());
        }

        Ok(ParseOutcome::Run(Self {
            version,
            game_dir,
            memory_bytes,
            width,
            height,
            demo,
            login,
            msa_client_id,
            quick_play,
            download_only,
            offline,
            interpreted,
            check_jni,
        }))
    }
}

fn next_value(iter: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    iter.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_applied() -> Result<(), String> {
        let default_dir = PathBuf::from("/tmp/mc-default");
        let dir_for_fn = default_dir.clone();
        let outcome = Options::parse_args(Vec::<&str>::new(), move || Ok(dir_for_fn), None)?;
        let ParseOutcome::Run(opts) = outcome else {
            return Err("expected Run outcome".to_string());
        };
        assert_eq!(opts.version, DEFAULT_MINECRAFT_VERSION);
        assert_eq!(opts.game_dir, default_dir);
        assert_eq!(opts.memory_bytes, DEFAULT_MEMORY_SIZE);
        assert!(!opts.demo);
        assert!(!opts.login);
        assert_eq!(opts.quick_play, None);
        Ok(())
    }

    #[test]
    fn parses_all_flags_and_quick_play() -> Result<(), String> {
        let outcome = Options::parse_args(
            [
                "--version",
                "1.21.4",
                "--game-dir",
                "/tmp/mc",
                "--memory",
                "1G",
                "--width",
                "1280",
                "--height",
                "720",
                "--login",
                "--msa-client-id",
                "client-123",
                "--quick-play-singleplayer",
                "MyWorld",
                "--interpreted",
                "--check-jni",
            ],
            || Err("default_game_dir should not be evaluated when --game-dir is given".to_string()),
            None,
        )?;
        let ParseOutcome::Run(opts) = outcome else {
            return Err("expected Run outcome".to_string());
        };
        assert_eq!(opts.version, "1.21.4");
        assert_eq!(opts.game_dir, PathBuf::from("/tmp/mc"));
        assert_eq!(opts.memory_bytes, 1024 * 1024 * 1024);
        assert_eq!(opts.width, Some(1280));
        assert_eq!(opts.height, Some(720));
        assert!(opts.login);
        assert_eq!(opts.msa_client_id.as_deref(), Some("client-123"));
        assert_eq!(
            opts.quick_play,
            Some(QuickPlay::Singleplayer("MyWorld".to_string()))
        );
        assert!(opts.interpreted);
        assert!(opts.check_jni);
        Ok(())
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn parses_4g_memory_on_64_bit() -> Result<(), String> {
        let outcome =
            Options::parse_args(["--memory", "4G"], || Ok(PathBuf::from("/tmp/mc")), None)?;
        let ParseOutcome::Run(opts) = outcome else {
            return Err("expected Run outcome".to_string());
        };
        assert_eq!(opts.memory_bytes, 4 * 1024 * 1024 * 1024);
        Ok(())
    }

    #[test]
    fn parses_logout_and_help_without_home_dir() -> Result<(), String> {
        let help = Options::parse_args(["--help"], || Err("no home directory".to_string()), None)?;
        assert_eq!(help, ParseOutcome::Help);

        let logout = Options::parse_args(
            ["--game-dir", "/tmp/custom", "--logout"],
            || Err("no home directory".to_string()),
            None,
        )?;
        assert_eq!(
            logout,
            ParseOutcome::Logout {
                game_dir: PathBuf::from("/tmp/custom"),
            }
        );
        Ok(())
    }

    #[test]
    fn rejects_conflicting_and_invalid_flags() {
        let ok_dir = || Ok(PathBuf::from("/tmp/mc"));
        assert!(Options::parse_args(["--demo", "--login"], ok_dir, None).is_err());
        assert!(Options::parse_args(["--offline", "--download-only"], ok_dir, None).is_err());
        assert!(
            Options::parse_args(
                [
                    "--quick-play-singleplayer",
                    "w",
                    "--quick-play-multiplayer",
                    "example.com"
                ],
                ok_dir,
                None
            )
            .is_err()
        );
        assert!(Options::parse_args(["--memory", "0"], ok_dir, None).is_err());
        assert!(Options::parse_args(["--width", "0"], ok_dir, None).is_err());
        assert!(Options::parse_args(["--unknown"], ok_dir, None).is_err());
    }
}
