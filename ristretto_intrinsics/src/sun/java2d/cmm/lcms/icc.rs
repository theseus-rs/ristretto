//! Pure-Rust ICC v2/v4 binary profile parser, validator, tag editor, and serializer.

#![forbid(unsafe_code)]

/// ICC header pseudo-tag signature (`"head"`).
pub(crate) const IC_SIG_HEAD: u32 = 0x6865_6164;

/// ICC profile file signature (`"acsp"`).
const IC_MAGIC: [u8; 4] = *b"acsp";

// Profile classes
pub(crate) const CLASS_INPUT: u32 = u32::from_be_bytes(*b"scnr");
pub(crate) const CLASS_DISPLAY: u32 = u32::from_be_bytes(*b"mntr");
pub(crate) const CLASS_OUTPUT: u32 = u32::from_be_bytes(*b"prtr");
pub(crate) const CLASS_LINK: u32 = u32::from_be_bytes(*b"link");
pub(crate) const CLASS_COLORSPACE: u32 = u32::from_be_bytes(*b"spac");
pub(crate) const CLASS_ABSTRACT: u32 = u32::from_be_bytes(*b"abst");
pub(crate) const CLASS_NAMED: u32 = u32::from_be_bytes(*b"nmcl");

// Color space signatures
pub(crate) const CS_XYZ: u32 = u32::from_be_bytes(*b"XYZ ");
pub(crate) const CS_LAB: u32 = u32::from_be_bytes(*b"Lab ");
pub(crate) const CS_LUV: u32 = u32::from_be_bytes(*b"Luv ");
pub(crate) const CS_YCBCR: u32 = u32::from_be_bytes(*b"YCbr");
pub(crate) const CS_YXY: u32 = u32::from_be_bytes(*b"Yxy ");
pub(crate) const CS_RGB: u32 = u32::from_be_bytes(*b"RGB ");
pub(crate) const CS_GRAY: u32 = u32::from_be_bytes(*b"GRAY");
pub(crate) const CS_HSV: u32 = u32::from_be_bytes(*b"HSV ");
pub(crate) const CS_HLS: u32 = u32::from_be_bytes(*b"HLS ");
pub(crate) const CS_CMYK: u32 = u32::from_be_bytes(*b"CMYK");
pub(crate) const CS_CMY: u32 = u32::from_be_bytes(*b"CMY ");

// Common tag signatures
pub(crate) const TAG_R_XYZ: u32 = u32::from_be_bytes(*b"rXYZ");
pub(crate) const TAG_G_XYZ: u32 = u32::from_be_bytes(*b"gXYZ");
pub(crate) const TAG_B_XYZ: u32 = u32::from_be_bytes(*b"bXYZ");
pub(crate) const TAG_R_TRC: u32 = u32::from_be_bytes(*b"rTRC");
pub(crate) const TAG_G_TRC: u32 = u32::from_be_bytes(*b"gTRC");
pub(crate) const TAG_B_TRC: u32 = u32::from_be_bytes(*b"bTRC");
pub(crate) const TAG_K_TRC: u32 = u32::from_be_bytes(*b"kTRC");
pub(crate) const TAG_WTPT: u32 = u32::from_be_bytes(*b"wtpt");
pub(crate) const TAG_A2B0: u32 = u32::from_be_bytes(*b"A2B0");
pub(crate) const TAG_A2B1: u32 = u32::from_be_bytes(*b"A2B1");
pub(crate) const TAG_A2B2: u32 = u32::from_be_bytes(*b"A2B2");
pub(crate) const TAG_B2A0: u32 = u32::from_be_bytes(*b"B2A0");
pub(crate) const TAG_B2A1: u32 = u32::from_be_bytes(*b"B2A1");
pub(crate) const TAG_B2A2: u32 = u32::from_be_bytes(*b"B2A2");

// Tag type signatures
pub(crate) const TYPE_XYZ: u32 = u32::from_be_bytes(*b"XYZ ");
pub(crate) const TYPE_CURV: u32 = u32::from_be_bytes(*b"curv");
pub(crate) const TYPE_PARA: u32 = u32::from_be_bytes(*b"para");
pub(crate) const TYPE_SF32: u32 = u32::from_be_bytes(*b"sf32");
pub(crate) const TYPE_MFT1: u32 = u32::from_be_bytes(*b"mft1");
pub(crate) const TYPE_MFT2: u32 = u32::from_be_bytes(*b"mft2");
pub(crate) const TYPE_MAB: u32 = u32::from_be_bytes(*b"mAB ");
pub(crate) const TYPE_MBA: u32 = u32::from_be_bytes(*b"mBA ");

const MAX_TAG_COUNT: usize = 1024;

#[must_use]
pub(crate) fn read_u16_be(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_be_bytes([*slice.first()?, *slice.get(1)?]))
}

#[must_use]
pub(crate) fn read_u32_be(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_be_bytes([
        *slice.first()?,
        *slice.get(1)?,
        *slice.get(2)?,
        *slice.get(3)?,
    ]))
}

#[must_use]
pub(crate) fn read_i32_be(bytes: &[u8], offset: usize) -> Option<i32> {
    read_u32_be(bytes, offset).map(u32::cast_signed)
}

#[must_use]
pub(crate) fn read_s15_fixed16(bytes: &[u8], offset: usize) -> Option<f64> {
    read_i32_be(bytes, offset).map(|v| f64::from(v) / 65536.0)
}

#[must_use]
pub(crate) fn is_valid_profile_class(sig: u32) -> bool {
    matches!(
        sig,
        CLASS_INPUT
            | CLASS_DISPLAY
            | CLASS_OUTPUT
            | CLASS_LINK
            | CLASS_COLORSPACE
            | CLASS_ABSTRACT
            | CLASS_NAMED
    )
}

#[must_use]
pub(crate) fn color_space_channels(sig: u32) -> Option<usize> {
    match sig {
        CS_GRAY => Some(1),
        CS_XYZ | CS_LAB | CS_LUV | CS_YCBCR | CS_YXY | CS_RGB | CS_HSV | CS_HLS | CS_CMY => Some(3),
        CS_CMYK => Some(4),
        _ => {
            let bytes = sig.to_be_bytes();
            if bytes.get(1..4) == Some(b"CLR") {
                match *bytes.first()? {
                    b'2'..=b'9' => Some(usize::from(bytes[0] - b'0')),
                    b'A'..=b'F' => Some(usize::from(bytes[0] - b'A' + 10)),
                    _ => None,
                }
            } else {
                None
            }
        }
    }
}

fn validate_header(header: &[u8; 128]) -> Result<(), &'static str> {
    if header.get(36..40) != Some(IC_MAGIC.as_slice()) {
        return Err("Invalid ICC profile magic");
    }
    let class = read_u32_be(header, 12).ok_or("Missing profile class")?;
    if !is_valid_profile_class(class) {
        return Err("Invalid ICC profile class");
    }
    let cs = read_u32_be(header, 16).ok_or("Missing color space")?;
    if color_space_channels(cs).is_none() {
        return Err("Invalid ICC color space");
    }
    let pcs = read_u32_be(header, 20).ok_or("Missing PCS")?;
    if class == CLASS_LINK {
        if color_space_channels(pcs).is_none() {
            return Err("Invalid DeviceLink output color space");
        }
    } else if pcs != CS_XYZ && pcs != CS_LAB {
        return Err("Invalid ICC PCS");
    }
    Ok(())
}

/// Validated in-memory ICC v2/v4 profile with lossless tag storage.
#[derive(Clone, Debug)]
pub(crate) struct IccProfile {
    pub(crate) header: [u8; 128],
    pub(crate) tags: Vec<(u32, Vec<u8>)>,
}

impl IccProfile {
    /// Parse and validate raw ICC v2/v4 binary profile bytes.
    pub(crate) fn from_bytes(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 132 {
            return Err("ICC profile data shorter than 132 bytes");
        }
        let header_slice = data.get(0..128).ok_or("Invalid ICC header")?;
        let mut header = [0u8; 128];
        header.copy_from_slice(header_slice);
        validate_header(&header)?;

        let profile_size = usize::try_from(read_u32_be(data, 0).ok_or("Missing profile size")?)
            .map_err(|_| "Profile size overflow")?;
        let tag_count = usize::try_from(read_u32_be(data, 128).ok_or("Missing tag count")?)
            .map_err(|_| "Tag count overflow")?;
        if tag_count > MAX_TAG_COUNT {
            return Err("ICC tag count exceeds maximum");
        }
        let table_end = tag_count
            .checked_mul(12)
            .and_then(|n| n.checked_add(132))
            .ok_or("Tag table size overflow")?;
        if profile_size > data.len() || profile_size < table_end {
            return Err("Invalid ICC profile size");
        }

        let mut tags: Vec<(u32, Vec<u8>)> = Vec::with_capacity(tag_count);
        for index in 0..tag_count {
            let entry_off = 132 + index * 12;
            let sig = read_u32_be(data, entry_off).ok_or("Truncated tag signature")?;
            let offset =
                usize::try_from(read_u32_be(data, entry_off + 4).ok_or("Truncated tag offset")?)
                    .map_err(|_| "Tag offset overflow")?;
            let size =
                usize::try_from(read_u32_be(data, entry_off + 8).ok_or("Truncated tag size")?)
                    .map_err(|_| "Tag size overflow")?;
            let end = offset.checked_add(size).ok_or("Tag end overflow")?;
            if offset < 132 || end > profile_size {
                return Err("ICC tag bounds out of profile range");
            }
            if tags.iter().any(|(existing, _)| *existing == sig) {
                continue;
            }
            let tag_bytes = data
                .get(offset..end)
                .ok_or("ICC tag slice out of bounds")?
                .to_vec();
            tags.push((sig, tag_bytes));
        }

        Ok(Self { header, tags })
    }

    #[must_use]
    pub(crate) fn device_class(&self) -> u32 {
        read_u32_be(&self.header, 12).unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn color_space(&self) -> u32 {
        read_u32_be(&self.header, 16).unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn pcs(&self) -> u32 {
        read_u32_be(&self.header, 20).unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn input_channels(&self) -> usize {
        color_space_channels(self.color_space()).unwrap_or(0)
    }

    #[must_use]
    pub(crate) fn output_channels(&self) -> usize {
        if self.device_class() == CLASS_LINK {
            color_space_channels(self.pcs()).unwrap_or(0)
        } else {
            color_space_channels(self.color_space()).unwrap_or(0)
        }
    }

    /// Compute the exact 4-byte-aligned serialized ICC binary length.
    #[must_use]
    pub(crate) fn serialized_size(&self) -> usize {
        let mut total = 132 + self.tags.len() * 12;
        for (_, data) in &self.tags {
            let aligned = (data.len() + 3) & !3;
            total += aligned;
        }
        total
    }

    /// Serialize this profile into valid 4-byte-aligned ICC binary bytes.
    #[must_use]
    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        let total_size = self.serialized_size();
        let mut out = vec![0u8; total_size];
        if let Some(hdr_dst) = out.get_mut(0..128) {
            hdr_dst.copy_from_slice(&self.header);
        }
        let size_u32 = u32::try_from(total_size).unwrap_or(u32::MAX);
        if let Some(sz_dst) = out.get_mut(0..4) {
            sz_dst.copy_from_slice(&size_u32.to_be_bytes());
        }
        let count_u32 = u32::try_from(self.tags.len()).unwrap_or(0);
        if let Some(cnt_dst) = out.get_mut(128..132) {
            cnt_dst.copy_from_slice(&count_u32.to_be_bytes());
        }

        let mut data_offset = 132 + self.tags.len() * 12;
        for (index, (sig, data)) in self.tags.iter().enumerate() {
            let entry_off = 132 + index * 12;
            let off_u32 = u32::try_from(data_offset).unwrap_or(u32::MAX);
            let len_u32 = u32::try_from(data.len()).unwrap_or(u32::MAX);
            if let Some(dst) = out.get_mut(entry_off..entry_off + 4) {
                dst.copy_from_slice(&sig.to_be_bytes());
            }
            if let Some(dst) = out.get_mut(entry_off + 4..entry_off + 8) {
                dst.copy_from_slice(&off_u32.to_be_bytes());
            }
            if let Some(dst) = out.get_mut(entry_off + 8..entry_off + 12) {
                dst.copy_from_slice(&len_u32.to_be_bytes());
            }
            if let Some(dst) = out.get_mut(data_offset..data_offset + data.len()) {
                dst.copy_from_slice(data);
            }
            data_offset += (data.len() + 3) & !3;
        }
        out
    }

    /// Retrieve raw bytes for `sig` (or 128-byte header when `sig == IC_SIG_HEAD`).
    #[must_use]
    pub(crate) fn get_tag(&self, sig: u32) -> Option<Vec<u8>> {
        if sig == IC_SIG_HEAD {
            let mut hdr = self.header.to_vec();
            let size_u32 = u32::try_from(self.serialized_size()).unwrap_or(u32::MAX);
            if let Some(sz_dst) = hdr.get_mut(0..4) {
                sz_dst.copy_from_slice(&size_u32.to_be_bytes());
            }
            return Some(hdr);
        }
        self.tags
            .iter()
            .find(|(existing, _)| *existing == sig)
            .map(|(_, data)| data.clone())
    }

    /// Look up raw slice for an internal tag (excluding `IC_SIG_HEAD`).
    #[must_use]
    pub(crate) fn find_tag(&self, sig: u32) -> Option<&[u8]> {
        self.tags
            .iter()
            .find(|(existing, _)| *existing == sig)
            .map(|(_, data)| data.as_slice())
    }

    /// Atomically update or insert a tag (validating before mutation).
    pub(crate) fn set_tag(&mut self, sig: u32, data: Vec<u8>) -> Result<(), &'static str> {
        if sig == IC_SIG_HEAD {
            let hdr_slice = data
                .get(0..128)
                .ok_or("Header tag shorter than 128 bytes")?;
            let mut new_hdr = [0u8; 128];
            new_hdr.copy_from_slice(hdr_slice);
            validate_header(&new_hdr)?;
            let intent = read_u16_be(&new_hdr, 66).ok_or("Missing rendering intent")?;
            if intent > 3 {
                return Err("Invalid rendering intent in ICC header");
            }
            self.header = new_hdr;
            return Ok(());
        }

        if data.len() < 4 {
            return Err("ICC tag data must be at least 4 bytes");
        }
        if let Some(type_sig) = read_u32_be(&data, 0) {
            match type_sig {
                TYPE_XYZ if data.len() < 20 => return Err("Truncated XYZ tag"),
                TYPE_CURV | TYPE_PARA if data.len() < 12 => return Err("Truncated curve tag"),
                TYPE_SF32 if data.len() < 8 => return Err("Truncated s15Fixed16Array tag"),
                _ => {}
            }
        }

        if let Some((_, existing)) = self.tags.iter_mut().find(|(s, _)| *s == sig) {
            *existing = data;
        } else {
            self.tags.push((sig, data));
        }
        Ok(())
    }

    /// Read a 3-component `XYZType` tag (returns physical `[X, Y, Z]` values).
    #[must_use]
    pub(crate) fn read_xyz_tag(&self, sig: u32) -> Option<[f64; 3]> {
        let data = self.find_tag(sig)?;
        if data.len() < 20 || read_u32_be(data, 0) != Some(TYPE_XYZ) {
            return None;
        }
        Some([
            read_s15_fixed16(data, 8)?,
            read_s15_fixed16(data, 12)?,
            read_s15_fixed16(data, 16)?,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_header(class: [u8; 4], cs: [u8; 4], pcs: [u8; 4]) -> [u8; 128] {
        let mut h = [0u8; 128];
        h[0..4].copy_from_slice(&132u32.to_be_bytes());
        h[12..16].copy_from_slice(&class);
        h[16..20].copy_from_slice(&cs);
        h[20..24].copy_from_slice(&pcs);
        h[36..40].copy_from_slice(b"acsp");
        h
    }

    #[test]
    fn icc_profile_validation_channels_and_tag_errors() {
        // Color space channels including 2CLR..9CLR, ACLR..FCLR, and invalid.
        assert_eq!(color_space_channels(CS_GRAY), Some(1));
        assert_eq!(color_space_channels(CS_RGB), Some(3));
        assert_eq!(color_space_channels(CS_CMYK), Some(4));
        assert_eq!(color_space_channels(u32::from_be_bytes(*b"5CLR")), Some(5));
        assert_eq!(color_space_channels(u32::from_be_bytes(*b"CCLR")), Some(12));
        assert_eq!(color_space_channels(u32::from_be_bytes(*b"ZCLR")), None);
        assert_eq!(color_space_channels(u32::from_be_bytes(*b"NOPE")), None);

        // Header validation error branches.
        assert!(IccProfile::from_bytes(&[0u8; 10]).is_err());
        let mut bad = [0u8; 132];
        assert!(IccProfile::from_bytes(&bad).is_err()); // bad magic
        bad[36..40].copy_from_slice(b"acsp");
        assert!(IccProfile::from_bytes(&bad).is_err()); // bad class
        bad[12..16].copy_from_slice(b"mntr");
        assert!(IccProfile::from_bytes(&bad).is_err()); // bad cs
        bad[16..20].copy_from_slice(b"RGB ");
        assert!(IccProfile::from_bytes(&bad).is_err()); // bad pcs
        bad[12..16].copy_from_slice(b"link");
        assert!(IccProfile::from_bytes(&bad).is_err()); // bad devicelink pcs
        bad[20..24].copy_from_slice(b"CMYK");
        bad[0..4].copy_from_slice(&132u32.to_be_bytes());
        let link_prof = IccProfile::from_bytes(&bad).expect("valid link profile");
        assert_eq!(link_prof.output_channels(), 4);

        // Tag count overflow & invalid profile size & out-of-range tag bounds.
        let mut big_count = bad;
        big_count[128..132].copy_from_slice(&2000u32.to_be_bytes());
        assert!(IccProfile::from_bytes(&big_count).is_err());
        let mut bad_size = bad;
        bad_size[0..4].copy_from_slice(&999u32.to_be_bytes());
        assert!(IccProfile::from_bytes(&bad_size).is_err());

        // Duplicate tag skipped + invalid tag bounds rejected.
        let mut dup_prof = [0u8; 180];
        let hdr = valid_header(*b"mntr", *b"RGB ", *b"XYZ ");
        dup_prof[0..128].copy_from_slice(&hdr);
        dup_prof[0..4].copy_from_slice(&180u32.to_be_bytes());
        dup_prof[128..132].copy_from_slice(&2u32.to_be_bytes());
        // Tag 0 & 1 both "desc" at offset 156, size 8.
        for i in 0..2 {
            let off = 132 + i * 12;
            dup_prof
                .get_mut(off..off + 4)
                .expect("sig")
                .copy_from_slice(b"desc");
            dup_prof
                .get_mut(off + 4..off + 8)
                .expect("off")
                .copy_from_slice(&156u32.to_be_bytes());
            dup_prof
                .get_mut(off + 8..off + 12)
                .expect("len")
                .copy_from_slice(&8u32.to_be_bytes());
        }
        let parsed = IccProfile::from_bytes(&dup_prof).expect("dup skipped");
        assert_eq!(parsed.tags.len(), 1);
        dup_prof[136..140].copy_from_slice(&10u32.to_be_bytes()); // offset < 132
        assert!(IccProfile::from_bytes(&dup_prof).is_err());

        // set_tag validation branches (header short, bad intent, valid header, short tag,
        // truncated XYZ/CURV/PARA/SF32, overwrite existing tag, read_xyz_tag).
        let mut prof = parsed;
        assert!(prof.set_tag(IC_SIG_HEAD, vec![0u8; 10]).is_err());
        let mut bad_intent = hdr;
        bad_intent[66..68].copy_from_slice(&9u16.to_be_bytes());
        assert!(prof.set_tag(IC_SIG_HEAD, bad_intent.to_vec()).is_err());
        assert!(prof.set_tag(IC_SIG_HEAD, hdr.to_vec()).is_ok());
        assert!(prof.set_tag(TAG_WTPT, vec![0u8; 2]).is_err());
        assert!(prof.set_tag(TAG_WTPT, b"XYZ \0\0\0\0".to_vec()).is_err());
        assert!(prof.set_tag(TAG_R_TRC, b"curv\0\0\0\0".to_vec()).is_err());
        assert!(prof.set_tag(TAG_R_TRC, b"para\0\0\0\0".to_vec()).is_err());
        assert!(prof.set_tag(TAG_R_TRC, b"sf32\0\0".to_vec()).is_err());
        assert!(prof.read_xyz_tag(TAG_WTPT).is_none());
        let mut wtpt = [0u8; 20];
        wtpt[0..4].copy_from_slice(b"XYZ ");
        wtpt[8..12].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        assert!(prof.set_tag(TAG_WTPT, wtpt.to_vec()).is_ok());
        assert!(prof.set_tag(TAG_WTPT, wtpt.to_vec()).is_ok()); // overwrite path
        assert!(prof.read_xyz_tag(TAG_WTPT).is_some());
    }
}
