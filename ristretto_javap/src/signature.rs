//! JVMS §4.3 descriptor and §4.7.9.1 generic signature parser and Java type formatter.

use std::fmt::Write as _;

/// Parsed generic class signature (`Signature` attribute on a class).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClassSignature {
    pub(crate) type_parameters: Vec<TypeParameter>,
    pub(crate) superclass: ClassType,
    pub(crate) superinterfaces: Vec<ClassType>,
}

/// Parsed generic method signature (`Signature` attribute on a method).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct MethodSignature {
    pub(crate) type_parameters: Vec<TypeParameter>,
    pub(crate) parameters: Vec<JavaType>,
    pub(crate) return_type: JavaType,
    pub(crate) throws: Vec<JavaType>,
}

/// Formal type parameter (`<T extends Bound1 & Bound2>`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TypeParameter {
    pub(crate) name: String,
    pub(crate) class_bound: Option<JavaType>,
    pub(crate) interface_bounds: Vec<JavaType>,
}

/// Java type from a descriptor or generic signature.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum JavaType {
    Primitive(&'static str),
    Void,
    Class(ClassType),
    TypeVariable(String),
    Array(Box<Self>),
}

/// Parameterized or raw class type (including nested `Outer<A>.Inner<B>` suffixes).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClassType {
    pub(crate) segments: Vec<ClassTypeSegment>,
}

/// Single segment of a class type (e.g. `java.util.Map<java.lang.String, T>`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClassTypeSegment {
    pub(crate) name: String,
    pub(crate) type_arguments: Vec<TypeArgument>,
}

/// Generic type argument (`?`, `? extends T`, `? super T`, or `T`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TypeArgument {
    Any,
    Extends(JavaType),
    Super(JavaType),
    Exact(JavaType),
}

impl ClassType {
    pub(crate) fn is_java_lang_object(&self) -> bool {
        self.segments.len() == 1
            && self
                .segments
                .first()
                .is_some_and(|seg| seg.name == "java.lang.Object" && seg.type_arguments.is_empty())
    }

    pub(crate) fn format(&self) -> String {
        let mut out = String::new();
        for (index, segment) in self.segments.iter().enumerate() {
            if index > 0 {
                out.push('.');
            }
            out.push_str(&segment.name);
            if !segment.type_arguments.is_empty() {
                out.push('<');
                for (arg_index, arg) in segment.type_arguments.iter().enumerate() {
                    if arg_index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&arg.format());
                }
                out.push('>');
            }
        }
        out
    }
}

impl TypeArgument {
    pub(crate) fn format(&self) -> String {
        match self {
            Self::Any => "?".to_string(),
            Self::Extends(inner) => format!("? extends {}", inner.format()),
            Self::Super(inner) => format!("? super {}", inner.format()),
            Self::Exact(inner) => inner.format(),
        }
    }
}

impl JavaType {
    pub(crate) fn is_java_lang_object(&self) -> bool {
        matches!(self, Self::Class(class_type) if class_type.is_java_lang_object())
    }

    pub(crate) fn format(&self) -> String {
        match self {
            Self::Primitive(name) => (*name).to_string(),
            Self::Void => "void".to_string(),
            Self::Class(class_type) => class_type.format(),
            Self::TypeVariable(name) => name.clone(),
            Self::Array(element) => format!("{}[]", element.format()),
        }
    }
}

/// Format formal type parameters `<T extends ..., U>`.
///
/// When `verbose` is `true`, `OpenJDK` `javap` prints an explicit `extends java.lang.Object` for
/// unbounded type parameters; when `false`, `extends java.lang.Object` is omitted.
pub(crate) fn format_type_parameters(params: &[TypeParameter], verbose: bool) -> String {
    if params.is_empty() {
        return String::new();
    }
    let mut out = String::from("<");
    for (index, param) in params.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        out.push_str(&param.name);
        let mut bounds: Vec<String> = Vec::new();
        if let Some(class_bound) = &param.class_bound {
            let omit_object = !verbose && class_bound.is_java_lang_object();
            if !omit_object {
                bounds.push(class_bound.format());
            }
        }
        for iface in &param.interface_bounds {
            bounds.push(iface.format());
        }
        if !bounds.is_empty() {
            out.push_str(" extends ");
            for (bound_idx, bound) in bounds.iter().enumerate() {
                if bound_idx > 0 {
                    out.push_str(" & ");
                }
                out.push_str(bound);
            }
        }
    }
    out.push('>');
    out
}

/// Convert an internal JVM binary name (`java/lang/String`) to dotted Java form (`java.lang.String`).
pub(crate) fn internal_to_java_name(name: &str) -> String {
    name.replace('/', ".")
}

/// Format a parameter list `(T1, T2)` adjusting the last `[]` to `...` when `is_varargs` is set.
pub(crate) fn format_parameter_list(params: &[JavaType], is_varargs: bool) -> String {
    let mut out = String::from("(");
    let last_index = params.len().saturating_sub(1);
    for (index, param) in params.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        let formatted = param.format();
        if is_varargs
            && index == last_index
            && let Some(stripped) = formatted.strip_suffix("[]")
        {
            let _ = write!(out, "{stripped}...");
            continue;
        }
        out.push_str(&formatted);
    }
    out.push(')');
    out
}

/// Compute `OpenJDK` `javap`'s `args_size` (number of parameters plus 1 for non-static `this`).
pub(crate) fn compute_args_size(descriptor: &str, is_static: bool) -> usize {
    let mut count = usize::from(!is_static);
    let mut parser = Parser::new(descriptor);
    if !parser.eat(b'(') {
        return count;
    }
    while let Some(byte) = parser.peek() {
        if byte == b')' {
            break;
        }
        match byte {
            b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => {
                parser.pos += 1;
                count += 1;
            }
            b'L' => {
                parser.pos += 1;
                while let Some(ch) = parser.peek() {
                    parser.pos += 1;
                    if ch == b';' {
                        break;
                    }
                }
                count += 1;
            }
            b'[' => {
                while parser.peek() == Some(b'[') {
                    parser.pos += 1;
                }
                if parser.peek() == Some(b'L') {
                    parser.pos += 1;
                    while let Some(ch) = parser.peek() {
                        parser.pos += 1;
                        if ch == b';' {
                            break;
                        }
                    }
                } else if parser.peek().is_some() {
                    parser.pos += 1;
                }
                count += 1;
            }
            _ => break,
        }
    }
    count
}

/// Parse a JVMS class signature (`ClassSignature`).
pub(crate) fn parse_class_signature(input: &str) -> Option<ClassSignature> {
    let mut parser = Parser::new(input);
    let type_parameters = if parser.peek() == Some(b'<') {
        parser.parse_type_parameters()?
    } else {
        Vec::new()
    };
    let superclass = parser.parse_class_type()?;
    let mut superinterfaces = Vec::new();
    while !parser.is_eof() {
        superinterfaces.push(parser.parse_class_type()?);
    }
    Some(ClassSignature {
        type_parameters,
        superclass,
        superinterfaces,
    })
}

/// Parse a JVMS method signature or raw method descriptor.
pub(crate) fn parse_method_signature(input: &str) -> Option<MethodSignature> {
    let mut parser = Parser::new(input);
    let type_parameters = if parser.peek() == Some(b'<') {
        parser.parse_type_parameters()?
    } else {
        Vec::new()
    };
    if !parser.eat(b'(') {
        return None;
    }
    let mut parameters = Vec::new();
    while parser.peek() != Some(b')') {
        parameters.push(parser.parse_java_type()?);
    }
    parser.eat(b')');
    let return_type = if parser.eat(b'V') {
        JavaType::Void
    } else {
        parser.parse_java_type()?
    };
    let mut throws = Vec::new();
    while parser.eat(b'^') {
        throws.push(parser.parse_reference_type()?);
    }
    if !parser.is_eof() {
        return None;
    }
    Some(MethodSignature {
        type_parameters,
        parameters,
        return_type,
        throws,
    })
}

/// Parse a JVMS field signature or raw field descriptor (`JavaTypeSignature`).
pub(crate) fn parse_field_type(input: &str) -> Option<JavaType> {
    let mut parser = Parser::new(input);
    let ty = parser.parse_java_type()?;
    if !parser.is_eof() {
        return None;
    }
    Some(ty)
}

/// Parse a descriptor for an annotation type or class literal (handles `V` as well as any field type).
pub(crate) fn parse_descriptor_type(input: &str) -> Option<JavaType> {
    if input == "V" {
        return Some(JavaType::Void);
    }
    parse_field_type(input)
}

struct Parser<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_identifier(&mut self) -> Option<&'a str> {
        let start = self.pos;
        while let Some(byte) = self.peek() {
            if matches!(byte, b'.' | b';' | b'[' | b'/' | b'<' | b'>' | b':') {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            None
        } else {
            self.input.get(start..self.pos)
        }
    }

    fn parse_type_parameters(&mut self) -> Option<Vec<TypeParameter>> {
        if !self.eat(b'<') {
            return None;
        }
        let mut params = Vec::new();
        while self.peek() != Some(b'>') {
            let name = self.parse_identifier()?.to_string();
            if !self.eat(b':') {
                return None;
            }
            let class_bound = if matches!(self.peek(), Some(b'L' | b'T' | b'[')) {
                Some(self.parse_reference_type()?)
            } else {
                None
            };
            let mut interface_bounds = Vec::new();
            while self.eat(b':') {
                interface_bounds.push(self.parse_reference_type()?);
            }
            params.push(TypeParameter {
                name,
                class_bound,
                interface_bounds,
            });
        }
        self.eat(b'>');
        Some(params)
    }

    fn parse_java_type(&mut self) -> Option<JavaType> {
        match self.peek()? {
            b'B' => {
                self.pos += 1;
                Some(JavaType::Primitive("byte"))
            }
            b'C' => {
                self.pos += 1;
                Some(JavaType::Primitive("char"))
            }
            b'D' => {
                self.pos += 1;
                Some(JavaType::Primitive("double"))
            }
            b'F' => {
                self.pos += 1;
                Some(JavaType::Primitive("float"))
            }
            b'I' => {
                self.pos += 1;
                Some(JavaType::Primitive("int"))
            }
            b'J' => {
                self.pos += 1;
                Some(JavaType::Primitive("long"))
            }
            b'S' => {
                self.pos += 1;
                Some(JavaType::Primitive("short"))
            }
            b'Z' => {
                self.pos += 1;
                Some(JavaType::Primitive("boolean"))
            }
            _ => self.parse_reference_type(),
        }
    }

    fn parse_reference_type(&mut self) -> Option<JavaType> {
        match self.peek()? {
            b'L' => Ok::<_, ()>(JavaType::Class(self.parse_class_type()?)).ok(),
            b'T' => {
                self.pos += 1;
                let name = self.parse_identifier()?.to_string();
                if !self.eat(b';') {
                    return None;
                }
                Some(JavaType::TypeVariable(name))
            }
            b'[' => {
                self.pos += 1;
                let inner = self.parse_java_type()?;
                Some(JavaType::Array(Box::new(inner)))
            }
            _ => None,
        }
    }

    fn parse_class_type(&mut self) -> Option<ClassType> {
        if !self.eat(b'L') {
            return None;
        }
        let mut segments = Vec::new();
        let mut first_name = String::new();
        loop {
            let ident = self.parse_identifier()?;
            first_name.push_str(ident);
            if self.eat(b'/') {
                first_name.push('.');
            } else {
                break;
            }
        }
        let first_args = if self.peek() == Some(b'<') {
            self.parse_type_arguments()?
        } else {
            Vec::new()
        };
        segments.push(ClassTypeSegment {
            name: first_name,
            type_arguments: first_args,
        });
        while self.eat(b'.') {
            let suffix_name = self.parse_identifier()?.to_string();
            let suffix_args = if self.peek() == Some(b'<') {
                self.parse_type_arguments()?
            } else {
                Vec::new()
            };
            segments.push(ClassTypeSegment {
                name: suffix_name,
                type_arguments: suffix_args,
            });
        }
        if !self.eat(b';') {
            return None;
        }
        Some(ClassType { segments })
    }

    fn parse_type_arguments(&mut self) -> Option<Vec<TypeArgument>> {
        if !self.eat(b'<') {
            return None;
        }
        let mut args = Vec::new();
        while self.peek() != Some(b'>') {
            let arg = match self.peek()? {
                b'*' => {
                    self.pos += 1;
                    TypeArgument::Any
                }
                b'+' => {
                    self.pos += 1;
                    TypeArgument::Extends(self.parse_reference_type()?)
                }
                b'-' => {
                    self.pos += 1;
                    TypeArgument::Super(self.parse_reference_type()?)
                }
                _ => TypeArgument::Exact(self.parse_reference_type()?),
            };
            args.push(arg);
        }
        self.eat(b'>');
        Some(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_signature_parser_and_args_size_edge_cases() {
        assert_eq!(compute_args_size("I", false), 1);
        assert_eq!(compute_args_size("([[I[[Ljava/lang/String;[?)", true), 3);
        assert_eq!(compute_args_size("([", true), 1);

        assert!(parse_method_signature("()Vextra").is_none());
        assert!(parse_field_type("II").is_none());
        assert_eq!(parse_descriptor_type("V"), Some(JavaType::Void));
        assert!(parse_field_type("L;").is_none());

        assert!(Parser::new("bad").parse_type_parameters().is_none());
        assert!(parse_class_signature("<T>Ljava/lang/Object;").is_none());
        assert!(parse_field_type("TT").is_none());
        assert!(parse_field_type("?").is_none());

        assert!(Parser::new("bad").parse_class_type().is_none());
        assert!(parse_field_type("Ljava/lang/String").is_none());
        assert!(Parser::new("bad").parse_type_arguments().is_none());

        let nested =
            parse_field_type("Ljava/util/Map<Ljava/lang/String;>.Entry<Ljava/lang/Integer;>;")
                .unwrap();
        assert_eq!(
            nested.format(),
            "java.util.Map<java.lang.String>.Entry<java.lang.Integer>"
        );
    }
}
