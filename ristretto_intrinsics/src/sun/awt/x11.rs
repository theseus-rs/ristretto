#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod gtkfiledialogpeer;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xdesktoppeer;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xfontpeer;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xinputmethod;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xlibwrapper;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xrobotpeer;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xtaskbarpeer;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xtoolkit;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xwindow;
#[cfg(any(target_os = "linux", target_family = "wasm"))]
pub mod xwindowpeer;

#[cfg(all(test, any(target_os = "linux", target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::sun::awt::display_state::test_support::{MockHeadfulBackend, headful_thread};
    use crate::sun::awt::display_state::{
        AwtDisplayState, QueuedX11Event, VIRTUAL_DISPLAY_PTR, VIRTUAL_ROOT_WINDOW, alloc_x11_zeroed,
    };
    use ristretto_classloader::{Reference, Value};
    use ristretto_types::{
        DisplayBackend, DisplayEvent, JavaObject, Parameters, Rect, Result, SelectedFile, Thread,
        VM, WindowId,
    };
    use std::sync::Arc;

    #[expect(clippy::too_many_lines)]
    async fn exercise_robot_and_window_peers<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        backend: &Arc<MockHeadfulBackend>,
    ) -> Result<()> {
        let null = Value::Object(None);
        // XRobotPeer (all methods).
        xrobotpeer::load_native_libraries(thread.clone(), Parameters::default())?;
        xrobotpeer::setup(
            thread.clone(),
            Parameters::new(vec![Value::Int(3), null.clone()]),
        )?;
        xrobotpeer::mouse_move_impl(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Int(50), Value::Int(60)]),
        )?;
        assert_eq!(*backend.pointer.read(), (50, 60));
        for mask in [1 << 10, 1 << 11, 1 << 12, 0] {
            xrobotpeer::mouse_press_impl(thread.clone(), Parameters::new(vec![Value::Int(mask)]))?;
            xrobotpeer::mouse_release_impl(
                thread.clone(),
                Parameters::new(vec![Value::Int(mask)]),
            )?;
        }
        xrobotpeer::mouse_wheel_impl(thread.clone(), Parameters::new(vec![Value::Int(-3)]))?;
        xrobotpeer::key_press_impl(thread.clone(), Parameters::new(vec![Value::Int(0x41)]))?;
        xrobotpeer::key_release_impl(thread.clone(), Parameters::new(vec![Value::Int(0x41)]))?;
        *backend.capture_pixels.write() =
            vec![0xFF_11_22_33, 0xFF_44_55_66, 0xFF_77_88_99, 0xFF_AA_BB_CC];
        let px_arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 4]));
        xrobotpeer::get_rgbpixels_impl(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Int(0),
                Value::Int(0),
                Value::Int(2),
                Value::Int(2),
                px_arr.clone(),
            ]),
        )?;
        xrobotpeer::get_rgbpixels_impl_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Int(0),
                Value::Int(0),
                Value::Int(2),
                Value::Int(2),
                px_arr.clone(),
                Value::from(true),
            ]),
        )?;
        xrobotpeer::get_rgbpixels_impl(
            thread.clone(),
            Parameters::new(vec![
                null.clone(),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                null.clone(),
            ]),
        )?;
        assert_eq!(
            px_arr.as_int_vec_ref()?.first().copied(),
            Some(0xFF_11_22_33u32.cast_signed())
        );

        // XWindow (all keysym/keycode mappings, native color, top window, insets, bounds, IM).
        for ks in [
            0xFF08, 0xFF09, 0xFF0D, 0xFF1B, 0xFFFF, 0xFF50, 0xFF51, 0xFF52, 0xFF53, 0xFF54, 0xFF55,
            0xFF56, 0xFF57, 0xFF63, 0xFFE1, 0xFFE3, 0xFFE5, 0xFFE9, 0xFFBE, 0x61, 0x41, 0x30, 0x20,
            0x2C, 0x2D, 0x2E, 0x2F, 0x3B, 0x3D, 0x5B, 0x5C, 0x5D, 0x9999,
        ] {
            let _ = xwindow::get_awtkey_code_for_key_sym(
                thread.clone(),
                Parameters::new(vec![Value::Int(ks)]),
            )?;
        }
        for kc in [
            0x08, 0x09, 0x0A, 0x1B, 0x7F, 0x24, 0x25, 0x26, 0x27, 0x28, 0x21, 0x22, 0x23, 0x9B,
            0x10, 0x11, 0x12, 0x14, 0x70, 0x41, 0x30, 0x20, 0x9999,
        ] {
            let _ = xwindow::get_key_sym_for_awtkey_code(
                thread.clone(),
                Parameters::new(vec![Value::Int(kc)]),
            )?;
        }
        let red = vm.class("java/awt/Color").await?.static_value("RED")?;
        assert_eq!(
            xwindow::get_native_color(thread.clone(), Parameters::new(vec![red, null.clone()]))?,
            Some(Value::Int(0x00FF_0000))
        );
        assert_eq!(
            xwindow::get_native_color(
                thread.clone(),
                Parameters::new(vec![null.clone(), null.clone()])
            )?,
            Some(Value::Int(0))
        );
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let top = state.create_x11_window(
            vm.as_ref(),
            VIRTUAL_ROOT_WINDOW,
            Rect::new(0, 0, 20, 20),
            false,
            0xFF_00_00_00,
        )?;
        let sub = state.create_x11_window(
            vm.as_ref(),
            top,
            Rect::new(2, 2, 10, 10),
            false,
            0xFF_00_00_00,
        )?;
        assert_eq!(
            xwindow::get_top_window(
                thread.clone(),
                Parameters::new(vec![Value::Long(VIRTUAL_DISPLAY_PTR), Value::Long(sub)])
            )?,
            Some(Value::Long(top))
        );
        let ptrs = alloc_x11_zeroed(vm.as_ref(), 32);
        xwindow::get_wminsets(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(VIRTUAL_DISPLAY_PTR),
                Value::Long(top),
                Value::Long(ptrs),
                Value::Long(ptrs + 4),
                Value::Long(ptrs + 8),
                Value::Long(ptrs + 12),
            ]),
        )?;
        xwindow::get_window_bounds(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(top),
                Value::Long(ptrs),
                Value::Long(ptrs + 4),
                Value::Long(ptrs + 8),
                Value::Long(ptrs + 12),
            ]),
        )?;
        vm.native_memory().free(ptrs);
        assert_eq!(
            xwindow::have_current_x11_input_method_instance(thread.clone(), Parameters::default())?,
            Some(Value::from(false))
        );
        xwindow::init_ids(thread.clone(), Parameters::default())?;
        assert_eq!(
            xwindow::x11input_method_lookup_string(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), null])
            )?,
            Some(Value::from(false))
        );
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    async fn exercise_desktop_taskbar_dialog_toolkit_and_im<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        backend: &Arc<MockHeadfulBackend>,
    ) -> Result<()> {
        let null = Value::Object(None);
        // GtkFileDialogPeer.
        gtkfiledialogpeer::init_ids(thread.clone(), Parameters::default())?;
        gtkfiledialogpeer::quit(thread.clone(), Parameters::default())?;
        gtkfiledialogpeer::to_front(thread.clone(), Parameters::default())?;
        gtkfiledialogpeer::set_bounds(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(0),
                Value::Int(100),
                Value::Int(100),
                Value::Int(0),
            ]),
        )?;
        *backend.file_dialog_result.write() = Some(vec![SelectedFile {
            name: "test.txt".to_string(),
            path: Some("/tmp/test.txt".to_string()),
            bytes: None,
        }]);
        let title = "Open".to_object(thread).await?;
        let dir = "/tmp".to_object(thread).await?;
        let file = "test.txt".to_object(thread).await?;
        for (mode, mult, this_v) in [
            (0, false, null.clone()),
            (0, true, null.clone()),
            (1, false, null.clone()),
        ] {
            gtkfiledialogpeer::run(
                thread.clone(),
                Parameters::new(vec![
                    this_v,
                    title.clone(),
                    Value::Int(mode),
                    dir.clone(),
                    file.clone(),
                    null.clone(),
                    Value::from(mult),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )
            .await?;
        }
        // Also run with non-null object (String) to execute parent_dir/names_arr construction path.
        gtkfiledialogpeer::run(
            thread.clone(),
            Parameters::new(vec![
                title.clone(),
                null.clone(),
                Value::Int(1),
                null.clone(),
                null.clone(),
                null.clone(),
                Value::from(false),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .await?;

        // XTaskbarPeer, XDesktopPeer, XFontPeer, XInputMethod.
        assert_eq!(
            xtaskbarpeer::init(
                thread.clone(),
                Parameters::new(vec![null.clone(), Value::Int(1), Value::from(false)])
            )?,
            Some(Value::from(true))
        );
        xtaskbarpeer::runloop(thread.clone(), Parameters::default())?;
        xtaskbarpeer::set_badge(
            thread.clone(),
            Parameters::new(vec![Value::Long(5), Value::from(true)]),
        )?;
        xtaskbarpeer::set_badge(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::from(false)]),
        )?;
        xtaskbarpeer::set_native_menu(thread.clone(), Parameters::new(vec![null.clone()]))?;
        xtaskbarpeer::set_urgent(thread.clone(), Parameters::new(vec![Value::from(true)]))?;
        xtaskbarpeer::update_progress(
            thread.clone(),
            Parameters::new(vec![Value::Double(0.5), Value::from(true)]),
        )?;
        xtaskbarpeer::update_progress(
            thread.clone(),
            Parameters::new(vec![Value::Double(0.0), Value::from(false)]),
        )?;

        *backend.desktop_result.write() = true;
        assert_eq!(
            xdesktoppeer::init(
                thread.clone(),
                Parameters::new(vec![Value::Int(3), Value::from(false)])
            )?,
            Some(Value::from(true))
        );
        let url_bytes = Value::new_object(
            vm.garbage_collector(),
            Reference::from(
                b"https://example.com\0"
                    .iter()
                    .map(|&b| b.cast_signed())
                    .collect::<Vec<_>>(),
            ),
        );
        assert_eq!(
            xdesktoppeer::gnome_url_show(thread.clone(), Parameters::new(vec![url_bytes]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            xdesktoppeer::gnome_url_show(thread.clone(), Parameters::new(vec![null.clone()]))?,
            Some(Value::from(false))
        );
        xfontpeer::init_ids(thread.clone(), Parameters::default())?;

        xinputmethod::adjust_status_window(thread.clone(), Parameters::new(vec![Value::Long(0)]))?;
        let _ =
            xinputmethod::create_xicnative(thread.clone(), Parameters::new(vec![Value::Long(0)]))?;
        let _ = xinputmethod::open_ximnative(
            thread.clone(),
            Parameters::new(vec![Value::Long(VIRTUAL_DISPLAY_PTR)]),
        )?;
        xinputmethod::set_xicfocus_native(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::from(true), Value::from(true)]),
        )?;

        // XToolkit remaining paths.
        xtoolkit::awt_output_flush(thread.clone(), Parameters::default())?;
        let _ = xtoolkit::get_tray_icon_display_timeout(thread.clone(), Parameters::default())?;
        let disp_key = "DISPLAY".to_object(thread).await?;
        let _ = xtoolkit::get_env(thread.clone(), Parameters::new(vec![disp_key])).await?;
        let miss_key = "__RISTRETTO_MISSING_ENV__".to_object(thread).await?;
        assert_eq!(
            xtoolkit::get_env(thread.clone(), Parameters::new(vec![miss_key])).await?,
            Some(Value::Object(None))
        );
        assert_eq!(
            xtoolkit::get_env(thread.clone(), Parameters::new(vec![null.clone()])).await?,
            Some(Value::Object(None))
        );
        let sys_colors = Value::new_object(vm.garbage_collector(), Reference::from(vec![0i32; 26]));
        xtoolkit::native_load_system_colors(thread.clone(), Parameters::new(vec![sys_colors]))?;
        xtoolkit::native_load_system_colors(thread.clone(), Parameters::new(vec![null]))?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        state.push_x11_event(QueuedX11Event::UnmapNotify { window: 1 });
        xtoolkit::wait_for_events(thread.clone(), Parameters::new(vec![Value::Long(1)])).await?;
        let _ = state.poll_x11_event(vm.as_ref());
        backend.push_event(DisplayEvent::WindowCloseRequested {
            window: WindowId(1),
        });
        xtoolkit::wait_for_events(thread.clone(), Parameters::new(vec![Value::Long(1)])).await?;
        let _ = state.poll_x11_event(vm.as_ref());
        xtoolkit::wait_for_events(thread.clone(), Parameters::new(vec![Value::Long(1)])).await?;
        xtoolkit::wakeup_poll(thread.clone(), Parameters::default())?;
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    async fn exercise_graphics_env_device_config_and_toolkits<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
    ) -> Result<()> {
        use crate::sun::awt::{
            defaultmouseinfopeer, unixtoolkit, x11graphicsconfig, x11graphicsdevice,
            x11graphicsenvironment, x11inputmethod, x11inputmethodbase,
        };
        let null = Value::Object(None);
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let win = state.create_x11_window(
            vm.as_ref(),
            VIRTUAL_ROOT_WINDOW,
            Rect::new(0, 0, 8, 8),
            false,
            0xFF_00_00_00,
        )?;

        // X11GraphicsConfig (JAVA_8 and Linux >= JAVA_11).
        x11graphicsconfig::init(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Int(0), Value::Int(0)]),
        )?;
        x11graphicsconfig::init_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Int(0x21), Value::Int(0)]),
        )?;
        x11graphicsconfig::init_ids(thread.clone(), Parameters::default())?;
        x11graphicsconfig::init_ids_linux_ge_v11(thread.clone(), Parameters::default())?;
        let _ = x11graphicsconfig::get_num_colors(thread.clone(), Parameters::default())?;
        let _ =
            x11graphicsconfig::get_num_colors_linux_ge_v11(thread.clone(), Parameters::default())?;
        let _ = x11graphicsconfig::get_x_resolution(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsconfig::get_xresolution_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsconfig::get_y_resolution(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsconfig::get_yresolution_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsconfig::is_translucency_capable(
            thread.clone(),
            Parameters::new(vec![Value::Long(0)]),
        )?;
        let _ = x11graphicsconfig::is_translucency_capable_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Long(0)]),
        )?;
        x11graphicsconfig::dispose(thread.clone(), Parameters::new(vec![Value::Long(0)]))?;
        x11graphicsconfig::dispose_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Long(0)]),
        )?;
        let back = x11graphicsconfig::create_back_buffer(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Long(win), Value::Int(0)]),
        )?
        .ok_or_else(|| ristretto_types::Error::InternalError("expected back buffer".to_string()))?
        .as_i64()?;
        x11graphicsconfig::swap_buffers(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Long(win), Value::Int(0)]),
        )?;
        x11graphicsconfig::destroy_back_buffer(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Long(back)]),
        )?;
        let back2 = x11graphicsconfig::create_back_buffer_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Long(win), Value::Int(0)]),
        )?
        .ok_or_else(|| {
            ristretto_types::Error::InternalError("expected back buffer v11".to_string())
        })?
        .as_i64()?;
        x11graphicsconfig::swap_buffers_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Long(win), Value::Int(0)]),
        )?;
        x11graphicsconfig::destroy_back_buffer_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Long(back2)]),
        )?;
        let _ = x11graphicsconfig::p_get_bounds(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Int(0)]),
        )
        .await?;
        let _ = x11graphicsconfig::p_get_bounds_linux_v11(
            thread.clone(),
            Parameters::new(vec![null.clone(), Value::Int(0)]),
        )
        .await?;

        // X11GraphicsDevice (JAVA_8 and Linux >= JAVA_11).
        x11graphicsdevice::config_display_mode(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(800),
                Value::Int(600),
                Value::Int(32),
            ]),
        )?;
        x11graphicsdevice::config_display_mode_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(800),
                Value::Int(600),
                Value::Int(32),
            ]),
        )?;
        x11graphicsdevice::enter_full_screen_exclusive(
            thread.clone(),
            Parameters::new(vec![Value::Long(win)]),
        )?;
        x11graphicsdevice::enter_full_screen_exclusive_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Long(win)]),
        )?;
        x11graphicsdevice::exit_full_screen_exclusive(
            thread.clone(),
            Parameters::new(vec![Value::Long(win)]),
        )?;
        x11graphicsdevice::exit_full_screen_exclusive_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Long(win)]),
        )?;
        let list = vm.object("java/util/ArrayList", "", &[]).await?;
        x11graphicsdevice::enum_display_modes(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), list.clone()]),
        )
        .await?;
        x11graphicsdevice::enum_display_modes_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), list]),
        )
        .await?;
        let _ = x11graphicsdevice::get_config_colormap(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_config_colormap_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_config_depth(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_config_depth_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_config_visual_id(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_config_visual_id_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0), Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_current_display_mode(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )
        .await?;
        let _ = x11graphicsdevice::get_current_display_mode_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )
        .await?;
        let _ = x11graphicsdevice::get_display(thread.clone(), Parameters::default())?;
        let _ = x11graphicsdevice::get_display_linux_ge_v11(thread.clone(), Parameters::default())?;
        x11graphicsdevice::get_double_buffer_visuals(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        x11graphicsdevice::get_double_buffer_visuals_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_num_configs(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_num_configs_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        x11graphicsdevice::init_ids(thread.clone(), Parameters::default())?;
        x11graphicsdevice::init_ids_linux_v11(thread.clone(), Parameters::default())?;
        let _ = x11graphicsdevice::init_xrandr_extension(thread.clone(), Parameters::default())?;
        let _ = x11graphicsdevice::init_xrandr_extension_linux_v11(
            thread.clone(),
            Parameters::default(),
        )?;
        let _ = x11graphicsdevice::init_xrandr_extension_linux_ge_v17_v1(
            thread.clone(),
            Parameters::new(vec![Value::from(true)]),
        )?;
        let _ = x11graphicsdevice::is_dbe_supported(thread.clone(), Parameters::default())?;
        let _ =
            x11graphicsdevice::is_dbesupported_linux_ge_v11(thread.clone(), Parameters::default())?;
        x11graphicsdevice::reset_native_data(thread.clone(), Parameters::new(vec![Value::Int(0)]))?;
        x11graphicsdevice::reset_native_data_linux_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ = x11graphicsdevice::get_native_scale_factor(
            thread.clone(),
            Parameters::new(vec![Value::Int(0)]),
        )?;
        let _ =
            x11graphicsdevice::p_get_bounds(thread.clone(), Parameters::new(vec![Value::Int(0)]))
                .await?;

        // X11GraphicsEnvironment (remaining methods).
        let _ = x11graphicsenvironment::check_shm_ext(thread.clone(), Parameters::default())?;
        let _ = x11graphicsenvironment::check_shm_ext_linux_ge_v11(
            thread.clone(),
            Parameters::default(),
        )?;
        let _ = x11graphicsenvironment::get_default_screen_num_linux_ge_v11(
            thread.clone(),
            Parameters::default(),
        )?;
        let _ = x11graphicsenvironment::get_display_string_linux_ge_v11(
            thread.clone(),
            Parameters::default(),
        )
        .await?;
        let _ = x11graphicsenvironment::get_num_screens_linux_ge_v11(
            thread.clone(),
            Parameters::default(),
        )?;
        let _ = x11graphicsenvironment::get_xinerama_center_point(
            thread.clone(),
            Parameters::default(),
        )
        .await?;
        let _ = x11graphicsenvironment::get_xinerama_center_point_linux_v11(
            thread.clone(),
            Parameters::default(),
        )
        .await?;
        x11graphicsenvironment::init_display(
            thread.clone(),
            Parameters::new(vec![Value::from(false)]),
        )?;
        x11graphicsenvironment::init_display_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::from(false)]),
        )?;
        x11graphicsenvironment::init_native_data(thread.clone(), Parameters::default())?;
        let _ =
            x11graphicsenvironment::init_glx_linux_ge_v11(thread.clone(), Parameters::default())?;
        let _ = x11graphicsenvironment::init_x_render(
            thread.clone(),
            Parameters::new(vec![Value::from(false), Value::from(false)]),
        )?;
        let _ = x11graphicsenvironment::init_xrender_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::from(false), Value::from(false)]),
        )?;
        let _ = x11graphicsenvironment::p_running_xinerama(thread.clone(), Parameters::default())?;
        let _ = x11graphicsenvironment::p_running_xinerama_linux_ge_v11(
            thread.clone(),
            Parameters::default(),
        )?;

        // UNIXToolkit (all JAVA_8 and Linux >= JAVA_11 methods).
        let _ = unixtoolkit::gtk_check_version_impl(
            thread.clone(),
            Parameters::new(vec![Value::Int(3), Value::Int(0), Value::Int(0)]),
        )?;
        let _ = unixtoolkit::load_gtk(
            thread.clone(),
            Parameters::new(vec![Value::Int(3), Value::from(false)]),
        )?;
        let _ = unixtoolkit::load_gtk_icon(thread.clone(), Parameters::new(vec![null.clone()]))?;
        let _ = unixtoolkit::load_stock_icon(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                null.clone(),
                Value::Int(0),
                Value::Int(0),
                null.clone(),
            ]),
        )?;
        let _ = unixtoolkit::unload_gtk(thread.clone(), Parameters::default())?;
        let _ = unixtoolkit::check_gtk_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(3)]),
        )?;
        let _ = unixtoolkit::get_gtk_version_linux_ge_v11(thread.clone(), Parameters::default())?;
        let _ = unixtoolkit::gtk_check_version_impl_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(3), Value::Int(0), Value::Int(0)]),
        )?;
        let _ = unixtoolkit::load_gtk_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![Value::Int(3), Value::from(false)]),
        )?;
        let _ = unixtoolkit::load_gtk_icon_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![null.clone()]),
        )?;
        let _ = unixtoolkit::load_stock_icon_linux_ge_v11(
            thread.clone(),
            Parameters::new(vec![
                Value::Int(0),
                null.clone(),
                Value::Int(0),
                Value::Int(0),
                null,
            ]),
        )?;
        unixtoolkit::native_sync_linux_ge_v11(thread.clone(), Parameters::default())?;
        let _ = unixtoolkit::unload_gtk_linux_ge_v11(thread.clone(), Parameters::default())?;

        // DefaultMouseInfoPeer with non-null Point and Rectangle/object.
        let pt = vm
            .object("java/awt/Point", "II", &[Value::Int(0), Value::Int(0)])
            .await?;
        let _ = defaultmouseinfopeer::fill_point_with_coords(
            thread.clone(),
            Parameters::new(vec![pt]),
        )?;
        let rect = vm
            .object(
                "java/awt/Rectangle",
                "IIII",
                &[0, 0, 100, 100].map(Value::Int),
            )
            .await?;
        let _ = defaultmouseinfopeer::is_window_under_mouse(
            thread.clone(),
            Parameters::new(vec![rect]),
        )?;

        // X11InputMethod & X11InputMethodBase (all methods).
        x11inputmethod::dispose_xic(thread.clone(), Parameters::default())?;
        x11inputmethod::init_ids(thread.clone(), Parameters::default())?;
        let _ =
            x11inputmethod::is_composition_enabled_native(thread.clone(), Parameters::default())?;
        let _ = x11inputmethod::reset_xic(thread.clone(), Parameters::default())?;
        let _ = x11inputmethod::set_composition_enabled_native(
            thread.clone(),
            Parameters::new(vec![Value::from(true)]),
        )?;
        x11inputmethod::turnoff_status_window(thread.clone(), Parameters::default())?;

        x11inputmethodbase::dispose_xic(thread.clone(), Parameters::default())?;
        x11inputmethodbase::init_ids(thread.clone(), Parameters::default())?;
        let _ = x11inputmethodbase::is_composition_enabled_native(
            thread.clone(),
            Parameters::default(),
        )?;
        let _ = x11inputmethodbase::reset_xic(thread.clone(), Parameters::default())?;
        let _ = x11inputmethodbase::set_composition_enabled_native(
            thread.clone(),
            Parameters::new(vec![Value::from(true)]),
        )?;
        x11inputmethodbase::turnoff_status_window(thread.clone(), Parameters::default())?;
        Ok(())
    }

    #[tokio::test]
    async fn test_x11_peers_and_graphics_subsystems() -> Result<()> {
        let (vm, thread, backend) = headful_thread().await?;
        exercise_robot_and_window_peers(&vm, &thread, &backend).await?;
        exercise_desktop_taskbar_dialog_toolkit_and_im(&vm, &thread, &backend).await?;
        exercise_graphics_env_device_config_and_toolkits(&vm, &thread).await?;
        Ok(())
    }
}
