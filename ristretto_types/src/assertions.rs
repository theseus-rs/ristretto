//! JVM assertion status configuration (`-ea`, `-da`, `-esa`, `-dsa`).

/// Stores VM-wide assertion directives configured from command-line flags or the VM builder.
///
/// Directives follow `HotSpot` / Java SE precedence rules:
/// 1. Exact class match (and enclosing outer class match for nested classes)
/// 2. Most-specific package match (including `None` for the unnamed/default package)
/// 3. Default status (`system_default` for bootstrap/system classes, `user_default` for all other
///    classes)
///
/// When multiple directives target the same class or package, the later directive overrides the
/// earlier one.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AssertionConfiguration {
    user_default: bool,
    system_default: bool,
    class_rules: Vec<(String, bool)>,
    package_rules: Vec<(Option<String>, bool)>,
}

impl AssertionConfiguration {
    /// Creates an empty assertion configuration with assertions disabled by default.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the default assertion status for non-system (user) classes.
    #[must_use]
    pub const fn user_default(&self) -> bool {
        self.user_default
    }

    /// Returns the default assertion status for system (bootstrap) classes.
    #[must_use]
    pub const fn system_default(&self) -> bool {
        self.system_default
    }

    /// Sets the default assertion status for non-system (user) classes (`-ea` / `-da`).
    pub const fn set_user_default(&mut self, enabled: bool) {
        self.user_default = enabled;
    }

    /// Sets the default assertion status for system (bootstrap) classes (`-esa` / `-dsa`).
    pub const fn set_system_default(&mut self, enabled: bool) {
        self.system_default = enabled;
    }

    /// Sets the assertion status for a specific class (`-ea:<class>` / `-da:<class>`).
    ///
    /// Both dot-separated (`com.example.Foo`) and slash-separated (`com/example/Foo`) class names
    /// are accepted and normalized to dot notation.
    pub fn set_class_assertion_status(&mut self, class_name: impl AsRef<str>, enabled: bool) {
        let normalized = normalize_name(class_name.as_ref());
        if let Some((_, existing)) = self
            .class_rules
            .iter_mut()
            .find(|(name, _)| *name == normalized)
        {
            *existing = enabled;
        } else {
            self.class_rules.push((normalized, enabled));
        }
    }

    /// Sets the assertion status for a package tree (`-ea:<pkg>...` / `-da:<pkg>...`).
    ///
    /// Pass `None` (or `Some("")`) to target the unnamed/default package (`-ea:...` / `-da:...`).
    pub fn set_package_assertion_status(&mut self, package_name: Option<&str>, enabled: bool) {
        let normalized = package_name
            .map(normalize_name)
            .map(|name| name.trim_end_matches('.').to_string())
            .filter(|name| !name.is_empty());

        if let Some((_, existing)) = self
            .package_rules
            .iter_mut()
            .find(|(name, _)| *name == normalized)
        {
            *existing = enabled;
        } else {
            self.package_rules.push((normalized, enabled));
        }
    }

    /// Applies an optional `-ea`/`-da` target specifier.
    ///
    /// - `None`: updates the user default (`-ea` / `-da`)
    /// - `Some("...")`: targets the unnamed package (`-ea:...` / `-da:...`)
    /// - `Some("<pkg>...")`: targets the package tree `<pkg>`
    /// - `Some("<class>")`: targets the class `<class>`
    pub fn apply_target(&mut self, target: Option<&str>, enabled: bool) {
        let Some(target) = target else {
            self.set_user_default(enabled);
            return;
        };

        if let Some(prefix) = target.strip_suffix("...") {
            if prefix.is_empty() {
                self.set_package_assertion_status(None, enabled);
            } else {
                self.set_package_assertion_status(Some(prefix), enabled);
            }
        } else if !target.is_empty() {
            self.set_class_assertion_status(target, enabled);
        }
    }

    /// Parses and applies a single JVM CLI assertion flag.
    ///
    /// Recognizes `-ea`, `-enableassertions`, `-da`, `-disableassertions` (with optional
    /// `:<target>`), `-esa`, `-enablesystemassertions`, `-dsa`, and `-disablesystemassertions`.
    /// Returns `true` if `flag` was a valid assertion flag.
    pub fn apply_cli_flag(&mut self, flag: &str) -> bool {
        match flag {
            "-ea" | "-enableassertions" => {
                self.set_user_default(true);
                true
            }
            "-da" | "-disableassertions" => {
                self.set_user_default(false);
                true
            }
            "-esa" | "-enablesystemassertions" => {
                self.set_system_default(true);
                true
            }
            "-dsa" | "-disablesystemassertions" => {
                self.set_system_default(false);
                true
            }
            _ => {
                if let Some(target) = flag
                    .strip_prefix("-ea:")
                    .or_else(|| flag.strip_prefix("-enableassertions:"))
                {
                    self.apply_target(Some(target), true);
                    true
                } else if let Some(target) = flag
                    .strip_prefix("-da:")
                    .or_else(|| flag.strip_prefix("-disableassertions:"))
                {
                    self.apply_target(Some(target), false);
                    true
                } else {
                    false
                }
            }
        }
    }

    /// Returns the ordered, deduplicated class assertion rules (`(dot_class_name, enabled)`).
    #[must_use]
    pub fn class_rules(&self) -> &[(String, bool)] {
        &self.class_rules
    }

    /// Returns the ordered, deduplicated package assertion rules (`(Option<dot_package>, enabled)`).
    ///
    /// A `None` package key represents the unnamed/default package (`-ea:...` / `-da:...`).
    #[must_use]
    pub fn package_rules(&self) -> &[(Option<String>, bool)] {
        &self.package_rules
    }

    /// Resolves the desired assertion status for `class_name`.
    ///
    /// Both internal (`java/lang/String`) and binary (`java.lang.String`) names are accepted.
    #[must_use]
    pub fn desired_assertion_status(&self, class_name: &str, is_system_class: bool) -> bool {
        let normalized = normalize_name(class_name);

        // 1. Exact class match (HotSpot does not strip nested `$` suffixes; javac emits
        //    top-level enclosing class checks directly in `<clinit>`).
        if let Some(enabled) = self.find_class_rule(&normalized) {
            return enabled;
        }

        // 2. Most-specific package match (or unnamed package when the class has no package).
        if let Some((mut package, _)) = normalized.rsplit_once('.') {
            loop {
                if let Some(enabled) = self.find_package_rule(Some(package)) {
                    return enabled;
                }
                let Some((parent, _)) = package.rsplit_once('.') else {
                    break;
                };
                package = parent;
            }
        } else if let Some(enabled) = self.find_package_rule(None) {
            return enabled;
        }

        // 3. Default assertion status.
        if is_system_class {
            self.system_default
        } else {
            self.user_default
        }
    }

    fn find_class_rule(&self, class_name: &str) -> Option<bool> {
        self.class_rules
            .iter()
            .find(|(name, _)| name == class_name)
            .map(|(_, enabled)| *enabled)
    }

    fn find_package_rule(&self, package_name: Option<&str>) -> Option<bool> {
        self.package_rules
            .iter()
            .find(|(name, _)| name.as_deref() == package_name)
            .map(|(_, enabled)| *enabled)
    }
}

fn normalize_name(name: &str) -> String {
    name.replace('/', ".")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_defaults_are_disabled() {
        let config = AssertionConfiguration::new();
        assert!(!config.user_default());
        assert!(!config.system_default());
        assert_eq!(config.class_rules(), []);
        assert_eq!(config.package_rules(), []);
        assert!(!config.desired_assertion_status("com/example/App", false));
        assert!(!config.desired_assertion_status("java/lang/String", true));
    }

    #[test]
    fn test_user_and_system_defaults_are_independent() {
        let mut config = AssertionConfiguration::new();
        assert!(config.apply_cli_flag("-ea"));
        assert!(config.desired_assertion_status("com.example.App", false));
        assert!(!config.desired_assertion_status("java.lang.String", true));

        assert!(config.apply_cli_flag("-esa"));
        assert!(config.desired_assertion_status("java.lang.String", true));

        assert!(config.apply_cli_flag("-da"));
        assert!(!config.desired_assertion_status("com.example.App", false));
        assert!(config.desired_assertion_status("java.lang.String", true));

        assert!(config.apply_cli_flag("-dsa"));
        assert!(!config.desired_assertion_status("java.lang.String", true));
    }

    #[test]
    fn test_specificity_and_later_flag_override() {
        let mut config = AssertionConfiguration::new();
        assert!(config.apply_cli_flag("-ea:com.example..."));
        assert!(config.apply_cli_flag("-da:com.example.sub..."));
        assert!(config.apply_cli_flag("-ea:com.example.sub.Special"));
        assert!(config.apply_cli_flag("-enableassertions:com/example/other/Target"));
        assert!(config.apply_cli_flag("-disableassertions:com.example.other.Target"));

        assert!(config.desired_assertion_status("com/example/Root", false));
        assert!(!config.desired_assertion_status("com/example/sub/Plain", false));
        assert!(config.desired_assertion_status("com/example/sub/Special", false));
        // Nested classes do not inherit a class-level rule via desiredAssertionStatus0;
        // they fall back to their package rule (javac checks the outer class in <clinit>).
        assert!(!config.desired_assertion_status("com/example/sub/Special$Inner", false));
        assert!(!config.desired_assertion_status("com/example/other/Target", false));
        assert!(!config.desired_assertion_status("org/other/Other", false));
    }

    #[test]
    fn test_unnamed_package_rule() {
        let mut config = AssertionConfiguration::new();
        assert!(config.apply_cli_flag("-ea:..."));
        assert_eq!(config.package_rules(), &[(None, true)]);
        assert!(config.desired_assertion_status("TopLevel", false));
        assert!(!config.desired_assertion_status("pkg/Nested", false));

        assert!(config.apply_cli_flag("-da:..."));
        assert_eq!(config.package_rules(), &[(None, false)]);
        assert!(!config.desired_assertion_status("TopLevel", false));
    }

    #[test]
    fn test_unrecognized_flag_returns_false() {
        let mut config = AssertionConfiguration::new();
        assert!(!config.apply_cli_flag("-Xmx1g"));
        assert!(!config.apply_cli_flag("-e"));
        assert!(!config.apply_cli_flag("-eab"));

        // Exercise apply_target(None, ...), empty target, and long CLI flag aliases.
        config.apply_target(None, true);
        assert!(config.user_default());
        config.apply_target(Some(""), false);
        assert_eq!(config.class_rules(), []);
        assert!(config.apply_cli_flag("-enableassertions"));
        assert!(config.apply_cli_flag("-disableassertions"));
        assert!(config.apply_cli_flag("-enablesystemassertions"));
        assert!(config.apply_cli_flag("-disablesystemassertions"));
        // Class without package falls back to user/system default when no unnamed package rule exists.
        config.set_user_default(true);
        assert!(config.desired_assertion_status("NoPackageClass", false));
    }
}
