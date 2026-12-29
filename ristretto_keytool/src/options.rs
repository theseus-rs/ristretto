use std::ffi::OsString;
use std::path::PathBuf;

/// Primary `keytool` command to execute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyToolCommand {
    /// Generates a certificate signing request (`-certreq`).
    CertReq,
    /// Changes an entry's alias (`-changealias`).
    ChangeAlias,
    /// Deletes an entry (`-delete`).
    Delete,
    /// Exports a certificate (`-exportcert`).
    ExportCert,
    /// Generates a certificate from a certificate request (`-gencert`).
    GenCert,
    /// Generates a key pair and self-signed certificate (`-genkeypair`).
    GenKeyPair,
    /// Generates a secret key (`-genseckey`).
    GenSecKey,
    /// Imports a certificate or certificate chain (`-importcert`).
    ImportCert,
    /// Imports one or all entries from another keystore (`-importkeystore`).
    ImportKeyStore,
    /// Imports a password (`-importpass`).
    ImportPass,
    /// Changes the key password of an entry (`-keypasswd`).
    KeyPasswd,
    /// Lists entries in a keystore (`-list`).
    List,
    /// Prints the content of a certificate (`-printcert`).
    PrintCert,
    /// Prints the content of a certificate request (`-printcertreq`).
    PrintCertReq,
    /// Prints the content of a CRL file (`-printcrl`).
    PrintCrl,
    /// Displays security-related information (`-showinfo`).
    ShowInfo,
    /// Changes the store password of a keystore (`-storepasswd`).
    StorePasswd,
    /// Prints the program version (`-version`).
    Version,
}

impl KeyToolCommand {
    /// Return the corresponding `keytool` command-line flag.
    #[must_use]
    pub fn as_flag(self) -> &'static str {
        match self {
            Self::CertReq => "-certreq",
            Self::ChangeAlias => "-changealias",
            Self::Delete => "-delete",
            Self::ExportCert => "-exportcert",
            Self::GenCert => "-gencert",
            Self::GenKeyPair => "-genkeypair",
            Self::GenSecKey => "-genseckey",
            Self::ImportCert => "-importcert",
            Self::ImportKeyStore => "-importkeystore",
            Self::ImportPass => "-importpass",
            Self::KeyPasswd => "-keypasswd",
            Self::List => "-list",
            Self::PrintCert => "-printcert",
            Self::PrintCertReq => "-printcertreq",
            Self::PrintCrl => "-printcrl",
            Self::ShowInfo => "-showinfo",
            Self::StorePasswd => "-storepasswd",
            Self::Version => "-version",
        }
    }
}

/// Typed, builder-friendly options for invoking `keytool`.
///
/// Convert into command-line arguments via [`KeyToolOptions::to_arguments`] or pass directly to
/// [`crate::KeyTool::execute_with_options`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "models independent OpenJDK keytool boolean flags directly"
)]
pub struct KeyToolOptions {
    command: Option<KeyToolCommand>,
    keystore: Option<PathBuf>,
    storepass: Option<String>,
    storetype: Option<String>,
    alias: Option<String>,
    destalias: Option<String>,
    dname: Option<String>,
    keyalg: Option<String>,
    keysize: Option<u32>,
    groupname: Option<String>,
    sigalg: Option<String>,
    validity: Option<u64>,
    keypass: Option<String>,
    new_password: Option<String>,
    file: Option<PathBuf>,
    infile: Option<PathBuf>,
    outfile: Option<PathBuf>,
    srckeystore: Option<PathBuf>,
    destkeystore: Option<PathBuf>,
    srcstorepass: Option<String>,
    deststorepass: Option<String>,
    srcstoretype: Option<String>,
    deststoretype: Option<String>,
    srcalias: Option<String>,
    extensions: Vec<String>,
    conf: Option<PathBuf>,
    rfc: bool,
    verbose: bool,
    noprompt: bool,
    trustcacerts: bool,
    tls: bool,
    extra_arguments: Vec<OsString>,
}

impl KeyToolOptions {
    /// Create a new empty set of `keytool` options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create options pre-configured with `-genkeypair`.
    #[must_use]
    pub fn genkeypair() -> Self {
        Self::new().command(KeyToolCommand::GenKeyPair)
    }

    /// Create options pre-configured with `-list`.
    #[must_use]
    pub fn list() -> Self {
        Self::new().command(KeyToolCommand::List)
    }

    /// Create options pre-configured with `-exportcert`.
    #[must_use]
    pub fn exportcert() -> Self {
        Self::new().command(KeyToolCommand::ExportCert)
    }

    /// Create options pre-configured with `-importcert`.
    #[must_use]
    pub fn importcert() -> Self {
        Self::new().command(KeyToolCommand::ImportCert)
    }

    /// Create options pre-configured with `-certreq`.
    #[must_use]
    pub fn certreq() -> Self {
        Self::new().command(KeyToolCommand::CertReq)
    }

    /// Create options pre-configured with `-gencert`.
    #[must_use]
    pub fn gencert() -> Self {
        Self::new().command(KeyToolCommand::GenCert)
    }

    /// Create options pre-configured with `-delete`.
    #[must_use]
    pub fn delete() -> Self {
        Self::new().command(KeyToolCommand::Delete)
    }

    /// Create options pre-configured with `-changealias`.
    #[must_use]
    pub fn changealias() -> Self {
        Self::new().command(KeyToolCommand::ChangeAlias)
    }

    /// Create options pre-configured with `-storepasswd`.
    #[must_use]
    pub fn storepasswd() -> Self {
        Self::new().command(KeyToolCommand::StorePasswd)
    }

    /// Create options pre-configured with `-keypasswd`.
    #[must_use]
    pub fn keypasswd() -> Self {
        Self::new().command(KeyToolCommand::KeyPasswd)
    }

    /// Create options pre-configured with `-importkeystore`.
    #[must_use]
    pub fn importkeystore() -> Self {
        Self::new().command(KeyToolCommand::ImportKeyStore)
    }

    /// Create options pre-configured with `-genseckey`.
    #[must_use]
    pub fn genseckey() -> Self {
        Self::new().command(KeyToolCommand::GenSecKey)
    }

    /// Create options pre-configured with `-printcert`.
    #[must_use]
    pub fn printcert() -> Self {
        Self::new().command(KeyToolCommand::PrintCert)
    }

    /// Create options pre-configured with `-printcertreq`.
    #[must_use]
    pub fn printcertreq() -> Self {
        Self::new().command(KeyToolCommand::PrintCertReq)
    }

    /// Create options pre-configured with `-printcrl`.
    #[must_use]
    pub fn printcrl() -> Self {
        Self::new().command(KeyToolCommand::PrintCrl)
    }

    /// Create options pre-configured with `-showinfo`.
    #[must_use]
    pub fn showinfo() -> Self {
        Self::new().command(KeyToolCommand::ShowInfo)
    }

    /// Create options pre-configured with `-version`.
    #[must_use]
    pub fn version() -> Self {
        Self::new().command(KeyToolCommand::Version)
    }

    /// Set the primary `keytool` command.
    #[must_use]
    pub fn command(mut self, command: KeyToolCommand) -> Self {
        self.command = Some(command);
        self
    }

    /// Set the keystore file path (`-keystore <keystore>`).
    #[must_use]
    pub fn keystore(mut self, path: impl Into<PathBuf>) -> Self {
        self.keystore = Some(path.into());
        self
    }

    /// Set the keystore password (`-storepass <arg>`).
    #[must_use]
    pub fn storepass(mut self, password: impl Into<String>) -> Self {
        self.storepass = Some(password.into());
        self
    }

    /// Set the keystore type such as `PKCS12` or `JKS` (`-storetype <type>`).
    #[must_use]
    pub fn storetype(mut self, storetype: impl Into<String>) -> Self {
        self.storetype = Some(storetype.into());
        self
    }

    /// Set the entry alias (`-alias <alias>`).
    #[must_use]
    pub fn alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    /// Set the destination entry alias (`-destalias <alias>`).
    #[must_use]
    pub fn destalias(mut self, destalias: impl Into<String>) -> Self {
        self.destalias = Some(destalias.into());
        self
    }

    /// Set the X.500 distinguished name (`-dname <name>`).
    #[must_use]
    pub fn dname(mut self, dname: impl Into<String>) -> Self {
        self.dname = Some(dname.into());
        self
    }

    /// Set the key algorithm name such as `RSA`, `EC`, or `AES` (`-keyalg <alg>`).
    #[must_use]
    pub fn keyalg(mut self, keyalg: impl Into<String>) -> Self {
        self.keyalg = Some(keyalg.into());
        self
    }

    /// Set the key bit size (`-keysize <size>`).
    #[must_use]
    pub fn keysize(mut self, keysize: u32) -> Self {
        self.keysize = Some(keysize);
        self
    }

    /// Set the group or elliptic curve name such as `secp256r1` (`-groupname <name>`).
    #[must_use]
    pub fn groupname(mut self, groupname: impl Into<String>) -> Self {
        self.groupname = Some(groupname.into());
        self
    }

    /// Set the signature algorithm name such as `SHA256withRSA` (`-sigalg <alg>`).
    #[must_use]
    pub fn sigalg(mut self, sigalg: impl Into<String>) -> Self {
        self.sigalg = Some(sigalg.into());
        self
    }

    /// Set the certificate validity duration in days (`-validity <days>`).
    #[must_use]
    pub fn validity(mut self, days: u64) -> Self {
        self.validity = Some(days);
        self
    }

    /// Set the key password (`-keypass <arg>`).
    #[must_use]
    pub fn keypass(mut self, password: impl Into<String>) -> Self {
        self.keypass = Some(password.into());
        self
    }

    /// Set the replacement password for `-storepasswd` or `-keypasswd` (`-new <arg>`).
    #[must_use]
    pub fn new_password(mut self, password: impl Into<String>) -> Self {
        self.new_password = Some(password.into());
        self
    }

    /// Set the input or output file path (`-file <file>`).
    #[must_use]
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.file = Some(path.into());
        self
    }

    /// Set the input file path for commands such as `-gencert` (`-infile <file>`).
    #[must_use]
    pub fn infile(mut self, path: impl Into<PathBuf>) -> Self {
        self.infile = Some(path.into());
        self
    }

    /// Set the output file path for commands such as `-gencert` (`-outfile <file>`).
    #[must_use]
    pub fn outfile(mut self, path: impl Into<PathBuf>) -> Self {
        self.outfile = Some(path.into());
        self
    }

    /// Set the source keystore path for `-importkeystore` (`-srckeystore <keystore>`).
    #[must_use]
    pub fn srckeystore(mut self, path: impl Into<PathBuf>) -> Self {
        self.srckeystore = Some(path.into());
        self
    }

    /// Set the destination keystore path for `-importkeystore` (`-destkeystore <keystore>`).
    #[must_use]
    pub fn destkeystore(mut self, path: impl Into<PathBuf>) -> Self {
        self.destkeystore = Some(path.into());
        self
    }

    /// Set the source keystore password (`-srcstorepass <arg>`).
    #[must_use]
    pub fn srcstorepass(mut self, password: impl Into<String>) -> Self {
        self.srcstorepass = Some(password.into());
        self
    }

    /// Set the destination keystore password (`-deststorepass <arg>`).
    #[must_use]
    pub fn deststorepass(mut self, password: impl Into<String>) -> Self {
        self.deststorepass = Some(password.into());
        self
    }

    /// Set the source keystore type (`-srcstoretype <type>`).
    #[must_use]
    pub fn srcstoretype(mut self, storetype: impl Into<String>) -> Self {
        self.srcstoretype = Some(storetype.into());
        self
    }

    /// Set the destination keystore type (`-deststoretype <type>`).
    #[must_use]
    pub fn deststoretype(mut self, storetype: impl Into<String>) -> Self {
        self.deststoretype = Some(storetype.into());
        self
    }

    /// Set the source alias for `-importkeystore` (`-srcalias <alias>`).
    #[must_use]
    pub fn srcalias(mut self, alias: impl Into<String>) -> Self {
        self.srcalias = Some(alias.into());
        self
    }

    /// Add an X.509 certificate extension (`-ext <value>`).
    #[must_use]
    pub fn ext(mut self, extension: impl Into<String>) -> Self {
        self.extensions.push(extension.into());
        self
    }

    /// Specify a pre-configured options file path (`-conf <url>`).
    #[must_use]
    pub fn conf(mut self, path: impl Into<PathBuf>) -> Self {
        self.conf = Some(path.into());
        self
    }

    /// Output certificates in RFC 1421 PEM format (`-rfc`).
    #[must_use]
    pub fn rfc(mut self, enabled: bool) -> Self {
        self.rfc = enabled;
        self
    }

    /// Enable verbose output (`-v`).
    #[must_use]
    pub fn verbose(mut self, enabled: bool) -> Self {
        self.verbose = enabled;
        self
    }

    /// Do not prompt for interactive confirmation (`-noprompt`).
    #[must_use]
    pub fn noprompt(mut self, enabled: bool) -> Self {
        self.noprompt = enabled;
        self
    }

    /// Trust certificates from `cacerts` (`-trustcacerts`).
    #[must_use]
    pub fn trustcacerts(mut self, enabled: bool) -> Self {
        self.trustcacerts = enabled;
        self
    }

    /// Display TLS configuration information with `-showinfo` (`-tls`).
    #[must_use]
    pub fn tls(mut self, enabled: bool) -> Self {
        self.tls = enabled;
        self
    }

    /// Append an extra raw argument to forward to `keytool`.
    #[must_use]
    pub fn extra_argument(mut self, argument: impl Into<OsString>) -> Self {
        self.extra_arguments.push(argument.into());
        self
    }

    /// Append multiple extra raw arguments to forward to `keytool`.
    #[must_use]
    pub fn extra_arguments<I, S>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<OsString>,
    {
        self.extra_arguments
            .extend(arguments.into_iter().map(Into::into));
        self
    }

    /// Convert these options into command-line arguments suitable for [`crate::KeyTool::execute`].
    #[must_use]
    pub fn to_arguments(&self) -> Vec<OsString> {
        let mut arguments = Vec::new();

        if let Some(command) = self.command {
            arguments.push(OsString::from(command.as_flag()));
        }
        push_path_option(&mut arguments, "-keystore", self.keystore.as_ref());
        push_string_option(&mut arguments, "-storepass", self.storepass.as_ref());
        push_string_option(&mut arguments, "-storetype", self.storetype.as_ref());
        push_string_option(&mut arguments, "-alias", self.alias.as_ref());
        push_string_option(&mut arguments, "-destalias", self.destalias.as_ref());
        push_string_option(&mut arguments, "-dname", self.dname.as_ref());
        push_string_option(&mut arguments, "-keyalg", self.keyalg.as_ref());
        if let Some(keysize) = self.keysize {
            arguments.push(OsString::from("-keysize"));
            arguments.push(OsString::from(keysize.to_string()));
        }
        push_string_option(&mut arguments, "-groupname", self.groupname.as_ref());
        push_string_option(&mut arguments, "-sigalg", self.sigalg.as_ref());
        if let Some(validity) = self.validity {
            arguments.push(OsString::from("-validity"));
            arguments.push(OsString::from(validity.to_string()));
        }
        push_string_option(&mut arguments, "-keypass", self.keypass.as_ref());
        push_string_option(&mut arguments, "-new", self.new_password.as_ref());
        push_path_option(&mut arguments, "-file", self.file.as_ref());
        push_path_option(&mut arguments, "-infile", self.infile.as_ref());
        push_path_option(&mut arguments, "-outfile", self.outfile.as_ref());
        push_path_option(&mut arguments, "-srckeystore", self.srckeystore.as_ref());
        push_path_option(&mut arguments, "-destkeystore", self.destkeystore.as_ref());
        push_string_option(&mut arguments, "-srcstorepass", self.srcstorepass.as_ref());
        push_string_option(
            &mut arguments,
            "-deststorepass",
            self.deststorepass.as_ref(),
        );
        push_string_option(&mut arguments, "-srcstoretype", self.srcstoretype.as_ref());
        push_string_option(
            &mut arguments,
            "-deststoretype",
            self.deststoretype.as_ref(),
        );
        push_string_option(&mut arguments, "-srcalias", self.srcalias.as_ref());
        for extension in &self.extensions {
            arguments.push(OsString::from("-ext"));
            arguments.push(OsString::from(extension));
        }
        push_path_option(&mut arguments, "-conf", self.conf.as_ref());

        if self.rfc {
            arguments.push(OsString::from("-rfc"));
        }
        if self.verbose {
            arguments.push(OsString::from("-v"));
        }
        if self.noprompt {
            arguments.push(OsString::from("-noprompt"));
        }
        if self.trustcacerts {
            arguments.push(OsString::from("-trustcacerts"));
        }
        if self.tls {
            arguments.push(OsString::from("-tls"));
        }

        arguments.extend(self.extra_arguments.iter().cloned());
        arguments
    }
}

fn push_string_option(arguments: &mut Vec<OsString>, flag: &str, value: Option<&String>) {
    if let Some(value) = value {
        arguments.push(OsString::from(flag));
        arguments.push(OsString::from(value));
    }
}

fn push_path_option(arguments: &mut Vec<OsString>, flag: &str, value: Option<&PathBuf>) {
    if let Some(value) = value {
        arguments.push(OsString::from(flag));
        arguments.push(value.as_os_str().to_os_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_flags() {
        assert_eq!("-certreq", KeyToolCommand::CertReq.as_flag());
        assert_eq!("-changealias", KeyToolCommand::ChangeAlias.as_flag());
        assert_eq!("-delete", KeyToolCommand::Delete.as_flag());
        assert_eq!("-exportcert", KeyToolCommand::ExportCert.as_flag());
        assert_eq!("-gencert", KeyToolCommand::GenCert.as_flag());
        assert_eq!("-genkeypair", KeyToolCommand::GenKeyPair.as_flag());
        assert_eq!("-genseckey", KeyToolCommand::GenSecKey.as_flag());
        assert_eq!("-importcert", KeyToolCommand::ImportCert.as_flag());
        assert_eq!("-importkeystore", KeyToolCommand::ImportKeyStore.as_flag());
        assert_eq!("-importpass", KeyToolCommand::ImportPass.as_flag());
        assert_eq!("-keypasswd", KeyToolCommand::KeyPasswd.as_flag());
        assert_eq!("-list", KeyToolCommand::List.as_flag());
        assert_eq!("-printcert", KeyToolCommand::PrintCert.as_flag());
        assert_eq!("-printcertreq", KeyToolCommand::PrintCertReq.as_flag());
        assert_eq!("-printcrl", KeyToolCommand::PrintCrl.as_flag());
        assert_eq!("-showinfo", KeyToolCommand::ShowInfo.as_flag());
        assert_eq!("-storepasswd", KeyToolCommand::StorePasswd.as_flag());
        assert_eq!("-version", KeyToolCommand::Version.as_flag());
    }

    #[test]
    fn test_command_constructors() {
        assert_eq!(Vec::<OsString>::new(), KeyToolOptions::new().to_arguments());
        assert_eq!(
            vec![OsString::from("-genkeypair")],
            KeyToolOptions::genkeypair().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-list")],
            KeyToolOptions::list().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-exportcert")],
            KeyToolOptions::exportcert().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-importcert")],
            KeyToolOptions::importcert().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-certreq")],
            KeyToolOptions::certreq().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-gencert")],
            KeyToolOptions::gencert().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-delete")],
            KeyToolOptions::delete().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-changealias")],
            KeyToolOptions::changealias().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-storepasswd")],
            KeyToolOptions::storepasswd().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-keypasswd")],
            KeyToolOptions::keypasswd().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-importkeystore")],
            KeyToolOptions::importkeystore().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-genseckey")],
            KeyToolOptions::genseckey().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-printcert")],
            KeyToolOptions::printcert().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-printcertreq")],
            KeyToolOptions::printcertreq().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-printcrl")],
            KeyToolOptions::printcrl().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-showinfo")],
            KeyToolOptions::showinfo().to_arguments()
        );
        assert_eq!(
            vec![OsString::from("-version")],
            KeyToolOptions::version().to_arguments()
        );
    }

    #[test]
    fn test_options_to_arguments_keypair_and_cert() {
        let options = KeyToolOptions::genkeypair()
            .keystore("keystore.p12")
            .storepass("changeit")
            .storetype("PKCS12")
            .alias("server")
            .destalias("server2")
            .dname("CN=example.com, O=Example")
            .keyalg("RSA")
            .keysize(2048)
            .groupname("secp256r1")
            .sigalg("SHA256withRSA")
            .validity(365)
            .keypass("keypass")
            .new_password("newpass")
            .file("cert.pem")
            .infile("req.csr")
            .outfile("signed.pem")
            .ext("SAN=dns:example.com")
            .ext("BC=ca:false")
            .conf("/tmp/keytool.conf");

        let strings: Vec<String> = options
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert_eq!(
            vec![
                "-genkeypair",
                "-keystore",
                "keystore.p12",
                "-storepass",
                "changeit",
                "-storetype",
                "PKCS12",
                "-alias",
                "server",
                "-destalias",
                "server2",
                "-dname",
                "CN=example.com, O=Example",
                "-keyalg",
                "RSA",
                "-keysize",
                "2048",
                "-groupname",
                "secp256r1",
                "-sigalg",
                "SHA256withRSA",
                "-validity",
                "365",
                "-keypass",
                "keypass",
                "-new",
                "newpass",
                "-file",
                "cert.pem",
                "-infile",
                "req.csr",
                "-outfile",
                "signed.pem",
                "-ext",
                "SAN=dns:example.com",
                "-ext",
                "BC=ca:false",
                "-conf",
                "/tmp/keytool.conf",
            ],
            strings
        );
    }

    #[test]
    fn test_options_to_arguments_importkeystore_and_flags() {
        let options = KeyToolOptions::importkeystore()
            .srckeystore("src.jks")
            .destkeystore("dest.p12")
            .srcstorepass("srcpass")
            .deststorepass("destpass")
            .srcstoretype("JKS")
            .deststoretype("PKCS12")
            .srcalias("old")
            .rfc(true)
            .verbose(true)
            .noprompt(true)
            .trustcacerts(true)
            .tls(true)
            .extra_argument("-nowarn")
            .extra_arguments(["-startdate", "+1d"]);

        let strings: Vec<String> = options
            .to_arguments()
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        assert_eq!(
            vec![
                "-importkeystore",
                "-srckeystore",
                "src.jks",
                "-destkeystore",
                "dest.p12",
                "-srcstorepass",
                "srcpass",
                "-deststorepass",
                "destpass",
                "-srcstoretype",
                "JKS",
                "-deststoretype",
                "PKCS12",
                "-srcalias",
                "old",
                "-rfc",
                "-v",
                "-noprompt",
                "-trustcacerts",
                "-tls",
                "-nowarn",
                "-startdate",
                "+1d",
            ],
            strings
        );
    }
}
