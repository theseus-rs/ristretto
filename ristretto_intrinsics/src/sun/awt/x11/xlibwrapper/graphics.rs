use crate::sun::awt::display_state::{
    AwtDisplayState, VIRTUAL_VISUAL_ID, X11GcState, alloc_x11_zeroed, read_x11_int, read_x11_long,
    write_x11_i64, write_x11_int,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.XAllocColor(JJJ)Z", Any)]
pub fn xalloc_color<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let color_ptr = parameters.pop_long()?;
    let _colormap = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    if color_ptr != 0 {
        let vm = thread.vm()?;
        // XColor LP64: pixel@0 (8 bytes), red@8 (2), green@10 (2), blue@12 (2)
        let rgb = vm.native_memory().read_bytes(color_ptr + 8, 6);
        if let Ok([r0, r1, g0, g1, b0, b1]) = <[u8; 6]>::try_from(rgb.as_slice()) {
            let r = u32::from(u16::from_ne_bytes([r0, r1]) >> 8);
            let g = u32::from(u16::from_ne_bytes([g0, g1]) >> 8);
            let b = u32::from(u16::from_ne_bytes([b0, b1]) >> 8);
            let pixel = i64::from((r << 16) | (g << 8) | b);
            write_x11_i64(vm.as_ref(), color_ptr, pixel);
        }
    }
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateBitmapFromData(JJJII)J", Any)]
pub fn xcreate_bitmap_from_data<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let width = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let _data = parameters.pop_long()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let pix = state.create_pixmap(width, height, 1);
    Ok(Some(Value::Long(pix)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateFontCursor(JI)I", Any)]
pub fn xcreate_font_cursor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let shape = parameters.pop_int()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(0x4000 + shape)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateGC(JJJJ)J", Any)]
pub fn xcreate_gc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _values = parameters.pop_long()?;
    let _valuemask = parameters.pop_long()?;
    let drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let gc_id = state.next_handle();
    state.gcs.write().insert(
        gc_id,
        X11GcState {
            drawable,
            ..X11GcState::default()
        },
    );
    Ok(Some(Value::Long(gc_id)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateImage(JJIIIJIIII)J", Any)]
pub fn xcreate_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let bytes_per_line = parameters.pop_int()?;
    let bitmap_pad = parameters.pop_int()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let data = parameters.pop_long()?;
    let offset = parameters.pop_int()?;
    let format = parameters.pop_int()?;
    let depth = parameters.pop_int()?;
    let _visual = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    // Store minimal XImage header in native memory: width@0, height@4, xoffset@8, format@12,
    // data@16 (8B), depth@24, bytes_per_line@28, bitmap_pad@32
    let ptr = alloc_x11_zeroed(vm.as_ref(), 64);
    write_x11_int(vm.as_ref(), ptr, width);
    write_x11_int(vm.as_ref(), ptr + 4, height);
    write_x11_int(vm.as_ref(), ptr + 8, offset);
    write_x11_int(vm.as_ref(), ptr + 12, format);
    write_x11_i64(vm.as_ref(), ptr + 16, data);
    write_x11_int(vm.as_ref(), ptr + 24, depth);
    write_x11_int(vm.as_ref(), ptr + 28, bytes_per_line);
    write_x11_int(vm.as_ref(), ptr + 32, bitmap_pad);
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreatePixmap(JJIII)J", Any)]
pub fn xcreate_pixmap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let depth = parameters.pop_int()?;
    let height = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let width = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let id = state.create_pixmap(width, height, depth);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreatePixmapCursor(JJJJJII)J", Any)]
pub fn xcreate_pixmap_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _back = parameters.pop_long()?;
    let _fore = parameters.pop_long()?;
    let _mask = parameters.pop_long()?;
    let _source = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(state.next_handle())))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDestroyImage(J)V", Any)]
pub fn xdestroy_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let image = parameters.pop_long()?;
    if image != 0 {
        let vm = thread.vm()?;
        if vm.native_memory().contains(image) {
            vm.native_memory().free(image);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreeCursor(JJ)V", Any)]
pub fn xfree_cursor<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _cursor = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreeGC(JJ)V", Any)]
pub fn xfree_gc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let gc = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        state.gcs.write().remove(&gc);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XFreePixmap(JJ)V", Any)]
pub fn xfree_pixmap<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let pixmap = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        state.pixmaps.write().remove(&pixmap);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetVisualInfo(JJJJ)J", Any)]
pub fn xget_visual_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nitems_ptr = parameters.pop_long()?;
    let _template = parameters.pop_long()?;
    let _vinfo_mask = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    // Exact LP64 XVisualInfo layout verified from Corretto 25 bytecode (64 bytes):
    let ptr = alloc_x11_zeroed(vm.as_ref(), 64);
    write_x11_i64(vm.as_ref(), ptr, 0x21); // visual ptr
    write_x11_i64(vm.as_ref(), ptr + 8, i64::from(VIRTUAL_VISUAL_ID)); // visualid
    write_x11_int(vm.as_ref(), ptr + 16, 0); // screen
    write_x11_int(vm.as_ref(), ptr + 20, 24); // depth
    write_x11_int(vm.as_ref(), ptr + 24, 4); // TrueColor
    write_x11_i64(vm.as_ref(), ptr + 32, 0x00FF_0000); // red_mask
    write_x11_i64(vm.as_ref(), ptr + 40, 0x0000_FF00); // green_mask
    write_x11_i64(vm.as_ref(), ptr + 48, 0x0000_00FF); // blue_mask
    write_x11_int(vm.as_ref(), ptr + 56, 256); // colormap_size
    write_x11_int(vm.as_ref(), ptr + 60, 8); // bits_per_rgb
    write_x11_int(vm.as_ref(), nitems_ptr, 1);
    Ok(Some(Value::Long(ptr)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XPutImage(JJJJIIIIII)V", Any)]
pub fn xput_image<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let dest_y = parameters.pop_int()?;
    let dest_x = parameters.pop_int()?;
    let src_y = parameters.pop_int()?;
    let src_x = parameters.pop_int()?;
    let image = parameters.pop_long()?;
    let _gc = parameters.pop_long()?;
    let drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    if image == 0 || width <= 0 || height <= 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let img_w = read_x11_int(vm.as_ref(), image);
    let data_ptr = read_x11_long(vm.as_ref(), image + 16);
    let bpl = read_x11_int(vm.as_ref(), image + 28);
    let stride_bytes = if bpl > 0 { bpl } else { img_w * 4 };
    if data_ptr == 0 || stride_bytes <= 0 {
        return Ok(None);
    }
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let dirty = ristretto_types::Rect::new(
        dest_x,
        dest_y,
        width.cast_unsigned(),
        height.cast_unsigned(),
    );
    let _ = state.with_drawable_pixels_mut_rect(
        vm.as_ref(),
        drawable,
        Some(dirty),
        |dst, dw, dh, ox, oy| {
            let dst_w = dw.cast_signed();
            let dst_h = dh.cast_signed();
            let dx_start = dest_x.saturating_add(ox);
            let col_lo = (0 - dx_start).max(0 - src_x).max(0);
            let col_hi = (dst_w - dx_start).min(width);
            if col_lo >= col_hi {
                return;
            }
            let copy_cols = usize::try_from(col_hi - col_lo).unwrap_or(0);
            let mut row_bytes = vec![0u8; copy_cols * 4];
            let native_mem = vm.native_memory();
            let stride = dw as usize;
            let dst_col0 = usize::try_from(dx_start + col_lo).unwrap_or(0);
            let src_col0 = src_x + col_lo;
            for row in 0..height {
                let dy = oy + dest_y + row;
                if dy < 0 || dy >= dst_h {
                    continue;
                }
                let sy = src_y + row;
                if sy < 0 {
                    continue;
                }
                let row_addr =
                    data_ptr + i64::from(sy) * i64::from(stride_bytes) + i64::from(src_col0) * 4;
                if native_mem.try_read_into(row_addr, &mut row_bytes).is_none() {
                    continue;
                }
                let dst_row_start = usize::try_from(dy).unwrap_or(0) * stride + dst_col0;
                if let Some(dst_slice) = dst.get_mut(dst_row_start..dst_row_start + copy_cols) {
                    for (slot, px) in dst_slice.iter_mut().zip(row_bytes.as_chunks::<4>().0) {
                        *slot = u32::from_ne_bytes(*px) | 0xFF00_0000;
                    }
                }
            }
        },
    );
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryBestCursor(JJIIJJ)Z", Any)]
pub fn xquery_best_cursor<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h_ret = parameters.pop_long()?;
    let w_ret = parameters.pop_long()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let _drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), w_ret, width.clamp(16, 64));
    write_x11_int(vm.as_ref(), h_ret, height.clamp(16, 64));
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeAllocateBackBufferName(JJI)J", Any)]
pub fn xdbe_allocate_back_buffer_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _swap_action = parameters.pop_int()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (w, h) = state
        .window_geometry(vm.as_ref(), window)
        .map_or((800, 600), |g| (g.width, g.height));
    let pix = state.create_pixmap(w, h, 32);
    if let Some(rec) = state.windows.write().get_mut(&window) {
        rec.back_buffer = Some(pix);
    }
    Ok(Some(Value::Long(pix)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeBeginIdiom(J)I", Any)]
pub fn xdbe_begin_idiom<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeDeallocateBackBufferName(JJ)I", Any)]
pub fn xdbe_deallocate_back_buffer_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let buffer = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        state.pixmaps.write().remove(&buffer);
    }
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeEndIdiom(J)I", Any)]
pub fn xdbe_end_idiom<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeQueryExtension(JJJ)I", Any)]
pub fn xdbe_query_extension<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let minor = parameters.pop_long()?;
    let major = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), major, 1);
    write_x11_int(vm.as_ref(), minor, 0);
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XdbeSwapBuffers(JJI)I", Any)]
pub fn xdbe_swap_buffers<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let num_windows = parameters.pop_int()?;
    let swap_info_ptr = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    for i in 0..num_windows.max(0) {
        let win = read_x11_long(vm.as_ref(), swap_info_ptr + i64::from(i) * 16);
        let back = state.windows.read().get(&win).and_then(|r| r.back_buffer);
        if let Some(pix) = back {
            let (w, h) = state
                .window_geometry(vm.as_ref(), win)
                .map_or((0, 0), |g| (g.width.cast_signed(), g.height.cast_signed()));
            state.copy_drawable_area(vm.as_ref(), pix, win, 0, 0, 0, 0, w, h);
            state.mark_drawable_dirty(vm.as_ref(), win, None);
        }
    }
    Ok(Some(Value::Int(1)))
}
