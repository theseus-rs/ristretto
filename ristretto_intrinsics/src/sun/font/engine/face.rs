//! Loaded `FontFace` representation and SFNT table metadata extraction.

#![forbid(unsafe_code)]

use std::fmt;
use std::sync::Arc;
use swash::{FontRef, StringId, TableProvider, Tag, tag_from_bytes};

/// Loaded font face backed by shared immutable font bytes.
pub(crate) struct FontFace {
    pub data: Arc<[u8]>,
    pub face_index: u32,
    pub units_per_em: u16,
    pub num_glyphs: u16,
    pub weight_class: u16,
    pub width_class: u16,
    pub is_bold: bool,
    pub is_italic: bool,
    pub is_fixed_pitch: bool,
    pub ascent_units: f32,
    pub descent_units: f32,
    pub leading_units: f32,
    pub max_advance_units: f32,
    pub family_name: String,
    pub style_name: String,
    pub full_name: String,
    pub ps_name: String,
}

impl fmt::Debug for FontFace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontFace")
            .field("face_index", &self.face_index)
            .field("units_per_em", &self.units_per_em)
            .field("num_glyphs", &self.num_glyphs)
            .field("full_name", &self.full_name)
            .finish_non_exhaustive()
    }
}

#[expect(clippy::struct_excessive_bools)]
pub(super) struct FaceMetadata {
    pub(super) family_name: String,
    pub(super) style_name: String,
    pub(super) full_name: String,
    pub(super) ps_name: String,
    pub(super) weight_class: u16,
    pub(super) width_class: u16,
    pub(super) is_bold: bool,
    pub(super) is_italic: bool,
    pub(super) is_fixed_pitch: bool,
    pub(super) is_serif: bool,
    pub(super) is_sans: bool,
}

fn read_be_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([*slice.first()?, *slice.get(1)?]))
}

fn read_be_i16(bytes: &[u8], offset: usize) -> Option<i16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(i16::from_be_bytes([*slice.first()?, *slice.get(1)?]))
}

fn read_be_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([
        *slice.first()?,
        *slice.get(1)?,
        *slice.get(2)?,
        *slice.get(3)?,
    ]))
}

fn best_localized_string(font: &FontRef<'_>, id: StringId) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for localized in font.localized_strings() {
        if localized.id() != id {
            continue;
        }
        let text = localized.to_string();
        let trimmed = text.trim_matches('\0').trim();
        if trimmed.is_empty() {
            continue;
        }
        let lang = localized.language();
        let priority = if lang == "en" {
            4
        } else if lang.starts_with("en") {
            3
        } else if localized.is_unicode() {
            2
        } else {
            1
        };
        if best.as_ref().is_none_or(|(p, _)| priority > *p) {
            best = Some((priority, trimmed.to_string()));
        }
    }
    best.map(|(_, s)| s)
}

#[expect(clippy::too_many_lines)]
pub(super) fn extract_face_metadata(font: &FontRef<'_>) -> FaceMetadata {
    let family_name = best_localized_string(font, StringId::Family)
        .or_else(|| best_localized_string(font, StringId::TypographicFamily))
        .unwrap_or_default();
    let style_name = best_localized_string(font, StringId::SubFamily)
        .or_else(|| best_localized_string(font, StringId::TypographicSubFamily))
        .unwrap_or_else(|| "Regular".to_string());
    let full_name = best_localized_string(font, StringId::Full).unwrap_or_else(|| {
        if style_name.eq_ignore_ascii_case("regular") || style_name.is_empty() {
            family_name.clone()
        } else {
            format!("{family_name} {style_name}")
        }
    });
    let ps_name = best_localized_string(font, StringId::PostScript).unwrap_or_default();

    let mut weight_class = 400u16;
    let mut width_class = 5u16;
    let mut is_bold = false;
    let mut is_italic = false;
    let mut is_serif = false;
    let mut is_sans = false;
    let mut is_fixed_pitch = false;

    if let Some(os2) = font.table_by_tag(tag_from_bytes(b"OS/2")) {
        if let Some(w) = read_be_u16(os2, 4)
            && (1..=1000).contains(&w)
        {
            weight_class = w;
        }
        if let Some(wd) = read_be_u16(os2, 6)
            && (1..=9).contains(&wd)
        {
            width_class = wd;
        }
        // PANOSE bytes at offset 32..42: byte 0 = bFamilyType (2 = Latin Text),
        // byte 1 = bSerifStyle (2..=10 = Serif, 11..=15 = Sans), byte 3 = bProportion (9 = Monospace).
        if let Some(panose) = os2.get(32..42) {
            let fam_type = panose.first().copied().unwrap_or(0);
            let serif_style = panose.get(1).copied().unwrap_or(0);
            let proportion = panose.get(3).copied().unwrap_or(0);
            if fam_type == 2 {
                if (2..=10).contains(&serif_style) {
                    is_serif = true;
                } else if (11..=15).contains(&serif_style) {
                    is_sans = true;
                }
            }
            if proportion == 9 {
                is_fixed_pitch = true;
            }
        }
        if let Some(fs_selection) = read_be_u16(os2, 62) {
            if (fs_selection & 0x0020) != 0 {
                is_bold = true;
            }
            if (fs_selection & 0x0001) != 0 || (fs_selection & 0x0200) != 0 {
                is_italic = true;
            }
        }
    }

    if let Some(head) = font.table_by_tag(tag_from_bytes(b"head"))
        && let Some(mac_style) = read_be_u16(head, 44)
    {
        if (mac_style & 0x0001) != 0 {
            is_bold = true;
        }
        if (mac_style & 0x0002) != 0 {
            is_italic = true;
        }
    }

    if let Some(post) = font.table_by_tag(tag_from_bytes(b"post"))
        && let Some(fixed) = read_be_u32(post, 12)
        && fixed != 0
    {
        is_fixed_pitch = true;
    }

    if weight_class >= 600 {
        is_bold = true;
    }

    let style_lower = style_name.to_ascii_lowercase();
    if style_lower.contains("bold") {
        is_bold = true;
    }
    if style_lower.contains("italic") || style_lower.contains("oblique") {
        is_italic = true;
    }

    let family_lower = family_name.to_ascii_lowercase();
    if family_lower.contains("mono")
        || family_lower.contains("courier")
        || family_lower.contains("menlo")
        || family_lower.contains("consolas")
    {
        is_fixed_pitch = true;
    }
    if family_lower.contains("sans")
        || family_lower.contains("helvetica")
        || family_lower.contains("arial")
    {
        is_sans = true;
    } else if family_lower.contains("serif")
        || family_lower.contains("times")
        || family_lower.contains("georgia")
    {
        is_serif = true;
    }

    FaceMetadata {
        family_name,
        style_name,
        full_name,
        ps_name,
        weight_class,
        width_class,
        is_bold,
        is_italic,
        is_fixed_pitch,
        is_serif,
        is_sans,
    }
}

impl FontFace {
    /// Parses a `FontFace` from shared SFNT / TTC bytes and face index.
    #[must_use]
    pub(crate) fn from_bytes(data: Arc<[u8]>, face_index: u32) -> Option<Self> {
        let index = usize::try_from(face_index).ok()?;
        let font_ref = FontRef::from_index(&data, index)?;
        let metrics = font_ref.metrics(&[]);
        let units_per_em = if metrics.units_per_em == 0 {
            2048
        } else {
            metrics.units_per_em
        };
        let num_glyphs = metrics.glyph_count.max(1);

        // Extract ascent / descent / leading matching FreeType / OpenJDK behavior:
        // prefer OS/2 typo metrics when USE_TYPO_METRICS (bit 7 of fsSelection) is set,
        // else fall back to hhea table, else swash metrics.
        let mut ascent = metrics.ascent.abs();
        let mut descent = metrics.descent.abs();
        let mut leading = metrics.leading.max(0.0);
        let mut max_advance = metrics.max_width.max(f32::from(units_per_em) * 0.5);

        if let Some(os2) = font_ref.table_by_tag(tag_from_bytes(b"OS/2"))
            && let Some(fs_selection) = read_be_u16(os2, 62)
            && (fs_selection & 0x0080) != 0
            && let (Some(ta), Some(td), Some(tl)) = (
                read_be_i16(os2, 68),
                read_be_i16(os2, 70),
                read_be_i16(os2, 72),
            )
            && (ta != 0 || td != 0)
        {
            ascent = f32::from(ta).abs();
            descent = f32::from(td).abs();
            leading = f32::from(tl).max(0.0);
        } else if let Some(hhea) = font_ref.table_by_tag(tag_from_bytes(b"hhea"))
            && let (Some(ha), Some(hd), Some(hl)) = (
                read_be_i16(hhea, 4),
                read_be_i16(hhea, 6),
                read_be_i16(hhea, 8),
            )
        {
            if ha != 0 || hd != 0 {
                ascent = f32::from(ha).abs();
                descent = f32::from(hd).abs();
                leading = f32::from(hl).max(0.0);
            }
            if let Some(adv_max) = read_be_u16(hhea, 10)
                && adv_max > 0
            {
                max_advance = f32::from(adv_max);
            }
        }

        let meta = extract_face_metadata(&font_ref);
        Some(Self {
            data,
            face_index,
            units_per_em,
            num_glyphs,
            weight_class: meta.weight_class,
            width_class: meta.width_class,
            is_bold: meta.is_bold,
            is_italic: meta.is_italic,
            is_fixed_pitch: meta.is_fixed_pitch || metrics.is_monospace,
            ascent_units: ascent,
            descent_units: descent,
            leading_units: leading,
            max_advance_units: max_advance,
            family_name: meta.family_name,
            style_name: meta.style_name,
            full_name: meta.full_name,
            ps_name: meta.ps_name,
        })
    }

    /// Reconstructs a zero-copy `swash::FontRef` for this face.
    #[must_use]
    pub(crate) fn as_font_ref(&self) -> Option<FontRef<'_>> {
        let index = usize::try_from(self.face_index).ok()?;
        FontRef::from_index(&self.data, index)
    }

    /// Maps a Unicode scalar value to a glyph ID (`0` = `.notdef`).
    #[must_use]
    pub(crate) fn map_char(&self, codepoint: u32) -> u16 {
        let Some(font_ref) = self.as_font_ref() else {
            return 0;
        };
        font_ref.charmap().map(codepoint)
    }

    /// Returns raw bytes of an SFNT table identified by big-endian 32-bit `tag`.
    #[must_use]
    pub(crate) fn table_bytes(&self, tag: i32) -> Option<Vec<u8>> {
        let font_ref = self.as_font_ref()?;
        let raw_tag: Tag = tag.cast_unsigned();
        font_ref.table_by_tag(raw_tag).map(<[u8]>::to_vec)
    }
}

#[cfg(test)]
mod tests {
    use super::super::TEST_FONT;
    use super::*;

    struct MinimalSfntSpec<'a> {
        family: &'a str,
        subfamily: &'a str,
        panose: [u8; 10],
        weight: u16,
        fs_selection: u16,
        mac_style: u16,
        fixed_pitch: u32,
    }

    fn build_name_table(family: &str, subfamily: &str) -> Vec<u8> {
        let utf16be =
            |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_be_bytes).collect() };
        let records: [(u16, u16, u16, u16, Vec<u8>); 5] = [
            (1, 0, 0, 1, b"   ".to_vec()),
            (1, 0, 1, 1, family.as_bytes().to_vec()),
            (3, 1, 0x0809, 1, utf16be(family)),
            (3, 1, 0x0409, 1, utf16be(family)),
            (3, 1, 0x0409, 2, utf16be(subfamily)),
        ];
        let count = u16::try_from(records.len()).expect("count");
        let str_off = u16::try_from(6 + records.len() * 12).expect("str_off");
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&count.to_be_bytes());
        name.extend_from_slice(&str_off.to_be_bytes());
        let mut str_blob = Vec::new();
        for (plat, enc, lang, nid, bytes) in &records {
            name.extend_from_slice(&plat.to_be_bytes());
            name.extend_from_slice(&enc.to_be_bytes());
            name.extend_from_slice(&lang.to_be_bytes());
            name.extend_from_slice(&nid.to_be_bytes());
            name.extend_from_slice(&u16::try_from(bytes.len()).expect("len").to_be_bytes());
            name.extend_from_slice(&u16::try_from(str_blob.len()).expect("off").to_be_bytes());
            str_blob.extend_from_slice(bytes);
        }
        name.extend_from_slice(&str_blob);
        name
    }

    fn build_minimal_sfnt(spec: &MinimalSfntSpec<'_>) -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head.get_mut(18..20)
            .expect("upem")
            .copy_from_slice(&1000u16.to_be_bytes());
        head.get_mut(44..46)
            .expect("macStyle")
            .copy_from_slice(&spec.mac_style.to_be_bytes());

        let mut hhea = vec![0u8; 36];
        hhea.get_mut(4..6)
            .expect("asc")
            .copy_from_slice(&800i16.to_be_bytes());
        hhea.get_mut(6..8)
            .expect("desc")
            .copy_from_slice(&(-200i16).to_be_bytes());
        hhea.get_mut(8..10)
            .expect("lead")
            .copy_from_slice(&50i16.to_be_bytes());
        hhea.get_mut(10..12)
            .expect("maxAdv")
            .copy_from_slice(&600u16.to_be_bytes());

        let mut maxp = vec![0u8; 6];
        maxp.get_mut(4..6)
            .expect("numGlyphs")
            .copy_from_slice(&4u16.to_be_bytes());

        let mut os2 = vec![0u8; 78];
        os2.get_mut(4..6)
            .expect("weight")
            .copy_from_slice(&spec.weight.to_be_bytes());
        os2.get_mut(6..8)
            .expect("width")
            .copy_from_slice(&5u16.to_be_bytes());
        os2.get_mut(32..42)
            .expect("panose")
            .copy_from_slice(&spec.panose);
        os2.get_mut(62..64)
            .expect("fsSel")
            .copy_from_slice(&spec.fs_selection.to_be_bytes());
        os2.get_mut(68..70)
            .expect("typoAsc")
            .copy_from_slice(&750i16.to_be_bytes());
        os2.get_mut(70..72)
            .expect("typoDesc")
            .copy_from_slice(&(-250i16).to_be_bytes());
        os2.get_mut(72..74)
            .expect("typoLead")
            .copy_from_slice(&40i16.to_be_bytes());

        let mut post = vec![0u8; 32];
        post.get_mut(12..16)
            .expect("fixed")
            .copy_from_slice(&spec.fixed_pitch.to_be_bytes());

        let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"OS/2", os2),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"maxp", maxp),
            (*b"name", build_name_table(spec.family, spec.subfamily)),
            (*b"post", post),
        ];
        tables.sort_by_key(|(tag, _)| *tag);
        let mut sfnt = Vec::new();
        sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        sfnt.extend_from_slice(&u16::try_from(tables.len()).expect("t").to_be_bytes());
        sfnt.extend_from_slice(&[0u8; 6]);
        let mut cur = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            sfnt.extend_from_slice(tag);
            sfnt.extend_from_slice(&0u32.to_be_bytes());
            sfnt.extend_from_slice(&u32::try_from(cur).expect("off").to_be_bytes());
            sfnt.extend_from_slice(&u32::try_from(data.len()).expect("len").to_be_bytes());
            cur += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            sfnt.extend_from_slice(data);
            let pad = (4 - (data.len() & 3)) & 3;
            sfnt.resize(sfnt.len() + pad, 0);
        }
        sfnt
    }

    #[test]
    fn test_face_debug_table_bytes_and_invalid_index() {
        let mut face = FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("valid face");
        let dbg_str = format!("{face:?}");
        assert!(dbg_str.contains("FontFace"));
        assert!(face.table_bytes(i32::from_be_bytes(*b"head")).is_some());
        assert!(face.table_bytes(i32::from_be_bytes(*b"ZZZZ")).is_none());

        face.face_index = 99;
        assert!(face.as_font_ref().is_none());
        assert_eq!(0, face.map_char(u32::from('A')));
    }

    #[test]
    fn test_extract_metadata_panose_typo_metrics_and_styles() {
        let serif_bytes = build_minimal_sfnt(&MinimalSfntSpec {
            family: "Georgia Serif Mono",
            subfamily: "Bold Italic",
            panose: [2, 5, 0, 9, 0, 0, 0, 0, 0, 0],
            weight: 700,
            fs_selection: 0x0020 | 0x0001 | 0x0080,
            mac_style: 0x0001 | 0x0002,
            fixed_pitch: 1,
        });
        let serif_face = FontFace::from_bytes(Arc::from(serif_bytes), 0).expect("serif face");
        assert!(serif_face.is_bold);
        assert!(serif_face.is_italic);
        assert!(serif_face.is_fixed_pitch);
        assert_eq!("Georgia Serif Mono Bold Italic", serif_face.full_name);
        assert!((serif_face.ascent_units - 750.0).abs() < 1e-4);

        let sans_bytes = build_minimal_sfnt(&MinimalSfntSpec {
            family: "Helvetica Sans",
            subfamily: "Regular",
            panose: [2, 12, 0, 0, 0, 0, 0, 0, 0, 0],
            weight: 400,
            fs_selection: 0,
            mac_style: 0,
            fixed_pitch: 0,
        });
        let sans_face = FontFace::from_bytes(Arc::from(sans_bytes), 0).expect("sans face");
        assert!(!sans_face.is_bold);
        assert!(!sans_face.is_italic);
        assert_eq!("Helvetica Sans", sans_face.full_name);
        assert!((sans_face.ascent_units - 800.0).abs() < 1e-4);
    }
}
