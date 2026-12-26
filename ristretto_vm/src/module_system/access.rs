use super::{
    ALL_UNNAMED, AccessCheckResult, JAVA_BASE_MODULE, ModuleSystem, is_java_base_unqualified_export,
};
use crate::JavaError::{IllegalAccessError, InaccessibleObjectException};
use crate::Result;
use ristretto_classloader::module::AccessCheck;

impl ModuleSystem {
    /// Checks if access from one module to a class in another module is allowed.
    ///
    /// This implements JPMS access checking by combining:
    /// 1. **Static configuration**: Module descriptors and command-line options
    /// 2. **Dynamic state**: Runtime modifications via `Module.addExports0()`, etc.
    ///
    /// # Arguments
    ///
    /// * `from_module` - The module requesting access (use `ALL_UNNAMED` for classpath code)
    /// * `to_module` - The module containing the target type
    /// * `to_class_name` - The fully qualified class name (in internal format)
    ///
    /// # Returns
    ///
    /// An `AccessCheckResult` indicating if access is allowed.
    #[must_use]
    pub fn check_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> AccessCheckResult {
        let from = from_module.unwrap_or(ALL_UNNAMED);
        let to = to_module.unwrap_or(ALL_UNNAMED);
        if from == to {
            return AccessCheckResult::Allowed;
        }
        let package = Self::package_from_class_name(to_class_name);

        // Fast path for standard classpath startups: every module (named or unnamed) implicitly
        // reads `java.base`, and the verified `JAVA_BASE_UNQUALIFIED_EXPORTS` packages are
        // unconditionally exported across JDK 11–25.
        if self.is_standard_system_only()
            && to == JAVA_BASE_MODULE
            && is_java_base_unqualified_export(package)
        {
            return AccessCheckResult::Allowed;
        }

        // First check static configuration
        let static_checker = AccessCheck::new(self.resolved_configuration());
        let static_result = static_checker.check_access(from, to, package);
        if static_result.is_allowed() {
            return static_result;
        }

        // Check dynamic runtime state
        self.check_dynamic_access(from, to, package)
    }

    /// Checks if reflection access from one module to a class in another module is allowed.
    ///
    /// This implements JPMS reflection access checking by combining:
    /// 1. **Static configuration**: Module descriptors and command-line options
    /// 2. **Dynamic state**: Runtime modifications via `Module.addOpens0()`, etc.
    ///
    /// # Arguments
    ///
    /// * `from_module` - The module requesting access (use `ALL_UNNAMED` for classpath code)
    /// * `to_module` - The module containing the target type
    /// * `to_class_name` - The fully qualified class name (in internal format)
    ///
    /// # Returns
    ///
    /// An `AccessCheckResult` indicating if reflection access is allowed.
    #[must_use]
    pub fn check_reflection_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> AccessCheckResult {
        // Unnamed modules open every package. Reflection assumes readability,
        // including JDK code instantiating a custom-loader lambda constructor.
        if to_module.is_none() || to_module == Some(ALL_UNNAMED) {
            return AccessCheckResult::Allowed;
        }
        let from = from_module.unwrap_or(ALL_UNNAMED);
        let to = to_module.unwrap_or(ALL_UNNAMED);
        if from == to {
            return AccessCheckResult::Allowed;
        }
        let package = Self::package_from_class_name(to_class_name);

        // First check static configuration
        let static_checker = AccessCheck::new(self.resolved_configuration());
        let static_result = static_checker.check_reflection_access(from, to, package);
        if static_result.is_allowed() {
            return static_result;
        }

        // Check dynamic runtime state
        self.check_dynamic_reflection_access(from, to, package)
    }

    /// Checks if `from_module` can access `package` in `to_module` based on **dynamic state only**.
    ///
    /// This checks only runtime modifications (via `Module.addExports0()`, etc.).
    /// For complete JPMS access checking, the VM should also check the static
    /// `ResolvedConfiguration` from the classloader.
    ///
    /// # Arguments
    ///
    /// * `from_module` - The module requesting access (use `ALL_UNNAMED` for classpath code)
    /// * `to_module` - The module containing the target type
    /// * `package` - The package containing the target type (in internal format, e.g., "java/lang")
    ///
    /// # Returns
    ///
    /// An `AccessCheckResult` indicating whether access is allowed by dynamic state.
    #[must_use]
    pub fn check_dynamic_access(
        &self,
        from_module: &str,
        to_module: &str,
        package: &str,
    ) -> AccessCheckResult {
        // Same module always has access
        if from_module == to_module {
            return AccessCheckResult::Allowed;
        }

        // Unnamed module (classpath code) has special rules
        if from_module == ALL_UNNAMED {
            return self.check_unnamed_module_access(to_module, package);
        }

        // Check readability first
        if !self.can_read(from_module, to_module) {
            return AccessCheckResult::NotReadable;
        }

        // Unnamed modules export all their packages to any module that reads them
        if to_module == ALL_UNNAMED {
            return AccessCheckResult::Allowed;
        }

        // Check if the package is exported
        if !self.is_exported(to_module, package, from_module) {
            return AccessCheckResult::NotExported;
        }

        AccessCheckResult::Allowed
    }

    /// Checks if `from_module` can reflect on `package` in `to_module` based on **dynamic state only**.
    ///
    /// This checks only runtime modifications (via `Module.addOpens0()`, etc.).
    /// For complete JPMS reflection checking, the VM should also check the static
    /// `ResolvedConfiguration` from the classloader.
    ///
    /// # Arguments
    ///
    /// * `from_module` - The module requesting access (use `ALL_UNNAMED` for classpath code)
    /// * `to_module` - The module containing the target type
    /// * `package` - The package containing the target type (in internal format)
    ///
    /// # Returns
    ///
    /// An `AccessCheckResult` indicating whether reflection access is allowed by dynamic state.
    #[must_use]
    pub fn check_dynamic_reflection_access(
        &self,
        from_module: &str,
        to_module: &str,
        package: &str,
    ) -> AccessCheckResult {
        // Same module always has access
        if from_module == to_module {
            return AccessCheckResult::Allowed;
        }

        // Unnamed module has special rules
        if from_module == ALL_UNNAMED {
            return self.check_unnamed_module_reflection(to_module, package);
        }

        // Check readability first
        if !self.can_read(from_module, to_module) {
            return AccessCheckResult::NotReadable;
        }

        // Check if the package is opened
        if !self.is_opened(to_module, package, from_module) {
            return AccessCheckResult::NotOpened;
        }

        AccessCheckResult::Allowed
    }

    /// Checks access for code in the unnamed module (classpath).
    ///
    /// The unnamed module can read all named modules, so we only check exports.
    /// Per JPMS spec, `opens` only grants deep reflection access, not normal access.
    fn check_unnamed_module_access(&self, to_module: &str, package: &str) -> AccessCheckResult {
        if self.is_exported(to_module, package, ALL_UNNAMED) {
            return AccessCheckResult::Allowed;
        }

        AccessCheckResult::NotExported
    }

    /// Checks reflection access for code in the unnamed module (classpath).
    fn check_unnamed_module_reflection(&self, to_module: &str, package: &str) -> AccessCheckResult {
        // Check if the package is opened (to ALL-UNNAMED or to ALL)
        if self.is_opened(to_module, package, ALL_UNNAMED) {
            return AccessCheckResult::Allowed;
        }

        AccessCheckResult::NotOpened
    }

    /// Extracts the package name from a fully qualified class name.
    ///
    /// # Examples
    ///
    /// - `java/lang/String` -> `java/lang`
    /// - `com/example/MyClass` -> `com/example`
    /// - `MyClass` -> empty string (default package)
    #[must_use]
    pub fn package_from_class_name(class_name: &str) -> &str {
        class_name
            .rsplit_once('/')
            .map_or("", |(package, _)| package)
    }

    /// Returns an `IllegalAccessError` message for a denied access check.
    #[must_use]
    pub fn illegal_access_error(
        from_module: &str,
        to_module: &str,
        class_name: &str,
        result: AccessCheckResult,
    ) -> String {
        let package = Self::package_from_class_name(class_name);
        let class_display = class_name.replace('/', ".");
        let from_display = if from_module == ALL_UNNAMED {
            "unnamed module".to_string()
        } else {
            ["module ", from_module].concat()
        };
        let to_display = if to_module == ALL_UNNAMED {
            "unnamed module".to_string()
        } else {
            ["module ", to_module].concat()
        };

        // Use dot notation for package names in error messages (JDK style)
        let package_display = package.replace('/', ".");

        match result {
            AccessCheckResult::Allowed => {
                ["access to ", &class_display, " allowed"].concat() // Should not happen
            }
            AccessCheckResult::NotReadable => [
                &from_display,
                " cannot access class ",
                &class_display,
                " (in ",
                &to_display,
                ") because ",
                &from_display,
                " does not read ",
                &to_display,
            ]
            .concat(),
            AccessCheckResult::NotExported => [
                &from_display,
                " cannot access class ",
                &class_display,
                " (in ",
                &to_display,
                ") because ",
                &to_display,
                " does not export ",
                &package_display,
                " to ",
                &from_display,
            ]
            .concat(),
            AccessCheckResult::NotOpened => {
                // Format to match JDK's InaccessibleObjectException message
                [
                    &to_display,
                    " does not \"opens ",
                    &package_display,
                    "\" to ",
                    &from_display,
                ]
                .concat()
            }
        }
    }

    /// Requires module access from one module to a class in another module.
    ///
    /// This is a convenience method that combines `check_access` with error generation.
    /// It throws `IllegalAccessError` if access is denied.
    ///
    /// # Arguments
    ///
    /// * `from_module` - The name of the module requesting access (None for unnamed/classpath)
    /// * `to_module` - The name of the module containing the target class (None for unnamed/classpath)
    /// * `to_class_name` - The fully qualified name of the target class (in internal format)
    ///
    /// # Errors
    ///
    /// Returns an `IllegalAccessError` if access is denied.
    pub fn require_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> Result<()> {
        let result = self.check_access(from_module, to_module, to_class_name);
        if result.is_allowed() {
            return Ok(());
        }

        let from = from_module.unwrap_or(ALL_UNNAMED);
        let to = to_module.unwrap_or(ALL_UNNAMED);
        let error_msg = Self::illegal_access_error(from, to, to_class_name, result);
        Err(IllegalAccessError(error_msg).into())
    }

    /// Requires reflection access from one module to a class in another module.
    ///
    /// This is a convenience method that combines `check_reflection_access` with error generation.
    /// It throws `InaccessibleObjectException` if reflection access is denied.
    ///
    /// # Arguments
    ///
    /// * `from_module` - The name of the module requesting access (None for unnamed/classpath)
    /// * `to_module` - The name of the module containing the target class (None for unnamed/classpath)
    /// * `to_class_name` - The fully qualified name of the target class (in internal format)
    ///
    /// # Errors
    ///
    /// Returns an `InaccessibleObjectException` if reflection access is denied.
    pub fn require_reflection_access(
        &self,
        from_module: Option<&str>,
        to_module: Option<&str>,
        to_class_name: &str,
    ) -> Result<()> {
        let result = self.check_reflection_access(from_module, to_module, to_class_name);
        if result.is_allowed() {
            return Ok(());
        }

        let from = from_module.unwrap_or(ALL_UNNAMED);
        let to = to_module.unwrap_or(ALL_UNNAMED);
        let error_msg = Self::illegal_access_error(from, to, to_class_name, result);
        Err(InaccessibleObjectException(error_msg).into())
    }
}
