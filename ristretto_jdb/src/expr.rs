//! Java expression tokenizer and recursive-descent parser for `jdb` commands (`print`, `dump`,
//! `eval`, `set`, `lock`, `disablegc`, `enablegc`, `kill`).

use crate::error::{Error, Result};

/// Maximum AST depth allowed by the expression parser (guards parsing, evaluation, and drop
/// even under unoptimized builds with small thread stacks).
const MAX_EXPR_DEPTH: usize = 64;

/// Literal value in a parsed debugger expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    /// `null` literal.
    Null,
    /// Boolean literal (`true` or `false`).
    Bool(bool),
    /// 32-bit integer literal.
    Int(i32),
    /// 64-bit integer literal (`...L`).
    Long(i64),
    /// 32-bit floating-point literal (`...f`).
    Float(f32),
    /// 64-bit floating-point literal.
    Double(f64),
    /// UTF-16 character literal (`'a'`).
    Char(u16),
    /// String literal (`"..."`).
    String(String),
}

/// Unary prefix operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    /// Arithmetic negation (`-`).
    Neg,
    /// Unary plus (`+`).
    Pos,
    /// Logical negation (`!`).
    Not,
    /// Bitwise complement (`~`).
    BitNot,
}

/// Binary infix operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    /// Addition or string concatenation (`+`).
    Add,
    /// Subtraction (`-`).
    Sub,
    /// Multiplication (`*`).
    Mul,
    /// Division (`/`).
    Div,
    /// Remainder (`%`).
    Rem,
    /// Left shift (`<<`).
    Shl,
    /// Signed right shift (`>>`).
    Shr,
    /// Unsigned right shift (`>>>`).
    UShr,
    /// Bitwise AND (`&`).
    BitAnd,
    /// Bitwise XOR (`^`).
    BitXor,
    /// Bitwise OR (`|`).
    BitOr,
    /// Less than (`<`).
    Lt,
    /// Less than or equal (`<=`).
    Le,
    /// Greater than (`>`).
    Gt,
    /// Greater than or equal (`>=`).
    Ge,
    /// Equality (`==`).
    Eq,
    /// Inequality (`!=`).
    Ne,
    /// Logical AND (`&&`).
    And,
    /// Logical OR (`||`).
    Or,
}

/// Abstract syntax tree for a `jdb` Java expression.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// Literal constant.
    Literal(Literal),
    /// Receiver reference `this`.
    This,
    /// Simple identifier (local variable, field, or class name prefix).
    Ident(String),
    /// Dotted member access (`target.name`).
    FieldAccess {
        /// Receiver expression or class name prefix.
        target: Box<Self>,
        /// Field or nested type name.
        name: String,
    },
    /// Array indexing (`array[index]`).
    Index {
        /// Array expression.
        array: Box<Self>,
        /// Integer index expression.
        index: Box<Self>,
    },
    /// Method invocation (`name(args)` or `target.name(args)`).
    Call {
        /// Optional receiver or class qualifier.
        target: Option<Box<Self>>,
        /// Method name.
        name: String,
        /// Evaluated argument expressions.
        args: Vec<Self>,
    },
    /// Constructor invocation (`new ClassName(args)`).
    New {
        /// Qualified class name.
        class_name: String,
        /// Constructor arguments.
        args: Vec<Self>,
    },
    /// Unary prefix operation.
    Unary {
        /// Operator.
        op: UnaryOp,
        /// Operand expression.
        expr: Box<Self>,
    },
    /// Binary infix operation.
    Binary {
        /// Operator.
        op: BinaryOp,
        /// Left-hand operand.
        left: Box<Self>,
        /// Right-hand operand.
        right: Box<Self>,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Literal(Literal),
    This,
    New,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Comma,
    Assign,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Tilde,
    Amp,
    AmpAmp,
    Pipe,
    PipePipe,
    Caret,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
    UShr,
}

/// Parses a Java debugger expression string into an [`Expr`] AST.
///
/// # Errors
/// Returns [`Error::Evaluation`] if the input contains lexical or syntax errors.
pub fn parse_expr(input: &str) -> Result<Expr> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err(Error::Evaluation("empty expression".to_string()));
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_or()?;
    if parser.pos < parser.tokens.len() {
        return Err(Error::Evaluation(format!(
            "unexpected trailing token in expression: {:?}",
            parser.peek()
        )));
    }
    Ok(expr)
}

/// Parses a `set <lvalue> = <expr>` assignment into `(lhs, rhs)`.
///
/// # Errors
/// Returns [`Error::Evaluation`] if the assignment lacks `=`, has an invalid lvalue, or fails to
/// parse.
pub fn parse_assignment(input: &str) -> Result<(Expr, Expr)> {
    let tokens = tokenize(input)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let lhs = parser.parse_postfix()?;
    if !matches!(
        lhs,
        Expr::Ident(_) | Expr::FieldAccess { .. } | Expr::Index { .. }
    ) {
        return Err(Error::Evaluation(
            "left-hand side of assignment must be a variable, field, or array element".to_string(),
        ));
    }
    if parser.peek() != Some(&Token::Assign) {
        return Err(Error::Evaluation(
            "expected '=' in assignment expression".to_string(),
        ));
    }
    parser.pos += 1;
    let rhs = parser.parse_or()?;
    if parser.pos < parser.tokens.len() {
        return Err(Error::Evaluation(format!(
            "unexpected trailing token in assignment: {:?}",
            parser.peek()
        )));
    }
    Ok((lhs, rhs))
}

fn tokenize(input: &str) -> Result<Vec<Token>> {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while let Some(&ch) = chars.get(i) {
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if let Some((tok, next_i)) = tokenize_punct(&chars, i)? {
            tokens.push(tok);
            i = next_i;
            continue;
        }
        match ch {
            '"' => {
                let (s, next_i) = read_string_literal(&chars, i)?;
                tokens.push(Token::Literal(Literal::String(s)));
                i = next_i;
            }
            '\'' => {
                let (c, next_i) = read_char_literal(&chars, i)?;
                tokens.push(Token::Literal(Literal::Char(c)));
                i = next_i;
            }
            c if c.is_ascii_digit() => {
                let (lit, next_i) = read_number(&chars, i)?;
                tokens.push(Token::Literal(lit));
                i = next_i;
            }
            c if is_ident_start(c) => {
                let (tok, next_i) = read_ident(&chars, i);
                tokens.push(tok);
                i = next_i;
            }
            other => {
                return Err(Error::Evaluation(format!(
                    "unexpected character '{other}' in expression"
                )));
            }
        }
    }
    Ok(tokens)
}

fn tokenize_punct(chars: &[char], i: usize) -> Result<Option<(Token, usize)>> {
    let ch = *chars.get(i).unwrap_or(&'\0');
    let next = chars.get(i + 1).copied();
    let tok = match ch {
        '(' => (Token::LParen, i + 1),
        ')' => (Token::RParen, i + 1),
        '[' => (Token::LBracket, i + 1),
        ']' => (Token::RBracket, i + 1),
        ',' => (Token::Comma, i + 1),
        '+' => (Token::Plus, i + 1),
        '-' => (Token::Minus, i + 1),
        '*' => (Token::Star, i + 1),
        '/' => (Token::Slash, i + 1),
        '%' => (Token::Percent, i + 1),
        '~' => (Token::Tilde, i + 1),
        '^' => (Token::Caret, i + 1),
        '.' => {
            if next.is_some_and(|c| c.is_ascii_digit()) {
                let (lit, next_i) = read_number(chars, i)?;
                (Token::Literal(lit), next_i)
            } else {
                (Token::Dot, i + 1)
            }
        }
        '=' => {
            if next == Some('=') {
                (Token::EqEq, i + 2)
            } else {
                (Token::Assign, i + 1)
            }
        }
        '!' => {
            if next == Some('=') {
                (Token::BangEq, i + 2)
            } else {
                (Token::Bang, i + 1)
            }
        }
        '&' => {
            if next == Some('&') {
                (Token::AmpAmp, i + 2)
            } else {
                (Token::Amp, i + 1)
            }
        }
        '|' => {
            if next == Some('|') {
                (Token::PipePipe, i + 2)
            } else {
                (Token::Pipe, i + 1)
            }
        }
        '<' => match next {
            Some('=') => (Token::Le, i + 2),
            Some('<') => (Token::Shl, i + 2),
            _ => (Token::Lt, i + 1),
        },
        '>' => match (next, chars.get(i + 2).copied()) {
            (Some('='), _) => (Token::Ge, i + 2),
            (Some('>'), Some('>')) => (Token::UShr, i + 3),
            (Some('>'), _) => (Token::Shr, i + 2),
            _ => (Token::Gt, i + 1),
        },
        _ => return Ok(None),
    };
    Ok(Some(tok))
}

fn read_ident(chars: &[char], start: usize) -> (Token, usize) {
    let mut i = start + 1;
    while chars.get(i).is_some_and(|&c| is_ident_part(c)) {
        i += 1;
    }
    let word: String = chars.get(start..i).unwrap_or_default().iter().collect();
    let tok = match word.as_str() {
        "true" => Token::Literal(Literal::Bool(true)),
        "false" => Token::Literal(Literal::Bool(false)),
        "null" => Token::Literal(Literal::Null),
        "this" => Token::This,
        "new" => Token::New,
        _ => Token::Ident(word),
    };
    (tok, i)
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '$'
}

fn is_ident_part(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn read_escape(chars: &[char], idx: usize) -> Result<(char, usize)> {
    let escaped = *chars
        .get(idx)
        .ok_or_else(|| Error::Evaluation("unterminated escape sequence".to_string()))?;
    match escaped {
        'n' => Ok(('\n', idx + 1)),
        'r' => Ok(('\r', idx + 1)),
        't' => Ok(('\t', idx + 1)),
        'b' => Ok(('\u{0008}', idx + 1)),
        'f' => Ok(('\u{000C}', idx + 1)),
        '\\' => Ok(('\\', idx + 1)),
        '\'' => Ok(('\'', idx + 1)),
        '"' => Ok(('"', idx + 1)),
        '0' => Ok(('\0', idx + 1)),
        'u' => {
            let hex_chars = chars.get(idx + 1..idx + 5).ok_or_else(|| {
                Error::Evaluation("incomplete \\uXXXX unicode escape".to_string())
            })?;
            let hex: String = hex_chars.iter().collect();
            let code = u32::from_str_radix(&hex, 16)
                .map_err(|_| Error::Evaluation(format!("invalid unicode escape \\u{hex}")))?;
            let ch = char::from_u32(code)
                .ok_or_else(|| Error::Evaluation(format!("invalid unicode scalar \\u{hex}")))?;
            Ok((ch, idx + 5))
        }
        other => Err(Error::Evaluation(format!(
            "unknown escape sequence '\\{other}'"
        ))),
    }
}

fn read_string_literal(chars: &[char], start: usize) -> Result<(String, usize)> {
    let mut i = start + 1;
    let mut out = String::new();
    while let Some(&ch) = chars.get(i) {
        if ch == '"' {
            return Ok((out, i + 1));
        }
        if ch == '\\' {
            let (esc, next_i) = read_escape(chars, i + 1)?;
            out.push(esc);
            i = next_i;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    Err(Error::Evaluation("unterminated string literal".to_string()))
}

fn read_char_literal(chars: &[char], start: usize) -> Result<(u16, usize)> {
    let mut i = start + 1;
    let ch = *chars
        .get(i)
        .ok_or_else(|| Error::Evaluation("unterminated char literal".to_string()))?;
    let val = if ch == '\\' {
        let (esc, next_i) = read_escape(chars, i + 1)?;
        i = next_i;
        esc
    } else {
        i += 1;
        ch
    };
    if chars.get(i) != Some(&'\'') {
        return Err(Error::Evaluation("unterminated char literal".to_string()));
    }
    let mut utf16 = [0u16; 2];
    let encoded = val.encode_utf16(&mut utf16);
    if encoded.len() != 1 {
        return Err(Error::Evaluation(
            "character literal exceeds BMP UTF-16 code unit".to_string(),
        ));
    }
    Ok((utf16[0], i + 1))
}

fn read_number(chars: &[char], start: usize) -> Result<(Literal, usize)> {
    let mut i = start;
    // Hex or binary integer prefix.
    if chars.get(i) == Some(&'0')
        && let Some(&prefix) = chars.get(i + 1)
        && matches!(prefix, 'x' | 'X' | 'b' | 'B')
    {
        let radix = if matches!(prefix, 'x' | 'X') { 16 } else { 2 };
        i += 2;
        let mut digits = String::new();
        while let Some(&c) = chars.get(i) {
            if c == '_' {
                i += 1;
            } else if c.is_digit(radix) {
                digits.push(c);
                i += 1;
            } else {
                break;
            }
        }
        let is_long = matches!(chars.get(i), Some('l' | 'L'));
        if is_long {
            i += 1;
        }
        if digits.is_empty() {
            return Err(Error::Evaluation(
                "invalid radix integer literal".to_string(),
            ));
        }
        if is_long {
            let val = u64::from_str_radix(&digits, radix)
                .map_err(|_| Error::Evaluation(format!("invalid long literal '{digits}'")))?;
            return Ok((Literal::Long(i64::from_be_bytes(val.to_be_bytes())), i));
        }
        let val = u32::from_str_radix(&digits, radix)
            .map_err(|_| Error::Evaluation(format!("invalid int literal '{digits}'")))?;
        return Ok((Literal::Int(i32::from_be_bytes(val.to_be_bytes())), i));
    }

    let mut raw = String::new();
    let mut is_float_syntax = false;
    while let Some(&c) = chars.get(i) {
        if c == '_' {
            i += 1;
        } else if c.is_ascii_digit() {
            raw.push(c);
            i += 1;
        } else if c == '.' && !is_float_syntax {
            is_float_syntax = true;
            raw.push(c);
            i += 1;
        } else if matches!(c, 'e' | 'E') {
            is_float_syntax = true;
            raw.push(c);
            i += 1;
            if let Some(&sign @ ('+' | '-')) = chars.get(i) {
                raw.push(sign);
                i += 1;
            }
        } else {
            break;
        }
    }

    match chars.get(i) {
        Some('l' | 'L') if !is_float_syntax => {
            let val = raw
                .parse::<i64>()
                .map_err(|_| Error::Evaluation(format!("invalid long literal '{raw}L'")))?;
            Ok((Literal::Long(val), i + 1))
        }
        Some('f' | 'F') => {
            let val = raw
                .parse::<f32>()
                .map_err(|_| Error::Evaluation(format!("invalid float literal '{raw}f'")))?;
            Ok((Literal::Float(val), i + 1))
        }
        Some('d' | 'D') => {
            let val = raw
                .parse::<f64>()
                .map_err(|_| Error::Evaluation(format!("invalid double literal '{raw}d'")))?;
            Ok((Literal::Double(val), i + 1))
        }
        _ if is_float_syntax => {
            let val = raw
                .parse::<f64>()
                .map_err(|_| Error::Evaluation(format!("invalid double literal '{raw}'")))?;
            Ok((Literal::Double(val), i))
        }
        _ => {
            if let Ok(val) = raw.parse::<i32>() {
                Ok((Literal::Int(val), i))
            } else if let Ok(val) = raw.parse::<i64>() {
                Ok((Literal::Long(val), i))
            } else {
                Err(Error::Evaluation(format!(
                    "invalid integer literal '{raw}'"
                )))
            }
        }
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn check_depth(&self, extra: usize) -> Result<()> {
        if self.depth.saturating_add(extra) >= MAX_EXPR_DEPTH {
            return Err(Error::Evaluation(
                "expression nesting exceeds maximum depth".to_string(),
            ));
        }
        Ok(())
    }

    fn parse_nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.check_depth(0)?;
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }

    const fn binary_op_prec(tok: &Token) -> Option<(BinaryOp, u8)> {
        match tok {
            Token::PipePipe => Some((BinaryOp::Or, 1)),
            Token::AmpAmp => Some((BinaryOp::And, 2)),
            Token::Pipe => Some((BinaryOp::BitOr, 3)),
            Token::Caret => Some((BinaryOp::BitXor, 4)),
            Token::Amp => Some((BinaryOp::BitAnd, 5)),
            Token::EqEq => Some((BinaryOp::Eq, 6)),
            Token::BangEq => Some((BinaryOp::Ne, 6)),
            Token::Lt => Some((BinaryOp::Lt, 7)),
            Token::Le => Some((BinaryOp::Le, 7)),
            Token::Gt => Some((BinaryOp::Gt, 7)),
            Token::Ge => Some((BinaryOp::Ge, 7)),
            Token::Shl => Some((BinaryOp::Shl, 8)),
            Token::Shr => Some((BinaryOp::Shr, 8)),
            Token::UShr => Some((BinaryOp::UShr, 8)),
            Token::Plus => Some((BinaryOp::Add, 9)),
            Token::Minus => Some((BinaryOp::Sub, 9)),
            Token::Star => Some((BinaryOp::Mul, 10)),
            Token::Slash => Some((BinaryOp::Div, 10)),
            Token::Percent => Some((BinaryOp::Rem, 10)),
            _ => None,
        }
    }

    fn parse_binary_prec(&mut self, min_prec: u8) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        let mut chain = 0usize;
        while let Some((op, prec)) = self.peek().and_then(Self::binary_op_prec) {
            if prec < min_prec {
                break;
            }
            chain += 1;
            self.check_depth(chain)?;
            self.pos += 1;
            let right = self.parse_binary_prec(prec + 1)?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next_token(&mut self) -> Option<Token> {
        let tok = self.tokens.get(self.pos).cloned();
        if tok.is_some() {
            self.pos += 1;
        }
        tok
    }

    fn parse_or(&mut self) -> Result<Expr> {
        self.parse_binary_prec(1)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        let mut ops = Vec::new();
        while let Some(op) = match self.peek() {
            Some(Token::Minus) => Some(UnaryOp::Neg),
            Some(Token::Plus) => Some(UnaryOp::Pos),
            Some(Token::Bang) => Some(UnaryOp::Not),
            Some(Token::Tilde) => Some(UnaryOp::BitNot),
            _ => None,
        } {
            self.check_depth(ops.len())?;
            self.pos += 1;
            ops.push(op);
        }
        let added = ops.len();
        self.depth += added;
        let result = self.parse_postfix();
        self.depth -= added;
        let mut expr = result?;
        for op in ops.into_iter().rev() {
            expr = Expr::Unary {
                op,
                expr: Box::new(expr),
            };
        }
        Ok(expr)
    }

    fn parse_postfix(&mut self) -> Result<Expr> {
        let mut expr = self.parse_primary()?;
        let mut chain = 0usize;
        loop {
            match self.peek() {
                Some(Token::Dot) => {
                    chain += 1;
                    self.check_depth(chain)?;
                    self.pos += 1;
                    let name = match self.next_token() {
                        Some(Token::Ident(name)) => name,
                        other => {
                            return Err(Error::Evaluation(format!(
                                "expected member name after '.', got {other:?}"
                            )));
                        }
                    };
                    if self.peek() == Some(&Token::LParen) {
                        let args = self.parse_arg_list()?;
                        expr = Expr::Call {
                            target: Some(Box::new(expr)),
                            name,
                            args,
                        };
                    } else {
                        expr = Expr::FieldAccess {
                            target: Box::new(expr),
                            name,
                        };
                    }
                }
                Some(Token::LBracket) => {
                    chain += 1;
                    self.check_depth(chain)?;
                    self.pos += 1;
                    let index = self.parse_nested(Self::parse_or)?;
                    if self.next_token() != Some(Token::RBracket) {
                        return Err(Error::Evaluation(
                            "expected ']' after array index".to_string(),
                        ));
                    }
                    expr = Expr::Index {
                        array: Box::new(expr),
                        index: Box::new(index),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        match self.next_token() {
            Some(Token::Literal(lit)) => Ok(Expr::Literal(lit)),
            Some(Token::This) => Ok(Expr::This),
            Some(Token::Ident(name)) => {
                if self.peek() == Some(&Token::LParen) {
                    let args = self.parse_arg_list()?;
                    Ok(Expr::Call {
                        target: None,
                        name,
                        args,
                    })
                } else {
                    Ok(Expr::Ident(name))
                }
            }
            Some(Token::New) => {
                let mut class_name = match self.next_token() {
                    Some(Token::Ident(first)) => first,
                    other => {
                        return Err(Error::Evaluation(format!(
                            "expected class name after 'new', got {other:?}"
                        )));
                    }
                };
                while self.peek() == Some(&Token::Dot) {
                    self.pos += 1;
                    match self.next_token() {
                        Some(Token::Ident(part)) => {
                            class_name.push('.');
                            class_name.push_str(&part);
                        }
                        other => {
                            return Err(Error::Evaluation(format!(
                                "expected identifier in class name, got {other:?}"
                            )));
                        }
                    }
                }
                let args = self.parse_arg_list()?;
                Ok(Expr::New { class_name, args })
            }
            Some(Token::LParen) => {
                let inner = self.parse_nested(Self::parse_or)?;
                if self.next_token() != Some(Token::RParen) {
                    return Err(Error::Evaluation(
                        "expected ')' to close parenthesized expression".to_string(),
                    ));
                }
                Ok(inner)
            }
            other => Err(Error::Evaluation(format!(
                "unexpected token in expression: {other:?}"
            ))),
        }
    }

    fn parse_arg_list(&mut self) -> Result<Vec<Expr>> {
        if self.next_token() != Some(Token::LParen) {
            return Err(Error::Evaluation(
                "expected '(' to start argument list".to_string(),
            ));
        }
        let mut args = Vec::new();
        if self.peek() == Some(&Token::RParen) {
            self.pos += 1;
            return Ok(args);
        }
        loop {
            args.push(self.parse_nested(Self::parse_or)?);
            match self.peek() {
                Some(Token::Comma) => {
                    self.pos += 1;
                }
                Some(Token::RParen) => {
                    self.pos += 1;
                    break;
                }
                other => {
                    return Err(Error::Evaluation(format!(
                        "expected ',' or ')' in argument list, got {other:?}"
                    )));
                }
            }
        }
        Ok(args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_literals_and_precedence() {
        assert_eq!(
            parse_expr("1 + 2 * 3").expect("parse"),
            Expr::Binary {
                op: BinaryOp::Add,
                left: Box::new(Expr::Literal(Literal::Int(1))),
                right: Box::new(Expr::Binary {
                    op: BinaryOp::Mul,
                    left: Box::new(Expr::Literal(Literal::Int(2))),
                    right: Box::new(Expr::Literal(Literal::Int(3))),
                }),
            }
        );
        assert_eq!(
            parse_expr("0x10L").expect("hex long"),
            Expr::Literal(Literal::Long(16))
        );
        assert_eq!(
            parse_expr("\"hi\\n\"").expect("string"),
            Expr::Literal(Literal::String("hi\n".to_string()))
        );
        assert_eq!(
            parse_expr("'Z'").expect("char"),
            Expr::Literal(Literal::Char(u16::from(b'Z')))
        );
    }

    #[test]
    fn test_parse_postfix_and_calls() {
        let expr = parse_expr("a.b[0].toString(1, \"x\")").expect("postfix");
        assert!(
            matches!(expr, Expr::Call { name, args, .. } if name == "toString" && args.len() == 2)
        );
    }

    #[test]
    fn test_parse_assignment() {
        let (lhs, rhs) = parse_assignment("arr[1] = x + 5").expect("assign");
        assert!(matches!(lhs, Expr::Index { .. }));
        assert!(matches!(
            rhs,
            Expr::Binary {
                op: BinaryOp::Add,
                ..
            }
        ));
        assert!(parse_assignment("1 + 2 = 3").is_err());
    }

    #[test]
    fn test_deeply_nested_expressions_do_not_overflow_stack() {
        let deep_parens = format!("{}1{}", "(".repeat(2_000), ")".repeat(2_000));
        assert!(parse_expr(&deep_parens).is_err());

        let deep_unary = format!("{}1", "-".repeat(2_000));
        assert!(parse_expr(&deep_unary).is_err());

        let deep_calls = format!("{}1{}", "f(".repeat(2_000), ")".repeat(2_000));
        assert!(parse_expr(&deep_calls).is_err());

        // Long binary chain exceeding max AST depth is rejected cleanly without stack overflow.
        let mut long_chain = String::from("1");
        for _ in 0..2_000 {
            long_chain.push_str("+1");
        }
        assert!(parse_expr(&long_chain).is_err());

        let mut long_postfix = String::from("a");
        for _ in 0..2_000 {
            long_postfix.push_str(".b");
        }
        assert!(parse_expr(&long_postfix).is_err());
    }

    #[test]
    fn test_parse_escapes_chars_and_number_variants() {
        assert_eq!(
            parse_expr(r#""\r\t\b\f\\\'\"\0\u0041""#).expect("escapes"),
            Expr::Literal(Literal::String("\r\t\u{0008}\u{000C}\\'\"\0A".to_string()))
        );
        assert_eq!(
            parse_expr(r"'\n'").expect("escaped char"),
            Expr::Literal(Literal::Char(u16::from(b'\n')))
        );
        assert_eq!(
            parse_expr("1_000").expect("dec underscore"),
            Expr::Literal(Literal::Int(1_000))
        );
        assert_eq!(
            parse_expr("3_000_000_000").expect("i64 fallback"),
            Expr::Literal(Literal::Long(3_000_000_000))
        );
        assert_eq!(
            parse_expr("42L").expect("long suffix"),
            Expr::Literal(Literal::Long(42))
        );
        assert_eq!(
            parse_expr("1e2").expect("exp without sign"),
            Expr::Literal(Literal::Double(100.0))
        );
        assert_eq!(
            parse_expr("1.5d").expect("double suffix"),
            Expr::Literal(Literal::Double(1.5))
        );
        assert_eq!(
            parse_expr("0x1a").expect("hex int"),
            Expr::Literal(Literal::Int(0x1a))
        );
        assert_eq!(
            parse_expr("0b1010L").expect("bin long"),
            Expr::Literal(Literal::Long(10))
        );
        assert_eq!(
            parse_expr("+5").expect("unary pos"),
            Expr::Unary {
                op: UnaryOp::Pos,
                expr: Box::new(Expr::Literal(Literal::Int(5))),
            }
        );
        assert_eq!(
            parse_expr("new java.lang.String(\"ok\")").expect("qualified new"),
            Expr::New {
                class_name: "java.lang.String".to_string(),
                args: vec![Expr::Literal(Literal::String("ok".to_string()))],
            }
        );
        assert_eq!(
            parse_expr("foo()").expect("zero-arg call"),
            Expr::Call {
                target: None,
                name: "foo".to_string(),
                args: Vec::new(),
            }
        );
        assert_eq!(parse_expr("this").expect("this"), Expr::This);
    }

    #[test]
    fn test_parse_expr_and_assignment_error_cases() {
        for bad_expr in [
            "",
            "   ",
            "1 2",
            "@",
            "\"\\",
            "\"\\q\"",
            "\"\\u12\"",
            "\"\\uZZZZ\"",
            "\"\\uD800\"",
            "\"unterminated",
            "'",
            "'ab'",
            "'😀'",
            "0x",
            "0b",
            "0x1_0000_0000",
            "0x1_0000_0000_0000_0000L",
            "99999999999999999999999L",
            "1ef",
            "1ed",
            "1e",
            "999999999999999999999999999999",
            "a.1",
            "a[0",
            "new 123()",
            "new java.123()",
            "new Foo",
            "f(1 2)",
            "(1 + 2",
            ")",
        ] {
            assert!(
                parse_expr(bad_expr).is_err(),
                "expected parse error for {bad_expr:?}"
            );
        }

        for bad_assign in ["x 1", "x = 1 2", "1 = 2", ""] {
            assert!(
                parse_assignment(bad_assign).is_err(),
                "expected assignment error for {bad_assign:?}"
            );
        }
    }
}
