//! JVM class name, field/method descriptor, and generic signature utilities.

use std::collections::BTreeSet;

/// Convert a JVM internal class name (`java/lang/Thread$State`) to its canonical display name
/// used in `jdeprscan --list` (`java.lang.Thread.State`).
#[must_use]
pub fn internal_to_canonical(internal_name: &str) -> String {
    internal_name.replace(['/', '$'], ".")
}

/// Convert a binary class name (`java.lang.Thread$State`) to a JVM internal class name
/// (`java/lang/Thread$State`), preserving `$` for nested classes.
#[must_use]
pub fn binary_to_internal(binary_name: &str) -> String {
    binary_name.replace('.', "/")
}

/// Convert a JVM internal class name (`java/lang/Thread$State`) to a binary class name
/// (`java.lang.Thread$State`), preserving `$` for nested classes.
#[must_use]
pub fn internal_to_binary(internal_name: &str) -> String {
    internal_name.replace('/', ".")
}

/// Extract the JVM internal class name from a `CONSTANT_Class_info` name entry.
///
/// Array descriptors such as `[Ljava/util/Observable;` or `[[Ljava/lang/String;` unwrap to their
/// element internal name (`java/util/Observable`, `java/lang/String`), while primitive array
/// descriptors (`[I`, `[[B`) return `None`.
#[must_use]
pub fn class_from_constant_name(raw: &str) -> Option<&str> {
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with('[') {
        let trimmed = raw.trim_start_matches('[');
        let inner = trimmed.strip_prefix('L')?.strip_suffix(';')?;
        if inner.is_empty() {
            return None;
        }
        return Some(inner);
    }
    Some(raw)
}

/// Extract the unwrapped JVM internal class name from a single JVMS §4.3.2 field descriptor.
///
/// Returns `Some("java/util/Observable")` for `"Ljava/util/Observable;"` or
/// `"[[Ljava/util/Observable;"`, and `None` for primitive or malformed descriptors.
#[must_use]
pub fn class_from_field_descriptor(descriptor: &str) -> Option<&str> {
    let trimmed = descriptor.trim_start_matches('[');
    let inner = trimmed.strip_prefix('L')?.strip_suffix(';')?;
    if inner.is_empty() { None } else { Some(inner) }
}

/// Parsed parameter and return type internal class names from a JVMS §4.3.3 method descriptor.
///
/// Each parameter slot holds `Some(internal_name)` for object/object-array parameters or `None`
/// for primitive/primitive-array parameters, preserving exact parameter order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MethodDescriptorTypes<'a> {
    /// Unwrapped object internal class names for each parameter in order.
    pub parameter_classes: Vec<&'a str>,
    /// Unwrapped object internal class name for the return type, if non-void and non-primitive.
    pub return_class: Option<&'a str>,
}

/// Parse a JVMS §4.3.3 method descriptor into its parameter and return object internal class names.
#[must_use]
pub fn parse_method_descriptor_classes(descriptor: &str) -> MethodDescriptorTypes<'_> {
    let mut parameter_classes = Vec::new();
    let mut return_class = None;

    let Some(rest) = descriptor.strip_prefix('(') else {
        return MethodDescriptorTypes {
            parameter_classes,
            return_class,
        };
    };
    let Some((params_part, ret_part)) = rest.split_once(')') else {
        return MethodDescriptorTypes {
            parameter_classes,
            return_class,
        };
    };

    let bytes = params_part.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        while bytes.get(i) == Some(&b'[') {
            i += 1;
        }
        match bytes.get(i).copied() {
            Some(b'L') => {
                if let Some(semi_rel) = params_part.get(i + 1..).and_then(|s| s.find(';')) {
                    let end = i + 1 + semi_rel;
                    if let Some(cls) = params_part.get(i + 1..end)
                        && !cls.is_empty()
                    {
                        parameter_classes.push(cls);
                    }
                    i = end + 1;
                } else {
                    break;
                }
            }
            Some(_) => {
                i += 1;
            }
            None => {
                if i == start {
                    break;
                }
            }
        }
    }

    return_class = class_from_field_descriptor(ret_part);
    MethodDescriptorTypes {
        parameter_classes,
        return_class,
    }
}

/// Format a single JVM type descriptor starting at byte offset `pos` into its `jdeprscan --list`
/// Java type string, returning `(formatted, next_pos)`.
///
/// For example, `"[Ljavax/security/cert/X509Certificate;"` formats to
/// `"javax.security.cert.X509Certificate[]"`.
#[must_use]
pub fn format_descriptor_type(descriptor: &str, pos: usize) -> Option<(String, usize)> {
    let bytes = descriptor.as_bytes();
    let mut i = pos;
    let mut dims = 0usize;
    while bytes.get(i) == Some(&b'[') {
        dims += 1;
        i += 1;
    }
    let ch = *bytes.get(i)?;
    let (base, next) = match ch {
        b'B' => ("byte".to_string(), i + 1),
        b'C' => ("char".to_string(), i + 1),
        b'D' => ("double".to_string(), i + 1),
        b'F' => ("float".to_string(), i + 1),
        b'I' => ("int".to_string(), i + 1),
        b'J' => ("long".to_string(), i + 1),
        b'S' => ("short".to_string(), i + 1),
        b'Z' => ("boolean".to_string(), i + 1),
        b'V' => ("void".to_string(), i + 1),
        b'L' => {
            let tail = descriptor.get(i + 1..)?;
            let semi = tail.find(';')?;
            let raw = tail.get(..semi)?;
            (internal_to_canonical(raw), i + 1 + semi + 1)
        }
        _ => return None,
    };
    let mut out = base;
    for _ in 0..dims {
        out.push_str("[]");
    }
    Some((out, next))
}

/// Format a method or constructor into its `OpenJDK` `jdeprscan --list` signature string.
///
/// - Constructors (`name == "<init>"`): `java.lang.Integer(int)`
/// - Methods: `int java.util.Date.getYear()`
#[must_use]
pub fn format_member_list_signature(
    owner_internal: &str,
    member_name: &str,
    descriptor: &str,
) -> String {
    let owner = internal_to_canonical(owner_internal);
    let Some(bytes) = descriptor.as_bytes().get(1..) else {
        return format!("{owner}.{member_name}{descriptor}");
    };
    if !descriptor.starts_with('(') {
        return format!("{owner}.{member_name}");
    }

    let mut params = Vec::new();
    let mut pos = 1usize;
    while pos < descriptor.len() {
        if descriptor.as_bytes().get(pos) == Some(&b')') {
            pos += 1;
            break;
        }
        let Some((ty, next)) = format_descriptor_type(descriptor, pos) else {
            break;
        };
        params.push(ty);
        pos = next;
    }

    let params_joined = params.join(",");
    if member_name == "<init>" {
        let _ = bytes;
        return format!("{owner}({params_joined})");
    }
    let ret =
        format_descriptor_type(descriptor, pos).map_or_else(|| "void".to_string(), |(ty, _)| ty);
    format!("{ret} {owner}.{member_name}({params_joined})")
}

/// Extract all JVM internal class names referenced anywhere inside a JVMS §4.7.9.1 generic
/// class, field, or method signature.
pub fn extract_signature_internal_classes(signature: &str, out: &mut BTreeSet<String>) {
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
            if self.peek() == Some(b'V') {
                self.advance(1);
            } else {
                let _ = self.parse_java_type_signature();
            }
            while self.peek() == Some(b'^') {
                self.advance(1);
                if !self.parse_reference_type_signature() {
                    break;
                }
            }
        } else {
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
            let Some(colon) = self.rest().find(':') else {
                self.pos = self.input.len();
                return;
            };
            self.advance(colon);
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
                self.out.insert(current_class.clone());
            }

            if self.peek() == Some(b'<') {
                self.parse_type_arguments();
            }

            match self.peek() {
                Some(b'.') => self.advance(1),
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
                b'*' => self.advance(1),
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
    fn test_name_conversions() {
        assert_eq!(
            internal_to_canonical("javax/swing/text/TableView$TableCell"),
            "javax.swing.text.TableView.TableCell"
        );
        assert_eq!(
            binary_to_internal("java.lang.Thread$State"),
            "java/lang/Thread$State"
        );
        assert_eq!(
            internal_to_binary("java/lang/Thread$State"),
            "java.lang.Thread$State"
        );
    }

    #[test]
    fn test_class_from_constant_and_field_descriptor() {
        assert_eq!(
            class_from_constant_name("java/util/Observable"),
            Some("java/util/Observable")
        );
        assert_eq!(
            class_from_constant_name("[[Ljava/util/Observable;"),
            Some("java/util/Observable")
        );
        assert_eq!(class_from_constant_name("[I"), None);
        assert_eq!(class_from_constant_name(""), None);

        assert_eq!(
            class_from_field_descriptor("Ljava/io/LineNumberInputStream;"),
            Some("java/io/LineNumberInputStream")
        );
        assert_eq!(
            class_from_field_descriptor("[Ljavax/security/cert/X509Certificate;"),
            Some("javax/security/cert/X509Certificate")
        );
        assert_eq!(class_from_field_descriptor("I"), None);
        assert_eq!(class_from_field_descriptor("[B"), None);
    }

    #[test]
    fn test_parse_method_descriptor_classes() {
        let parsed = parse_method_descriptor_classes(
            "(I[Ljava/util/Observable;Ljava/io/LineNumberInputStream;)Ljava/io/StringBufferInputStream;",
        );
        assert_eq!(
            parsed.parameter_classes,
            vec!["java/util/Observable", "java/io/LineNumberInputStream"]
        );
        assert_eq!(parsed.return_class, Some("java/io/StringBufferInputStream"));

        let void_parsed = parse_method_descriptor_classes("(II)V");
        assert_eq!(void_parsed.parameter_classes, Vec::<&str>::new());
        assert_eq!(void_parsed.return_class, None);
    }

    #[test]
    fn test_format_member_list_signature() {
        assert_eq!(
            format_member_list_signature("java/lang/Integer", "<init>", "(I)V"),
            "java.lang.Integer(int)"
        );
        assert_eq!(
            format_member_list_signature(
                "javax/net/ssl/SSLSession",
                "getPeerCertificateChain",
                "()[Ljavax/security/cert/X509Certificate;",
            ),
            "javax.security.cert.X509Certificate[] javax.net.ssl.SSLSession.getPeerCertificateChain()"
        );
        assert_eq!(
            format_member_list_signature(
                "java/security/Provider",
                "<init>",
                "(Ljava/lang/String;DLjava/lang/String;)V",
            ),
            "java.security.Provider(java.lang.String,double,java.lang.String)"
        );
    }

    #[test]
    fn test_extract_signature_internal_classes() {
        let mut out = BTreeSet::new();
        extract_signature_internal_classes(
            "<T:Ljava/util/Observable;>(Ljava/util/List<TT;>;)Ljava/util/Map<Ljava/lang/String;+Ljava/util/Observer;>;^Ljavax/security/cert/CertificateException;",
            &mut out,
        );
        assert!(out.contains("java/util/Observable"));
        assert!(out.contains("java/util/Observer"));
        assert!(out.contains("javax/security/cert/CertificateException"));
        assert!(out.contains("java/util/List"));
        assert!(out.contains("java/util/Map"));
    }

    #[test]
    fn test_descriptor_edge_and_malformed_cases() {
        assert_eq!(class_from_constant_name("[L;"), None);
        assert_eq!(class_from_field_descriptor("L;"), None);

        // Malformed method descriptors
        let no_open = parse_method_descriptor_classes("IV");
        assert_eq!(no_open.parameter_classes, Vec::<&str>::new());
        assert_eq!(no_open.return_class, None);
        assert_eq!(no_open.clone(), no_open);
        assert_ne!(format!("{no_open:?}"), "");

        let no_close = parse_method_descriptor_classes("(Ljava/lang/String;");
        assert_eq!(no_close.parameter_classes, Vec::<&str>::new());
        assert_eq!(no_close.return_class, None);

        let empty_cls = parse_method_descriptor_classes("(L;Ljava/util/Date;)V");
        assert_eq!(empty_cls.parameter_classes, vec!["java/util/Date"]);

        let missing_semi = parse_method_descriptor_classes("(Ljava/util/Date)V");
        assert_eq!(missing_semi.parameter_classes, Vec::<&str>::new());

        let trailing_array = parse_method_descriptor_classes("([)V");
        assert_eq!(trailing_array.parameter_classes, Vec::<&str>::new());

        // Primitive & invalid descriptor types
        for (desc, expected) in [
            ("B", "byte"),
            ("C", "char"),
            ("D", "double"),
            ("F", "float"),
            ("I", "int"),
            ("J", "long"),
            ("S", "short"),
            ("Z", "boolean"),
            ("V", "void"),
            ("[[I", "int[][]"),
        ] {
            let (ty, next) = format_descriptor_type(desc, 0).unwrap();
            assert_eq!(ty, expected);
            assert_eq!(next, desc.len());
        }
        assert_eq!(format_descriptor_type("X", 0), None);
        assert_eq!(format_descriptor_type("", 0), None);

        // format_member_list_signature fallbacks
        assert_eq!(format_member_list_signature("a/B", "m", ""), "a.B.m");
        assert_eq!(format_member_list_signature("a/B", "m", "I"), "a.B.m");
        assert_eq!(
            format_member_list_signature("a/B", "m", "(X)V"),
            "void a.B.m()"
        );
        assert_eq!(
            format_member_list_signature("a/B", "m", "()"),
            "void a.B.m()"
        );
    }

    #[test]
    fn test_extract_signature_internal_classes_edge_cases() {
        let mut out = BTreeSet::new();

        // Void return, primitive params, unexpected chars, malformed throws
        extract_signature_internal_classes("(?IJ[Ljava/util/Date;[I)V^?", &mut out);
        assert!(out.contains("java/util/Date"));

        // Non-method signature with unexpected leading characters
        out.clear();
        extract_signature_internal_classes("???Ljava/util/Observable;", &mut out);
        assert!(out.contains("java/util/Observable"));

        // Interface-only bound `::`, missing colon `<T>`, malformed bound `<T:?>`
        out.clear();
        extract_signature_internal_classes(
            "<T::Ljava/io/Serializable;>Ljava/lang/Object;",
            &mut out,
        );
        assert!(out.contains("java/io/Serializable"));

        out.clear();
        extract_signature_internal_classes("<T>", &mut out);
        assert!(out.is_empty());

        out.clear();
        extract_signature_internal_classes("<T:?>Ljava/util/Observer;", &mut out);
        assert!(out.is_empty());

        // Unterminated type var, malformed bounded wildcard, inner class `.Entry`, empty segment, unterminated class, wildcards
        out.clear();
        extract_signature_internal_classes("TT", &mut out);
        assert!(out.is_empty());

        out.clear();
        extract_signature_internal_classes("Ljava/util/List<+?>;", &mut out);
        assert!(out.contains("java/util/List"));

        out.clear();
        extract_signature_internal_classes(
            "Ljava/util/Map<*-Ljava/util/Date;?Ljava/util/Observer;>.Entry<Ljava/util/Observable;>;",
            &mut out,
        );
        assert!(out.contains("java/util/Map"));
        assert!(out.contains("java/util/Map$Entry"));
        assert!(out.contains("java/util/Date"));
        assert!(out.contains("java/util/Observer"));
        assert!(out.contains("java/util/Observable"));

        out.clear();
        extract_signature_internal_classes("L;", &mut out);
        assert!(out.is_empty());

        out.clear();
        extract_signature_internal_classes("Ljava/util/Date", &mut out);
        assert!(out.contains("java/util/Date"));

        // Defensive guards on SigParser helper methods when peek doesn't match
        out.clear();
        let mut parser = SigParser::new("X", &mut out);
        parser.parse_type_parameters();
        assert!(!parser.parse_class_type_signature());
        parser.parse_type_arguments();
        assert!(!parser.parse_reference_type_signature());
    }
}
