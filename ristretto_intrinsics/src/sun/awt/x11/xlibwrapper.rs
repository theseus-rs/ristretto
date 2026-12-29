pub(crate) mod display;
pub(crate) mod graphics;
pub(crate) mod input;
pub(crate) mod properties;
pub(crate) mod window;

pub use display::{
    call_error_handler, copy_int_array, copy_long_array, default_screen, display_height,
    display_height_mm, display_width, display_width_mm, does_backing_store, get_address,
    get_screen_of_window, get_string_bytes, memcpy, print_xerror_event, root_window, screen_count,
    screen_of_display, server_vendor, set_toolkit_error_handler, vendor_release, xbell,
    xclose_display, xdisplay_string, xflush, xfree, xget_default, xgrab_server, xmax_request_size,
    xopen_display, xquery_extension, xscreen_number_of_screen, xset_close_down_mode,
    xset_error_handler, xset_locale_modifiers, xsupports_locale, xsync, xsynchronize,
    xungrab_server,
};
pub use graphics::{
    xalloc_color, xcreate_bitmap_from_data, xcreate_font_cursor, xcreate_gc, xcreate_image,
    xcreate_pixmap, xcreate_pixmap_cursor, xdbe_allocate_back_buffer_name, xdbe_begin_idiom,
    xdbe_deallocate_back_buffer_name, xdbe_end_idiom, xdbe_query_extension, xdbe_swap_buffers,
    xdestroy_image, xfree_cursor, xfree_gc, xfree_pixmap, xget_visual_info, xput_image,
    xquery_best_cursor,
};
pub use input::{
    exit_secondary_loop, is_kana_keyboard, is_keypad_key, is_sun_keyboard, is_xsun_kpbehavior,
    xchange_active_pointer_grab, xconvert_case, xevents_queued, xfilter_event, xfree_modifiermap,
    xget_input_focus, xget_modifier_mapping, xget_pointer_mapping, xgrab_keyboard, xgrab_pointer,
    xkb_free_keyboard, xkb_get_effective_group, xkb_get_map, xkb_get_updated_map,
    xkb_keycode_to_keysym, xkb_library_version, xkb_query_extension, xkb_select_event_details,
    xkb_select_events, xkb_set_detectable_auto_repeat, xkb_translate_key_code, xkeycode_to_keysym,
    xkeysym_to_keycode, xmask_event, xnext_event, xnext_secondary_loop_event, xpeek_event,
    xput_back_event, xquery_keymap, xquery_pointer, xrefresh_keyboard_mapping, xselect_input,
    xsend_event, xset_input_focus, xset_input_focus2, xungrab_keyboard, xungrab_pointer,
    xwindow_event,
};
pub use properties::{
    get_property, intern_atom, set_property, xalloc_size_hints, xalloc_wmhints,
    xchange_property_impl, xchange_property_s, xconvert_selection, xdelete_property,
    xget_atom_name, xget_icon_sizes, xget_selection_owner, xget_window_property, xget_wmhints,
    xget_wmnormal_hints, xintern_atoms, xset_min_max_hints, xset_selection_owner, xset_wmhints,
    xset_wmnormal_hints, xtext_property_to_string_list,
};
pub use window::{
    set_bitmap_shape, set_rectangular_shape, set_zorder, xchange_window_attributes, xclear_window,
    xconfigure_window, xcreate_window, xdestroy_window, xget_geometry, xget_window_attributes,
    xiconify_window, xlower_window, xmap_raised, xmap_window, xmove_resize_window, xmove_window,
    xquery_tree, xraise_window, xreparent_window, xresize_window, xrestack_windows,
    xset_transient_for, xset_window_background, xset_window_background_pixmap,
    xshape_query_extension, xtranslate_coordinates, xunmap_window,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::awt::display_state::test_support::{MockHeadfulBackend, headful_thread};
    use crate::sun::awt::display_state::{
        AwtDisplayState, QueuedX11Event, VIRTUAL_COLORMAP_ID, VIRTUAL_DISPLAY_PTR,
        VIRTUAL_ROOT_WINDOW, alloc_x11_zeroed, read_x11_int, read_x11_long, write_x11_int,
        write_x11_long,
    };
    use ristretto_classloader::{Reference, Value};
    use ristretto_types::{
        ClipboardData, DisplayBackend, DisplayEvent, JavaObject, Modifiers, MouseButton,
        Parameters, Rect, Result, Thread, VM, WindowId,
    };
    use std::sync::Arc;

    #[expect(clippy::too_many_lines)]
    async fn exercise_display_wrapper<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
    ) -> Result<()> {
        let d = Value::Long(VIRTUAL_DISPLAY_PTR);
        assert_eq!(
            xopen_display(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Long(VIRTUAL_DISPLAY_PTR))
        );
        assert_eq!(
            call_error_handler(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), d.clone(), Value::Long(0)])
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(
            default_screen(thread.clone(), Parameters::new(vec![d.clone()]))?,
            Some(Value::Long(0))
        );
        let _ = display_height(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        let _ = display_height_mm(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        let _ = display_width(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        let _ = display_width_mm(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        assert_eq!(
            does_backing_store(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Int(0))
        );
        print_xerror_event(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        assert_eq!(
            root_window(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(0)])
            )?,
            Some(Value::Long(VIRTUAL_ROOT_WINDOW))
        );
        assert_eq!(
            screen_count(thread.clone(), Parameters::new(vec![d.clone()]))?,
            Some(Value::Int(1))
        );
        let scr = screen_of_display(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?
        .expect("screen")
        .as_i64()?;
        assert_eq!(
            xscreen_number_of_screen(thread.clone(), Parameters::new(vec![Value::Long(scr)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            xscreen_number_of_screen(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Long(0))
        );
        let vendor = server_vendor(thread.clone(), Parameters::new(vec![d.clone()])).await?;
        assert!(vendor.is_some());
        let _ = set_toolkit_error_handler(thread.clone(), Parameters::default())?;
        let _ = vendor_release(thread.clone(), Parameters::new(vec![d.clone()]))?;
        xbell(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Int(50)]),
        )?;
        xclose_display(thread.clone(), Parameters::new(vec![d.clone()]))?;
        let disp_str_ptr = xdisplay_string(thread.clone(), Parameters::new(vec![d.clone()]))?
            .expect("disp str")
            .as_i64()?;
        let str_bytes = get_string_bytes(
            thread.clone(),
            Parameters::new(vec![Value::Long(disp_str_ptr)]),
        )
        .await?;
        assert!(str_bytes.is_some());
        assert_eq!(
            get_string_bytes(thread.clone(), Parameters::new(vec![Value::Long(0)])).await?,
            Some(Value::Object(None))
        );
        xfree(
            thread.clone(),
            Parameters::new(vec![Value::Long(disp_str_ptr)]),
        )?;
        xfree(thread.clone(), Parameters::new(vec![Value::Long(0)]))?;
        xflush(thread.clone(), Parameters::new(vec![d.clone()]))?;
        let _ = xget_default(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Object(None), Value::Object(None)]),
        )?;
        xgrab_server(thread.clone(), Parameters::new(vec![d.clone()]))?;
        xungrab_server(thread.clone(), Parameters::new(vec![d.clone()]))?;
        let _ = xmax_request_size(thread.clone(), Parameters::new(vec![d.clone()]))?;

        let out_ints = alloc_x11_zeroed(vm.as_ref(), 24);
        let shape_name = "SHAPE".to_object(thread).await?;
        assert_eq!(
            xquery_extension(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    shape_name,
                    Value::Long(out_ints),
                    Value::Long(out_ints + 4),
                    Value::Long(out_ints + 8),
                ])
            )?,
            Some(Value::from(true))
        );
        assert_eq!(
            xquery_extension(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    Value::Object(None),
                    Value::Long(out_ints),
                    Value::Long(out_ints + 4),
                    Value::Long(out_ints + 8),
                ])
            )?,
            Some(Value::from(false))
        );
        xset_close_down_mode(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Int(0)]),
        )?;
        xset_error_handler(thread.clone(), Parameters::new(vec![Value::Long(0)]))?;
        let _ = xset_locale_modifiers(thread.clone(), Parameters::new(vec![Value::Object(None)]))
            .await?;
        let mod_str = "@im=none".to_object(thread).await?;
        let _ = xset_locale_modifiers(thread.clone(), Parameters::new(vec![mod_str])).await?;
        assert_eq!(
            xsupports_locale(thread.clone(), Parameters::default())?,
            Some(Value::from(true))
        );
        xsync(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Int(0)]),
        )?;
        let _ = xsynchronize(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::from(true)]),
        )?;

        // Array copies, get_address, get_screen_of_window, memcpy.
        let int_arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![10i32, 20]));
        let long_arr = Value::new_object(vm.garbage_collector(), Reference::from(vec![30i64, 40]));
        copy_int_array(
            thread.clone(),
            Parameters::new(vec![Value::Long(out_ints), int_arr.clone(), Value::Int(8)]),
        )?;
        assert_eq!(read_x11_int(vm.as_ref(), out_ints), 10);
        copy_long_array(
            thread.clone(),
            Parameters::new(vec![Value::Long(out_ints), long_arr, Value::Int(16)]),
        )?;
        let copy_dst = alloc_x11_zeroed(vm.as_ref(), 16);
        memcpy(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(copy_dst),
                Value::Long(out_ints),
                Value::Long(16),
            ]),
        )?;
        memcpy(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        )?;
        let addr = get_address(thread.clone(), Parameters::new(vec![int_arr]))?
            .expect("addr")
            .as_i64()?;
        assert_ne!(addr, 0);
        xfree(thread.clone(), Parameters::new(vec![Value::Long(addr)]))?;
        assert_eq!(
            get_address(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            Some(Value::Long(0))
        );
        assert_eq!(
            get_screen_of_window(
                thread.clone(),
                Parameters::new(vec![d, Value::Long(VIRTUAL_ROOT_WINDOW)])
            )?,
            Some(Value::Long(0))
        );
        vm.native_memory().free(out_ints);
        vm.native_memory().free(copy_dst);
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    fn exercise_window_and_graphics_wrapper<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
    ) -> Result<i64> {
        let d = Value::Long(VIRTUAL_DISPLAY_PTR);
        let attrs = alloc_x11_zeroed(vm.as_ref(), 160);
        write_x11_long(vm.as_ref(), attrs + 8, 0x0011_2233);
        write_x11_long(vm.as_ref(), attrs + 72, 0xFFFF);
        write_x11_int(vm.as_ref(), attrs + 88, 0);
        let mask_all = (1i64 << 1) | (1i64 << 9) | (1i64 << 11);

        let win = xcreate_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(VIRTUAL_ROOT_WINDOW),
                Value::Int(10),
                Value::Int(20),
                Value::Int(16),
                Value::Int(16),
                Value::Int(0),
                Value::Int(24),
                Value::Long(1),
                Value::Long(0x21),
                Value::Long(mask_all),
                Value::Long(attrs),
            ]),
        )?
        .expect("win")
        .as_i64()?;
        let child = xcreate_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(2),
                Value::Int(2),
                Value::Int(6),
                Value::Int(6),
                Value::Int(0),
                Value::Int(24),
                Value::Long(1),
                Value::Long(0x21),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?
        .expect("child")
        .as_i64()?;

        xmap_window(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(child)]),
        )?;
        xmap_raised(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win)]),
        )?;
        xchange_window_attributes(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(mask_all),
                Value::Long(attrs),
            ]),
        )?;
        xclear_window(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win)]),
        )?;

        let changes = alloc_x11_zeroed(vm.as_ref(), 32);
        write_x11_int(vm.as_ref(), changes, 12);
        write_x11_int(vm.as_ref(), changes + 4, 24);
        write_x11_int(vm.as_ref(), changes + 8, 20);
        write_x11_int(vm.as_ref(), changes + 12, 20);
        xconfigure_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(1 | 2 | 4 | 8),
                Value::Long(changes),
            ]),
        )?;
        xmove_resize_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(14),
                Value::Int(26),
                Value::Int(22),
                Value::Int(22),
            ]),
        )?;
        xmove_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(15),
                Value::Int(27),
            ]),
        )?;
        xresize_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(24),
                Value::Int(24),
            ]),
        )?;
        xraise_window(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win)]),
        )?;
        xlower_window(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win)]),
        )?;
        let _ = xiconify_window(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(0)]),
        )?;
        xset_window_background(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(0x00AA_BBCC)]),
        )?;
        xset_window_background_pixmap(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(0)]),
        )?;
        xset_transient_for(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(child), Value::Long(win)]),
        )?;
        xrestack_windows(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0), Value::Int(0)]),
        )?;
        set_bitmap_shape(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(4),
                Value::Int(4),
                Value::Object(None),
            ]),
        )?;
        set_rectangular_shape(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
                Value::Object(None),
            ]),
        )?;
        set_zorder(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(0)]),
        )?;

        let out = alloc_x11_zeroed(vm.as_ref(), 64);
        assert_eq!(
            xshape_query_extension(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(out), Value::Long(out + 4)])
            )?,
            Some(Value::from(true))
        );
        let _ = xtranslate_coordinates(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(child),
                Value::Long(win),
                Value::Long(1),
                Value::Long(2),
                Value::Long(out),
                Value::Long(out + 4),
                Value::Long(out + 8),
            ]),
        )?;
        let _ = xquery_tree(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(out),
                Value::Long(out + 8),
                Value::Long(out + 16),
                Value::Long(out + 24),
            ]),
        )?;
        let children_buf = read_x11_long(vm.as_ref(), out + 16);
        if children_buf != 0 {
            vm.native_memory().free(children_buf);
        }
        let _ = xget_geometry(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(out),
                Value::Long(out + 8),
                Value::Long(out + 12),
                Value::Long(out + 16),
                Value::Long(out + 20),
                Value::Long(out + 24),
                Value::Long(out + 28),
            ]),
        )?;
        let _ = xget_window_attributes(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(attrs)]),
        )?;
        let _ = xget_window_attributes(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(999_999), Value::Long(attrs)]),
        )?;
        assert_eq!(
            xget_window_attributes(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(0)])
            )?,
            Some(Value::Int(0))
        );

        // Graphics wrapper: color, pixmap, cursor, gc, image, XPutImage, visual info, DBE.
        let color_ptr = alloc_x11_zeroed(vm.as_ref(), 16);
        vm.native_memory()
            .write_bytes(color_ptr + 8, &[0x00, 0xFF, 0x00, 0x80, 0x00, 0x40]);
        assert_eq!(
            xalloc_color(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    Value::Long(VIRTUAL_COLORMAP_ID),
                    Value::Long(color_ptr)
                ])
            )?,
            Some(Value::from(true))
        );
        let bmp = xcreate_bitmap_from_data(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(0),
                Value::Int(8),
                Value::Int(8),
            ]),
        )?
        .expect("bmp")
        .as_i64()?;
        let _ = xget_geometry(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(bmp),
                Value::Long(out),
                Value::Long(out + 8),
                Value::Long(out + 12),
                Value::Long(out + 16),
                Value::Long(out + 20),
                Value::Long(out + 24),
                Value::Long(out + 28),
            ]),
        )?;
        let pix = xcreate_pixmap(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(8),
                Value::Int(8),
                Value::Int(32),
            ]),
        )?
        .expect("pix")
        .as_i64()?;
        let cur1 = xcreate_font_cursor(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Int(2)]),
        )?
        .expect("cur1")
        .as_i32()?;
        let cur2 = xcreate_pixmap_cursor(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(bmp),
                Value::Long(bmp),
                Value::Long(color_ptr),
                Value::Long(color_ptr),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?
        .expect("cur2")
        .as_i64()?;
        xfree_cursor(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(i64::from(cur1))]),
        )?;
        xfree_cursor(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(cur2)]),
        )?;
        let gc = xcreate_gc(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(pix),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?
        .expect("gc")
        .as_i64()?;
        let img_data = alloc_x11_zeroed(vm.as_ref(), 4 * 4 * 4);
        vm.native_memory()
            .write_bytes(img_data, &0x0011_2233u32.to_ne_bytes());
        let img = xcreate_image(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(0x21),
                Value::Int(24),
                Value::Int(2),
                Value::Int(0),
                Value::Long(img_data),
                Value::Int(4),
                Value::Int(4),
                Value::Int(32),
                Value::Int(16),
            ]),
        )?
        .expect("img")
        .as_i64()?;
        xput_image(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(pix),
                Value::Long(gc),
                Value::Long(img),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(4),
                Value::Int(4),
            ]),
        )?;
        xdestroy_image(thread.clone(), Parameters::new(vec![Value::Long(img)]))?;
        let vinfo = xget_visual_info(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(0),
                Value::Long(0),
                Value::Long(out),
            ]),
        )?
        .expect("vinfo")
        .as_i64()?;
        vm.native_memory().free(vinfo);
        assert_eq!(
            xquery_best_cursor(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    Value::Long(win),
                    Value::Int(32),
                    Value::Int(32),
                    Value::Long(out),
                    Value::Long(out + 4),
                ])
            )?,
            Some(Value::from(true))
        );
        let _ = xdbe_query_extension(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(out), Value::Long(out + 4)]),
        )?;
        let _ = xdbe_begin_idiom(thread.clone(), Parameters::new(vec![d.clone()]))?;
        let back = xdbe_allocate_back_buffer_name(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Int(0)]),
        )?
        .expect("back")
        .as_i64()?;
        write_x11_long(vm.as_ref(), out, win);
        let _ = xdbe_swap_buffers(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(out), Value::Int(1)]),
        )?;
        let _ = xdbe_deallocate_back_buffer_name(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(back)]),
        )?;
        let _ = xdbe_end_idiom(thread.clone(), Parameters::new(vec![d.clone()]))?;
        xfree_gc(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(gc)]),
        )?;
        xfree_pixmap(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(pix)]),
        )?;
        xfree_pixmap(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(bmp)]),
        )?;

        xreparent_window(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(child),
                Value::Long(VIRTUAL_ROOT_WINDOW),
                Value::Int(0),
                Value::Int(0),
            ]),
        )?;
        xunmap_window(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(child)]),
        )?;
        xdestroy_window(thread.clone(), Parameters::new(vec![d, Value::Long(child)]))?;

        vm.native_memory().free(attrs);
        vm.native_memory().free(changes);
        vm.native_memory().free(out);
        vm.native_memory().free(color_ptr);
        vm.native_memory().free(img_data);
        Ok(win)
    }

    #[expect(clippy::too_many_lines)]
    async fn exercise_properties_wrapper<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        backend: &Arc<MockHeadfulBackend>,
        win: i64,
    ) -> Result<()> {
        let d = Value::Long(VIRTUAL_DISPLAY_PTR);
        let wm_name_str = "WM_NAME".to_object(thread).await?;
        let wm_name = intern_atom(
            thread.clone(),
            Parameters::new(vec![d.clone(), wm_name_str, Value::Int(0)]),
        )?
        .expect("atom")
        .as_i64()?;
        assert_eq!(
            intern_atom(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Object(None), Value::Int(0)])
            )?,
            Some(Value::Long(0))
        );
        let fetched_name = xget_atom_name(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(wm_name)]),
        )
        .await?;
        assert_eq!(fetched_name.expect("name").as_string()?, "WM_NAME");
        assert_eq!(
            xget_atom_name(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(999_999)])
            )
            .await?,
            Some(Value::Object(None))
        );

        let title = "Hello".to_object(thread).await?;
        set_property(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(wm_name),
                title,
            ]),
        )?;
        let got = get_property(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(wm_name)]),
        )
        .await?;
        assert_eq!(got.expect("prop").as_string()?, "Hello");

        let title2 = "World".to_object(thread).await?;
        xchange_property_s(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(wm_name),
                Value::Long(31),
                Value::Int(8),
                Value::Int(0),
                title2,
            ]),
        )?;

        // XChangePropertyImpl for WM_NAME (format 8) and _MOTIF_WM_HINTS (format 32).
        let raw_ptr = alloc_x11_zeroed(vm.as_ref(), 40);
        vm.native_memory().write_bytes(raw_ptr, b"Title\0");
        xchange_property_impl(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(wm_name),
                Value::Long(31),
                Value::Int(8),
                Value::Int(0),
                Value::Long(raw_ptr),
                Value::Int(6),
            ]),
        )?;
        let motif_str = "_MOTIF_WM_HINTS".to_object(thread).await?;
        let motif_atom = intern_atom(
            thread.clone(),
            Parameters::new(vec![d.clone(), motif_str, Value::Int(0)]),
        )?
        .expect("motif")
        .as_i64()?;
        write_x11_long(vm.as_ref(), raw_ptr, 2);
        write_x11_long(vm.as_ref(), raw_ptr + 16, 1);
        xchange_property_impl(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(motif_atom),
                Value::Long(motif_atom),
                Value::Int(32),
                Value::Int(0),
                Value::Long(raw_ptr),
                Value::Int(5),
            ]),
        )?;

        // XGetWindowProperty (present + delete + absent).
        let out = alloc_x11_zeroed(vm.as_ref(), 64);
        for delete in [0i64, 1, 0] {
            let _ = xget_window_property(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    Value::Long(win),
                    Value::Long(wm_name),
                    Value::Long(0),
                    Value::Long(1024),
                    Value::Long(delete),
                    Value::Long(0),
                    Value::Long(out),
                    Value::Long(out + 8),
                    Value::Long(out + 16),
                    Value::Long(out + 24),
                    Value::Long(out + 32),
                ]),
            )?;
            let data_ptr = read_x11_long(vm.as_ref(), out + 32);
            if data_ptr != 0 {
                vm.native_memory().free(data_ptr);
            }
        }
        xdelete_property(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(motif_atom)]),
        )?;

        // Selection & clipboard conversion (TARGETS and text clipboard).
        let sel_atom = intern_atom(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                "CLIPBOARD".to_object(thread).await?,
                Value::Int(0),
            ]),
        )?
        .expect("sel")
        .as_i64()?;
        let targets_atom = intern_atom(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                "TARGETS".to_object(thread).await?,
                Value::Int(0),
            ]),
        )?
        .expect("targets")
        .as_i64()?;
        let utf8_atom = intern_atom(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                "UTF8_STRING".to_object(thread).await?,
                Value::Int(0),
            ]),
        )?
        .expect("utf8")
        .as_i64()?;
        xset_selection_owner(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(sel_atom),
                Value::Long(win),
                Value::Long(0),
            ]),
        )?;
        assert_eq!(
            xget_selection_owner(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(sel_atom)])
            )?,
            Some(Value::Long(win))
        );
        *backend.clipboard.write() = Some(ClipboardData::Text("copied".to_string()));
        for tgt in [targets_atom, utf8_atom] {
            xconvert_selection(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    Value::Long(sel_atom),
                    Value::Long(tgt),
                    Value::Long(wm_name),
                    Value::Long(win),
                    Value::Long(0),
                ]),
            )?;
        }

        // Size / WM hints, XInternAtoms, XGetIconSizes, XTextPropertyToStringList.
        let sh = xalloc_size_hints(thread.clone(), Parameters::default())?
            .expect("sh")
            .as_i64()?;
        let wh = xalloc_wmhints(thread.clone(), Parameters::default())?
            .expect("wh")
            .as_i64()?;
        write_x11_long(vm.as_ref(), sh, 16 | 32);
        write_x11_int(vm.as_ref(), sh + 24, 100);
        write_x11_int(vm.as_ref(), sh + 28, 100);
        write_x11_int(vm.as_ref(), sh + 32, 800);
        write_x11_int(vm.as_ref(), sh + 36, 600);
        xset_wmnormal_hints(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(sh)]),
        )?;
        xset_min_max_hints(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(0),
                Value::Int(0),
                Value::Int(200),
                Value::Int(150),
                Value::Long(16 | 32),
            ]),
        )?;
        xget_wmhints(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(wh)]),
        )?;
        xset_wmhints(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(wh)]),
        )?;
        let _ = xget_wmnormal_hints(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(sh),
                Value::Long(out),
            ]),
        )?;
        let _ = xget_icon_sizes(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(out),
                Value::Long(out + 8),
            ]),
        )?;
        let str_arr_cls = vm.class("[Ljava/lang/String;").await?;
        let names = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::try_from((
                str_arr_cls,
                vec!["A_ONE".to_object(thread).await?, Value::Object(None)],
            ))?,
        )
        .await?;
        assert_eq!(
            xintern_atoms(
                thread.clone(),
                Parameters::new(vec![d, names, Value::from(false), Value::Long(out)])
            )?,
            Some(Value::Int(1))
        );
        let raw_text = Value::new_object(
            vm.garbage_collector(),
            Reference::from(
                b"foo\0bar\0"
                    .iter()
                    .map(|&b| b.cast_signed())
                    .collect::<Vec<_>>(),
            ),
        );
        let list = xtext_property_to_string_list(
            thread.clone(),
            Parameters::new(vec![raw_text, Value::Long(31)]),
        )
        .await?;
        assert!(list.is_some());

        vm.native_memory().free(raw_ptr);
        vm.native_memory().free(out);
        vm.native_memory().free(sh);
        vm.native_memory().free(wh);
        Ok(())
    }

    #[expect(clippy::too_many_lines)]
    async fn exercise_input_wrapper<T: Thread + 'static>(
        vm: &Arc<ristretto_vm::VM>,
        thread: &Arc<T>,
        backend: &Arc<MockHeadfulBackend>,
        win: i64,
    ) -> Result<()> {
        let d = Value::Long(VIRTUAL_DISPLAY_PTR);
        let state = AwtDisplayState::for_vm(vm.as_ref())?;
        let ev_buf = alloc_x11_zeroed(vm.as_ref(), 192);
        let scratch = alloc_x11_zeroed(vm.as_ref(), 64);

        // Keyboard / keysym / keycode / case conversion / XKB helpers.
        assert_eq!(
            is_kana_keyboard(thread.clone(), Parameters::new(vec![d.clone()]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            is_keypad_key(thread.clone(), Parameters::new(vec![Value::Long(0xFF90)]))?,
            Some(Value::from(true))
        );
        assert_eq!(
            is_sun_keyboard(thread.clone(), Parameters::new(vec![d.clone()]))?,
            Some(Value::from(false))
        );
        assert_eq!(
            is_xsun_kpbehavior(thread.clone(), Parameters::new(vec![d.clone()]))?,
            Some(Value::from(false))
        );
        for ks in [0x41i64, 0x61, 0x30] {
            xconvert_case(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(ks),
                    Value::Long(scratch),
                    Value::Long(scratch + 8),
                ]),
            )?;
        }
        for kc in (9..=76).chain([
            95, 96, 110, 111, 112, 113, 114, 115, 116, 117, 118, 119, 250,
        ]) {
            let _ = xkeycode_to_keysym(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Int(kc), Value::Int(0)]),
            )?;
            let _ = xkb_keycode_to_keysym(
                thread.clone(),
                Parameters::new(vec![
                    d.clone(),
                    Value::Int(kc),
                    Value::Int(0),
                    Value::Int(1),
                ]),
            )?;
        }
        for ks in [
            0xFF1Bi64, 0xFF08, 0xFF09, 0xFF0D, 0xFFE1, 0xFFE3, 0xFFE5, 0xFFE9, 0x0020, 0x61, 0x41,
            0x30, 0x9999,
        ] {
            let _ = xkeysym_to_keycode(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(ks)]),
            )?;
        }
        let mod_map = xget_modifier_mapping(thread.clone(), Parameters::new(vec![d.clone()]))?
            .expect("mod_map")
            .as_i64()?;
        xfree_modifiermap(thread.clone(), Parameters::new(vec![Value::Long(mod_map)]))?;
        let _ = xget_pointer_mapping(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(scratch), Value::Int(5)]),
        )?;
        let _ = xgrab_keyboard(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(0),
                Value::Int(1),
                Value::Int(1),
                Value::Long(0),
            ]),
        )?;
        let _ = xgrab_pointer(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Int(0),
                Value::Int(0),
                Value::Int(1),
                Value::Int(1),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?;
        xchange_active_pointer_grab(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Int(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?;
        xungrab_keyboard(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        xungrab_pointer(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0)]),
        )?;
        xquery_keymap(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(scratch)]),
        )?;
        let _ = xquery_pointer(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(scratch),
                Value::Long(scratch + 8),
                Value::Long(scratch + 16),
                Value::Long(scratch + 20),
                Value::Long(scratch + 24),
                Value::Long(scratch + 28),
                Value::Long(scratch + 32),
            ]),
        )?;
        xrefresh_keyboard_mapping(thread.clone(), Parameters::new(vec![Value::Long(ev_buf)]))?;
        xselect_input(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win), Value::Long(0xFFFF)]),
        )?;
        let _ = xsend_event(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::from(false),
                Value::Long(0),
                Value::Long(ev_buf),
            ]),
        )?;
        xset_input_focus(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win)]),
        )?;
        xset_input_focus2(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(win + 1), Value::Long(0)]),
        )?;
        let _ = xget_input_focus(thread.clone(), Parameters::new(vec![d.clone()]))?;
        let _ = xfilter_event(
            thread.clone(),
            Parameters::new(vec![Value::Long(ev_buf), Value::Long(win)]),
        )?;
        xput_back_event(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(ev_buf)]),
        )?;

        // XKB functions.
        let _ = xkb_get_effective_group(thread.clone(), Parameters::new(vec![d.clone()]))?;
        let xkb = xkb_get_map(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0), Value::Long(0)]),
        )?
        .expect("xkb")
        .as_i64()?;
        let _ = xkb_get_updated_map(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(0), Value::Long(xkb)]),
        )?;
        let _ = xkb_library_version(
            thread.clone(),
            Parameters::new(vec![Value::Long(scratch), Value::Long(scratch + 4)]),
        )?;
        let _ = xkb_query_extension(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(scratch),
                Value::Long(scratch + 4),
                Value::Long(scratch + 8),
                Value::Long(scratch + 12),
                Value::Long(scratch + 16),
            ]),
        )?;
        xkb_select_event_details(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?;
        xkb_select_events(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?;
        xkb_set_detectable_auto_repeat(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::from(true)]),
        )?;
        let _ = xkb_translate_key_code(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(xkb),
                Value::Int(38),
                Value::Long(1),
                Value::Long(scratch),
                Value::Long(scratch + 8),
            ]),
        )?;
        xkb_free_keyboard(
            thread.clone(),
            Parameters::new(vec![Value::Long(xkb), Value::Long(0), Value::from(true)]),
        )?;

        // Push every QueuedX11Event & DisplayEvent variant and drain via XEventsQueued / XPeekEvent /
        // XMaskEvent / XWindowEvent / XNextEvent / XNextSecondaryLoopEvent.
        let wid = WindowId(1);
        let _ = state.register_surface_for_backend_window(wid);
        let queued = vec![
            QueuedX11Event::MapNotify {
                window: win,
                override_redirect: false,
            },
            QueuedX11Event::UnmapNotify { window: win },
            QueuedX11Event::DestroyNotify { window: win },
            QueuedX11Event::ReparentNotify {
                window: win,
                parent: VIRTUAL_ROOT_WINDOW,
                x: 0,
                y: 0,
            },
            QueuedX11Event::ConfigureNotify {
                window: win,
                x: 1,
                y: 2,
                width: 10,
                height: 10,
                override_redirect: true,
            },
            QueuedX11Event::Expose {
                window: win,
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            QueuedX11Event::PropertyNotify {
                window: win,
                atom: 1,
                state: 0,
            },
            QueuedX11Event::SelectionNotify {
                requestor: win,
                selection: 1,
                target: 2,
                property: 3,
            },
            QueuedX11Event::ClientMessage {
                window: win,
                message_type: 1,
                format: 32,
                data: [1, 2, 3, 4, 5],
            },
            QueuedX11Event::FocusChange {
                window: win,
                focused: true,
            },
            QueuedX11Event::FocusChange {
                window: win,
                focused: false,
            },
        ];
        for ev in queued {
            state.push_x11_event(ev);
        }
        let disp_events = vec![
            DisplayEvent::WindowExposed {
                window: wid,
                rect: Rect::new(0, 0, 8, 8),
            },
            DisplayEvent::WindowResized {
                window: wid,
                width: 10,
                height: 10,
                scale_factor: 1.0,
            },
            DisplayEvent::WindowMoved {
                window: wid,
                x: 5,
                y: 6,
            },
            DisplayEvent::WindowCloseRequested { window: wid },
            DisplayEvent::WindowFocused {
                window: wid,
                focused: true,
            },
            DisplayEvent::MouseMoved {
                window: wid,
                x: 1,
                y: 1,
                screen_x: 11,
                screen_y: 21,
                modifiers: Modifiers::SHIFT,
                timestamp_ms: 1,
            },
            DisplayEvent::MouseEntered {
                window: wid,
                x: 1,
                y: 1,
                screen_x: 11,
                screen_y: 21,
                modifiers: Modifiers::empty(),
                timestamp_ms: 2,
            },
            DisplayEvent::MouseExited {
                window: wid,
                x: 1,
                y: 1,
                screen_x: 11,
                screen_y: 21,
                modifiers: Modifiers::empty(),
                timestamp_ms: 3,
            },
            DisplayEvent::MousePressed {
                window: wid,
                x: 1,
                y: 1,
                screen_x: 11,
                screen_y: 21,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: Modifiers::BUTTON1,
                timestamp_ms: 4,
            },
            DisplayEvent::MouseReleased {
                window: wid,
                x: 1,
                y: 1,
                screen_x: 11,
                screen_y: 21,
                button: MouseButton::Left,
                click_count: 1,
                modifiers: Modifiers::empty(),
                timestamp_ms: 5,
            },
            DisplayEvent::MouseWheel {
                window: wid,
                x: 1,
                y: 1,
                screen_x: 11,
                screen_y: 21,
                delta_x: 0.0,
                delta_y: -1.0,
                modifiers: Modifiers::empty(),
                timestamp_ms: 6,
            },
            DisplayEvent::KeyPressed {
                window: wid,
                key_code: 0x41,
                key_location: 1,
                key_char: Some('a'),
                raw_code: 0,
                modifiers: Modifiers::empty(),
                timestamp_ms: 7,
            },
            DisplayEvent::KeyReleased {
                window: wid,
                key_code: 0x1B,
                key_location: 1,
                key_char: None,
                raw_code: 9,
                modifiers: Modifiers::empty(),
                timestamp_ms: 8,
            },
        ];
        for ev in disp_events {
            backend.push_event(ev);
        }

        let count = xevents_queued(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Int(0)]),
        )?
        .expect("count")
        .as_i32()?;
        assert!(count >= 20);
        xpeek_event(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(ev_buf)]),
        )
        .await?;
        xmask_event(
            thread.clone(),
            Parameters::new(vec![d.clone(), Value::Long(1 << 15), Value::Long(ev_buf)]),
        )
        .await?;
        xwindow_event(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win),
                Value::Long(1 << 22),
                Value::Long(ev_buf),
            ]),
        )
        .await?;
        // Synthesize PropertyNotify when no matching event exists.
        xwindow_event(
            thread.clone(),
            Parameters::new(vec![
                d.clone(),
                Value::Long(win + 999),
                Value::Long(1 << 22),
                Value::Long(ev_buf),
            ]),
        )
        .await?;
        // Drain one event via XNextSecondaryLoopEvent, then drain remaining via XNextEvent.
        assert_eq!(
            xnext_secondary_loop_event(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(ev_buf)])
            )
            .await?,
            Some(Value::from(true))
        );
        while !state.x11_events.read().is_empty() {
            xnext_event(
                thread.clone(),
                Parameters::new(vec![d.clone(), Value::Long(ev_buf)]),
            )
            .await?;
        }
        exit_secondary_loop(thread.clone(), Parameters::default())?;

        vm.native_memory().free(ev_buf);
        vm.native_memory().free(scratch);
        Ok(())
    }

    #[tokio::test]
    async fn test_xlibwrapper_all_submodules() -> Result<()> {
        let (vm, thread, backend) = headful_thread().await?;
        exercise_display_wrapper(&vm, &thread).await?;
        let win = exercise_window_and_graphics_wrapper(&vm, &thread)?;
        exercise_properties_wrapper(&vm, &thread, &backend, win).await?;
        exercise_input_wrapper(&vm, &thread, &backend, win).await?;
        Ok(())
    }
}
