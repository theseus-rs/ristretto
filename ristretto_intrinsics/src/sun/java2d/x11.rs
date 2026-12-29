#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub mod x11pmblitbgloops;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub mod x11pmblitloops;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub mod x11renderer;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub mod x11surfacedata;
#[cfg(any(target_family = "unix", target_family = "wasm"))]
pub mod xsurfacedata;

#[cfg(all(test, any(target_family = "unix", target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::sun::awt::display_state::AwtDisplayState;
    use crate::sun::awt::display_state::test_support::headful_thread;
    use crate::sun::java2d::software::ClipRegion;
    use ristretto_classloader::Value;
    use ristretto_types::{Parameters, Result, WindowId};
    use std::sync::Arc;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_x11_surfaces_and_pm_blit_loops() -> Result<()> {
        let (vm, thread, _backend) = headful_thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let win_surf = state.register_surface_for_backend_window(WindowId(1));
        let win_handle = state.native_handle_for_backend(WindowId(1)).expect("win1");
        let pix1 = state.create_pixmap(8, 8, 32);
        let pix2 = state.create_pixmap(8, 8, 32);
        if let Some(p) = state.pixmaps.write().get_mut(&pix1) {
            p.pixels.fill(0xFF_33_66_99);
        }
        let pix1_surf = state.register_surface_for_drawable(pix1);
        let pix2_surf = state.register_surface_for_drawable(pix2);

        // XSurfaceData GC, clip, exposures, valid/invalid, flush, initOps.
        let gc = xsurfacedata::x_create_gc(
            thread.clone(),
            Parameters::new(vec![Value::Long(pix1_surf)]),
        )?
        .expect("gc")
        .as_i64()?;
        let region = vm
            .try_invoke(
                "sun/java2d/pipe/Region",
                "getInstanceXYWH(IIII)Lsun/java2d/pipe/Region;",
                &[1, 1, 5, 5].map(Value::Int),
            )
            .await?;
        xsurfacedata::x_set_clip(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(gc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(6),
                Value::Int(6),
                Value::Object(None),
            ]),
        )?;
        xsurfacedata::x_set_clip(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(gc),
                Value::Int(1),
                Value::Int(1),
                Value::Int(6),
                Value::Int(6),
                region.clone(),
            ]),
        )?;
        xsurfacedata::x_set_graphics_exposures(
            thread.clone(),
            Parameters::new(vec![Value::Long(gc), Value::from(true)]),
        )?;
        xsurfacedata::flush_native_surface(
            thread.clone(),
            Parameters::new(vec![Value::Object(None)]),
        )?;
        xsurfacedata::init_ops(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
                Value::Int(24),
            ]),
        )?;
        assert_eq!(
            xsurfacedata::is_drawable_valid(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)])
            )?,
            Some(Value::from(true))
        );
        xsurfacedata::set_invalid(thread.clone(), Parameters::new(vec![Value::Object(None)]))?;

        // X11SurfaceData mode, foreground, initIDs, initSurface, availability flags.
        x11surfacedata::x_set_foreground(
            thread.clone(),
            Parameters::new(vec![Value::Long(gc), Value::Int(0x00AA_BBCC)]),
        )?;
        x11surfacedata::x_set_xor_mode(thread.clone(), Parameters::new(vec![Value::Long(gc)]))?;
        x11surfacedata::x_set_copy_mode(thread.clone(), Parameters::new(vec![Value::Long(gc)]))?;
        x11surfacedata::init_ids(
            thread.clone(),
            Parameters::new(vec![Value::Object(None), Value::from(false)]),
        )?;
        assert_eq!(
            x11surfacedata::is_dga_available(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        assert_eq!(
            x11surfacedata::is_shm_pm_available(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        for drawable in [0i64, pix1, win_handle] {
            x11surfacedata::init_surface(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(24),
                    Value::Int(8),
                    Value::Int(8),
                    Value::Long(drawable),
                ]),
            )?;
        }

        // X11PMBlitLoops (clipped via Region, clipped via GC, unclipped, empty clip, zero size, updateBitmask).
        for (src, dst, clip_v) in [
            (pix1_surf, win_surf, region),
            (pix1_surf, pix2_surf, Value::Object(None)),
            (win_surf, pix2_surf, Value::Object(None)),
        ] {
            x11pmblitloops::native_blit(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(src),
                    Value::Long(dst),
                    Value::Long(gc),
                    clip_v,
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?;
        }
        x11pmblitloops::native_blit(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(pix1_surf),
                Value::Long(pix2_surf),
                Value::Long(gc),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
            ]),
        )?;
        x11pmblitloops::update_bitmask(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::from(false),
            ]),
        )?;

        // X11PMBlitBgLoops (with GC clip, without GC clip, empty clip, zero size).
        x11pmblitbgloops::native_blit_bg(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(pix1_surf),
                Value::Long(win_surf),
                Value::Long(gc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
            ]),
        )?;
        xsurfacedata::x_reset_clip(thread.clone(), Parameters::new(vec![Value::Long(gc)]))?;
        x11pmblitbgloops::native_blit_bg(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(win_surf),
                Value::Long(pix2_surf),
                Value::Long(gc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
            ]),
        )?;
        if let Some(g) = state.gcs.write().get_mut(&gc) {
            g.clip = Some(Arc::new(ClipRegion::empty()));
        }
        x11pmblitbgloops::native_blit_bg(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(pix1_surf),
                Value::Long(pix2_surf),
                Value::Long(gc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
            ]),
        )?;
        x11pmblitbgloops::native_blit_bg(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Long(pix1_surf),
                Value::Long(pix2_surf),
                Value::Long(gc),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
            ]),
        )?;

        // Exercise Linux >= JAVA_11 wrappers too.
        #[cfg(any(target_os = "linux", target_family = "wasm"))]
        {
            let gc2 = xsurfacedata::xcreate_gc_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Long(pix1_surf)]),
            )?
            .expect("gc2")
            .as_i64()?;
            xsurfacedata::xset_clip_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(gc2),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                    Value::Object(None),
                ]),
            )?;
            xsurfacedata::xreset_clip_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Long(gc2)]),
            )?;
            xsurfacedata::xset_graphics_exposures_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Long(gc2), Value::from(false)]),
            )?;
            xsurfacedata::flush_native_surface_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?;
            xsurfacedata::init_ops_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None),
                    Value::Int(24),
                ]),
            )?;
            let _ = xsurfacedata::is_drawable_valid_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?;
            xsurfacedata::set_invalid_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?;
            x11surfacedata::init_ids_linux_ge_v11_v1(
                thread.clone(),
                Parameters::new(vec![Value::Object(None)]),
            )?;
            x11surfacedata::xset_foreground_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Long(gc2), Value::Int(0x0011_2233)]),
            )?;
            x11surfacedata::xset_xor_mode_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Long(gc2)]),
            )?;
            x11surfacedata::xset_copy_mode_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![Value::Long(gc2)]),
            )?;
            x11surfacedata::init_surface_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Int(24),
                    Value::Int(4),
                    Value::Int(4),
                    Value::Long(0),
                ]),
            )?;
            let _ = x11surfacedata::is_shm_pmavailable_linux_ge_v11(
                thread.clone(),
                Parameters::default(),
            )?;
            x11pmblitloops::native_blit_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(pix1_surf),
                    Value::Long(pix2_surf),
                    Value::Long(gc2),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?;
            x11pmblitloops::update_bitmask_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::from(true),
                ]),
            )?;
            x11pmblitbgloops::native_blit_bg_linux_ge_v11(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Long(pix1_surf),
                    Value::Long(pix2_surf),
                    Value::Long(gc2),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Int(4),
                    Value::Int(4),
                ]),
            )?;
        }
        Ok(())
    }
}
