//! Pure-Rust font parsing, scaling, rasterization, `OpenType` text shaping, and OS font discovery
//! engine backing `sun.font.*` and `sun.awt.Win32FontManager` intrinsics.

#![forbid(unsafe_code)]

mod catalog;
mod face;
mod java;
mod scaler;
mod shaper;

#[cfg(all(test, any(target_family = "unix", target_family = "wasm")))]
pub(crate) use catalog::inspect_font_bytes;
pub(crate) use catalog::inspect_font_file;
pub(crate) use catalog::{DiscoveredFace, OsFontCatalog, parse_xlfd};
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub(crate) use catalog::{detect_fontconfig_aa_hint, detect_fontconfig_settings};
pub(crate) use face::FontFace;
pub(crate) use java::{
    build_general_path, build_point_2d_float, build_rect_2d_float, build_strike_metrics,
    read_font_bytes_from_font2d, resolve_font_face,
};
pub(crate) use scaler::{ScalerContext, StrikeMetricsData, rasterize_to_glyph_info_ptr};
pub(crate) use shaper::shape_run;

use ahash::AHashMap;
use catalog::normalize_font_name;
use catalog::score_named_match;
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_types::{Result, VM};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Non-zero sentinel handle returned by `NullFontScaler.getNullScalerContext()` and
/// `NativeStrike.createNullScalerContext()`.
pub(crate) const NULL_SCALER_CONTEXT_HANDLE: i64 = 1;

/// `Java2D` invisible glyph sentinel IDs.
pub(crate) const INVISIBLE_GLYPH_ID: u32 = 0xFFFF;
pub(crate) const INVISIBLE_GLYPH_THRESHOLD: i32 = 0xFFFE;

/// `SunHints.INTVAL_TEXT_ANTIALIAS_*` constants.
pub(crate) const AA_OFF: i32 = 1;
pub(crate) const AA_ON: i32 = 2;
pub(crate) const AA_LCD_HRGB: i32 = 4;
pub(crate) const AA_LCD_HBGR: i32 = 5;
pub(crate) const AA_LCD_VRGB: i32 = 6;
pub(crate) const AA_LCD_VBGR: i32 = 7;

/// `SunHints.INTVAL_FRACTIONALMETRICS_OFF`.
pub(crate) const FM_OFF: i32 = 1;

/// Identity 2x2 matrix `[m00, m10, m01, m11]`.
pub(crate) const IDENTITY_2X2: [f64; 4] = [1.0, 0.0, 0.0, 1.0];

/// Per-VM state for all font faces, scaler contexts, color glyph surfaces, and OS font discovery.
pub(crate) struct FontEngine {
    next_id: AtomicI64,
    faces: RwLock<AHashMap<i64, Arc<FontFace>>>,
    contexts: RwLock<AHashMap<i64, Arc<ScalerContext>>>,
    color_surfaces: RwLock<AHashMap<i64, i64>>,
    os_fonts: OnceLock<OsFontCatalog>,
    extra_fonts: RwLock<Vec<DiscoveredFace>>,
    file_cache: RwLock<AHashMap<PathBuf, Arc<[u8]>>>,
}

impl fmt::Debug for FontEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontEngine")
            .field("faces", &self.faces.read().len())
            .field("contexts", &self.contexts.read().len())
            .field("color_surfaces", &self.color_surfaces.read().len())
            .finish_non_exhaustive()
    }
}

impl Default for FontEngine {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(100),
            faces: RwLock::new(AHashMap::new()),
            contexts: RwLock::new(AHashMap::new()),
            color_surfaces: RwLock::new(AHashMap::new()),
            os_fonts: OnceLock::new(),
            extra_fonts: RwLock::new(Vec::new()),
            file_cache: RwLock::new(AHashMap::new()),
        }
    }
}

impl FontEngine {
    /// Returns the per-VM `FontEngine` instance.
    ///
    /// # Errors
    ///
    /// Returns an error if the VM resource manager fails to initialize the engine.
    pub(crate) fn for_vm<V: VM + ?Sized>(vm: &V) -> Result<Arc<Self>> {
        vm.resource_manager().get_or_init(Self::default)
    }

    /// Allocates a new unique non-zero handle ID.
    #[must_use]
    pub(crate) fn next_handle(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Inserts a `FontFace` and returns its opaque handle.
    #[must_use]
    pub(crate) fn insert_face(&self, face: Arc<FontFace>) -> i64 {
        let id = self.next_handle();
        self.faces.write().insert(id, face);
        id
    }

    /// Looks up a `FontFace` by handle.
    #[must_use]
    pub(crate) fn get_face(&self, id: i64) -> Option<Arc<FontFace>> {
        if id == 0 {
            return None;
        }
        self.faces.read().get(&id).cloned()
    }

    /// Removes a `FontFace` handle.
    pub(crate) fn remove_face(&self, id: i64) {
        if id != 0 {
            self.faces.write().remove(&id);
        }
    }

    /// Inserts a `ScalerContext` and returns its opaque handle.
    #[must_use]
    pub(crate) fn insert_context(&self, ctx: Arc<ScalerContext>) -> i64 {
        let id = self.next_handle();
        self.contexts.write().insert(id, ctx);
        id
    }

    /// Looks up a `ScalerContext` by handle.
    #[must_use]
    pub(crate) fn get_context(&self, id: i64) -> Option<Arc<ScalerContext>> {
        if id == 0 || id == NULL_SCALER_CONTEXT_HANDLE {
            return None;
        }
        self.contexts.read().get(&id).cloned()
    }

    /// Removes a `ScalerContext` handle (no-op for `0` or `NULL_SCALER_CONTEXT_HANDLE`).
    pub(crate) fn remove_context(&self, id: i64) {
        if id != 0 && id != NULL_SCALER_CONTEXT_HANDLE {
            self.contexts.write().remove(&id);
        }
    }

    /// Allocates a surface ID for `ColorGlyphSurfaceData`.
    #[must_use]
    pub(crate) fn create_color_surface(&self) -> i64 {
        let id = self.next_handle();
        self.color_surfaces.write().insert(id, 0);
        id
    }

    /// Sets the active `GlyphInfo*` pointer on a `ColorGlyphSurfaceData` surface.
    pub(crate) fn set_color_surface_glyph(&self, surface_id: i64, glyph_ptr: i64) {
        if surface_id != 0 {
            self.color_surfaces.write().insert(surface_id, glyph_ptr);
        }
    }

    /// Returns the active `GlyphInfo*` pointer on a `ColorGlyphSurfaceData` surface, if any.
    #[must_use]
    pub(crate) fn get_color_surface_glyph(&self, surface_id: i64) -> Option<i64> {
        if surface_id == 0 {
            return None;
        }
        self.color_surfaces.read().get(&surface_id).copied()
    }

    /// Returns the lazily scanned OS font catalog.
    #[must_use]
    pub(crate) fn os_catalog(&self, java_home: Option<&Path>) -> &OsFontCatalog {
        self.os_fonts.get_or_init(|| OsFontCatalog::scan(java_home))
    }

    /// Registers all faces from an additional font file path (dynamic / directory font loading).
    #[must_use]
    pub(crate) fn register_extra_font_file(&self, path: &Path) -> Vec<DiscoveredFace> {
        let discovered = inspect_font_file(path);
        if !discovered.is_empty() {
            self.extra_fonts.write().extend(discovered.iter().cloned());
        }
        discovered
    }

    /// Removes all dynamically registered faces associated with `path`.
    pub(crate) fn unregister_extra_font_file(&self, path: &Path) {
        self.extra_fonts.write().retain(|face| face.path != path);
        self.file_cache.write().remove(path);
    }

    /// Loads and caches immutable file bytes for `path` so TTC faces share one allocation.
    #[must_use]
    pub(crate) fn load_file_bytes(&self, path: &Path) -> Option<Arc<[u8]>> {
        let cached = self.file_cache.read().get(path).cloned();
        if let Some(cached) = cached {
            return Some(cached);
        }
        let bytes = std::fs::read(path).ok()?;
        let arc: Arc<[u8]> = Arc::from(bytes);
        self.file_cache
            .write()
            .insert(path.to_path_buf(), arc.clone());
        Some(arc)
    }

    /// Resolves a font name + Java `Font` style bitmask (`1 = BOLD, 2 = ITALIC`) against
    /// dynamically registered fonts and the OS font catalog, loading a `FontFace`.
    #[must_use]
    pub(crate) fn load_named_font(
        &self,
        name: &str,
        style: i32,
        java_home: Option<&Path>,
    ) -> Option<Arc<FontFace>> {
        let extra = self.extra_fonts.read();
        let catalog = self.os_catalog(java_home);
        let want_bold = (style & 1) != 0;
        let want_italic = (style & 2) != 0;

        let best = extra
            .iter()
            .chain(catalog.faces.iter())
            .max_by_key(|face| score_named_match(face, name, want_bold, want_italic))
            .cloned()?;
        drop(extra);
        let data = self.load_file_bytes(&best.path)?;
        FontFace::from_bytes(data, best.face_index).map(Arc::new)
    }

    /// Resolves an X11 XLFD string (e.g. `-*-helvetica-bold-o-normal-*-*-120-*-*-p-*-iso8859-1`)
    /// to a matching discovered `FontFace`.
    #[must_use]
    pub(crate) fn load_xlfd_font(
        &self,
        xlfd: &str,
        java_home: Option<&Path>,
    ) -> Option<Arc<FontFace>> {
        let (family, style) = parse_xlfd(xlfd);
        self.load_named_font(&family, style, java_home)
    }

    /// Returns true if an OS or registered font matches the XLFD family.
    #[must_use]
    pub(crate) fn xlfd_exists(&self, xlfd: &str, java_home: Option<&Path>) -> bool {
        let (family, _) = parse_xlfd(xlfd);
        let target = normalize_font_name(&family);
        let extra = self.extra_fonts.read();
        let catalog = self.os_catalog(java_home);
        if target.is_empty() || target == "*" {
            return !extra.is_empty() || !catalog.faces.is_empty();
        }
        extra.iter().chain(catalog.faces.iter()).any(|face| {
            let fam = normalize_font_name(&face.family_name);
            let full = normalize_font_name(&face.full_name);
            fam == target || full == target || fam.contains(&target)
        })
    }
}

#[cfg(test)]
pub(super) const TEST_FONT: &[u8] = include_bytes!("../../../tests/fixtures/RistrettoTestFont.ttf");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_font_engine_debug_surfaces_extra_fonts_and_xlfd() {
        let engine = FontEngine::default();
        let dbg_str = format!("{engine:?}");
        assert!(dbg_str.contains("FontEngine"));

        // Face insert + remove
        let face = Arc::new(FontFace::from_bytes(Arc::from(TEST_FONT), 0).expect("face"));
        let face_id = engine.insert_face(face);
        assert!(engine.get_face(face_id).is_some());
        engine.remove_face(face_id);
        assert!(engine.get_face(face_id).is_none());

        // Color surface glyph getters/setters including 0
        assert_eq!(None, engine.get_color_surface_glyph(0));
        let surface_id = engine.create_color_surface();
        engine.set_color_surface_glyph(0, 123);
        engine.set_color_surface_glyph(surface_id, 456);
        assert_eq!(Some(456), engine.get_color_surface_glyph(surface_id));

        // Register & unregister extra font file, load_xlfd_font, xlfd_exists
        let tmp = tempfile::tempdir_in(crate::properties::host_temp_dir()).expect("tempdir");
        let font_path = tmp.path().join("RistrettoTestFont.ttf");
        std::fs::write(&font_path, TEST_FONT).expect("write");
        let discovered = engine.register_extra_font_file(&font_path);
        assert_eq!(1, discovered.len());
        assert!(engine.xlfd_exists("-*-RistrettoTestFont-medium-r-normal", None));
        assert!(engine.xlfd_exists("", None));
        assert!(
            engine
                .load_xlfd_font("-*-RistrettoTestFont-medium-r-normal", None)
                .is_some()
        );
        engine.unregister_extra_font_file(&font_path);
    }
}
