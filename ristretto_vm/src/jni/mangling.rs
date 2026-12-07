//! JNI native method symbol name mangling (JNI Specification §2: Resolving Native Method Names).

use std::fmt::Write;

/// Escapes a JNI identifier component according to the JNI Specification:
/// - `_` -> `_1`
/// - `;` -> `_2`
/// - `[` -> `_3`
/// - `/` -> `_`
/// - ASCII alphanumeric -> unchanged
/// - Any other UTF-16 code unit `u` -> `_0xxxx` (lowercase 4-digit hex)
pub(crate) fn escape_jni_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for ch in input.chars() {
        match ch {
            '/' => out.push('_'),
            '_' => out.push_str("_1"),
            ';' => out.push_str("_2"),
            '[' => out.push_str("_3"),
            c if c.is_ascii_alphanumeric() => out.push(c),
            c => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    let _ = write!(out, "_0{:04x}", *unit);
                }
            }
        }
    }
    out
}

/// Computes the JNI short symbol name (`Java_<pkg>_<cls>_<method>`).
#[must_use]
pub(crate) fn short_symbol_name(class_name: &str, method_name: &str) -> String {
    let escaped_class = escape_jni_component(class_name);
    let escaped_method = escape_jni_component(method_name);
    format!("Java_{escaped_class}_{escaped_method}")
}

/// Computes the JNI overloaded long symbol name (`Java_<pkg>_<cls>_<method>__<params>`).
#[must_use]
pub(crate) fn long_symbol_name(class_name: &str, method_name: &str, descriptor: &str) -> String {
    let short = short_symbol_name(class_name, method_name);
    let params = descriptor
        .strip_prefix('(')
        .and_then(|rest| rest.split_once(')'))
        .map_or("", |(p, _)| p);
    let escaped_params = escape_jni_component(params);
    format!("{short}__{escaped_params}")
}

/// Returns candidate JNI symbol names in resolution order (short name, then overloaded long name).
#[must_use]
pub(crate) fn candidate_symbol_names(
    class_name: &str,
    method_name: &str,
    descriptor: &str,
) -> Vec<String> {
    let short = short_symbol_name(class_name, method_name);
    let long = long_symbol_name(class_name, method_name, descriptor);
    vec![short, long]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_short_and_long_mangling() {
        assert_eq!(short_symbol_name("pkg/Cls", "f"), "Java_pkg_Cls_f");
        assert_eq!(
            long_symbol_name("pkg/Cls", "f", "(ILjava/lang/String;)D"),
            "Java_pkg_Cls_f__ILjava_lang_String_2"
        );
        assert_eq!(
            long_symbol_name("pkg/Cls$Inner", "foo_bar", "([I[Ljava/lang/Object;)V"),
            "Java_pkg_Cls_00024Inner_foo_1bar___3I_3Ljava_lang_Object_2"
        );
    }

    #[test]
    fn test_unicode_mangling() {
        assert_eq!(
            short_symbol_name("pkg/Café", "αβ"),
            "Java_pkg_Caf_000e9__003b1_003b2"
        );
    }
}
