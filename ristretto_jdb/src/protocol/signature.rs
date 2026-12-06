//! JNI type signature parsing, formatting, and class pattern matching utilities.

use super::constants::Tag;

/// Converts a Java source type name (such as `java.lang.String`, `int`, or `int[][]`) into a JNI
/// type signature (`Ljava/lang/String;`, `I`, `[[I`).
#[must_use]
pub fn class_name_to_signature(name: &str) -> String {
    let mut trimmed = name.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut dims = 0usize;
    while let Some(stripped) = trimmed.strip_suffix("[]") {
        dims += 1;
        trimmed = stripped.trim_end();
    }
    let mut out = String::with_capacity(dims + trimmed.len() + 2);
    for _ in 0..dims {
        out.push('[');
    }
    match trimmed {
        "boolean" => out.push('Z'),
        "byte" => out.push('B'),
        "char" => out.push('C'),
        "short" => out.push('S'),
        "int" => out.push('I'),
        "long" => out.push('J'),
        "float" => out.push('F'),
        "double" => out.push('D'),
        "void" => out.push('V'),
        other if other.starts_with('[') || (other.starts_with('L') && other.ends_with(';')) => {
            out.push_str(other);
        }
        other => {
            out.push('L');
            for ch in other.chars() {
                out.push(if ch == '.' { '/' } else { ch });
            }
            out.push(';');
        }
    }
    out
}

/// Converts a JNI type signature (`Ljava/lang/String;`, `[I`, `Z`, `V`) into a Java source type
/// name (`java.lang.String`, `int[]`, `boolean`, `void`).
#[must_use]
pub fn signature_to_type_name(signature: &str) -> String {
    let mut dims = 0usize;
    let mut rest = signature;
    while let Some(stripped) = rest.strip_prefix('[') {
        dims += 1;
        rest = stripped;
    }
    let base = match rest {
        "B" => "byte".to_string(),
        "C" => "char".to_string(),
        "D" => "double".to_string(),
        "F" => "float".to_string(),
        "I" => "int".to_string(),
        "J" => "long".to_string(),
        "S" => "short".to_string(),
        "Z" => "boolean".to_string(),
        "V" => "void".to_string(),
        other => other
            .strip_prefix('L')
            .and_then(|s| s.strip_suffix(';'))
            .map_or_else(|| other.to_string(), |inner| inner.replace('/', ".")),
    };
    if dims == 0 {
        return base;
    }
    let mut out = String::with_capacity(base.len() + dims * 2);
    out.push_str(&base);
    for _ in 0..dims {
        out.push_str("[]");
    }
    out
}

/// Parses a JNI method descriptor (such as `(ILjava/lang/String;)Z`) into parameter type names and
/// return type name.
#[must_use]
pub fn parse_method_signature(descriptor: &str) -> Option<(Vec<String>, String)> {
    let rest = descriptor.strip_prefix('(')?;
    let (params_str, ret_str) = rest.split_once(')')?;
    let mut params = Vec::new();
    let mut cursor = params_str;
    while !cursor.is_empty() {
        let (elem, next) = split_next_jni_type(cursor)?;
        params.push(signature_to_type_name(elem));
        cursor = next;
    }
    Some((params, signature_to_type_name(ret_str)))
}

/// Parses a JNI method descriptor into parameter [`Tag`]s and return [`Tag`].
#[must_use]
pub fn parse_method_param_tags(descriptor: &str) -> Option<(Vec<Tag>, Tag)> {
    let body = descriptor.strip_prefix('(')?;
    let (params_str, ret_str) = body.split_once(')')?;
    let mut params = Vec::new();
    let mut cursor = params_str;
    while !cursor.is_empty() {
        let (elem, next) = split_next_jni_type(cursor)?;
        params.push(Tag::from_signature(elem)?);
        cursor = next;
    }
    let return_tag = Tag::from_signature(ret_str)?;
    Some((params, return_tag))
}

fn split_next_jni_type(input: &str) -> Option<(&str, &str)> {
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    while bytes.get(idx).copied() == Some(b'[') {
        idx += 1;
    }
    let first = bytes.get(idx).copied()?;
    let end = if first == b'L' {
        let semi = input.get(idx..)?.find(';')?;
        idx + semi + 1
    } else {
        idx + 1
    };
    Some((input.get(..end)?, input.get(end..)?))
}

/// Tests whether a fully qualified Java class name matches a JDB/JDWP class pattern.
///
/// Patterns may have a leading `*`, a trailing `*`, be `*`, or match an exact class name.
#[must_use]
pub fn class_pattern_matches(pattern: &str, class_name: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return class_name.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return class_name.ends_with(suffix);
    }
    pattern == class_name
}
