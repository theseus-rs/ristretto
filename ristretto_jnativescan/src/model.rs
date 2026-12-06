//! Data model for `ristretto_jnativescan` scan options, findings, diagnostics, and reports.

use crate::descriptor::{binary_to_internal, display_method_descriptor, internal_to_binary};
use crate::error::Result;
use crate::release::DEFAULT_RELEASE;
use crate::restricted::RestrictedMethods;
use std::collections::BTreeSet;
use std::fmt;

/// Sentinel module name used by `OpenJDK` `jnativescan` for classpath (unnamed module) sources.
pub const ALL_UNNAMED: &str = "ALL-UNNAMED";

/// A fully-qualified method reference (`owner`, `name`, JVM `descriptor`).
///
/// Formats identically to `OpenJDK` `com.sun.tools.jnativescan.MethodRef#toString`:
/// `<qualified-binary-owner>::<name><displayDescriptor>`, for example
/// `java.lang.System::loadLibrary(String)void` or `RootNative::<init>()void`.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct MethodRef {
    /// Qualified binary owner class name (e.g., `java.lang.System`,
    /// `java.lang.ModuleLayer$Controller`, or `RootNative`).
    pub owner: String,
    /// Method name (e.g., `loadLibrary`, `<init>`, `<clinit>`).
    pub name: String,
    /// Raw JVM method descriptor (e.g., `(Ljava/lang/String;)V`).
    pub descriptor: String,
}

impl MethodRef {
    /// Create a [`MethodRef`] from a binary or internal class name, method name, and JVM method
    /// descriptor.
    #[must_use]
    pub fn new(
        owner: impl AsRef<str>,
        name: impl Into<String>,
        descriptor: impl Into<String>,
    ) -> Self {
        Self {
            owner: internal_to_binary(owner.as_ref()),
            name: name.into(),
            descriptor: descriptor.into(),
        }
    }

    /// Create a [`MethodRef`] from a JVM internal owner name (slash-separated), method name, and
    /// JVM method descriptor.
    #[must_use]
    pub fn from_internal(
        owner_internal: &str,
        name: impl Into<String>,
        descriptor: impl Into<String>,
    ) -> Self {
        Self {
            owner: internal_to_binary(owner_internal),
            name: name.into(),
            descriptor: descriptor.into(),
        }
    }

    /// Return the owner class name in JVM internal slash-separated form (e.g., `java/lang/System`).
    #[must_use]
    pub fn owner_internal(&self) -> String {
        binary_to_internal(&self.owner)
    }

    /// Return the `OpenJDK` `MethodTypeDesc.displayDescriptor()` representation of this method's
    /// descriptor (e.g., `(String)void`).
    #[must_use]
    pub fn display_descriptor(&self) -> String {
        display_method_descriptor(&self.descriptor)
    }

    /// Return the `OpenJDK` `jnativescan` display representation
    /// (`<owner>::<name><displayDescriptor>`).
    #[must_use]
    pub fn display_string(&self) -> String {
        format!(
            "{}::{}{}",
            self.owner,
            self.name,
            display_method_descriptor(&self.descriptor)
        )
    }
}

impl fmt::Display for MethodRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}::{}{}",
            self.owner,
            self.name,
            display_method_descriptor(&self.descriptor)
        )
    }
}

/// Classification of native access performed by a scanned method.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeAccessKind {
    /// A `native` method declaration (`ACC_NATIVE`).
    NativeMethodDeclaration,
    /// One or more calls to restricted JDK methods, deduplicated and sorted by their `OpenJDK`
    /// display string (`MethodRef::display_string`).
    RestrictedMethodReferences(Vec<MethodRef>),
}

/// Native access finding for a single method inside a class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MethodReport {
    /// The declaring or calling method.
    pub method: MethodRef,
    /// Whether the method is itself a `native` declaration or references restricted JDK methods.
    pub kind: NativeAccessKind,
}

/// Native access findings for a single class.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassReport {
    /// Qualified binary class name (e.g., `com.example.App` or `com.example.App$Inner`).
    pub class_name: String,
    /// Methods in this class that access native functionality, in class-file declaration order.
    pub methods: Vec<MethodReport>,
}

/// Native access findings for a single scanned archive, directory, or module source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleReport {
    /// Source path or logical identifier (e.g., `/path/to/app.jar`, `classes`, or `Demo.class`).
    pub path: String,
    /// JPMS module name, or [`ALL_UNNAMED`] for classpath / unnamed-module sources.
    pub module_name: String,
    /// Classes with native access findings, sorted by [`ClassReport::class_name`].
    pub classes: Vec<ClassReport>,
}

/// A non-fatal diagnostic emitted while scanning a method.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanDiagnostic {
    /// Method being scanned when the error occurred.
    pub method: MethodRef,
    /// Diagnostic error message.
    pub message: String,
}

/// Complete output of a `jnativescan` scan across one or more class file sources.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanReport {
    /// Sources containing at least one native access finding, sorted by [`ModuleReport::path`].
    pub modules: Vec<ModuleReport>,
    /// Non-fatal diagnostics encountered while scanning methods, deduplicated in encounter order.
    pub diagnostics: Vec<ScanDiagnostic>,
}

impl ScanReport {
    /// Return `true` if no native method declarations or restricted method calls were found.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Return `true` if any native method declaration or restricted method call was found.
    #[must_use]
    pub fn has_native_access(&self) -> bool {
        !self.modules.is_empty()
    }

    /// Return the distinct module names that perform native access, preserving source-path order
    /// (matching `OpenJDK` 25 `--print-native-access`).
    #[must_use]
    pub fn native_access_modules(&self) -> Vec<&str> {
        let mut seen = BTreeSet::new();
        let mut result = Vec::new();
        for module in &self.modules {
            if seen.insert(module.module_name.as_str()) {
                result.push(module.module_name.as_str());
            }
        }
        result
    }
}

/// Configuration options controlling a `jnativescan` scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScanOptions {
    /// Target Java runtime feature release version (`8..=25`; defaults to `25`).
    pub release: u16,
    /// Optional explicit restricted-method registry overriding the built-in table for [`release`](Self::release).
    pub restricted_methods: Option<RestrictedMethods>,
    /// Whether to format output as a comma-separated list of modules (`--print-native-access`).
    pub print_native_access: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            release: DEFAULT_RELEASE,
            restricted_methods: None,
            print_native_access: false,
        }
    }
}

impl ScanOptions {
    /// Construct options targeting a specific Java feature release (e.g., `21`, `24`, `25`).
    #[must_use]
    pub fn for_release(release: u16) -> Self {
        Self {
            release,
            ..Self::default()
        }
    }

    /// Override the target Java runtime feature release version.
    #[must_use]
    pub const fn with_release(mut self, release: u16) -> Self {
        self.release = release;
        self
    }

    /// Override the restricted method registry used during scanning.
    #[must_use]
    pub fn with_restricted_methods(mut self, restricted_methods: RestrictedMethods) -> Self {
        self.restricted_methods = Some(restricted_methods);
        self
    }

    /// Configure whether `--print-native-access` formatting is selected.
    #[must_use]
    pub const fn with_print_native_access(mut self, print_native_access: bool) -> Self {
        self.print_native_access = print_native_access;
        self
    }

    /// Resolve the effective [`RestrictedMethods`] table for this configuration.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::UnsupportedRelease`] if no custom registry was provided and
    /// [`release`](Self::release) is outside `8..=25`.
    pub fn effective_restricted_methods(&self) -> Result<RestrictedMethods> {
        match &self.restricted_methods {
            Some(custom) => Ok(custom.clone()),
            None => RestrictedMethods::for_release(self.release),
        }
    }
}
