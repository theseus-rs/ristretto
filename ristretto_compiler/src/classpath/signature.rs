//! JVMS §4.7.9 generic signature parser (`ClassSignature`, `MethodSignature`, `TypeSignature`).

/// Parsed generic type parameter (`T:Bound1:Bound2`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SigTypeParam {
    /// Type parameter identifier.
    pub name: String,
    /// Optional class bound (`None` if omitted, e.g., `T::Comparable<T>`).
    pub class_bound: Option<SigType>,
    /// Interface bounds.
    pub interface_bounds: Vec<SigType>,
}

/// Wildcard type argument inside a generic signature.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SigTypeArg {
    /// Unbounded `*` (`?`).
    Star,
    /// Upper-bounded `+T` (`? extends T`).
    Extends(SigType),
    /// Lower-bounded `-T` (`? super T`).
    Super(SigType),
    /// Exact type `T`.
    Exact(SigType),
}

/// A single segment of a class type signature (`Outer<A>.Inner<B>`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SigClassSegment {
    /// Simple or package-qualified segment name (slash-separated for the first segment).
    pub name: String,
    /// Type arguments on this segment.
    pub type_args: Vec<SigTypeArg>,
}

/// A parsed JVMS generic type or field descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SigType {
    /// Primitive byte (`B`), char (`C`), double (`D`), float (`F`), int (`I`), long (`J`), short (`S`), boolean (`Z`).
    Base(char),
    /// `V` (`void`).
    Void,
    /// Class or interface type (`Ljava/util/Map<TK;TV;>.Entry<TK;TV;>;`).
    Class {
        /// Segments; the full JVM internal name is formed by joining segment names with `$`.
        segments: Vec<SigClassSegment>,
    },
    /// Type variable reference (`TT;`).
    TypeVar(String),
    /// Array type (`[T`).
    Array(Box<Self>),
}

impl SigType {
    /// Return the erased JVM internal class name for a [`SigType::Class`] (joining nested segments with `$`).
    #[must_use]
    pub fn class_internal_name(&self) -> Option<String> {
        if let Self::Class { segments } = self {
            let mut out = String::new();
            for (idx, seg) in segments.iter().enumerate() {
                if idx > 0 {
                    out.push('$');
                }
                out.push_str(&seg.name);
            }
            Some(out)
        } else {
            None
        }
    }
}

/// Parsed JVMS §4.7.9 `ClassSignature`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClassSignature {
    /// Class type parameters.
    pub type_params: Vec<SigTypeParam>,
    /// Superclass type.
    pub super_class: SigType,
    /// Implemented/extended superinterface types.
    pub super_interfaces: Vec<SigType>,
}

/// Parsed JVMS §4.7.9 `MethodSignature` (or plain method descriptor).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MethodSignature {
    /// Method type parameters.
    pub type_params: Vec<SigTypeParam>,
    /// Parameter types.
    pub params: Vec<SigType>,
    /// Return type (or `SigType::Void`).
    pub return_type: SigType,
    /// Optional `^` throws type signatures.
    pub throws: Vec<SigType>,
}

/// Maximum recursion depth allowed while parsing nested generic signatures and array types.
const MAX_SIG_DEPTH: usize = 256;

struct SigParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> SigParser<'a> {
    const fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn with_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.depth >= MAX_SIG_DEPTH {
            return None;
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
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

    fn take_until(&mut self, stop: impl Fn(u8) -> bool) -> &'a str {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if stop(b) {
                break;
            }
            self.pos += 1;
        }
        std::str::from_utf8(self.bytes.get(start..self.pos).unwrap_or(&[])).unwrap_or("")
    }

    fn parse_type_params(&mut self) -> Option<Vec<SigTypeParam>> {
        if !self.eat(b'<') {
            return Some(Vec::new());
        }
        let mut params = Vec::new();
        while self.peek().is_some_and(|b| b != b'>') {
            let name = self.take_until(|b| b == b':').to_string();
            if !self.eat(b':') {
                return None;
            }
            let class_bound = if matches!(self.peek(), Some(b'L' | b'T' | b'[')) {
                Some(self.parse_type()?)
            } else {
                None
            };
            let mut interface_bounds = Vec::new();
            while self.eat(b':') {
                interface_bounds.push(self.parse_type()?);
            }
            params.push(SigTypeParam {
                name,
                class_bound,
                interface_bounds,
            });
        }
        if !self.eat(b'>') {
            return None;
        }
        Some(params)
    }

    fn parse_type(&mut self) -> Option<SigType> {
        let b = self.peek()?;
        match b {
            b'B' | b'C' | b'D' | b'F' | b'I' | b'J' | b'S' | b'Z' => {
                self.pos += 1;
                Some(SigType::Base(char::from(b)))
            }
            b'V' => {
                self.pos += 1;
                Some(SigType::Void)
            }
            b'[' => {
                self.pos += 1;
                self.with_depth(|p| Some(SigType::Array(Box::new(p.parse_type()?))))
            }
            b'T' => {
                self.pos += 1;
                let name = self.take_until(|c| c == b';').to_string();
                if !self.eat(b';') {
                    return None;
                }
                Some(SigType::TypeVar(name))
            }
            b'L' => self.parse_class_type(),
            _ => None,
        }
    }

    fn parse_class_type(&mut self) -> Option<SigType> {
        self.with_depth(|p| {
            if !p.eat(b'L') {
                return None;
            }
            let mut segments = Vec::new();
            loop {
                let name = p
                    .take_until(|c| matches!(c, b'<' | b';' | b'.'))
                    .to_string();
                let type_args = if p.eat(b'<') {
                    p.parse_type_args()?
                } else {
                    Vec::new()
                };
                segments.push(SigClassSegment { name, type_args });
                if !p.eat(b'.') {
                    break;
                }
            }
            if !p.eat(b';') {
                return None;
            }
            Some(SigType::Class { segments })
        })
    }

    fn parse_type_args(&mut self) -> Option<Vec<SigTypeArg>> {
        self.with_depth(|p| {
            let mut args = Vec::new();
            while p.peek().is_some_and(|c| c != b'>') {
                match p.peek()? {
                    b'*' => {
                        p.pos += 1;
                        args.push(SigTypeArg::Star);
                    }
                    b'+' => {
                        p.pos += 1;
                        args.push(SigTypeArg::Extends(p.parse_type()?));
                    }
                    b'-' => {
                        p.pos += 1;
                        args.push(SigTypeArg::Super(p.parse_type()?));
                    }
                    _ => {
                        args.push(SigTypeArg::Exact(p.parse_type()?));
                    }
                }
            }
            if !p.eat(b'>') {
                return None;
            }
            Some(args)
        })
    }
}

/// Parse a JVMS `ClassSignature` attribute value.
#[must_use]
pub fn parse_class_signature(sig: &str) -> Option<ClassSignature> {
    let mut p = SigParser::new(sig);
    let type_params = p.parse_type_params()?;
    let super_class = p.parse_type()?;
    let mut super_interfaces = Vec::new();
    while p.peek().is_some() {
        super_interfaces.push(p.parse_type()?);
    }
    Some(ClassSignature {
        type_params,
        super_class,
        super_interfaces,
    })
}

/// Parse a JVMS `MethodSignature` or method descriptor (`(II)V`, `<T:Ljava/lang/Object;>(TT;)TT;`).
#[must_use]
pub fn parse_method_signature(sig: &str) -> Option<MethodSignature> {
    let mut p = SigParser::new(sig);
    let type_params = p.parse_type_params()?;
    if !p.eat(b'(') {
        return None;
    }
    let mut params = Vec::new();
    while p.peek().is_some_and(|c| c != b')') {
        params.push(p.parse_type()?);
    }
    if !p.eat(b')') {
        return None;
    }
    let return_type = p.parse_type()?;
    let mut throws = Vec::new();
    while p.eat(b'^') {
        throws.push(p.parse_type()?);
    }
    Some(MethodSignature {
        type_params,
        params,
        return_type,
        throws,
    })
}

/// Parse a JVMS field/type signature or descriptor (`Ljava/util/List<Ljava/lang/String;>;`, `[I`).
#[must_use]
pub fn parse_field_signature(sig: &str) -> Option<SigType> {
    let mut p = SigParser::new(sig);
    p.parse_type()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_generic_signatures() {
        let cs = parse_class_signature(
            "<K:Ljava/lang/Object;V::Ljava/lang/Comparable<-TV;>;>Ljava/util/AbstractMap<TK;TV;>;Ljava/util/Map<TK;TV;>;",
        )
        .expect("class sig");
        assert_eq!(cs.type_params.len(), 2);
        assert_eq!(cs.type_params[0].name, "K");
        assert!(cs.type_params[1].class_bound.is_none());
        assert_eq!(cs.type_params[1].interface_bounds.len(), 1);
        assert_eq!(
            cs.super_class.class_internal_name().as_deref(),
            Some("java/util/AbstractMap")
        );
        assert_eq!(cs.super_interfaces.len(), 1);

        let ms = parse_method_signature(
            "<T:Ljava/lang/Object;>(Ljava/util/List<+TT;>;)TT;^Ljava/io/IOException;",
        )
        .expect("method sig");
        assert_eq!(ms.type_params.len(), 1);
        assert_eq!(ms.params.len(), 1);
        assert_eq!(ms.return_type, SigType::TypeVar("T".to_string()));
        assert_eq!(ms.throws.len(), 1);
    }

    #[test]
    fn test_deep_signature_recursion_is_bounded() {
        let deep_array = format!("{}I", "[".repeat(300));
        assert!(parse_field_signature(&deep_array).is_none());

        let max_legal_array = format!("{}I", "[".repeat(255));
        assert!(parse_field_signature(&max_legal_array).is_some());

        let deep_generic = format!("{}LA;{}", "LA<".repeat(300), ">;".repeat(300));
        assert!(parse_field_signature(&deep_generic).is_none());
    }

    #[test]
    fn test_signature_void_nested_and_malformed_paths() {
        // Multi-segment nested class internal name (`$`)
        let nested =
            parse_field_signature("Lpkg/Outer<Ljava/lang/String;>.Inner;").expect("nested");
        assert_eq!(
            nested.class_internal_name().as_deref(),
            Some("pkg/Outer$Inner")
        );
        assert!(SigType::Void.class_internal_name().is_none());

        // Void return in method signature
        let ms = parse_method_signature("()V").expect("void method");
        assert_eq!(ms.return_type, SigType::Void);

        // Malformed signatures covering every error branch
        assert!(parse_class_signature("<T>Ljava/lang/Object;").is_none());
        assert!(parse_class_signature("<T:Ljava/lang/Object;Ljava/lang/Object;").is_none());
        assert!(parse_class_signature("BAD").is_none());
        assert!(parse_field_signature("TT").is_none());
        assert!(parse_field_signature("?").is_none());
        assert!(parse_field_signature("Lpkg/A").is_none());
        assert!(parse_field_signature("Lpkg/A<Ljava/lang/String;").is_none());
        assert!(parse_method_signature(")V").is_none());
        assert!(parse_method_signature("(I").is_none());
    }
}
