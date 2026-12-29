//! JVM class and method descriptor formatting helpers matching `OpenJDK` 25 `jnativescan`.
//!
//! Specifically matches `JNativeScanTask.qualName(ClassDesc)` and
//! `MethodTypeDesc.displayDescriptor()`.

/// Convert a JVM internal class name (`java/lang/ModuleLayer$Controller`) into its qualified
/// binary name (`java.lang.ModuleLayer$Controller`), matching `JNativeScanTask.qualName`.
#[must_use]
pub fn internal_to_binary(internal: &str) -> String {
    internal.replace('/', ".")
}

/// Convert a qualified binary class name (`java.lang.System`) into a JVM internal name
/// (`java/lang/System`).
#[must_use]
pub fn binary_to_internal(binary: &str) -> String {
    binary.replace('.', "/")
}

/// Extract the dot-separated package name of a binary class name (empty string for the unnamed
/// package).
#[must_use]
pub fn package_of(binary_class_name: &str) -> &str {
    binary_class_name
        .rsplit_once('.')
        .map_or("", |(pkg, _)| pkg)
}

/// Return the unqualified display name of a JVM internal class name, matching
/// `java.lang.constant.ClassDesc.displayName()`.
///
/// For example:
/// - `"java/lang/String"` -> `"String"`
/// - `"java/lang/ModuleLayer$Controller"` -> `"ModuleLayer$Controller"`
/// - `"RootNative"` -> `"RootNative"`
#[must_use]
pub fn simple_name_of_internal(internal: &str) -> &str {
    internal
        .rsplit_once('/')
        .map_or(internal, |(_, simple)| simple)
}

/// Format a JVM method descriptor (e.g., `(Ljava/lang/String;[[IJ)[I`) using `OpenJDK`'s
/// `MethodTypeDesc.displayDescriptor()` format (e.g., `(String,int[][],long)int[]`).
///
/// Parameter types use their unqualified display names separated by `,` with no spaces, followed
/// immediately by the return type's unqualified display name.
#[must_use]
pub fn display_method_descriptor(descriptor: &str) -> String {
    let Some(rest) = descriptor.strip_prefix('(') else {
        return descriptor.to_string();
    };
    let Some((params_raw, ret_raw)) = rest.split_once(')') else {
        return descriptor.to_string();
    };

    let mut out = String::with_capacity(descriptor.len());
    out.push('(');

    let mut cursor = params_raw;
    let mut first = true;
    while !cursor.is_empty() {
        let Some((ty, next)) = parse_field_descriptor(cursor) else {
            return descriptor.to_string();
        };
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&ty);
        cursor = next;
    }

    out.push(')');
    if let Some((ret_ty, trailing)) = parse_field_descriptor(ret_raw)
        && trailing.is_empty()
    {
        out.push_str(&ret_ty);
        out
    } else {
        descriptor.to_string()
    }
}

/// Parse one JVM field or return-type descriptor from the start of `input`, returning its
/// `ClassDesc.displayName()` representation and the remaining unparsed slice.
fn parse_field_descriptor(input: &str) -> Option<(String, &str)> {
    let mut dims: usize = 0;
    let mut cursor = input;
    while let Some(rest) = cursor.strip_prefix('[') {
        dims += 1;
        cursor = rest;
    }

    let first = cursor.as_bytes().first().copied()?;
    let (base, remaining) = match first {
        b'B' => ("byte", cursor.get(1..)?),
        b'C' => ("char", cursor.get(1..)?),
        b'D' => ("double", cursor.get(1..)?),
        b'F' => ("float", cursor.get(1..)?),
        b'I' => ("int", cursor.get(1..)?),
        b'J' => ("long", cursor.get(1..)?),
        b'S' => ("short", cursor.get(1..)?),
        b'Z' => ("boolean", cursor.get(1..)?),
        b'V' if dims == 0 => ("void", cursor.get(1..)?),
        b'L' => {
            let after_l = cursor.get(1..)?;
            let (internal, after_semi) = after_l.split_once(';')?;
            if internal.is_empty() {
                return None;
            }
            (simple_name_of_internal(internal), after_semi)
        }
        _ => return None,
    };

    let mut formatted = String::with_capacity(base.len() + dims * 2);
    formatted.push_str(base);
    for _ in 0..dims {
        formatted.push_str("[]");
    }
    Some((formatted, remaining))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_internal_and_binary_conversion() {
        assert_eq!(
            internal_to_binary("java/lang/ModuleLayer$Controller"),
            "java.lang.ModuleLayer$Controller"
        );
        assert_eq!(internal_to_binary("RootNative"), "RootNative");
        assert_eq!(
            binary_to_internal("java.lang.foreign.Linker"),
            "java/lang/foreign/Linker"
        );
        assert_eq!(package_of("java.lang.System"), "java.lang");
        assert_eq!(package_of("RootNative"), "");
    }

    #[test]
    fn test_display_method_descriptor_primitives_and_void() {
        assert_eq!(display_method_descriptor("()V"), "()void");
        assert_eq!(
            display_method_descriptor("(BCDFIJSZ)V"),
            "(byte,char,double,float,int,long,short,boolean)void"
        );
    }

    #[test]
    fn test_display_method_descriptor_objects_inner_and_arrays() {
        assert_eq!(
            display_method_descriptor("(Ljava/lang/String;[[IJ)[I"),
            "(String,int[][],long)int[]"
        );
        assert_eq!(
            display_method_descriptor(
                "(Ljava/lang/foreign/MemorySegment;Ljava/lang/foreign/FunctionDescriptor;[Ljava/lang/foreign/Linker$Option;)Ljava/lang/invoke/MethodHandle;"
            ),
            "(MemorySegment,FunctionDescriptor,Linker$Option[])MethodHandle"
        );
        assert_eq!(
            display_method_descriptor("(Ljava/lang/Module;)Ljava/lang/ModuleLayer$Controller;"),
            "(Module)ModuleLayer$Controller"
        );
        assert_eq!(
            display_method_descriptor("(I[D[[Ljava/lang/Object;)Ljava/lang/String;"),
            "(int,double[],Object[][])String"
        );
    }

    #[test]
    fn test_display_method_descriptor_malformed_passthrough() {
        assert_eq!(display_method_descriptor("invalid"), "invalid");
        assert_eq!(
            display_method_descriptor("(Ljava/lang/String;"),
            "(Ljava/lang/String;"
        );
        assert_eq!(display_method_descriptor("(L;)V"), "(L;)V");
        assert_eq!(display_method_descriptor("(X)V"), "(X)V");
        assert_eq!(display_method_descriptor("()"), "()");
        assert_eq!(display_method_descriptor("([V)V"), "([V)V");
    }
}
