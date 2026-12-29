//! JVM class name, field/method descriptor, and generic signature type-reference parsers.
//!
//! Implements JVMS §4.2 (binary/internal names), §4.3 (descriptors), and §4.7.9.1 (generic
//! signatures) to extract every referenced binary class name.

use std::collections::BTreeSet;

/// Placeholder display name for the unnamed (default) Java package, matching `OpenJDK` `jdeps`.
pub const UNNAMED_PACKAGE_DISPLAY: &str = "<unnamed>";

/// Convert a JVM internal class name (`java/lang/String`) to a binary name (`java.lang.String`).
#[must_use]
pub fn internal_to_binary(internal_name: &str) -> String {
    internal_name.replace('/', ".")
}

/// Convert a binary class name (`java.lang.String`) to a JVM internal name (`java/lang/String`).
#[must_use]
pub fn binary_to_internal(binary_name: &str) -> String {
    binary_name.replace('.', "/")
}

/// Return the package portion of a binary class name, or `""` for the unnamed package.
#[must_use]
pub fn package_of(binary_class_name: &str) -> &str {
    match binary_class_name.rsplit_once('.') {
        Some((pkg, _)) => pkg,
        None => "",
    }
}

/// Format a package name for display, rendering `""` as `"<unnamed>"`.
#[must_use]
pub fn display_package(package: &str) -> &str {
    if package.is_empty() {
        UNNAMED_PACKAGE_DISPLAY
    } else {
        package
    }
}

/// Extract the binary class name from a `CONSTANT_Class_info` name entry.
///
/// Array descriptors such as `[Ljava/lang/String;` resolve to their element class
/// (`java.lang.String`), while primitive array descriptors (`[I`, `[[B`) return `None`.
#[must_use]
pub fn class_from_constant_name(raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('[') {
        let trimmed = raw.trim_start_matches('[');
        let inner = trimmed.strip_prefix('L')?.strip_suffix(';')?;
        if inner.is_empty() {
            return None;
        }
        return Some(internal_to_binary(inner));
    }
    Some(internal_to_binary(raw))
}

/// Extract all binary class names referenced by a JVM field descriptor (JVMS §4.3.2).
pub fn extract_field_descriptor_classes(descriptor: &str, out: &mut BTreeSet<String>) {
    let mut bytes = descriptor.as_bytes();
    while !bytes.is_empty() {
        if bytes.first().copied() == Some(b'L') {
            let rest = bytes.get(1..).unwrap_or(&[]);
            if let Some(semi) = rest.iter().position(|&b| b == b';') {
                if let Some(slice) = rest.get(..semi)
                    && let Ok(name) = std::str::from_utf8(slice)
                    && !name.is_empty()
                {
                    out.insert(internal_to_binary(name));
                }
                bytes = rest.get(semi + 1..).unwrap_or(&[]);
            } else {
                break;
            }
        } else {
            bytes = bytes.get(1..).unwrap_or(&[]);
        }
    }
}

/// Extract all binary class names referenced by a JVM method descriptor (JVMS §4.3.3).
pub fn extract_method_descriptor_classes(descriptor: &str, out: &mut BTreeSet<String>) {
    let mut cursor = descriptor;
    while !cursor.is_empty() {
        if let Some(rest) = cursor.strip_prefix('L') {
            if let Some((name, after)) = rest.split_once(';') {
                if !name.is_empty() {
                    out.insert(internal_to_binary(name));
                }
                cursor = after;
            } else {
                break;
            }
        } else {
            let step = cursor.chars().next().map_or(1, char::len_utf8);
            cursor = cursor.get(step..).unwrap_or("");
        }
    }
}

/// Extract all binary class names referenced anywhere inside a JVMS §4.7.9.1 generic class,
/// field, or method signature.
///
/// Correctly distinguishes class types (`L...;`), nested parameterized inner classes
/// (`LOuter<TA;>.Inner<TB;>;` -> `Outer` and `Outer$Inner`), type variables (`TName;`),
/// formal type parameter bounds (`<T:LBound;:LIface;>`), wildcards (`+`, `-`, `*`),
/// array types (`[`), and `^` throws clauses.
pub fn extract_signature_classes(signature: &str, out: &mut BTreeSet<String>) {
    let mut parser = SigParser::new(signature, out);
    parser.parse_any();
}

struct SigParser<'a> {
    input: &'a str,
    pos: usize,
    out: &'a mut BTreeSet<String>,
}

impl<'a> SigParser<'a> {
    fn new(input: &'a str, out: &'a mut BTreeSet<String>) -> Self {
        Self { input, pos: 0, out }
    }

    fn rest(&self) -> &'a str {
        self.input.get(self.pos..).unwrap_or("")
    }

    fn peek(&self) -> Option<u8> {
        self.input.as_bytes().get(self.pos).copied()
    }

    fn advance(&mut self, count: usize) {
        self.pos = self.pos.saturating_add(count).min(self.input.len());
    }

    fn parse_any(&mut self) {
        if self.peek() == Some(b'<') {
            self.parse_type_parameters();
        }
        if self.peek() == Some(b'(') {
            // Method signature: ( JavaTypeSignature* ) Result ThrowsSignature*
            self.advance(1);
            while let Some(b) = self.peek() {
                if b == b')' {
                    self.advance(1);
                    break;
                }
                if !self.parse_java_type_signature() {
                    self.advance(1);
                }
            }
            // Return type (may be V)
            if self.peek() == Some(b'V') {
                self.advance(1);
            } else {
                let _ = self.parse_java_type_signature();
            }
            // Throws signatures (^ClassTypeSignature or ^TypeVariableSignature)
            while self.peek() == Some(b'^') {
                self.advance(1);
                if !self.parse_reference_type_signature() {
                    break;
                }
            }
        } else {
            // Class signature (SuperclassSignature SuperinterfaceSignature*) or Field signature.
            while self.pos < self.input.len() {
                if !self.parse_java_type_signature() {
                    self.advance(1);
                }
            }
        }
    }

    fn parse_type_parameters(&mut self) {
        if self.peek() != Some(b'<') {
            return;
        }
        self.advance(1);
        while let Some(b) = self.peek() {
            if b == b'>' {
                self.advance(1);
                return;
            }
            // Identifier up to ':'
            let rest = self.rest();
            let Some(colon) = rest.find(':') else {
                self.pos = self.input.len();
                return;
            };
            self.advance(colon);
            // One or more bounds introduced by ':' (class bound may be empty before interface bound)
            while self.peek() == Some(b':') {
                self.advance(1);
                if matches!(self.peek(), Some(b':' | b'>')) {
                    continue;
                }
                if !self.parse_reference_type_signature() {
                    break;
                }
            }
        }
    }

    fn parse_java_type_signature(&mut self) -> bool {
        match self.peek() {
            Some(b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z') => {
                self.advance(1);
                true
            }
            Some(b'L' | b'[' | b'T') => self.parse_reference_type_signature(),
            _ => false,
        }
    }

    fn parse_reference_type_signature(&mut self) -> bool {
        match self.peek() {
            Some(b'L') => self.parse_class_type_signature(),
            Some(b'[') => {
                self.advance(1);
                self.parse_java_type_signature()
            }
            Some(b'T') => {
                // TypeVariableSignature: T Identifier ;
                self.advance(1);
                if let Some(semi) = self.rest().find(';') {
                    self.advance(semi + 1);
                } else {
                    self.pos = self.input.len();
                }
                true
            }
            _ => false,
        }
    }

    fn parse_class_type_signature(&mut self) -> bool {
        if self.peek() != Some(b'L') {
            return false;
        }
        self.advance(1);
        let mut current_class = String::new();
        let mut first_segment = true;

        loop {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if matches!(b, b';' | b'<' | b'.') {
                    break;
                }
                self.advance(1);
            }
            if let Some(segment) = self.input.get(start..self.pos)
                && !segment.is_empty()
            {
                if first_segment {
                    current_class.push_str(segment);
                    first_segment = false;
                } else {
                    current_class.push('$');
                    current_class.push_str(segment);
                }
                self.out.insert(internal_to_binary(&current_class));
            }

            if self.peek() == Some(b'<') {
                self.parse_type_arguments();
            }

            match self.peek() {
                Some(b'.') => {
                    self.advance(1);
                }
                Some(b';') => {
                    self.advance(1);
                    return true;
                }
                _ => return true,
            }
        }
    }

    fn parse_type_arguments(&mut self) {
        if self.peek() != Some(b'<') {
            return;
        }
        self.advance(1);
        while let Some(b) = self.peek() {
            match b {
                b'>' => {
                    self.advance(1);
                    return;
                }
                b'*' => {
                    self.advance(1);
                }
                b'+' | b'-' => {
                    self.advance(1);
                    if !self.parse_reference_type_signature() {
                        break;
                    }
                }
                _ => {
                    if !self.parse_reference_type_signature() {
                        self.advance(1);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_name_and_package_helpers() {
        assert_eq!(internal_to_binary("java/lang/String"), "java.lang.String");
        assert_eq!(binary_to_internal("java.lang.String"), "java/lang/String");
        assert_eq!(package_of("java.lang.String"), "java.lang");
        assert_eq!(package_of("Minimum"), "");
        assert_eq!(display_package(""), "<unnamed>");
        assert_eq!(display_package("java.util"), "java.util");
    }

    #[test]
    fn test_class_from_constant_name() {
        assert_eq!(
            class_from_constant_name("java/lang/Object"),
            Some("java.lang.Object".to_string())
        );
        assert_eq!(
            class_from_constant_name("[[Ljava/lang/String;"),
            Some("java.lang.String".to_string())
        );
        assert_eq!(class_from_constant_name("[I"), None);
        assert_eq!(class_from_constant_name("[[B"), None);
        assert_eq!(class_from_constant_name(""), None);
    }

    #[test]
    fn test_descriptors() {
        let mut out = BTreeSet::new();
        extract_field_descriptor_classes("[[Ljava/util/List;", &mut out);
        assert_eq!(out, BTreeSet::from(["java.util.List".to_string()]));

        out.clear();
        extract_method_descriptor_classes(
            "(I[Ljava/lang/String;Ljava/util/Map;)Ljava/io/InputStream;",
            &mut out,
        );
        assert_eq!(
            out,
            BTreeSet::from([
                "java.io.InputStream".to_string(),
                "java.lang.String".to_string(),
                "java.util.Map".to_string(),
            ])
        );
    }

    #[test]
    fn test_generic_signatures() {
        let mut out = BTreeSet::new();
        extract_signature_classes(
            "<T:Ljava/lang/Number;:Ljava/lang/Comparable<TT;>;>(Ljava/util/Map<Ljava/lang/String;+Ljava/util/List<*>;>;)Lcom/example/Outer<Ljava/lang/Integer;>.Inner<Ljava/math/BigDecimal;>;^Ljava/io/IOException;",
            &mut out,
        );
        assert_eq!(
            out,
            BTreeSet::from([
                "com.example.Outer".to_string(),
                "com.example.Outer$Inner".to_string(),
                "java.io.IOException".to_string(),
                "java.lang.Comparable".to_string(),
                "java.lang.Integer".to_string(),
                "java.lang.Number".to_string(),
                "java.lang.String".to_string(),
                "java.math.BigDecimal".to_string(),
                "java.util.List".to_string(),
                "java.util.Map".to_string(),
            ])
        );
    }

    #[test]
    fn test_malformed_and_edge_case_descriptors_and_signatures() {
        // Empty array class element name
        assert_eq!(class_from_constant_name("[L;"), None);
        assert_eq!(class_from_constant_name("[L"), None);

        // Field descriptors: empty class name, unterminated class name, primitives
        let mut out = BTreeSet::new();
        extract_field_descriptor_classes("L;I", &mut out);
        assert!(out.is_empty());
        extract_field_descriptor_classes("Ljava/lang/String", &mut out);
        assert!(out.is_empty());

        // Method descriptors: empty class name, unterminated class name
        extract_method_descriptor_classes("(L;I)V", &mut out);
        assert!(out.is_empty());
        extract_method_descriptor_classes("(Ljava/lang/String)V", &mut out);
        assert!(out.is_empty());

        // Method signatures: invalid param char, non-void return, throws invalid & type var, arrays
        extract_signature_classes("(?I[Ljava/lang/String;)Ljava/lang/Object;^TE;^!", &mut out);
        assert_eq!(
            out,
            BTreeSet::from([
                "java.lang.Object".to_string(),
                "java.lang.String".to_string(),
            ])
        );

        // Class/field signature with invalid char, primitives, and array
        out.clear();
        extract_signature_classes("?B[Ljava/lang/Double;", &mut out);
        assert_eq!(out, BTreeSet::from(["java.lang.Double".to_string()]));

        // Type parameters: missing colon, empty class bound, invalid bound
        out.clear();
        extract_signature_classes("<T>Ljava/lang/Object;", &mut out);
        assert!(out.is_empty());

        extract_signature_classes("<T::Ljava/io/Serializable;U:!>Ljava/lang/Object;", &mut out);
        assert!(out.contains("java.io.Serializable"));

        // Unclosed type variable
        out.clear();
        extract_signature_classes("TUnclosed", &mut out);
        assert!(out.is_empty());

        // Empty class segment, unclosed class signature, wildcard `-`, invalid wildcard & type arg
        out.clear();
        extract_signature_classes("L;", &mut out);
        assert!(out.is_empty());

        extract_signature_classes("L<Ljava/lang/String;>;", &mut out);
        assert_eq!(out, BTreeSet::from(["java.lang.String".to_string()]));

        out.clear();
        extract_signature_classes("Ljava/lang/String", &mut out);
        assert_eq!(out, BTreeSet::from(["java.lang.String".to_string()]));

        out.clear();
        extract_signature_classes(
            "Ljava/util/List<-Ljava/lang/Number;>;Ljava/util/List<+!>;Ljava/util/List<!>;",
            &mut out,
        );
        assert_eq!(
            out,
            BTreeSet::from(["java.lang.Number".to_string(), "java.util.List".to_string(),])
        );

        // Direct defensive guard checks on SigParser
        out.clear();
        let mut parser = SigParser::new("X", &mut out);
        parser.parse_type_parameters();
        assert!(!parser.parse_class_type_signature());
        parser.parse_type_arguments();
        assert_eq!(parser.pos, 0);
    }
}
