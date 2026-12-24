use crate::sun::awt::display_state::SurfaceTarget;
use crate::sun::java2d::software::{ClipRegion, CompositeOp, SurfaceDesc};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread};
use std::sync::Arc;

#[expect(clippy::too_many_arguments)]
pub(super) fn blit_int_direct(
    src_desc: &SurfaceDesc,
    dst_desc: &SurfaceDesc,
    src_is_argb: bool,
    clip: &ClipRegion,
    comp: CompositeOp,
    src_x: i32,
    src_y: i32,
    dst_x: i32,
    dst_y: i32,
    bounds: [i32; 4],
    dirty: Rect,
) -> Result<()> {
    let [dx0, dy0, dx1, dy1] = bounds;
    let src_data = src_desc.data_array.as_int_vec_ref()?;
    let src_w = i32::try_from(src_desc.width).unwrap_or(0);
    let src_h = i32::try_from(src_desc.height).unwrap_or(0);
    if src_w == 0 || src_h == 0 {
        return Ok(());
    }
    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        let src_left = i64::from(src_x);
        let src_top = i64::from(src_y);
        let dst_left = i64::from(dst_x);
        let dst_top = i64::from(dst_y);
        let src_width = i64::from(src_w);
        let src_y_offset = src_top - dst_top;
        clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
            let span_x0_64 = i64::from(rx0).max(dst_left - src_left);
            let span_x1_64 = i64::from(rx1).min(dst_left + src_width - src_left);
            if span_x0_64 >= span_x1_64 {
                return;
            }
            let Ok(span_x0) = i32::try_from(span_x0_64) else {
                return;
            };
            let Ok(src_col0) = usize::try_from(src_left + (span_x0_64 - dst_left)) else {
                return;
            };
            let Ok(span_len) = usize::try_from(span_x1_64 - span_x0_64) else {
                return;
            };
            writer.blit_int_rect(
                &src_data,
                src_desc.base_offset,
                src_desc.scanline_stride,
                src_h,
                src_is_argb,
                src_col0,
                span_x0,
                span_len,
                ry0,
                ry1,
                src_y_offset,
                comp,
            );
        });
    })
}

/// Zero-allocation fast path for blitting an offscreen AWT `Pixmap` directly into a disjoint
/// destination surface (such as an X11/virtual window or `BufferedImage`), avoiding the
/// intermediate `snapshot_argb_rect` patch allocation and double-copy.
#[expect(clippy::too_many_arguments)]
fn try_blit_pixmap_direct(
    src_desc: &SurfaceDesc,
    dst_desc: &SurfaceDesc,
    clip: &ClipRegion,
    comp: CompositeOp,
    src_x: i32,
    src_y: i32,
    dst_x: i32,
    dst_y: i32,
    bounds: [i32; 4],
    dirty: Rect,
) -> Result<bool> {
    let Some(src_ds) = &src_desc.display_surface else {
        return Ok(false);
    };
    let SurfaceTarget::Pixmap { id: src_id } = src_ds.target else {
        return Ok(false);
    };
    // Avoid `pixmaps.read()` -> `pixmaps.write()` lock re-entry when dst is also a Pixmap.
    if dst_desc
        .display_surface
        .as_ref()
        .is_some_and(|d| matches!(d.target, SurfaceTarget::Pixmap { .. }))
    {
        return Ok(false);
    }
    let [dx0, dy0, dx1, dy1] = bounds;
    let is_src_copy = comp.is_opaque_src();
    let is_src_over_full = comp.is_full_src_over();
    let src_left = i64::from(src_x);
    let src_top = i64::from(src_y);
    let dst_left = i64::from(dst_x);
    let dst_top = i64::from(dst_y);
    // Drop `pixmaps.read()` BEFORE flushing the window backend to preserve lock order
    // (`pixmaps` -> `backend` surface lock, then flush with `pixmaps` released).
    let deferred_flush = {
        let pixmaps = src_ds.state.pixmaps.read();
        let Some(pix) = pixmaps.get(&src_id) else {
            return Ok(false);
        };
        let src_w = i32::try_from(pix.width).unwrap_or(0);
        let src_h = i32::try_from(pix.height).unwrap_or(0);
        if src_w == 0 || src_h == 0 {
            return Ok(true);
        }
        let src_width = i64::from(src_w);
        let src_height = i64::from(src_h);
        let pix_stride = pix.width as usize;
        let src_pixels = &pix.pixels;
        let ((), flush_target) =
            dst_desc.with_writer_dirty_deferred_flush(Some(dirty), |writer| {
                clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
                    let span_x0_64 = i64::from(rx0).max(dst_left - src_left);
                    let span_x1_64 = i64::from(rx1).min(dst_left + src_width - src_left);
                    if span_x0_64 >= span_x1_64 {
                        return;
                    }
                    let Ok(span_x0) = i32::try_from(span_x0_64) else {
                        return;
                    };
                    let Ok(src_col0) = usize::try_from(src_left + (span_x0_64 - dst_left)) else {
                        return;
                    };
                    let Ok(span_len) = usize::try_from(span_x1_64 - span_x0_64) else {
                        return;
                    };
                    for y in ry0..ry1 {
                        let sy = src_top + (i64::from(y) - dst_top);
                        if sy < 0 || sy >= src_height {
                            continue;
                        }
                        let Some(row_base) = usize::try_from(sy)
                            .ok()
                            .and_then(|u| u.checked_mul(pix_stride))
                            .and_then(|b| b.checked_add(src_col0))
                        else {
                            continue;
                        };
                        let Some(row_end) = row_base.checked_add(span_len) else {
                            continue;
                        };
                        let Some(src_row) = src_pixels.get(row_base..row_end) else {
                            continue;
                        };
                        if is_src_copy
                            || (is_src_over_full
                                && src_row.iter().fold(0xFF00_0000u32, |acc, &p| acc & p)
                                    == 0xFF00_0000)
                        {
                            writer.write_argb_scanline(span_x0, y, src_row);
                        } else {
                            writer.blend_argb_scanline(span_x0, y, src_row, comp);
                        }
                    }
                });
            })?;
        flush_target
    };
    if let Some((backend, wid)) = deferred_flush {
        backend.flush(Some(wid));
    }
    Ok(true)
}

#[intrinsic_method(
    "sun/java2d/loops/Blit.Blit(Lsun/java2d/SurfaceData;Lsun/java2d/SurfaceData;Ljava/awt/Composite;Lsun/java2d/pipe/Region;IIIIII)V",
    Any
)]
pub fn blit<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dst_y = parameters.pop_int()?;
    let dst_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let clip_val = parameters.pop()?;
    let comp_val = parameters.pop()?;
    let dst_val = parameters.pop()?;
    let src_val = parameters.pop()?;
    let _this = parameters.pop().ok();

    if width <= 0 || height <= 0 || src_val.is_null() || dst_val.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let Some(src_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &src_val)? else {
        return Ok(None);
    };
    let Some(dst_desc) = SurfaceDesc::from_surface_data(vm.as_ref(), &dst_val)? else {
        return Ok(None);
    };
    let clip = ClipRegion::from_region_value(&clip_val)?;
    if clip.is_empty() {
        return Ok(None);
    }
    let comp = CompositeOp::from_composite_value(&comp_val);

    let Some((bounds @ [dx0, dy0, dx1, dy1], dirty)) = clip.clipped_bounds(
        dst_x,
        dst_y,
        dst_x.saturating_add(width),
        dst_y.saturating_add(height),
        dst_desc.width,
        dst_desc.height,
    ) else {
        return Ok(None);
    };

    if let Some(src_is_argb) = src_desc.can_direct_read_int_for(&dst_desc) {
        blit_int_direct(
            &src_desc,
            &dst_desc,
            src_is_argb,
            &clip,
            comp,
            src_x,
            src_y,
            dst_x,
            dst_y,
            bounds,
            dirty,
        )?;
        return Ok(None);
    }

    if try_blit_pixmap_direct(
        &src_desc, &dst_desc, &clip, comp, src_x, src_y, dst_x, dst_y, bounds, dirty,
    )? {
        return Ok(None);
    }

    // Snapshot only the clipped source sub-rectangle before acquiring mutable lock on dst
    // (handles src == dst self-blits and non-int formats safely without copying the whole surface).
    let patch_origin_x = src_x.saturating_add(dx0 - dst_x);
    let patch_origin_y = src_y.saturating_add(dy0 - dst_y);
    let (patch_left, patch_top, src_snap) =
        src_desc.snapshot_argb_rect(patch_origin_x, patch_origin_y, dx1 - dx0, dy1 - dy0)?;
    let snap_w = i32::try_from(src_snap.width).unwrap_or(0);
    let snap_h = i32::try_from(src_snap.height).unwrap_or(0);
    if snap_w == 0 || snap_h == 0 {
        return Ok(None);
    }

    let is_src_copy = comp.is_opaque_src();
    let is_src_over_full = comp.is_full_src_over();

    dst_desc.with_writer_dirty(Some(dirty), |writer| {
        clip.for_each_clipped_rect(dx0, dy0, dx1, dy1, |rx0, ry0, rx1, ry1| {
            let span_x0 = rx0.max(dst_x + (patch_left - src_x));
            let span_x1 = rx1.min(dst_x + (patch_left + snap_w - src_x));
            if span_x0 >= span_x1 {
                return;
            }
            let src_col0 = usize::try_from(src_x + (span_x0 - dst_x) - patch_left).unwrap_or(0);
            let span_len = usize::try_from(span_x1 - span_x0).unwrap_or(0);
            for y in ry0..ry1 {
                let sy = src_y + (y - dst_y) - patch_top;
                if sy < 0 || sy >= snap_h {
                    continue;
                }
                let row_base = usize::try_from(sy).unwrap_or(0) * src_snap.width;
                let Some(src_row) = src_snap
                    .pixels
                    .get(row_base + src_col0..row_base + src_col0 + span_len)
                else {
                    continue;
                };
                if is_src_copy || (is_src_over_full && src_row.iter().all(|&p| (p >> 24) == 0xFF)) {
                    writer.write_argb_scanline(span_x0, y, src_row);
                } else {
                    writer.blend_argb_scanline(span_x0, y, src_row, comp);
                }
            }
        });
    })?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_blit_null() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let result = blit(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        assert_eq!(result, None);
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "white-box try_blit_pixmap_direct coverage test exercises all composite and clipping paths"
    )]
    fn test_try_blit_pixmap_direct_paths() -> Result<()> {
        use crate::sun::awt::display_state::AwtDisplayState;
        use crate::sun::awt::display_state::test_support::MockHeadfulBackend;
        use crate::sun::java2d::software::{BackingKind, DisplaySurfaceRef, PixelFormat};
        use ristretto_types::WindowId;

        let state = Arc::new(AwtDisplayState::default());
        let backend: Arc<dyn ristretto_types::DisplayBackend> = Arc::new(MockHeadfulBackend::new());
        let _ = state.register_surface_for_backend_window(WindowId(1));
        let win1 = state.native_handle_for_backend(WindowId(1)).expect("win1");
        let pix1 = state.create_pixmap(4, 4, 32);
        if let Some(p) = state.pixmaps.write().get_mut(&pix1) {
            p.pixels.fill(0xFF_12_34_56);
        }

        let make_desc = |target: SurfaceTarget, w: usize, h: usize| SurfaceDesc {
            width: w,
            height: h,
            pixel_stride: 1,
            scanline_stride: w,
            base_offset: 0,
            format: PixelFormat::IntArgb,
            backing_kind: BackingKind::DisplaySurface,
            data_array: Value::Object(None),
            off_heap_argb_pre: None,
            display_surface: Some(DisplaySurfaceRef {
                state: Arc::clone(&state),
                backend: Some(Arc::clone(&backend)),
                target,
            }),
        };

        let clip = ClipRegion::unbounded();
        let dirty = Rect::new(0, 0, 4, 4);
        let bounds = [0, 0, 4, 4];

        let pix_desc = make_desc(SurfaceTarget::Pixmap { id: pix1 }, 4, 4);
        let win_desc = make_desc(SurfaceTarget::Window { handle: win1 }, 8, 8);
        let mut non_display = win_desc.clone();
        non_display.display_surface = None;

        // 1. Non-display src -> false; Window src -> false; Pixmap -> Pixmap -> false; missing pixmap -> false.
        assert!(!try_blit_pixmap_direct(
            &non_display,
            &win_desc,
            &clip,
            CompositeOp::default(),
            0,
            0,
            0,
            0,
            bounds,
            dirty
        )?);
        assert!(!try_blit_pixmap_direct(
            &win_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            0,
            0,
            0,
            0,
            bounds,
            dirty
        )?);
        assert!(!try_blit_pixmap_direct(
            &pix_desc,
            &pix_desc,
            &clip,
            CompositeOp::default(),
            0,
            0,
            0,
            0,
            bounds,
            dirty
        )?);
        let missing_pix = make_desc(SurfaceTarget::Pixmap { id: 999_999 }, 4, 4);
        assert!(!try_blit_pixmap_direct(
            &missing_pix,
            &win_desc,
            &clip,
            CompositeOp::default(),
            0,
            0,
            0,
            0,
            bounds,
            dirty
        )?);

        // 2. Opaque SrcOver fast scanline path -> true.
        assert!(try_blit_pixmap_direct(
            &pix_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            0,
            0,
            1,
            1,
            [1, 1, 5, 5],
            dirty
        )?);

        // 3. Opaque Src copy path -> true.
        let src_comp = CompositeOp::Alpha {
            rule: 2,
            extra_alpha: 1.0,
        };
        assert!(try_blit_pixmap_direct(
            &pix_desc, &win_desc, &clip, src_comp, 0, 0, 0, 0, bounds, dirty
        )?);

        // 4. Translucent SrcOver blend path + out-of-range y rows -> true.
        if let Some(p) = state.pixmaps.write().get_mut(&pix1) {
            p.pixels.fill(0x80_AA_BB_CC);
        }
        assert!(try_blit_pixmap_direct(
            &pix_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            -1,
            -1,
            0,
            0,
            [0, 0, 6, 6],
            dirty
        )?);

        // 5. Disjoint x span -> true (early return in clipped rect).
        assert!(try_blit_pixmap_direct(
            &pix_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            10,
            0,
            0,
            0,
            bounds,
            dirty
        )?);

        // 6. Zero-width pixmap -> true.
        if let Some(p) = state.pixmaps.write().get_mut(&pix1) {
            p.width = 0;
        }
        assert!(try_blit_pixmap_direct(
            &pix_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            0,
            0,
            0,
            0,
            bounds,
            dirty
        )?);

        // 7. Extreme `i32::MIN` source/destination coordinates must never panic or corrupt pixels.
        if let Some(p) = state.pixmaps.write().get_mut(&pix1) {
            p.width = 4;
            p.pixels = vec![0xFF_AA_BB_CC; 16];
        }
        assert!(try_blit_pixmap_direct(
            &pix_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            i32::MIN,
            i32::MIN,
            10,
            10,
            [0, 0, 8, 8],
            dirty
        )?);
        assert!(try_blit_pixmap_direct(
            &pix_desc,
            &win_desc,
            &clip,
            CompositeOp::default(),
            10,
            10,
            i32::MIN,
            i32::MIN,
            [0, 0, 8, 8],
            dirty
        )?);

        let gc = ristretto_gc::GarbageCollector::new();
        let src_arr = Value::new_object(
            &gc,
            ristretto_classloader::Reference::from(vec![0x1122_3344i32; 16]),
        );
        let dst_arr =
            Value::new_object(&gc, ristretto_classloader::Reference::from(vec![0i32; 16]));
        let src_int = SurfaceDesc {
            data_array: src_arr,
            width: 4,
            height: 4,
            pixel_stride: 1,
            scanline_stride: 4,
            base_offset: 0,
            format: PixelFormat::IntArgb,
            backing_kind: BackingKind::Int,
            off_heap_argb_pre: None,
            display_surface: None,
        };
        let dst_int = SurfaceDesc {
            data_array: dst_arr.clone(),
            width: 4,
            height: 4,
            pixel_stride: 1,
            scanline_stride: 4,
            base_offset: 0,
            format: PixelFormat::IntArgb,
            backing_kind: BackingKind::Int,
            off_heap_argb_pre: None,
            display_surface: None,
        };
        blit_int_direct(
            &src_int,
            &dst_int,
            true,
            &clip,
            CompositeOp::default(),
            i32::MIN,
            i32::MIN,
            10,
            10,
            [0, 0, 4, 4],
            dirty,
        )?;
        assert!(dst_arr.as_int_vec_ref()?.iter().all(|&p| p == 0));
        Ok(())
    }
}
