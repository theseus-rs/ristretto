use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

/// Verbosity mode controlling `jarsigner -verbose[:suboptions]` output.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VerboseMode {
    /// Standard verbose output (`-verbose`).
    #[default]
    Default,
    /// Show every archive entry individually (`-verbose:all`).
    All,
    /// Group archive entries by signer (`-verbose:grouped`).
    Grouped,
    /// Display a concise summary table (`-verbose:summary`).
    Summary,
}

impl VerboseMode {
    /// Return the corresponding `jarsigner` command-line flag.
    #[must_use]
    pub fn as_flag(self) -> &'static str {
        match self {
            Self::Default => "-verbose",
            Self::All => "-verbose:all",
            Self::Grouped => "-verbose:grouped",
            Self::Summary => "-verbose:summary",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ProviderSpec {
    flag: &'static str,
    name_or_class: String,
    arg: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CommonOptions {
    keystore: Option<OsString>,
    store_pass: Option<String>,
    store_type: Option<String>,
    protected_path: bool,
    verbose: Option<VerboseMode>,
    strict: bool,
    debug: bool,
    conf: Option<OsString>,
    provider_name: Option<String>,
    providers: Vec<ProviderSpec>,
    provider_path: Vec<PathBuf>,
    extra_arguments: Vec<OsString>,
}

impl CommonOptions {
    fn append_arguments(&self, arguments: &mut Vec<OsString>) {
        if let Some(keystore) = &self.keystore {
            arguments.push(OsString::from("-keystore"));
            arguments.push(keystore.clone());
        }
        if let Some(store_pass) = &self.store_pass {
            arguments.push(OsString::from("-storepass"));
            arguments.push(OsString::from(store_pass));
        }
        if let Some(store_type) = &self.store_type {
            arguments.push(OsString::from("-storetype"));
            arguments.push(OsString::from(store_type));
        }
        if self.protected_path {
            arguments.push(OsString::from("-protected"));
        }
        if let Some(verbose) = self.verbose {
            arguments.push(OsString::from(verbose.as_flag()));
        }
        if self.strict {
            arguments.push(OsString::from("-strict"));
        }
        if self.debug {
            arguments.push(OsString::from("-debug"));
        }
        if let Some(conf) = &self.conf {
            arguments.push(OsString::from("-conf"));
            arguments.push(conf.clone());
        }
        if let Some(provider_name) = &self.provider_name {
            arguments.push(OsString::from("-providerName"));
            arguments.push(OsString::from(provider_name));
        }
        for provider in &self.providers {
            arguments.push(OsString::from(provider.flag));
            arguments.push(OsString::from(&provider.name_or_class));
            if let Some(arg) = &provider.arg {
                arguments.push(OsString::from("-providerArg"));
                arguments.push(OsString::from(arg));
            }
        }
        if !self.provider_path.is_empty() {
            arguments.push(OsString::from("-providerPath"));
            arguments.push(join_path_list(&self.provider_path));
        }
    }
}

/// Typed, builder-friendly options for signing a JAR archive with `jarsigner`.
///
/// Convert into command-line arguments via [`SignOptions::to_arguments`] or pass directly to
/// [`crate::JarSigner::sign`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SignOptions {
    common: CommonOptions,
    key_pass: Option<String>,
    cert_chain: Option<PathBuf>,
    sig_file: Option<String>,
    signed_jar: Option<PathBuf>,
    digest_alg: Option<String>,
    sig_alg: Option<String>,
    tsa: Option<String>,
    tsa_cert: Option<String>,
    tsa_policy_id: Option<String>,
    tsa_digest_alg: Option<String>,
    internal_sf: bool,
    sections_only: bool,
    jar_file: PathBuf,
    alias: String,
}

impl SignOptions {
    /// Create signing options for `jar_file` using the keystore entry `alias`.
    #[must_use]
    pub fn new(jar_file: impl Into<PathBuf>, alias: impl Into<String>) -> Self {
        Self {
            common: CommonOptions::default(),
            key_pass: None,
            cert_chain: None,
            sig_file: None,
            signed_jar: None,
            digest_alg: None,
            sig_alg: None,
            tsa: None,
            tsa_cert: None,
            tsa_policy_id: None,
            tsa_digest_alg: None,
            internal_sf: false,
            sections_only: false,
            jar_file: jar_file.into(),
            alias: alias.into(),
        }
    }

    /// Set the target JAR file to sign.
    #[must_use]
    pub fn jar_file(mut self, jar_file: impl Into<PathBuf>) -> Self {
        self.jar_file = jar_file.into();
        self
    }

    /// Set the keystore alias of the signing private key.
    #[must_use]
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = alias.into();
        self
    }

    /// Set the keystore file path or URL (`-keystore <url>`).
    #[must_use]
    pub fn keystore(mut self, keystore: impl AsRef<OsStr>) -> Self {
        self.common.keystore = Some(keystore.as_ref().to_os_string());
        self
    }

    /// Set the keystore integrity password (`-storepass <password>`).
    #[must_use]
    pub fn store_pass(mut self, password: impl Into<String>) -> Self {
        self.common.store_pass = Some(password.into());
        self
    }

    /// Set the keystore type (`-storetype <type>`, for example `"PKCS12"` or `"JKS"`).
    #[must_use]
    pub fn store_type(mut self, store_type: impl Into<String>) -> Self {
        self.common.store_type = Some(store_type.into());
        self
    }

    /// Set the private key password if different from the keystore password (`-keypass <password>`).
    #[must_use]
    pub fn key_pass(mut self, password: impl Into<String>) -> Self {
        self.key_pass = Some(password.into());
        self
    }

    /// Indicate that the keystore uses a protected authentication path (`-protected`).
    #[must_use]
    pub fn protected_path(mut self, enabled: bool) -> Self {
        self.common.protected_path = enabled;
        self
    }

    /// Set an alternative certificate chain file (`-certchain <file>`).
    #[must_use]
    pub fn cert_chain(mut self, path: impl Into<PathBuf>) -> Self {
        self.cert_chain = Some(path.into());
        self
    }

    /// Set the base name of the `.SF` and signature block files (`-sigfile <file>`).
    #[must_use]
    pub fn sig_file(mut self, name: impl Into<String>) -> Self {
        self.sig_file = Some(name.into());
        self
    }

    /// Set the output path for the signed JAR (`-signedjar <file>`).
    #[must_use]
    pub fn signed_jar(mut self, path: impl Into<PathBuf>) -> Self {
        self.signed_jar = Some(path.into());
        self
    }

    /// Set the message digest algorithm (`-digestalg <algorithm>`, for example `"SHA-256"`).
    #[must_use]
    pub fn digest_alg(mut self, algorithm: impl Into<String>) -> Self {
        self.digest_alg = Some(algorithm.into());
        self
    }

    /// Set the signature algorithm (`-sigalg <algorithm>`, for example `"SHA256withRSA"`).
    #[must_use]
    pub fn sig_alg(mut self, algorithm: impl Into<String>) -> Self {
        self.sig_alg = Some(algorithm.into());
        self
    }

    /// Set the Timestamping Authority URL (`-tsa <url>`).
    #[must_use]
    pub fn tsa(mut self, url: impl Into<String>) -> Self {
        self.tsa = Some(url.into());
        self
    }

    /// Set the keystore alias of the Timestamping Authority certificate (`-tsacert <alias>`).
    #[must_use]
    pub fn tsa_cert(mut self, alias: impl Into<String>) -> Self {
        self.tsa_cert = Some(alias.into());
        self
    }

    /// Set the Timestamping Authority policy OID (`-tsapolicyid <oid>`).
    #[must_use]
    pub fn tsa_policy_id(mut self, oid: impl Into<String>) -> Self {
        self.tsa_policy_id = Some(oid.into());
        self
    }

    /// Set the digest algorithm used in timestamping requests (`-tsadigestalg <algorithm>`).
    #[must_use]
    pub fn tsa_digest_alg(mut self, algorithm: impl Into<String>) -> Self {
        self.tsa_digest_alg = Some(algorithm.into());
        self
    }

    /// Include the `.SF` file inside the signature block (`-internalsf`).
    #[must_use]
    pub fn internal_sf(mut self, enabled: bool) -> Self {
        self.internal_sf = enabled;
        self
    }

    /// Omit the whole-manifest hash from the `.SF` file (`-sectionsonly`).
    #[must_use]
    pub fn sections_only(mut self, enabled: bool) -> Self {
        self.sections_only = enabled;
        self
    }

    /// Enable or disable standard verbose output (`-verbose`).
    #[must_use]
    pub fn verbose(mut self, enabled: bool) -> Self {
        self.common.verbose = enabled.then_some(VerboseMode::Default);
        self
    }

    /// Set a specific verbose suboption (`-verbose`, `-verbose:all`, `-verbose:grouped`, or
    /// `-verbose:summary`).
    #[must_use]
    pub fn verbose_mode(mut self, mode: VerboseMode) -> Self {
        self.common.verbose = Some(mode);
        self
    }

    /// Treat signer warnings as errors (`-strict`).
    #[must_use]
    pub fn strict(mut self, enabled: bool) -> Self {
        self.common.strict = enabled;
        self
    }

    /// Print stack traces when errors occur (`-debug`).
    #[must_use]
    pub fn debug(mut self, enabled: bool) -> Self {
        self.common.debug = enabled;
        self
    }

    /// Specify a pre-configured options file path or URL (`-conf <url>`).
    #[must_use]
    pub fn conf(mut self, conf: impl AsRef<OsStr>) -> Self {
        self.common.conf = Some(conf.as_ref().to_os_string());
        self
    }

    /// Set the security provider name (`-providerName <name>`).
    #[must_use]
    pub fn provider_name(mut self, name: impl Into<String>) -> Self {
        self.common.provider_name = Some(name.into());
        self
    }

    /// Add a security provider by name (`-addprovider <name> [-providerArg <arg>]`).
    #[must_use]
    pub fn add_provider(mut self, name: impl Into<String>, arg: Option<String>) -> Self {
        self.common.providers.push(ProviderSpec {
            flag: "-addprovider",
            name_or_class: name.into(),
            arg,
        });
        self
    }

    /// Add a security provider by class name (`-providerClass <class> [-providerArg <arg>]`).
    #[must_use]
    pub fn provider_class(mut self, class_name: impl Into<String>, arg: Option<String>) -> Self {
        self.common.providers.push(ProviderSpec {
            flag: "-providerClass",
            name_or_class: class_name.into(),
            arg,
        });
        self
    }

    /// Add an entry to the security provider class path (`-providerPath <list>`).
    #[must_use]
    pub fn provider_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.common.provider_path.push(path.into());
        self
    }

    /// Add multiple entries to the security provider class path (`-providerPath <list>`).
    #[must_use]
    pub fn provider_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.common
            .provider_path
            .extend(paths.into_iter().map(Into::into));
        self
    }

    /// Append an extra raw argument to forward to `jarsigner` before positional arguments.
    #[must_use]
    pub fn extra_argument(mut self, argument: impl Into<OsString>) -> Self {
        self.common.extra_arguments.push(argument.into());
        self
    }

    /// Append multiple extra raw arguments to forward to `jarsigner` before positional arguments.
    #[must_use]
    pub fn extra_arguments<I, S>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.common
            .extra_arguments
            .extend(arguments.into_iter().map(Into::into));
        self
    }

    /// Convert these options into command-line arguments suitable for [`crate::JarSigner::execute`].
    #[must_use]
    pub fn to_arguments(&self) -> Vec<OsString> {
        let mut arguments = Vec::new();
        self.common.append_arguments(&mut arguments);

        if let Some(key_pass) = &self.key_pass {
            arguments.push(OsString::from("-keypass"));
            arguments.push(OsString::from(key_pass));
        }
        if let Some(cert_chain) = &self.cert_chain {
            arguments.push(OsString::from("-certchain"));
            arguments.push(cert_chain.as_os_str().to_os_string());
        }
        if let Some(sig_file) = &self.sig_file {
            arguments.push(OsString::from("-sigfile"));
            arguments.push(OsString::from(sig_file));
        }
        if let Some(signed_jar) = &self.signed_jar {
            arguments.push(OsString::from("-signedjar"));
            arguments.push(signed_jar.as_os_str().to_os_string());
        }
        if let Some(digest_alg) = &self.digest_alg {
            arguments.push(OsString::from("-digestalg"));
            arguments.push(OsString::from(digest_alg));
        }
        if let Some(sig_alg) = &self.sig_alg {
            arguments.push(OsString::from("-sigalg"));
            arguments.push(OsString::from(sig_alg));
        }
        if let Some(tsa) = &self.tsa {
            arguments.push(OsString::from("-tsa"));
            arguments.push(OsString::from(tsa));
        }
        if let Some(tsa_cert) = &self.tsa_cert {
            arguments.push(OsString::from("-tsacert"));
            arguments.push(OsString::from(tsa_cert));
        }
        if let Some(tsa_policy_id) = &self.tsa_policy_id {
            arguments.push(OsString::from("-tsapolicyid"));
            arguments.push(OsString::from(tsa_policy_id));
        }
        if let Some(tsa_digest_alg) = &self.tsa_digest_alg {
            arguments.push(OsString::from("-tsadigestalg"));
            arguments.push(OsString::from(tsa_digest_alg));
        }
        if self.internal_sf {
            arguments.push(OsString::from("-internalsf"));
        }
        if self.sections_only {
            arguments.push(OsString::from("-sectionsonly"));
        }

        arguments.extend(self.common.extra_arguments.iter().cloned());
        arguments.push(self.jar_file.as_os_str().to_os_string());
        arguments.push(OsString::from(&self.alias));

        arguments
    }
}

/// Typed, builder-friendly options for verifying a signed JAR archive with `jarsigner -verify`.
///
/// Convert into command-line arguments via [`VerifyOptions::to_arguments`] or pass directly to
/// [`crate::JarSigner::verify`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifyOptions {
    common: CommonOptions,
    certs: bool,
    rev_check: bool,
    jar_file: PathBuf,
    aliases: Vec<String>,
}

impl VerifyOptions {
    /// Create verification options for `jar_file`.
    #[must_use]
    pub fn new(jar_file: impl Into<PathBuf>) -> Self {
        Self {
            common: CommonOptions::default(),
            certs: false,
            rev_check: false,
            jar_file: jar_file.into(),
            aliases: Vec::new(),
        }
    }

    /// Set the target JAR file to verify.
    #[must_use]
    pub fn jar_file(mut self, jar_file: impl Into<PathBuf>) -> Self {
        self.jar_file = jar_file.into();
        self
    }

    /// Add an expected signer alias to check against the keystore (`[alias...]`).
    #[must_use]
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.aliases.push(alias.into());
        self
    }

    /// Add multiple expected signer aliases to check against the keystore (`[alias...]`).
    #[must_use]
    pub fn aliases<I, S>(mut self, aliases: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.aliases.extend(aliases.into_iter().map(Into::into));
        self
    }

    /// Set the keystore file path or URL (`-keystore <url>`).
    #[must_use]
    pub fn keystore(mut self, keystore: impl AsRef<OsStr>) -> Self {
        self.common.keystore = Some(keystore.as_ref().to_os_string());
        self
    }

    /// Set the keystore integrity password (`-storepass <password>`).
    #[must_use]
    pub fn store_pass(mut self, password: impl Into<String>) -> Self {
        self.common.store_pass = Some(password.into());
        self
    }

    /// Set the keystore type (`-storetype <type>`, for example `"PKCS12"` or `"JKS"`).
    #[must_use]
    pub fn store_type(mut self, store_type: impl Into<String>) -> Self {
        self.common.store_type = Some(store_type.into());
        self
    }

    /// Indicate that the keystore uses a protected authentication path (`-protected`).
    #[must_use]
    pub fn protected_path(mut self, enabled: bool) -> Self {
        self.common.protected_path = enabled;
        self
    }

    /// Enable or disable standard verbose output (`-verbose`).
    #[must_use]
    pub fn verbose(mut self, enabled: bool) -> Self {
        self.common.verbose = enabled.then_some(VerboseMode::Default);
        self
    }

    /// Set a specific verbose suboption (`-verbose`, `-verbose:all`, `-verbose:grouped`, or
    /// `-verbose:summary`).
    #[must_use]
    pub fn verbose_mode(mut self, mode: VerboseMode) -> Self {
        self.common.verbose = Some(mode);
        self
    }

    /// Display certificate details when verifying with verbose output (`-certs`).
    #[must_use]
    pub fn certs(mut self, enabled: bool) -> Self {
        self.certs = enabled;
        self
    }

    /// Enable certificate revocation checking (`-revCheck`).
    #[must_use]
    pub fn rev_check(mut self, enabled: bool) -> Self {
        self.rev_check = enabled;
        self
    }

    /// Treat verification warnings as errors (`-strict`).
    #[must_use]
    pub fn strict(mut self, enabled: bool) -> Self {
        self.common.strict = enabled;
        self
    }

    /// Print stack traces when errors occur (`-debug`).
    #[must_use]
    pub fn debug(mut self, enabled: bool) -> Self {
        self.common.debug = enabled;
        self
    }

    /// Specify a pre-configured options file path or URL (`-conf <url>`).
    #[must_use]
    pub fn conf(mut self, conf: impl AsRef<OsStr>) -> Self {
        self.common.conf = Some(conf.as_ref().to_os_string());
        self
    }

    /// Set the security provider name (`-providerName <name>`).
    #[must_use]
    pub fn provider_name(mut self, name: impl Into<String>) -> Self {
        self.common.provider_name = Some(name.into());
        self
    }

    /// Add a security provider by name (`-addprovider <name> [-providerArg <arg>]`).
    #[must_use]
    pub fn add_provider(mut self, name: impl Into<String>, arg: Option<String>) -> Self {
        self.common.providers.push(ProviderSpec {
            flag: "-addprovider",
            name_or_class: name.into(),
            arg,
        });
        self
    }

    /// Add a security provider by class name (`-providerClass <class> [-providerArg <arg>]`).
    #[must_use]
    pub fn provider_class(mut self, class_name: impl Into<String>, arg: Option<String>) -> Self {
        self.common.providers.push(ProviderSpec {
            flag: "-providerClass",
            name_or_class: class_name.into(),
            arg,
        });
        self
    }

    /// Add an entry to the security provider class path (`-providerPath <list>`).
    #[must_use]
    pub fn provider_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.common.provider_path.push(path.into());
        self
    }

    /// Add multiple entries to the security provider class path (`-providerPath <list>`).
    #[must_use]
    pub fn provider_paths<I, P>(mut self, paths: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.common
            .provider_path
            .extend(paths.into_iter().map(Into::into));
        self
    }

    /// Append an extra raw argument to forward to `jarsigner` before positional arguments.
    #[must_use]
    pub fn extra_argument(mut self, argument: impl Into<OsString>) -> Self {
        self.common.extra_arguments.push(argument.into());
        self
    }

    /// Append multiple extra raw arguments to forward to `jarsigner` before positional arguments.
    #[must_use]
    pub fn extra_arguments<I, S>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.common
            .extra_arguments
            .extend(arguments.into_iter().map(Into::into));
        self
    }

    /// Convert these options into command-line arguments suitable for [`crate::JarSigner::execute`].
    #[must_use]
    pub fn to_arguments(&self) -> Vec<OsString> {
        let mut arguments = vec![OsString::from("-verify")];
        self.common.append_arguments(&mut arguments);

        if self.certs {
            arguments.push(OsString::from("-certs"));
        }
        if self.rev_check {
            arguments.push(OsString::from("-revCheck"));
        }

        arguments.extend(self.common.extra_arguments.iter().cloned());
        arguments.push(self.jar_file.as_os_str().to_os_string());
        arguments.extend(self.aliases.iter().map(OsString::from));

        arguments
    }
}

fn join_path_list(paths: &[PathBuf]) -> OsString {
    #[cfg(not(target_os = "wasi"))]
    if let Ok(joined) = std::env::join_paths(paths) {
        return joined;
    }

    let separator = if cfg!(windows) { ";" } else { ":" };
    let mut joined = OsString::new();
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            joined.push(separator);
        }
        joined.push(path.as_os_str());
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_verbose_mode_flags() {
        assert_eq!("-verbose", VerboseMode::Default.as_flag());
        assert_eq!("-verbose:all", VerboseMode::All.as_flag());
        assert_eq!("-verbose:grouped", VerboseMode::Grouped.as_flag());
        assert_eq!("-verbose:summary", VerboseMode::Summary.as_flag());
        assert_eq!(VerboseMode::Default, VerboseMode::default());
    }

    #[test]
    fn test_sign_options_to_arguments_full() {
        let options = SignOptions::new("app.jar", "myalias")
            .keystore("store.p12")
            .store_pass("changeit")
            .store_type("PKCS12")
            .key_pass("keysecret")
            .protected_path(true)
            .cert_chain("chain.pem")
            .sig_file("MYSIG")
            .signed_jar("app-signed.jar")
            .digest_alg("SHA-256")
            .sig_alg("SHA256withRSA")
            .tsa("http://tsa.example.com")
            .tsa_cert("tsacert")
            .tsa_policy_id("1.2.3.4")
            .tsa_digest_alg("SHA-256")
            .internal_sf(true)
            .sections_only(true)
            .verbose_mode(VerboseMode::Summary)
            .strict(true)
            .debug(true)
            .conf("jarsigner.conf")
            .provider_name("SunJCE")
            .add_provider("SunPKCS11", Some("pkcs11.cfg".to_string()))
            .provider_class("com.example.Provider", Some("arg".to_string()))
            .provider_path("prov1.jar")
            .provider_path("prov2.jar")
            .extra_argument("-storepass:env")
            .extra_argument("MY_PASS");

        let strings: Vec<String> = options
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        let expected_provider_path =
            join_path_list(&[PathBuf::from("prov1.jar"), PathBuf::from("prov2.jar")])
                .to_string_lossy()
                .into_owned();

        assert_eq!(
            vec![
                "-keystore",
                "store.p12",
                "-storepass",
                "changeit",
                "-storetype",
                "PKCS12",
                "-protected",
                "-verbose:summary",
                "-strict",
                "-debug",
                "-conf",
                "jarsigner.conf",
                "-providerName",
                "SunJCE",
                "-addprovider",
                "SunPKCS11",
                "-providerArg",
                "pkcs11.cfg",
                "-providerClass",
                "com.example.Provider",
                "-providerArg",
                "arg",
                "-providerPath",
                &expected_provider_path,
                "-keypass",
                "keysecret",
                "-certchain",
                "chain.pem",
                "-sigfile",
                "MYSIG",
                "-signedjar",
                "app-signed.jar",
                "-digestalg",
                "SHA-256",
                "-sigalg",
                "SHA256withRSA",
                "-tsa",
                "http://tsa.example.com",
                "-tsacert",
                "tsacert",
                "-tsapolicyid",
                "1.2.3.4",
                "-tsadigestalg",
                "SHA-256",
                "-internalsf",
                "-sectionsonly",
                "-storepass:env",
                "MY_PASS",
                "app.jar",
                "myalias",
            ],
            strings
        );
    }

    #[test]
    fn test_verify_options_to_arguments_full() {
        let options = VerifyOptions::new("signed.jar")
            .keystore("store.jks")
            .store_pass("changeit")
            .store_type("JKS")
            .protected_path(true)
            .verbose(true)
            .certs(true)
            .rev_check(true)
            .strict(true)
            .debug(true)
            .conf("verify.conf")
            .provider_name("SUN")
            .add_provider("SunEC", None)
            .provider_class("com.example.MyProv", None)
            .provider_paths(["p1.jar", "p2.jar"])
            .extra_arguments(["-J-Dunused=1"])
            .alias("signer1")
            .aliases(["signer2", "signer3"]);

        let strings: Vec<String> = options
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        let expected_provider_path =
            join_path_list(&[PathBuf::from("p1.jar"), PathBuf::from("p2.jar")])
                .to_string_lossy()
                .into_owned();

        assert_eq!(
            vec![
                "-verify",
                "-keystore",
                "store.jks",
                "-storepass",
                "changeit",
                "-storetype",
                "JKS",
                "-protected",
                "-verbose",
                "-strict",
                "-debug",
                "-conf",
                "verify.conf",
                "-providerName",
                "SUN",
                "-addprovider",
                "SunEC",
                "-providerClass",
                "com.example.MyProv",
                "-providerPath",
                &expected_provider_path,
                "-certs",
                "-revCheck",
                "-J-Dunused=1",
                "signed.jar",
                "signer1",
                "signer2",
                "signer3",
            ],
            strings
        );
    }

    #[test]
    fn test_sign_and_verify_override_setters() {
        let sign = SignOptions::new("old.jar", "old")
            .jar_file("new.jar")
            .alias("new")
            .verbose(true)
            .verbose(false)
            .provider_paths(["a.jar"])
            .extra_arguments(["-debug"]);
        let sign_args: Vec<String> = sign
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            vec!["-providerPath", "a.jar", "-debug", "new.jar", "new"],
            sign_args
        );

        let verify = VerifyOptions::new("old.jar")
            .jar_file("new.jar")
            .verbose_mode(VerboseMode::Grouped)
            .provider_path("single.jar")
            .extra_argument("-debug");
        let verify_args: Vec<String> = verify
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            vec![
                "-verify",
                "-verbose:grouped",
                "-providerPath",
                "single.jar",
                "-debug",
                "new.jar",
            ],
            verify_args
        );
    }

    #[test]
    fn test_join_path_list_fallback_when_env_join_paths_fails() {
        let disallowed = if cfg!(windows) { "\"" } else { ":" };
        let separator = if cfg!(windows) { ";" } else { ":" };
        let first = format!("a{disallowed}b");
        let second = format!("c{disallowed}d");
        let joined = join_path_list(&[PathBuf::from(&first), PathBuf::from(&second)]);
        assert_eq!(
            OsString::from(format!("{first}{separator}{second}")),
            joined
        );
    }
}
