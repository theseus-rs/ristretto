//! Full JLS §3 Java 1.0–25 lexer with Unicode escape preprocessing and trivia preservation.

mod scanner;
pub mod token;

pub use scanner::{
    decode_char_literal, decode_string_literal, decode_text_block, lex, lex_with_options,
};
pub use token::{Token, TokenKind, TokenStream, Trivia, TriviaKind};

pub(crate) use scanner::{
    decode_char_literal_with_surrogates, decode_string_literal_units_with_surrogates,
    decode_text_block_units_with_surrogates,
};
