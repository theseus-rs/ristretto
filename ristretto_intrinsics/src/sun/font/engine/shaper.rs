//! `OpenType` and AAT text shaping backed by `swash`.

#![forbid(unsafe_code)]

use super::face::FontFace;
use swash::shape::{Direction, ShapeContext};
use swash::text::cluster::{CharCluster, Parser, Token};
use swash::text::{Codepoint, Script};

/// Positioned glyph emitted by `shape_run`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapedGlyph {
    pub glyph_id: u16,
    pub cluster_utf16: usize,
    pub x_offset: f32,
    pub y_offset: f32,
    pub x_advance: f32,
    pub y_advance: f32,
}

/// Maps `sun.font.Script` integer constants to `swash::text::Script`.
#[must_use]
pub(crate) fn java_script_to_swash(script: i32) -> Script {
    match script {
        1 => Script::Inherited,
        2 => Script::Arabic,
        3 => Script::Armenian,
        4 => Script::Bengali,
        5 => Script::Bopomofo,
        6 => Script::Cherokee,
        7 => Script::Coptic,
        8 => Script::Cyrillic,
        9 => Script::Deseret,
        10 => Script::Devanagari,
        11 => Script::Ethiopic,
        12 => Script::Georgian,
        13 => Script::Gothic,
        14 => Script::Greek,
        15 => Script::Gujarati,
        16 => Script::Gurmukhi,
        17 => Script::Han,
        18 => Script::Hangul,
        19 => Script::Hebrew,
        20 => Script::Hiragana,
        21 => Script::Kannada,
        22 => Script::Katakana,
        23 => Script::Khmer,
        24 => Script::Lao,
        25 => Script::Latin,
        26 => Script::Malayalam,
        27 => Script::Mongolian,
        28 => Script::Myanmar,
        29 => Script::Ogham,
        30 => Script::OldItalic,
        31 => Script::Oriya,
        32 => Script::Runic,
        33 => Script::Sinhala,
        34 => Script::Syriac,
        35 => Script::Tamil,
        36 => Script::Telugu,
        37 => Script::Thaana,
        38 => Script::Thai,
        39 => Script::Tibetan,
        40 => Script::CanadianAboriginal,
        41 => Script::Yi,
        42 => Script::Tagalog,
        43 => Script::Hanunoo,
        44 => Script::Buhid,
        45 => Script::Tagbanwa,
        _ => Script::Common,
    }
}

/// Decodes a UTF-16 slice `[offset..limit]` into `(char, utf16_index, utf16_len)` tuples.
fn decode_utf16_tokens(text: &[u16], offset: usize, limit: usize) -> Vec<Token> {
    let end = limit.min(text.len());
    let start = offset.min(end);
    let mut tokens = Vec::with_capacity(end.saturating_sub(start));
    let mut i = start;
    while i < end {
        let code = text.get(i).copied().unwrap_or(0);
        let (ch, len) = if (0xD800..=0xDBFF).contains(&code)
            && i + 1 < end
            && let Some(&low) = text.get(i + 1)
            && (0xDC00..=0xDFFF).contains(&low)
        {
            let cp = 0x1_0000 + ((u32::from(code) - 0xD800) << 10) + (u32::from(low) - 0xDC00);
            (char::from_u32(cp).unwrap_or('\u{FFFD}'), 2u8)
        } else {
            (char::from_u32(u32::from(code)).unwrap_or('\u{FFFD}'), 1u8)
        };
        tokens.push(Token {
            ch,
            offset: u32::try_from(i).unwrap_or(u32::MAX),
            len,
            info: ch.properties().into(),
            data: 0,
        });
        i += usize::from(len);
    }
    tokens
}

/// Shapes a UTF-16 text run with `OpenType` GSUB/GPOS and AAT `morx`/`kerx` via `swash`.
#[must_use]
#[expect(clippy::too_many_arguments)]
pub(crate) fn shape_run(
    face: &FontFace,
    text: &[u16],
    offset: usize,
    limit: usize,
    script_id: i32,
    pt_size: f32,
    matrix: [f32; 4],
    flags: i32,
) -> Vec<ShapedGlyph> {
    let Some(font_ref) = face.as_font_ref() else {
        return Vec::new();
    };
    let tokens = decode_utf16_tokens(text, offset, limit);
    if tokens.is_empty() {
        return Vec::new();
    }

    let script = java_script_to_swash(script_id);
    let direction = if flags < 0 {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    };
    let enable_kern = (flags & 1) != 0;
    let enable_liga = (flags & 2) != 0;

    // Matrix is [m00, m10, m01, m11] (Java2D Y-down).
    // Shape at `size = pt_size`, then transform by normalized `matrix / pt_size`.
    let safe_pt = if pt_size.is_finite() && pt_size > 1e-4 {
        pt_size
    } else {
        matrix[2]
            .hypot(matrix[3])
            .max(matrix[0].hypot(matrix[1]))
            .max(1.0)
    };
    let inv_pt = 1.0 / safe_pt;
    let n00 = matrix[0] * inv_pt;
    let n10 = matrix[1] * inv_pt;
    let n01 = matrix[2] * inv_pt;
    let n11 = matrix[3] * inv_pt;

    let mut features = Vec::with_capacity(3);
    features.push(("kern", u16::from(enable_kern)));
    if !enable_liga
        && matches!(
            script,
            Script::Latin | Script::Common | Script::Greek | Script::Cyrillic
        )
    {
        features.push(("liga", 0u16));
        features.push(("clig", 0u16));
    } else if enable_liga {
        features.push(("liga", 1u16));
        features.push(("clig", 1u16));
    }

    let mut shape_ctx = ShapeContext::new();
    let mut shaper = shape_ctx
        .builder(font_ref)
        .script(script)
        .direction(direction)
        .size(safe_pt)
        .features(features)
        .build();

    let mut parser = Parser::new(script, tokens.into_iter());
    let mut cluster = CharCluster::new();
    while parser.next(&mut cluster) {
        shaper.add_cluster(&cluster);
    }

    let mut out = Vec::new();
    shaper.shape_with(|glyph_cluster| {
        let cluster_idx = usize::try_from(glyph_cluster.source.start).unwrap_or(offset);
        for g in glyph_cluster.glyphs {
            // Convert swash Y-up offsets (g.x, g.y) to Java2D Y-down (g.x, -g.y) and apply
            // normalized transform matrix.
            let jx = g.x;
            let jy = -g.y;
            let x_offset = n01.mul_add(jy, n00 * jx);
            let y_offset = n11.mul_add(jy, n10 * jx);
            let x_advance = n00 * g.advance;
            let y_advance = n10 * g.advance;
            out.push(ShapedGlyph {
                glyph_id: g.id,
                cluster_utf16: cluster_idx,
                x_offset,
                y_offset,
                x_advance,
                y_advance,
            });
        }
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn java_shaping_script_ids_select_the_unicode_script_of_the_run() {
        use swash::text::Codepoint;

        // One representative per sun.font.Script ID, in ID order. ScriptRunData
        // supplied the same representatives on OpenJDK 8 and 25, except for
        // Coptic (ID 7), which its legacy table does not emit.
        let points = [
            0x0020, 0x0300, 0x0621, 0x0531, 0x0985, 0x3105, 0x13a0, 0x03e2, 0x0400, 0x10400,
            0x0905, 0x1200, 0x10a0, 0x10330, 0x037a, 0x0a85, 0x0a05, 0x3005, 0x1100, 0x05d0,
            0x3041, 0x0c85, 0x30a1, 0x1780, 0x0e81, 0x0041, 0x0d05, 0x1820, 0x1000, 0x1681,
            0x10300, 0x0b05, 0x16a0, 0x0d85, 0x0710, 0x0b83, 0x0c05, 0x0780, 0x0e01, 0x0f00,
            0x1401, 0xa000, 0x1700, 0x1720, 0x1740, 0x1760,
        ];
        for (id, point) in (0..).zip(points) {
            let character = char::from_u32(point).expect("Unicode scalar");
            assert_eq!(
                java_script_to_swash(id),
                character.script(),
                "U+{point:04X}, Java script {id}"
            );
        }
        assert_eq!(java_script_to_swash(-1), Script::Common);
    }

    #[test]
    fn shaping_tokens_respect_utf16_run_boundaries() {
        let text = [0x41, 0xd83d, 0xde00, 0xdc00, 0x42];
        let tokens = |start, end| {
            decode_utf16_tokens(&text, start, end)
                .into_iter()
                .map(|t| (t.ch, t.offset, t.len))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tokens(0, 5),
            [('A', 0, 1), ('😀', 1, 2), ('�', 3, 1), ('B', 4, 1)]
        );
        assert_eq!(tokens(1, 2), [('�', 1, 1)]);
        assert_eq!(tokens(2, 3), [('�', 2, 1)]);
        assert_eq!(tokens(5, 9), []);
    }

    #[test]
    fn shape_run_covers_empty_invalid_rtl_zero_pt_and_ligatures() {
        use super::super::TEST_FONT;
        use std::sync::Arc;

        let mut face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face");
        let text = [u16::from(b'A'), u16::from(b' '), u16::from(b'A')];

        assert!(shape_run(&face, &text, 2, 2, 25, 16.0, [16.0, 0.0, 0.0, 16.0], 0).is_empty());
        assert_eq!(
            3,
            shape_run(&face, &text, 0, 3, 25, 0.0, [16.0, 0.0, 0.0, 16.0], -1).len()
        );
        assert_eq!(
            3,
            shape_run(&face, &text, 0, 3, 25, 16.0, [16.0, 0.0, 0.0, 16.0], 2).len()
        );
        assert_eq!(
            3,
            shape_run(&face, &text, 0, 3, 25, 16.0, [16.0, 0.0, 0.0, 16.0], 0).len()
        );

        face.face_index = 99;
        assert!(shape_run(&face, &text, 0, 3, 25, 16.0, [16.0, 0.0, 0.0, 16.0], 0).is_empty());
    }
}
