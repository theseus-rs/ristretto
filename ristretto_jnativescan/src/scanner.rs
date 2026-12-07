//! Core pure-Rust bytecode scanner for `native` method declarations and restricted JDK method
//! invocations.

use crate::descriptor::internal_to_binary;
use crate::error::Result;
use crate::model::{
    ALL_UNNAMED, ClassReport, MethodRef, MethodReport, ModuleReport, NativeAccessKind, ScanOptions,
    ScanReport,
};
use crate::restricted::RestrictedMethods;
use ristretto_classfile::attributes::{Attribute, Instruction};
use ristretto_classfile::{ClassFile, Constant, MethodAccessFlags};
use std::collections::BTreeMap;

/// An in-memory collection of `.class` file payloads originating from a single archive, directory,
/// or JPMS module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceInput {
    /// Filesystem path or logical identifier of the source (printed in headers and used as the
    /// deterministic sort key, matching `OpenJDK` `ClassFileSource::path`).
    pub path: String,
    /// JPMS module name, or [`ALL_UNNAMED`] for classpath / unnamed-module sources.
    pub module_name: String,
    /// Raw `.class` file byte slices belonging to this source.
    pub class_files: Vec<Vec<u8>>,
}

impl SourceInput {
    /// Create a [`SourceInput`] with an explicit source path, module name, and raw `.class`
    /// payloads.
    #[must_use]
    pub fn new(
        path: impl Into<String>,
        module_name: impl Into<String>,
        class_files: Vec<Vec<u8>>,
    ) -> Self {
        Self {
            path: path.into(),
            module_name: module_name.into(),
            class_files,
        }
    }

    /// Create an unnamed-module (`ALL-UNNAMED`) [`SourceInput`] for classpath entries.
    #[must_use]
    pub fn unnamed(path: impl Into<String>, class_files: Vec<Vec<u8>>) -> Self {
        Self::new(path, ALL_UNNAMED, class_files)
    }
}

/// Pure-Rust static bytecode scanner implementing `OpenJDK` 25 `jnativescan` detection semantics.
#[derive(Clone, Debug)]
pub struct Scanner {
    options: ScanOptions,
    restricted_methods: RestrictedMethods,
}

impl Scanner {
    /// Construct a [`Scanner`] from `options`, resolving and validating the restricted method
    /// table for the configured release.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::UnsupportedRelease`] if no custom restricted-method registry was
    /// provided and [`ScanOptions::release`] is outside `8..=25`.
    pub fn new(options: ScanOptions) -> Result<Self> {
        let restricted_methods = options.effective_restricted_methods()?;
        Ok(Self {
            options,
            restricted_methods,
        })
    }

    /// Return the scan options configured for this scanner.
    #[must_use]
    pub const fn options(&self) -> &ScanOptions {
        &self.options
    }

    /// Return the active restricted-method registry used by this scanner.
    #[must_use]
    pub const fn restricted_methods(&self) -> &RestrictedMethods {
        &self.restricted_methods
    }

    /// Scan a single parsed [`ClassFile`] for `native` method declarations and calls to
    /// restricted JDK methods.
    ///
    /// Returns `Ok(None)` when the class performs no native access.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if required constant-pool entries cannot be resolved.
    pub fn scan_class_file(&self, class_file: &ClassFile<'_>) -> Result<Option<ClassReport>> {
        let cp = &class_file.constant_pool;
        let class_name = internal_to_binary(&class_file.class_name()?.to_str_lossy());
        let mut method_reports = Vec::new();

        for method in &class_file.methods {
            let method_name = cp.try_get_utf8(method.name_index)?.to_str_lossy();
            let method_desc = cp.try_get_utf8(method.descriptor_index)?.to_str_lossy();

            if method.access_flags.contains(MethodAccessFlags::NATIVE) {
                method_reports.push(MethodReport {
                    method: MethodRef::new(&class_name, method_name.as_ref(), method_desc.as_ref()),
                    kind: NativeAccessKind::NativeMethodDeclaration,
                });
                continue;
            }

            let refs = self.find_restricted_invocations(class_file, &method.attributes)?;
            if !refs.is_empty() {
                method_reports.push(MethodReport {
                    method: MethodRef::new(&class_name, method_name.as_ref(), method_desc.as_ref()),
                    kind: NativeAccessKind::RestrictedMethodReferences(refs),
                });
            }
        }

        if method_reports.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ClassReport {
                class_name,
                methods: method_reports,
            }))
        }
    }

    /// Parse and scan raw `.class` bytes.
    ///
    /// Returns `Ok(None)` when the class performs no native access.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if `bytes` is not a valid `.class` file.
    pub fn scan_bytes(&self, bytes: &[u8]) -> Result<Option<ClassReport>> {
        let class_file = ClassFile::from_slice(bytes)?;
        self.scan_class_file(&class_file)
    }

    /// Scan all classes in a single [`SourceInput`], returning a [`ModuleReport`] with classes
    /// sorted by qualified binary class name, or `Ok(None)` if no native access is found.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if any `.class` entry fails to parse.
    pub fn scan_source(&self, source: &SourceInput) -> Result<Option<ModuleReport>> {
        let mut classes: BTreeMap<String, ClassReport> = BTreeMap::new();
        for bytes in &source.class_files {
            if let Some(class_report) = self.scan_bytes(bytes)? {
                classes.insert(class_report.class_name.clone(), class_report);
            }
        }
        if classes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ModuleReport {
                path: source.path.clone(),
                module_name: source.module_name.clone(),
                classes: classes.into_values().collect(),
            }))
        }
    }

    /// Scan a slice of [`SourceInput`]s and assemble a deterministic [`ScanReport`] with sources
    /// ordered by [`SourceInput::path`] (matching `OpenJDK` 25 `JNativeScanTask`).
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::ClassFile`] if any `.class` entry fails to parse.
    pub fn scan_sources(&self, sources: &[SourceInput]) -> Result<ScanReport> {
        let mut by_path: BTreeMap<String, ModuleReport> = BTreeMap::new();
        for source in sources {
            if let Some(module_report) = self.scan_source(source)? {
                by_path.insert(module_report.path.clone(), module_report);
            }
        }
        Ok(ScanReport {
            modules: by_path.into_values().collect(),
            diagnostics: Vec::new(),
        })
    }

    /// Inspect all `InvokeInstruction` opcodes (`invokevirtual`, `invokespecial`, `invokestatic`,
    /// `invokeinterface`) in a method's `Code` attribute and return all deduplicated restricted
    /// method references sorted by [`MethodRef::display_string`].
    fn find_restricted_invocations(
        &self,
        class_file: &ClassFile<'_>,
        attributes: &[Attribute],
    ) -> Result<Vec<MethodRef>> {
        if self.restricted_methods.is_empty() {
            return Ok(Vec::new());
        }

        let cp = &class_file.constant_pool;
        let mut refs: BTreeMap<String, MethodRef> = BTreeMap::new();

        for attr in attributes {
            let Attribute::Code { code, .. } = attr else {
                continue;
            };
            for instruction in code {
                let (Instruction::Invokevirtual(cp_index)
                | Instruction::Invokespecial(cp_index)
                | Instruction::Invokestatic(cp_index)
                | Instruction::Invokeinterface(cp_index, _)) = *instruction
                else {
                    continue;
                };

                let (class_index, name_and_type_index) = match cp.try_get(cp_index)? {
                    Constant::MethodRef {
                        class_index,
                        name_and_type_index,
                    }
                    | Constant::InterfaceMethodRef {
                        class_index,
                        name_and_type_index,
                    } => (*class_index, *name_and_type_index),
                    _ => continue,
                };

                let owner_raw = cp.try_get_class(class_index)?.to_str_lossy();
                // Array owners (e.g., `[I.clone()`) can never be restricted methods.
                if owner_raw.starts_with('[') {
                    continue;
                }

                let (&target_name_idx, &target_desc_idx) =
                    cp.try_get_name_and_type(name_and_type_index)?;
                let target_name = cp.try_get_utf8(target_name_idx)?.to_str_lossy();
                let target_desc = cp.try_get_utf8(target_desc_idx)?.to_str_lossy();
                let target_ref = MethodRef::from_internal(
                    owner_raw.as_ref(),
                    target_name.as_ref(),
                    target_desc.as_ref(),
                );

                if self.restricted_methods.is_restricted(&target_ref) {
                    let sort_key = target_ref.display_string();
                    refs.entry(sort_key).or_insert(target_ref);
                }
            }
        }

        Ok(refs.into_values().collect())
    }
}
