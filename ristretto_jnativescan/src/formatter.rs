//! `OpenJDK` 25 compatible text formatters for `jnativescan` reports, `--print-native-access`,
//! and scan diagnostics.

use crate::model::{NativeAccessKind, ScanReport};
use std::collections::BTreeSet;
use std::io::{self, Write};

/// Format a [`ScanReport`] in the default `OpenJDK` 25 tree format.
///
/// When the report contains no findings, outputs `  <no restricted methods>\n`.
#[must_use]
pub fn format_report(report: &ScanReport) -> String {
    let mut buf = Vec::new();
    let _ = write_report(report, &mut buf);
    String::from_utf8(buf).unwrap_or_default()
}

/// Write a [`ScanReport`] in the default `OpenJDK` 25 tree format to `writer`.
///
/// # Errors
///
/// Returns an [`io::Error`] if writing to `writer` fails.
pub fn write_report<W: Write>(report: &ScanReport, writer: &mut W) -> io::Result<()> {
    if report.modules.is_empty() {
        return writeln!(writer, "  <no restricted methods>");
    }

    for module in &report.modules {
        writeln!(writer, "{} ({}):", module.path, module.module_name)?;
        for class in &module.classes {
            writeln!(writer, "  {}:", class.class_name)?;
            for method in &class.methods {
                match &method.kind {
                    NativeAccessKind::NativeMethodDeclaration => {
                        writeln!(
                            writer,
                            "    {} is a native method declaration",
                            method.method
                        )?;
                    }
                    NativeAccessKind::RestrictedMethodReferences(refs) => {
                        writeln!(
                            writer,
                            "    {} references restricted methods:",
                            method.method
                        )?;
                        for target in refs {
                            writeln!(writer, "      {target}")?;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

/// Format a [`ScanReport`] for `--print-native-access` as a comma-separated list of distinct
/// module names terminated by a newline (empty line `"\n"` when no modules perform native access).
#[must_use]
pub fn format_native_access(report: &ScanReport) -> String {
    let mut buf = Vec::new();
    let _ = write_native_access(report, &mut buf);
    String::from_utf8(buf).unwrap_or_default()
}

/// Write the `--print-native-access` comma-separated module list to `writer`.
///
/// # Errors
///
/// Returns an [`io::Error`] if writing to `writer` fails.
pub fn write_native_access<W: Write>(report: &ScanReport, writer: &mut W) -> io::Result<()> {
    let modules = report.native_access_modules();
    writeln!(writer, "{}", modules.join(","))
}

/// Format any non-fatal scan diagnostics matching `OpenJDK` 25 `JNativeScanTask.dumpAll` stderr
/// output. Returns an empty string when [`ScanReport::diagnostics`] is empty.
#[must_use]
pub fn format_diagnostics(report: &ScanReport) -> String {
    let mut buf = Vec::new();
    let _ = write_diagnostics(report, &mut buf);
    String::from_utf8(buf).unwrap_or_default()
}

/// Write any non-fatal scan diagnostics to `writer` (writes nothing if there are no diagnostics).
///
/// # Errors
///
/// Returns an [`io::Error`] if writing to `writer` fails.
pub fn write_diagnostics<W: Write>(report: &ScanReport, writer: &mut W) -> io::Result<()> {
    if report.diagnostics.is_empty() {
        return Ok(());
    }

    writeln!(writer, "Error(s) while processing classes:")?;
    let mut seen = BTreeSet::new();
    for diag in &report.diagnostics {
        let line = format!(
            "Error while processing method: {}: {}",
            diag.method, diag.message
        );
        if seen.insert(line.clone()) {
            writeln!(writer, "  {line}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        ALL_UNNAMED, ClassReport, MethodRef, MethodReport, ModuleReport, ScanDiagnostic,
    };

    #[test]
    fn test_format_empty_report_and_native_access() {
        let report = ScanReport::default();
        assert_eq!(format_report(&report), "  <no restricted methods>\n");
        assert_eq!(format_native_access(&report), "\n");
        assert_eq!(format_diagnostics(&report), "");
    }

    #[test]
    fn test_format_populated_report_and_deduplicated_native_access() {
        let report = ScanReport {
            modules: vec![
                ModuleReport {
                    path: "/app/a.jar".to_string(),
                    module_name: ALL_UNNAMED.to_string(),
                    classes: vec![ClassReport {
                        class_name: "Demo".to_string(),
                        methods: vec![
                            MethodReport {
                                method: MethodRef::new("Demo", "run", "()V"),
                                kind: NativeAccessKind::RestrictedMethodReferences(vec![
                                    MethodRef::new(
                                        "java.lang.System",
                                        "loadLibrary",
                                        "(Ljava/lang/String;)V",
                                    ),
                                ]),
                            },
                            MethodReport {
                                method: MethodRef::new("Demo", "nativeOp", "(I)V"),
                                kind: NativeAccessKind::NativeMethodDeclaration,
                            },
                        ],
                    }],
                },
                ModuleReport {
                    path: "/app/b.jar".to_string(),
                    module_name: ALL_UNNAMED.to_string(),
                    classes: vec![ClassReport {
                        class_name: "Other".to_string(),
                        methods: vec![MethodReport {
                            method: MethodRef::new("Other", "f", "()V"),
                            kind: NativeAccessKind::NativeMethodDeclaration,
                        }],
                    }],
                },
                ModuleReport {
                    path: "/mods/c.jar".to_string(),
                    module_name: "com.example.c".to_string(),
                    classes: vec![ClassReport {
                        class_name: "com.example.c.C".to_string(),
                        methods: vec![MethodReport {
                            method: MethodRef::new("com.example.c.C", "g", "()V"),
                            kind: NativeAccessKind::NativeMethodDeclaration,
                        }],
                    }],
                },
            ],
            diagnostics: vec![ScanDiagnostic {
                method: MethodRef::new("Demo", "bad", "()V"),
                message: "System class can not be found: java.lang.ScopedValue".to_string(),
            }],
        };

        let expected = "\
/app/a.jar (ALL-UNNAMED):
  Demo:
    Demo::run()void references restricted methods:
      java.lang.System::loadLibrary(String)void
    Demo::nativeOp(int)void is a native method declaration
/app/b.jar (ALL-UNNAMED):
  Other:
    Other::f()void is a native method declaration
/mods/c.jar (com.example.c):
  com.example.c.C:
    com.example.c.C::g()void is a native method declaration
";
        assert_eq!(format_report(&report), expected);
        assert_eq!(format_native_access(&report), "ALL-UNNAMED,com.example.c\n");
        assert_eq!(
            format_diagnostics(&report),
            "Error(s) while processing classes:\n  Error while processing method: Demo::bad()void: System class can not be found: java.lang.ScopedValue\n"
        );
    }

    #[test]
    fn test_duplicate_diagnostics_and_write_error_propagation() {
        struct FailAfter {
            remaining: usize,
        }
        impl Write for FailAfter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if self.remaining == 0 {
                    return Err(io::Error::other("write failed"));
                }
                self.remaining -= 1;
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let dup_diag = ScanReport {
            modules: Vec::new(),
            diagnostics: vec![
                ScanDiagnostic {
                    method: MethodRef::new("Demo", "bad", "()V"),
                    message: "dup error".to_string(),
                },
                ScanDiagnostic {
                    method: MethodRef::new("Demo", "bad", "()V"),
                    message: "dup error".to_string(),
                },
            ],
        };
        assert_eq!(
            format_diagnostics(&dup_diag),
            "Error(s) while processing classes:\n  Error while processing method: Demo::bad()void: dup error\n"
        );

        let report = ScanReport {
            modules: vec![ModuleReport {
                path: "/app/a.jar".to_string(),
                module_name: ALL_UNNAMED.to_string(),
                classes: vec![ClassReport {
                    class_name: "Demo".to_string(),
                    methods: vec![
                        MethodReport {
                            method: MethodRef::new("Demo", "run", "()V"),
                            kind: NativeAccessKind::RestrictedMethodReferences(vec![
                                MethodRef::new(
                                    "java.lang.System",
                                    "loadLibrary",
                                    "(Ljava/lang/String;)V",
                                ),
                            ]),
                        },
                        MethodReport {
                            method: MethodRef::new("Demo", "nativeOp", "(I)V"),
                            kind: NativeAccessKind::NativeMethodDeclaration,
                        },
                    ],
                }],
            }],
            diagnostics: Vec::new(),
        };

        for limit in 0..20 {
            let mut w = FailAfter { remaining: limit };
            let _ = write_report(&report, &mut w);
        }
    }
}
