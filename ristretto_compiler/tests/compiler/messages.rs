//! Independent expected diagnostics for generated programs. Compare the
//! complete, ordered list of error codes and messages, including recovery errors.
pub(super) fn rendered_errors(rendered: &str) -> String {
    rendered
        .lines()
        .filter_map(|line| {
            let (code, message) = line.strip_prefix("error[")?.split_once("]: ")?;
            Some(format!("{code} {message}"))
        })
        .collect::<Vec<_>>()
        .join(" || ")
}

fn qualified(ty: &str) -> String {
    match ty.trim_end_matches("[]") {
        "Object" | "Number" | "Cloneable" | "CharSequence" | "String" | "Boolean" | "Byte"
        | "Character" | "Short" | "Integer" | "Long" | "Float" | "Double" | "Exception" => {
            format!("java.lang.{ty}")
        }
        _ => ty.to_owned(),
    }
}

fn incompatible(from: &str, to: &str) -> String {
    format!(
        "J0210 incompatible types: required `{}`, provided `{}`",
        qualified(to),
        qualified(from)
    )
}

fn binary(left: &str, op: &str, right: &str) -> String {
    let left = qualified(left);
    let right = qualified(right);
    let kind = match op {
        "+" | "-" | "*" | "/" | "%" => "arithmetic operator",
        "&" | "|" | "^" => "bitwise operator",
        "<<" | ">>" | ">>>" => "shift operator",
        "<" | "<=" | ">" | ">=" => "comparison",
        "&&" | "||" => "binary operator",
        "==" | "!=" => return format!("J0200 incomparable types: {left} and {right}"),
        _ if op.ends_with('=') => "compound assignment",
        _ => panic!("unknown binary operator {op}"),
    };
    format!("J0200 bad operand types for {kind}: {left}, {right}")
}

fn dimensions(detail: &str) -> String {
    let mut errors =
        vec!["J0002 array dimension after empty dimension"; detail.matches("[][2]").count()];
    match (detail.starts_with("[2]"), detail.ends_with("{}")) {
        (true, true) => {
            errors.push("J0002 array creation with both dimension expressions and initialization");
        }
        (false, false) => errors.push("J0002 array dimension missing"),
        _ => {}
    }
    errors.join(" || ")
}

fn modifier(site: &str, name: &str) -> &'static str {
    match (site, name) {
        ("class" | "member", _) => "J0203 modifier not allowed on this type declaration",
        ("field" | "interface", _) => "J0203 illegal combination of field modifiers",
        ("constructor", _) => "J0203 illegal constructor modifiers",
        ("parameter", _) => "J0203 illegal parameter modifier",
        ("method", "abstract") => "J0203 abstract methods cannot have a body",
        ("method", "native") => "J0203 native methods cannot have a body",
        ("method", _) => "J0203 illegal combination of method modifiers",
        ("local", "synchronized") => "J0002 '(' expected",
        ("local", _) => "J0002 expression expected",
        _ => panic!("unknown modifier site {site}"),
    }
}

fn list(arg: &str) -> String {
    format!(
        "java.util.List<{}>",
        arg.replace("Object", "java.lang.Object")
    )
}

pub(super) fn expected(id: &str) -> String {
    let (family, detail) = id.split_once('/').expect("case family");
    match family {
        "keywords" => match detail {
            "class" | "boolean" => "J0002 identifier expected || J0002 identifier expected",
            "default" => "J0002 identifier expected || J0002 type expected",
            _ => "J0002 identifier expected",
        }
        .to_owned(),
        "assignment" | "cast" | "return" | "arrays" | "invocation" | "boxing" | "array-super"
        | "constants" => {
            let (from, to) = detail.split_once('-').expect("source and target types");
            match family {
                "cast" => format!(
                    "J0200 incompatible types: {} cannot be converted to {}",
                    qualified(from),
                    qualified(to)
                ),
                "arrays" => incompatible(&format!("{from}[]"), &format!("{to}[]")),
                "invocation" => format!(
                    "J0220 cannot apply `take({})` to any overload",
                    qualified(from)
                ),
                "constants" => incompatible("int", from),
                _ => incompatible(from, to),
            }
        }
        "binary" | "compound" => {
            let (left, rest) = detail.split_once('/').expect("left operand");
            // Divide and divide-assign contain the separator themselves.
            let (op, right) = rest.rsplit_once('/').expect("right operand");
            binary(left, op, right)
        }
        "unary" | "postfix" => {
            let (op, operand) = detail.split_once('/').expect("operator");
            let what = match op {
                "++" | "--" => "increment/decrement",
                "!" => "unary operator '!'",
                "~" => "unary operator '~'",
                _ => "unary operator",
            };
            format!("J0200 bad operand type {} for {what}", qualified(operand))
        }
        "dimensions" => dimensions(detail),
        "null" => incompatible("<null>", detail),
        "targets" | "type-use" => {
            "J0200 annotation interface not applicable to this kind of declaration".to_owned()
        }
        "exhaustive" => {
            "J0204 the switch expression does not cover all possible input values".to_owned()
        }
        _ => context_message(family, detail),
    }
}

fn context_message(family: &str, detail: &str) -> String {
    let parts: Vec<_> = detail.split('/').collect();
    match (family, parts.as_slice()) {
        ("index", [_, ty]) => format!(
            "J0200 incompatible types: {} cannot be converted to int",
            qualified(ty)
        ),
        ("containment", [a, b]) => incompatible(&list(a), &list(b)),
        ("read", [a, b]) => incompatible(if a.starts_with('?') { "E" } else { a }, b),
        ("write", [_, arg]) => {
            format!(
                "J0220 cannot apply `add({})` to any overload",
                qualified(arg)
            )
        }
        ("bounds", [_, "method-reference", _]) => {
            "J0201 invalid method reference: cannot find matching method pick in Probe".to_owned()
        }
        ("bounds", [_, _, arg]) => format!(
            "J0220 cannot apply `pick({})` to any overload",
            qualified(arg)
        ),
        ("sam", ["argument", _, _]) => {
            "J0201 invalid method reference: cannot find matching method consume in Probe"
                .to_owned()
        }
        ("sam", ["result", a, b]) => format!(
            "J0200 bad return type in method reference: {} cannot be converted to {}",
            qualified(a),
            qualified(b)
        ),
        ("sam", [_, a, b]) => incompatible(a, b),
        ("throws", ["override", ty, _]) => format!(
            "J0202 work cannot override work in Port: overridden method does not throw {}",
            qualified(ty)
        ),
        ("throws", [_, ty, _]) => {
            format!("J0330 unhandled checked exception `{}`", qualified(ty))
        }
        ("join", [_, _, "return" | "throw", "return" | "throw"]) => {
            "J0321 unreachable statement".to_owned()
        }
        ("join", [_, "read", _, _]) => {
            "J0300 variable n might not have been initialized".to_owned()
        }
        ("join", [_, "write", _, _]) => {
            "J0300 variable n might already have been assigned".to_owned()
        }
        ("contextual", [name, "type"]) => format!("J0002 '{name}' is not allowed here"),
        ("modifiers", [site, name]) => modifier(site, name).to_owned(),
        _ => panic!("missing expected diagnostic for {family}/{detail}"),
    }
}

pub(super) fn assert_message(
    result: ristretto_compiler::Result<ristretto_compiler::CompileOutput>,
    expected: &str,
) {
    let rendered = crate::harness::source_error(result);
    let messages: Vec<_> = rendered
        .lines()
        .filter_map(|line| line.split_once(": error: ").map(|(_, msg)| msg))
        .collect();
    assert_eq!(messages, [expected], "{rendered}");
}
