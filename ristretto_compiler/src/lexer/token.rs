//! Compact flat token and trivia representations for Java 1.0–25.

use crate::span::TextRange;

/// Kind of a lexical token produced by the Java lexer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TokenKind {
    // --- Identifiers & Literals ---
    /// Identifier (including contextual keywords like `var`, `record`, `yield`, `sealed`, `module`).
    Ident,
    /// Integer literal (`int` or `long` with `L`/`l` suffix).
    IntLiteral,
    /// Floating-point literal (`float` with `F`/`f` suffix or `double`).
    FloatLiteral,
    /// Character literal (`'a'`).
    CharLiteral,
    /// String literal (`"..."`).
    StringLiteral,
    /// Text block literal (`"""..."""`, Java 15+).
    TextBlock,

    // --- Reserved Keywords (JLS §3.9) ---
    KwAbstract,
    KwAssert,
    KwBoolean,
    KwBreak,
    KwByte,
    KwCase,
    KwCatch,
    KwChar,
    KwClass,
    KwConst,
    KwContinue,
    KwDefault,
    KwDo,
    KwDouble,
    KwElse,
    KwEnum,
    KwExtends,
    KwFalse,
    KwFinal,
    KwFinally,
    KwFloat,
    KwFor,
    KwGoto,
    KwIf,
    KwImplements,
    KwImport,
    KwInstanceof,
    KwInt,
    KwInterface,
    KwLong,
    KwNative,
    KwNew,
    KwNull,
    KwPackage,
    KwPrivate,
    KwProtected,
    KwPublic,
    KwReturn,
    KwShort,
    KwStatic,
    KwStrictfp,
    KwSuper,
    KwSwitch,
    KwSynchronized,
    KwThis,
    KwThrow,
    KwThrows,
    KwTransient,
    KwTrue,
    KwTry,
    KwVoid,
    KwVolatile,
    KwWhile,
    /// Single underscore `_` (keyword in Java 9+, unnamed variable/pattern in Java 22+).
    KwUnderscore,

    // --- Separators ---
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Dot,
    Ellipsis,
    At,
    ColonColon,

    // --- Operators ---
    Eq,
    Gt,
    Lt,
    Bang,
    Tilde,
    Question,
    Colon,
    Arrow,
    EqEq,
    GtEq,
    LtEq,
    BangEq,
    AmpAmp,
    PipePipe,
    PlusPlus,
    MinusMinus,
    Plus,
    Minus,
    Star,
    Slash,
    Amp,
    Pipe,
    Caret,
    Percent,
    LtLt,
    GtGt,
    GtGtGt,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    AmpEq,
    PipeEq,
    CaretEq,
    PercentEq,
    LtLtEq,
    GtGtEq,
    GtGtGtEq,

    // --- Special ---
    /// Invalid character or malformed token (retained for error recovery).
    Invalid,
    /// End of file sentinel.
    Eof,
}

impl TokenKind {
    /// Return `true` if this token is a Java reserved keyword (or boolean/null literal keyword).
    #[must_use]
    pub const fn is_keyword(self) -> bool {
        matches!(
            self,
            Self::KwAbstract
                | Self::KwAssert
                | Self::KwBoolean
                | Self::KwBreak
                | Self::KwByte
                | Self::KwCase
                | Self::KwCatch
                | Self::KwChar
                | Self::KwClass
                | Self::KwConst
                | Self::KwContinue
                | Self::KwDefault
                | Self::KwDo
                | Self::KwDouble
                | Self::KwElse
                | Self::KwEnum
                | Self::KwExtends
                | Self::KwFalse
                | Self::KwFinal
                | Self::KwFinally
                | Self::KwFloat
                | Self::KwFor
                | Self::KwGoto
                | Self::KwIf
                | Self::KwImplements
                | Self::KwImport
                | Self::KwInstanceof
                | Self::KwInt
                | Self::KwInterface
                | Self::KwLong
                | Self::KwNative
                | Self::KwNew
                | Self::KwNull
                | Self::KwPackage
                | Self::KwPrivate
                | Self::KwProtected
                | Self::KwPublic
                | Self::KwReturn
                | Self::KwShort
                | Self::KwStatic
                | Self::KwStrictfp
                | Self::KwSuper
                | Self::KwSwitch
                | Self::KwSynchronized
                | Self::KwThis
                | Self::KwThrow
                | Self::KwThrows
                | Self::KwTransient
                | Self::KwTrue
                | Self::KwTry
                | Self::KwVoid
                | Self::KwVolatile
                | Self::KwWhile
                | Self::KwUnderscore
        )
    }

    /// Return `true` if this token is a primitive type keyword.
    #[must_use]
    pub const fn is_primitive_type(self) -> bool {
        matches!(
            self,
            Self::KwBoolean
                | Self::KwByte
                | Self::KwShort
                | Self::KwInt
                | Self::KwLong
                | Self::KwChar
                | Self::KwFloat
                | Self::KwDouble
        )
    }

    /// Return `true` if this token is an assignment operator (`=`, `+=`, etc.).
    #[must_use]
    pub const fn is_assignment_op(self) -> bool {
        matches!(
            self,
            Self::Eq
                | Self::PlusEq
                | Self::MinusEq
                | Self::StarEq
                | Self::SlashEq
                | Self::AmpEq
                | Self::PipeEq
                | Self::CaretEq
                | Self::PercentEq
                | Self::LtLtEq
                | Self::GtGtEq
                | Self::GtGtGtEq
        )
    }

    /// Return a human-readable display description for diagnostic messages.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "exhaustive human-readable token description table for javac diagnostics"
    )]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Ident => "identifier",
            Self::IntLiteral => "integer literal",
            Self::FloatLiteral => "floating-point literal",
            Self::CharLiteral => "character literal",
            Self::StringLiteral => "string literal",
            Self::TextBlock => "text block",
            Self::KwAbstract => "'abstract'",
            Self::KwAssert => "'assert'",
            Self::KwBoolean => "'boolean'",
            Self::KwBreak => "'break'",
            Self::KwByte => "'byte'",
            Self::KwCase => "'case'",
            Self::KwCatch => "'catch'",
            Self::KwChar => "'char'",
            Self::KwClass => "'class'",
            Self::KwConst => "'const'",
            Self::KwContinue => "'continue'",
            Self::KwDefault => "'default'",
            Self::KwDo => "'do'",
            Self::KwDouble => "'double'",
            Self::KwElse => "'else'",
            Self::KwEnum => "'enum'",
            Self::KwExtends => "'extends'",
            Self::KwFalse => "'false'",
            Self::KwFinal => "'final'",
            Self::KwFinally => "'finally'",
            Self::KwFloat => "'float'",
            Self::KwFor => "'for'",
            Self::KwGoto => "'goto'",
            Self::KwIf => "'if'",
            Self::KwImplements => "'implements'",
            Self::KwImport => "'import'",
            Self::KwInstanceof => "'instanceof'",
            Self::KwInt => "'int'",
            Self::KwInterface => "'interface'",
            Self::KwLong => "'long'",
            Self::KwNative => "'native'",
            Self::KwNew => "'new'",
            Self::KwNull => "'null'",
            Self::KwPackage => "'package'",
            Self::KwPrivate => "'private'",
            Self::KwProtected => "'protected'",
            Self::KwPublic => "'public'",
            Self::KwReturn => "'return'",
            Self::KwShort => "'short'",
            Self::KwStatic => "'static'",
            Self::KwStrictfp => "'strictfp'",
            Self::KwSuper => "'super'",
            Self::KwSwitch => "'switch'",
            Self::KwSynchronized => "'synchronized'",
            Self::KwThis => "'this'",
            Self::KwThrow => "'throw'",
            Self::KwThrows => "'throws'",
            Self::KwTransient => "'transient'",
            Self::KwTrue => "'true'",
            Self::KwTry => "'try'",
            Self::KwVoid => "'void'",
            Self::KwVolatile => "'volatile'",
            Self::KwWhile => "'while'",
            Self::KwUnderscore => "'_'",
            Self::LParen => "'('",
            Self::RParen => "')'",
            Self::LBrace => "'{'",
            Self::RBrace => "'}'",
            Self::LBracket => "'['",
            Self::RBracket => "']'",
            Self::Semi => "';'",
            Self::Comma => "','",
            Self::Dot => "'.'",
            Self::Ellipsis => "'...'",
            Self::At => "'@'",
            Self::ColonColon => "'::'",
            Self::Eq => "'='",
            Self::Gt => "'>'",
            Self::Lt => "'<'",
            Self::Bang => "'!'",
            Self::Tilde => "'~'",
            Self::Question => "'?'",
            Self::Colon => "':'",
            Self::Arrow => "'->'",
            Self::EqEq => "'=='",
            Self::GtEq => "'>='",
            Self::LtEq => "'<='",
            Self::BangEq => "'!='",
            Self::AmpAmp => "'&&'",
            Self::PipePipe => "'||'",
            Self::PlusPlus => "'++'",
            Self::MinusMinus => "'--'",
            Self::Plus => "'+'",
            Self::Minus => "'-'",
            Self::Star => "'*'",
            Self::Slash => "'/'",
            Self::Amp => "'&'",
            Self::Pipe => "'|'",
            Self::Caret => "'^'",
            Self::Percent => "'%'",
            Self::LtLt => "'<<'",
            Self::GtGt => "'>>'",
            Self::GtGtGt => "'>>>'",
            Self::PlusEq => "'+='",
            Self::MinusEq => "'-='",
            Self::StarEq => "'*='",
            Self::SlashEq => "'/='",
            Self::AmpEq => "'&='",
            Self::PipeEq => "'|='",
            Self::CaretEq => "'^='",
            Self::PercentEq => "'%='",
            Self::LtLtEq => "'<<='",
            Self::GtGtEq => "'>>='",
            Self::GtGtGtEq => "'>>>='",
            Self::Invalid => "invalid token",
            Self::Eof => "end of file",
        }
    }
}

/// A compact lexical token storing its kind and byte range in the original source text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Token {
    /// Lexical kind of the token.
    pub kind: TokenKind,
    /// Byte range within the original source file.
    pub range: TextRange,
}

/// Kind of non-semantic source trivia preserved for LSP features (Javadoc hover, semantic tokens).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TriviaKind {
    /// Single-line `// ...` comment.
    LineComment,
    /// Multi-line `/* ... */` comment.
    BlockComment,
    /// Documentation `/** ... */` comment.
    DocComment,
}

/// A preserved comment span in the source file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Trivia {
    /// Trivia classification.
    pub kind: TriviaKind,
    /// Byte range in the original source file.
    pub range: TextRange,
}

/// Result of lexing a Java source file.
#[derive(Clone, Debug)]
pub struct TokenStream {
    /// Flat stream of tokens terminated by a single [`TokenKind::Eof`].
    pub tokens: Vec<Token>,
    /// Preserved comment trivia in source order (for Javadoc / LSP).
    pub trivia: Vec<Trivia>,
    /// Decoded token text after Unicode translation or identifier normalization. Absent on the fast path.
    pub decoded_text: Option<String>,
    /// Decoded token ranges parallel to `tokens`, populated ONLY when `decoded_text.is_some()`.
    pub decoded_ranges: Vec<TextRange>,
    /// Out-of-band sorted `(decoded_byte_offset, utf16_unit)` table for isolated UTF-16 surrogates
    /// translated from `\uD800`..`\uDFFF` escapes in JLS §3.3 preprocessing.
    pub(crate) isolated_surrogates: Vec<(u32, u16)>,
}

impl TokenStream {
    /// Return the decoded byte range in [`Self::decoded_text`] for the token at `index`, if any.
    #[inline]
    #[must_use]
    pub(crate) fn decoded_range_at(&self, index: usize) -> Option<TextRange> {
        if self.decoded_text.is_some() {
            self.decoded_ranges
                .get(index)
                .copied()
                .or_else(|| self.tokens.get(index).map(|tok| tok.range))
        } else {
            None
        }
    }

    /// Return the sorted slice of isolated UTF-16 surrogates whose decoded offsets lie inside `range`.
    #[inline]
    #[must_use]
    pub(crate) fn surrogates_in(&self, range: TextRange) -> &[(u32, u16)] {
        if self.isolated_surrogates.is_empty() {
            return &[];
        }
        let start = self
            .isolated_surrogates
            .partition_point(|&(off, _)| off < range.start);
        let end = self
            .isolated_surrogates
            .partition_point(|&(off, _)| off < range.end);
        self.isolated_surrogates.get(start..end).unwrap_or(&[])
    }

    /// Extract the decoded lexeme text for the token at `index` in `O(1)`.
    #[inline]
    #[must_use]
    pub fn text_at<'a>(&'a self, index: usize, original_source: &'a str) -> &'a str {
        if let Some(decoded) = self.decoded_text.as_deref() {
            if let Some(range) = self.decoded_ranges.get(index) {
                return range.slice(decoded).unwrap_or("");
            }
            return self
                .tokens
                .get(index)
                .and_then(|tok| tok.range.slice(decoded))
                .unwrap_or("");
        }
        self.tokens
            .get(index)
            .and_then(|tok| tok.range.slice(original_source))
            .unwrap_or("")
    }

    /// Extract the decoded lexeme text for `token` from `original_source`.
    #[inline]
    #[must_use]
    pub fn text<'a>(&'a self, token: Token, original_source: &'a str) -> &'a str {
        if let Some(decoded) = self.decoded_text.as_deref() {
            if !self.decoded_ranges.is_empty()
                && let Ok(idx) = self
                    .tokens
                    .binary_search_by_key(&(token.range.start, token.range.end), |t| {
                        (t.range.start, t.range.end)
                    })
                && let Some(range) = self.decoded_ranges.get(idx)
            {
                return range.slice(decoded).unwrap_or("");
            }
            return token.range.slice(decoded).unwrap_or("");
        }
        token.range.slice(original_source).unwrap_or("")
    }
}
