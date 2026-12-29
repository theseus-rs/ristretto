//! `OpenJDK` 25 compatible text formatters for `jdeprscan --list` and scan reports.

use crate::descriptor::{format_member_list_signature, internal_to_canonical};
use crate::model::{
    DeprecatedEntry, DeprecatedKind, DeprecationUsage, ScanReport, TargetHeader, UsageKind,
};
use std::fmt::{self, Write};

/// Format a single [`DeprecatedEntry`] in exact `OpenJDK` 25 `jdeprscan --list` syntax.
#[must_use]
pub fn format_list_entry(entry: &DeprecatedEntry) -> String {
    let mut out = String::new();
    let _ = write_list_entry(&mut out, entry);
    out
}

/// Write a single [`DeprecatedEntry`] in exact `OpenJDK` 25 `jdeprscan --list` syntax.
///
/// # Errors
///
/// Returns [`fmt::Error`] if writing to `writer` fails.
pub fn write_list_entry<W: Write>(writer: &mut W, entry: &DeprecatedEntry) -> fmt::Result {
    match (entry.since.is_empty(), entry.for_removal) {
        (true, false) => writer.write_str("@Deprecated ")?,
        (false, false) => write!(writer, "@Deprecated(since=\"{}\") ", entry.since)?,
        (true, true) => writer.write_str("@Deprecated(forRemoval=true) ")?,
        (false, true) => write!(
            writer,
            "@Deprecated(since=\"{}\", forRemoval=true) ",
            entry.since
        )?,
    }

    if let Some(override_body) = &entry.list_display_override {
        return writer.write_str(override_body);
    }

    if let Some(keyword) = entry.kind.type_keyword() {
        return write!(writer, "{keyword} {}", internal_to_canonical(&entry.owner));
    }

    if entry.kind == DeprecatedKind::Field {
        return write!(
            writer,
            "{}.{}",
            internal_to_canonical(&entry.owner),
            entry.name
        );
    }

    writer.write_str(&format_member_list_signature(
        &entry.owner,
        &entry.name,
        &entry.descriptor,
    ))
}

/// Format a slice of [`DeprecatedEntry`] items as newline-terminated `jdeprscan --list` output.
#[must_use]
pub fn format_list(entries: &[&DeprecatedEntry]) -> String {
    let mut out = String::new();
    let _ = write_list(&mut out, entries);
    out
}

/// Write a slice of [`DeprecatedEntry`] items as newline-terminated `jdeprscan --list` output.
///
/// # Errors
///
/// Returns [`fmt::Error`] if writing to `writer` fails.
pub fn write_list<W: Write>(writer: &mut W, entries: &[&DeprecatedEntry]) -> fmt::Result {
    for entry in entries {
        write_list_entry(writer, entry)?;
        writer.write_char('\n')?;
    }
    Ok(())
}

/// Format a single [`DeprecationUsage`] line matching `OpenJDK` 25 `jdeprscan` output.
#[must_use]
pub fn format_usage(usage: &DeprecationUsage) -> String {
    let mut out = String::new();
    let _ = write_usage(&mut out, usage);
    out
}

/// Write a single [`DeprecationUsage`] line matching `OpenJDK` 25 `jdeprscan` output.
///
/// Note that `OpenJDK` 25's message templates always place a space before the optional
/// `(forRemoval=true)` suffix, leaving a single trailing space when `for_removal` is `false`.
///
/// # Errors
///
/// Returns [`fmt::Error`] if writing to `writer` fails.
pub fn write_usage<W: Write>(writer: &mut W, usage: &DeprecationUsage) -> fmt::Result {
    let rem = if usage.target.for_removal {
        "(forRemoval=true)"
    } else {
        ""
    };
    let sk = usage.source_kind;
    let sc = &usage.source_class;
    let owner = &usage.target.owner;

    match &usage.usage_kind {
        UsageKind::ExtendsClass => {
            write!(writer, "{sk} {sc} extends deprecated class {owner} {rem}")
        }
        UsageKind::ImplementsInterface => {
            write!(
                writer,
                "{sk} {sc} implements deprecated interface {owner} {rem}"
            )
        }
        UsageKind::UsesClass => {
            write!(writer, "{sk} {sc} uses deprecated class {owner} {rem}")
        }
        UsageKind::UsesMethod => {
            write!(
                writer,
                "{sk} {sc} uses deprecated method {owner}::{}{} {rem}",
                usage.target.name, usage.target.descriptor
            )
        }
        UsageKind::UsesField => {
            write!(
                writer,
                "{sk} {sc} uses deprecated field {owner}::{} {rem}",
                usage.target.name
            )
        }
        UsageKind::FieldType { field_name } => {
            write!(
                writer,
                "{sk} {sc} has field named {field_name} of deprecated type {owner} {rem}"
            )
        }
        UsageKind::MethodParameter { method_name } => {
            write!(
                writer,
                "{sk} {sc} has method named {method_name} having deprecated parameter type {owner} {rem}"
            )
        }
        UsageKind::MethodReturn { method_name } => {
            write!(
                writer,
                "{sk} {sc} has method named {method_name} having deprecated return type {owner} {rem}"
            )
        }
        UsageKind::OverridesMethod => {
            write!(
                writer,
                "{sk} {sc} overrides deprecated method {owner}::{}{} {rem}",
                usage.target.name, usage.target.descriptor
            )
        }
        UsageKind::Annotation => {
            write!(writer, "{sk} {sc} uses deprecated annotation {owner} {rem}")
        }
        UsageKind::GenericSignature => {
            write!(
                writer,
                "{sk} {sc} references deprecated class {owner} in signature {rem}"
            )
        }
        UsageKind::MethodType => {
            write!(
                writer,
                "{sk} {sc} references deprecated class {owner} in method type {rem}"
            )
        }
        UsageKind::RecordComponent { component_name } => {
            write!(
                writer,
                "{sk} {sc} has record component named {component_name} of deprecated type {owner} {rem}"
            )
        }
        UsageKind::PermittedSubclass => {
            write!(
                writer,
                "{sk} {sc} permits deprecated subclass {owner} {rem}"
            )
        }
    }
}

/// Format a [`ScanReport`] as `OpenJDK` 25 compatible `jdeprscan` stdout text.
#[must_use]
pub fn format_report(report: &ScanReport, verbose: bool) -> String {
    let mut out = String::new();
    let _ = write_report(&mut out, report, verbose);
    out
}

/// Write a [`ScanReport`] as `OpenJDK` 25 compatible `jdeprscan` stdout text.
///
/// # Errors
///
/// Returns [`fmt::Error`] if writing to `writer` fails.
pub fn write_report<W: Write>(writer: &mut W, report: &ScanReport, verbose: bool) -> fmt::Result {
    for target in &report.targets {
        match &target.header {
            TargetHeader::None => {}
            TargetHeader::Directory(path) => writeln!(writer, "Directory {path}:")?,
            TargetHeader::JarFile(path) => writeln!(writer, "Jar file {path}:")?,
        }

        if verbose {
            let mut usage_idx = 0usize;
            if target.class_usage_counts.len() == target.classes_scanned.len() {
                for (cls, &count) in target
                    .classes_scanned
                    .iter()
                    .zip(target.class_usage_counts.iter())
                {
                    writeln!(writer, "Processing class {cls}...")?;
                    let end = usage_idx.saturating_add(count).min(target.usages.len());
                    if let Some(slice) = target.usages.get(usage_idx..end) {
                        for u in slice {
                            write_usage(writer, u)?;
                            writer.write_char('\n')?;
                        }
                    }
                    usage_idx = end;
                }
            } else {
                for cls in &target.classes_scanned {
                    writeln!(writer, "Processing class {cls}...")?;
                    while let Some(u) = target.usages.get(usage_idx) {
                        if u.source_class != *cls {
                            break;
                        }
                        write_usage(writer, u)?;
                        writer.write_char('\n')?;
                        usage_idx += 1;
                    }
                }
            }
            while let Some(u) = target.usages.get(usage_idx) {
                write_usage(writer, u)?;
                writer.write_char('\n')?;
                usage_idx += 1;
            }
        } else {
            for usage in &target.usages {
                write_usage(writer, usage)?;
                writer.write_char('\n')?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TypeKind;

    #[test]
    fn test_format_list_entry_variants() {
        let cls =
            DeprecatedEntry::new_type(DeprecatedKind::Class, "java/net/URLPermission", "25", true);
        assert_eq!(
            format_list_entry(&cls),
            "@Deprecated(since=\"25\", forRemoval=true) class java.net.URLPermission"
        );

        let nested = DeprecatedEntry::new_type(
            DeprecatedKind::Class,
            "javax/swing/text/TableView$TableCell",
            "",
            false,
        );
        assert_eq!(
            format_list_entry(&nested),
            "@Deprecated class javax.swing.text.TableView.TableCell"
        );

        let anno = DeprecatedEntry::new_type(
            DeprecatedKind::Annotation,
            "javax/jws/soap/SOAPMessageHandlers",
            "",
            false,
        );
        assert_eq!(
            format_list_entry(&anno),
            "@Deprecated @interface javax.jws.soap.SOAPMessageHandlers"
        );

        let ctor = DeprecatedEntry::new_constructor("java/lang/Integer", "(I)V", "9", false);
        assert_eq!(
            format_list_entry(&ctor),
            "@Deprecated(since=\"9\") java.lang.Integer(int)"
        );

        let method = DeprecatedEntry::new_method(
            "sun/reflect/Reflection",
            "getCallerClass",
            "(I)Ljava/lang/Class;",
            "",
            true,
        );
        assert_eq!(
            format_list_entry(&method),
            "@Deprecated(forRemoval=true) java.lang.Class sun.reflect.Reflection.getCallerClass(int)"
        );

        let field = DeprecatedEntry::new_field(
            "java/net/HttpURLConnection",
            "HTTP_SERVER_ERROR",
            "I",
            "",
            false,
        );
        assert_eq!(
            format_list_entry(&field),
            "@Deprecated java.net.HttpURLConnection.HTTP_SERVER_ERROR"
        );
    }

    #[test]
    fn test_format_usage_matches_openjdk_25() {
        let usage = DeprecationUsage {
            source_kind: TypeKind::Class,
            source_class: "com/demo/App".to_string(),
            usage_kind: UsageKind::UsesMethod,
            target: DeprecatedEntry::new_method("java/util/Date", "getYear", "()I", "1.1", false),
        };
        assert_eq!(
            format_usage(&usage),
            "class com/demo/App uses deprecated method java/util/Date::getYear()I "
        );

        let rem_usage = DeprecationUsage {
            source_kind: TypeKind::Class,
            source_class: "com/demo/App".to_string(),
            usage_kind: UsageKind::OverridesMethod,
            target: DeprecatedEntry::new_method("java/lang/Object", "finalize", "()V", "9", true),
        };
        assert_eq!(
            format_usage(&rem_usage),
            "class com/demo/App overrides deprecated method java/lang/Object::finalize()V (forRemoval=true)"
        );
    }

    struct FailingFmtWriter;

    impl Write for FailingFmtWriter {
        fn write_str(&mut self, _s: &str) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    #[test]
    fn test_format_extended_usage_kinds_and_verbose_fallback() {
        let target =
            DeprecatedEntry::new_type(DeprecatedKind::Class, "java/util/Observable", "9", false);
        let rem_target = DeprecatedEntry::new_type(
            DeprecatedKind::Annotation,
            "javax/jws/soap/SOAPMessageHandlers",
            "9",
            true,
        );

        let anno = DeprecationUsage {
            source_kind: TypeKind::Class,
            source_class: "p/A".to_string(),
            usage_kind: UsageKind::Annotation,
            target: rem_target,
        };
        assert_eq!(
            format_usage(&anno),
            "class p/A uses deprecated annotation javax/jws/soap/SOAPMessageHandlers (forRemoval=true)"
        );

        let sig = DeprecationUsage {
            source_kind: TypeKind::Class,
            source_class: "p/A".to_string(),
            usage_kind: UsageKind::GenericSignature,
            target: target.clone(),
        };
        assert_eq!(
            format_usage(&sig),
            "class p/A references deprecated class java/util/Observable in signature "
        );

        let mt = DeprecationUsage {
            source_kind: TypeKind::Interface,
            source_class: "p/B".to_string(),
            usage_kind: UsageKind::MethodType,
            target: target.clone(),
        };
        assert_eq!(
            format_usage(&mt),
            "interface p/B references deprecated class java/util/Observable in method type "
        );

        let rec = DeprecationUsage {
            source_kind: TypeKind::Class,
            source_class: "p/B".to_string(),
            usage_kind: UsageKind::RecordComponent {
                component_name: "obs".to_string(),
            },
            target: target.clone(),
        };
        assert_eq!(
            format_usage(&rec),
            "class p/B has record component named obs of deprecated type java/util/Observable "
        );

        let permitted = DeprecationUsage {
            source_kind: TypeKind::Class,
            source_class: "p/C".to_string(),
            usage_kind: UsageKind::PermittedSubclass,
            target,
        };
        assert_eq!(
            format_usage(&permitted),
            "class p/C permits deprecated subclass java/util/Observable "
        );

        // Mismatched class_usage_counts triggers the source_class fallback loop AND trailing loop
        let report = ScanReport {
            targets: vec![crate::model::TargetScanResult {
                header: TargetHeader::Directory("classes".to_string()),
                classes_scanned: vec!["p/A".to_string(), "p/B".to_string()],
                class_usage_counts: Vec::new(),
                usages: vec![anno, sig, mt, rec, permitted],
                missing_classes: Vec::new(),
            }],
        };
        let rendered = format_report(&report, true);
        assert!(rendered.contains("Directory classes:\n"));
        assert!(rendered.contains("Processing class p/A...\n"));
        assert!(rendered.contains("Processing class p/B...\n"));
        assert!(rendered.contains("permits deprecated subclass java/util/Observable "));

        // Failing writer exercises error propagation in write_list_entry
        let mut entry =
            DeprecatedEntry::new_type(DeprecatedKind::Class, "java/net/URLPermission", "25", true);
        assert!(write_list_entry(&mut FailingFmtWriter, &entry).is_err());
        entry.list_display_override = Some("custom override".to_string());
        assert_eq!(
            format_list_entry(&entry),
            "@Deprecated(since=\"25\", forRemoval=true) custom override"
        );
    }
}
