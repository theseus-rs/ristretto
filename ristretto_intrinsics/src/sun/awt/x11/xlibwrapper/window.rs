use crate::sun::awt::display_state::{
    AwtDisplayState, QueuedX11Event, VIRTUAL_COLORMAP_ID, VIRTUAL_ROOT_WINDOW, alloc_x11_zeroed,
    read_x11_int, read_x11_long, write_x11_i64, write_x11_int, write_x11_long, x11_long_size,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Rect, Result, Thread, WindowState};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetBitmapShape(JJII[I)V", Any)]
pub fn set_bitmap_shape<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _bitmap = parameters.pop_reference()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.SetRectangularShape(JJIIIILsun/java2d/pipe/Region;)V",
    Any
)]
pub fn set_rectangular_shape<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _region = parameters.pop_reference()?;
    let _hiy = parameters.pop_int()?;
    let _hix = parameters.pop_int()?;
    let _loy = parameters.pop_int()?;
    let _lox = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetZOrder(JJJ)V", Any)]
pub fn set_zorder<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _above = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XChangeWindowAttributes(JJJJ)V", Any)]
pub fn xchange_window_attributes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attrs_ptr = parameters.pop_long()?;
    let valuemask = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    // XSetWindowAttributes LP64 offsets (verified from OpenJDK XSetWindowAttributes bytecode):
    // background_pixel @ 8 (long), save_under @ 64 (bool), event_mask @ 72 (long),
    // do_not_propagate_mask @ 80 (long), override_redirect @ 88 (bool).
    if attrs_ptr != 0 {
        if (valuemask & (1 << 1)) != 0 {
            let bg = read_x11_long(vm.as_ref(), attrs_ptr + 8);
            #[expect(clippy::cast_possible_truncation)]
            let argb = (bg.cast_unsigned() as u32) | 0xFF00_0000;
            if let Some(rec) = state.windows.write().get_mut(&window) {
                rec.background = argb;
            }
        }
        if (valuemask & (1 << 9)) != 0 {
            let or_flag = read_x11_int(vm.as_ref(), attrs_ptr + 88) != 0;
            let wid = state.windows.write().get_mut(&window).and_then(|rec| {
                rec.override_redirect = or_flag;
                rec.backend_window
            });
            if let Some(wid) = wid
                && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            {
                let _ = backend.set_decorated(wid, !or_flag);
                let _ = backend.set_always_on_top(wid, or_flag);
            }
        }
        if (valuemask & (1 << 11)) != 0 {
            let mask = read_x11_long(vm.as_ref(), attrs_ptr + 72);
            if let Some(rec) = state.windows.write().get_mut(&window) {
                rec.event_mask = mask;
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XClearWindow(JJ)V", Any)]
pub fn xclear_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let bg = state
        .windows
        .read()
        .get(&window)
        .map_or(0xFF_EE_EE_EE, |r| r.background);
    let _ = state.with_drawable_pixels_mut(vm.as_ref(), window, |px, _w, _h, _ox, _oy| {
        px.fill(bg);
    });
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XConfigureWindow(JJJJ)V", Any)]
pub fn xconfigure_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let values_ptr = parameters.pop_long()?;
    let value_mask = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    if values_ptr == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    // XWindowChanges offsets: x@0, y@4, width@8, height@12
    let (nx, ny, nw, nh, wid, ovr, resized) = {
        let mut windows = state.windows.write();
        let Some(rec) = windows.get_mut(&window) else {
            return Ok(None);
        };
        let prev_w = rec.width;
        let prev_h = rec.height;
        if (value_mask & 1) != 0 {
            rec.x = read_x11_int(vm.as_ref(), values_ptr);
        }
        if (value_mask & 2) != 0 {
            rec.y = read_x11_int(vm.as_ref(), values_ptr + 4);
        }
        if (value_mask & 4) != 0 {
            rec.width =
                u32::try_from(read_x11_int(vm.as_ref(), values_ptr + 8).max(1)).unwrap_or(1);
        }
        if (value_mask & 8) != 0 {
            rec.height =
                u32::try_from(read_x11_int(vm.as_ref(), values_ptr + 12).max(1)).unwrap_or(1);
        }
        let resized = rec.width != prev_w || rec.height != prev_h;
        (
            rec.x,
            rec.y,
            rec.width,
            rec.height,
            rec.backend_window,
            rec.override_redirect,
            resized,
        )
    };
    if let Some(wid) = wid
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.set_bounds(wid, nx, ny, nw, nh);
    }
    state.push_x11_event(QueuedX11Event::ConfigureNotify {
        window,
        x: nx,
        y: ny,
        width: nw,
        height: nh,
        override_redirect: ovr,
    });
    if resized && state.is_window_viewable(window) {
        state.push_x11_event(QueuedX11Event::Expose {
            window,
            x: 0,
            y: 0,
            width: nw,
            height: nh,
        });
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XCreateWindow(JJIIIIIIJJJJ)J", Any)]
pub fn xcreate_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attrs_ptr = parameters.pop_long()?;
    let valuemask = parameters.pop_long()?;
    let _visual = parameters.pop_long()?;
    let _window_class = parameters.pop_long()?;
    let _depth = parameters.pop_int()?;
    let _border_width = parameters.pop_int()?;
    let height = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let width = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let parent = parameters.pop_long()?;
    let _display = parameters.pop_long()?;

    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let override_redirect = attrs_ptr != 0
        && (valuemask & (1 << 9)) != 0
        && read_x11_int(vm.as_ref(), attrs_ptr + 88) != 0;
    let background = if attrs_ptr != 0 && (valuemask & (1 << 1)) != 0 {
        #[expect(clippy::cast_possible_truncation)]
        let px = (read_x11_long(vm.as_ref(), attrs_ptr + 8).cast_unsigned() as u32) | 0xFF00_0000;
        px
    } else {
        0xFF_EE_EE_EE
    };
    let handle = state.create_x11_window(
        vm.as_ref(),
        parent,
        Rect::new(x, y, width, height),
        override_redirect,
        background,
    )?;
    if attrs_ptr != 0 && (valuemask & (1 << 11)) != 0 {
        let mask = read_x11_long(vm.as_ref(), attrs_ptr + 72);
        if let Some(rec) = state.windows.write().get_mut(&handle) {
            rec.event_mask = mask;
        }
    }
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDestroyWindow(JJ)V", Any)]
pub fn xdestroy_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let removed = state.windows.write().remove(&window);
    if let Some(rec) = removed {
        if let Some(p) = state.windows.write().get_mut(&rec.parent) {
            p.children.retain(|&c| c != window);
        }
        if let Some(wid) = rec.backend_window {
            state.backend_to_native.write().remove(&wid);
            if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
                let _ = backend.destroy_window(wid);
            }
        }
        state.push_x11_event(QueuedX11Event::DestroyNotify { window });
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetGeometry(JJJJJJJJJ)I", Any)]
pub fn xget_geometry<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let depth_ptr = parameters.pop_long()?;
    let border_ptr = parameters.pop_long()?;
    let height_ptr = parameters.pop_long()?;
    let width_ptr = parameters.pop_long()?;
    let y_ptr = parameters.pop_long()?;
    let x_ptr = parameters.pop_long()?;
    let root_ptr = parameters.pop_long()?;
    let drawable = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (x, y, w, h, depth) = if let Some(pix) = state.pixmaps.read().get(&drawable) {
        (
            0,
            0,
            pix.width.cast_signed(),
            pix.height.cast_signed(),
            pix.depth,
        )
    } else if let Some(g) = state.window_geometry(vm.as_ref(), drawable) {
        (g.x, g.y, g.width.cast_signed(), g.height.cast_signed(), 24)
    } else {
        let s = AwtDisplayState::primary_screen(vm.as_ref());
        (0, 0, s.width.cast_signed(), s.height.cast_signed(), 24)
    };
    write_x11_long(vm.as_ref(), root_ptr, VIRTUAL_ROOT_WINDOW);
    write_x11_int(vm.as_ref(), x_ptr, x);
    write_x11_int(vm.as_ref(), y_ptr, y);
    write_x11_int(vm.as_ref(), width_ptr, w);
    write_x11_int(vm.as_ref(), height_ptr, h);
    write_x11_int(vm.as_ref(), border_ptr, 0);
    write_x11_int(vm.as_ref(), depth_ptr, depth);
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWindowAttributes(JJJ)I", Any)]
pub fn xget_window_attributes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let attrs_ptr = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    if attrs_ptr == 0 {
        return Ok(Some(Value::Int(0)));
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (x, y, w, h, mapped, ovr, mask) = if let Some(rec) = state.windows.read().get(&window) {
        (
            rec.x,
            rec.y,
            rec.width.cast_signed(),
            rec.height.cast_signed(),
            rec.mapped,
            rec.override_redirect,
            rec.event_mask,
        )
    } else {
        let s = AwtDisplayState::primary_screen(vm.as_ref());
        (
            0,
            0,
            s.width.cast_signed(),
            s.height.cast_signed(),
            true,
            false,
            0,
        )
    };
    // Exact LP64 XWindowAttributes offsets verified from Corretto 25 bytecode:
    write_x11_int(vm.as_ref(), attrs_ptr, x);
    write_x11_int(vm.as_ref(), attrs_ptr + 4, y);
    write_x11_int(vm.as_ref(), attrs_ptr + 8, w);
    write_x11_int(vm.as_ref(), attrs_ptr + 12, h);
    write_x11_int(vm.as_ref(), attrs_ptr + 16, 0); // border_width
    write_x11_int(vm.as_ref(), attrs_ptr + 20, 24); // depth
    write_x11_i64(vm.as_ref(), attrs_ptr + 24, 0x21); // visual
    write_x11_i64(vm.as_ref(), attrs_ptr + 32, VIRTUAL_ROOT_WINDOW); // root
    write_x11_int(vm.as_ref(), attrs_ptr + 40, 1); // InputOutput
    write_x11_i64(vm.as_ref(), attrs_ptr + 80, VIRTUAL_COLORMAP_ID); // colormap
    write_x11_int(vm.as_ref(), attrs_ptr + 88, 1); // map_installed
    write_x11_int(vm.as_ref(), attrs_ptr + 92, if mapped { 2 } else { 0 }); // IsViewable : IsUnmapped
    write_x11_i64(vm.as_ref(), attrs_ptr + 96, mask);
    write_x11_i64(vm.as_ref(), attrs_ptr + 104, mask);
    write_x11_int(vm.as_ref(), attrs_ptr + 120, i32::from(ovr));
    write_x11_i64(vm.as_ref(), attrs_ptr + 128, 0x2000); // screen ptr
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XIconifyWindow(JJJ)I", Any)]
pub fn xiconify_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _screen = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(wid) = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.set_state(wid, WindowState::Iconified);
    }
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XLowerWindow(JJ)V", Any)]
pub fn xlower_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(wid) = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.to_back(wid);
    }
    Ok(None)
}

fn map_window_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    window: i64,
    raise: bool,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let info = {
        let mut windows = state.windows.write();
        windows.get_mut(&window).map(|rec| {
            rec.mapped = true;
            (
                rec.backend_window,
                rec.x,
                rec.y,
                rec.width,
                rec.height,
                rec.override_redirect,
            )
        })
    };
    if let Some((wid, x, y, w, h, ovr)) = info {
        if let Some(wid) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_visible(wid, true);
            if raise {
                let _ = backend.to_front(wid);
            }
        }
        state.push_x11_event(QueuedX11Event::MapNotify {
            window,
            override_redirect: ovr,
        });
        state.push_x11_event(QueuedX11Event::ConfigureNotify {
            window,
            x,
            y,
            width: w,
            height: h,
            override_redirect: ovr,
        });
        // In X11, Expose is only generated once the window and all of its ancestors are mapped
        // (viewable). Mapping a 1x1 child before its parent frame is mapped and laid out must not
        // enqueue a premature 1x1 Expose.
        if state.is_window_viewable(window) {
            state.push_x11_event(QueuedX11Event::Expose {
                window,
                x: 0,
                y: 0,
                width: w,
                height: h,
            });
            // Also expose already-mapped viewable descendant windows (e.g., XContentWindow, XCanvasPeer)
            let mut stack = Vec::new();
            if let Some(rec) = state.windows.read().get(&window) {
                stack.extend(rec.children.iter().copied());
            }
            let mut descendants = Vec::new();
            {
                let windows = state.windows.read();
                while let Some(child) = stack.pop() {
                    if let Some(crec) = windows.get(&child)
                        && crec.mapped
                    {
                        descendants.push((child, crec.width, crec.height));
                        stack.extend(crec.children.iter().copied());
                    }
                }
            }
            for (child, cw, ch) in descendants {
                state.push_x11_event(QueuedX11Event::Expose {
                    window: child,
                    x: 0,
                    y: 0,
                    width: cw,
                    height: ch,
                });
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMapRaised(JJ)V", Any)]
pub fn xmap_raised<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    map_window_impl(&thread, window, true)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMapWindow(JJ)V", Any)]
pub fn xmap_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    map_window_impl(&thread, window, false)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMoveResizeWindow(JJIIII)V", Any)]
pub fn xmove_resize_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let width = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let info = {
        let mut windows = state.windows.write();
        windows.get_mut(&window).map(|rec| {
            let resized = rec.width != width || rec.height != height;
            rec.x = x;
            rec.y = y;
            rec.width = width;
            rec.height = height;
            (rec.backend_window, rec.override_redirect, resized)
        })
    };
    if let Some((wid, ovr, resized)) = info {
        if let Some(wid) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_bounds(wid, x, y, width, height);
        }
        state.push_x11_event(QueuedX11Event::ConfigureNotify {
            window,
            x,
            y,
            width,
            height,
            override_redirect: ovr,
        });
        if resized && state.is_window_viewable(window) {
            state.push_x11_event(QueuedX11Event::Expose {
                window,
                x: 0,
                y: 0,
                width,
                height,
            });
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XMoveWindow(JJII)V", Any)]
pub fn xmove_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let info = {
        let mut windows = state.windows.write();
        windows.get_mut(&window).map(|rec| {
            rec.x = x;
            rec.y = y;
            (
                rec.backend_window,
                rec.width,
                rec.height,
                rec.override_redirect,
            )
        })
    };
    if let Some((wid, w, h, ovr)) = info {
        if let Some(wid) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_bounds(wid, x, y, w, h);
        }
        state.push_x11_event(QueuedX11Event::ConfigureNotify {
            window,
            x,
            y,
            width: w,
            height: h,
            override_redirect: ovr,
        });
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XQueryTree(JJJJJJ)I", Any)]
pub fn xquery_tree<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nchildren_ptr = parameters.pop_long()?;
    let children_ptr = parameters.pop_long()?;
    let parent_ptr = parameters.pop_long()?;
    let root_ptr = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (parent, children) = state
        .windows
        .read()
        .get(&window)
        .map_or((VIRTUAL_ROOT_WINDOW, Vec::new()), |r| {
            (r.parent, r.children.clone())
        });
    write_x11_long(vm.as_ref(), root_ptr, VIRTUAL_ROOT_WINDOW);
    write_x11_long(vm.as_ref(), parent_ptr, parent);
    write_x11_int(
        vm.as_ref(),
        nchildren_ptr,
        i32::try_from(children.len()).unwrap_or(0),
    );
    if children.is_empty() {
        write_x11_long(vm.as_ref(), children_ptr, 0);
    } else {
        let elem = x11_long_size(vm.as_ref());
        let buf = alloc_x11_zeroed(vm.as_ref(), children.len() * elem);
        for (idx, child) in children.iter().enumerate() {
            let off = i64::try_from(idx * elem).unwrap_or(0);
            write_x11_long(vm.as_ref(), buf + off, *child);
        }
        write_x11_long(vm.as_ref(), children_ptr, buf);
    }
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XRaiseWindow(JJ)V", Any)]
pub fn xraise_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(wid) = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.to_front(wid);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XReparentWindow(JJJII)V", Any)]
pub fn xreparent_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_int()?;
    let x = parameters.pop_int()?;
    let parent = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    {
        let mut windows = state.windows.write();
        let old_parent = windows.get(&window).map(|r| r.parent);
        if let Some(op) = old_parent
            && let Some(op_rec) = windows.get_mut(&op)
        {
            op_rec.children.retain(|&c| c != window);
        }
        if let Some(rec) = windows.get_mut(&window) {
            rec.parent = parent;
            rec.x = x;
            rec.y = y;
        }
        if let Some(np_rec) = windows.get_mut(&parent) {
            np_rec.children.push(window);
        }
    }
    state.push_x11_event(QueuedX11Event::ReparentNotify {
        window,
        parent,
        x,
        y,
    });
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XResizeWindow(JJII)V", Any)]
pub fn xresize_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let height = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let width = u32::try_from(parameters.pop_int()?.max(1)).unwrap_or(1);
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let info = {
        let mut windows = state.windows.write();
        windows.get_mut(&window).map(|rec| {
            let resized = rec.width != width || rec.height != height;
            rec.width = width;
            rec.height = height;
            (
                rec.backend_window,
                rec.x,
                rec.y,
                rec.override_redirect,
                resized,
            )
        })
    };
    if let Some((wid, x, y, ovr, resized)) = info {
        if let Some(wid) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_bounds(wid, x, y, width, height);
        }
        state.push_x11_event(QueuedX11Event::ConfigureNotify {
            window,
            x,
            y,
            width,
            height,
            override_redirect: ovr,
        });
        if resized && state.is_window_viewable(window) {
            state.push_x11_event(QueuedX11Event::Expose {
                window,
                x: 0,
                y: 0,
                width,
                height,
            });
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XRestackWindows(JJI)V", Any)]
pub fn xrestack_windows<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _nwindows = parameters.pop_int()?;
    let _windows = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetTransientFor(JJJ)V", Any)]
pub fn xset_transient_for<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _transient_for = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWindowBackground(JJJ)V", Any)]
pub fn xset_window_background<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let background_pixel = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    #[expect(clippy::cast_possible_truncation)]
    let argb = (background_pixel.cast_unsigned() as u32) | 0xFF00_0000;
    if let Some(rec) = state.windows.write().get_mut(&window) {
        rec.background = argb;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWindowBackgroundPixmap(JJJ)V", Any)]
pub fn xset_window_background_pixmap<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _pixmap = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XShapeQueryExtension(JJJ)Z", Any)]
pub fn xshape_query_extension<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let error_base = parameters.pop_long()?;
    let event_base = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), event_base, 64);
    write_x11_int(vm.as_ref(), error_base, 128);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XTranslateCoordinates(JJJJJJJJ)I", Any)]
pub fn xtranslate_coordinates<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let child_ptr = parameters.pop_long()?;
    let ptr_dest_y = parameters.pop_long()?;
    let ptr_dest_x = parameters.pop_long()?;
    let src_y = parameters.pop_long()?;
    let src_x = parameters.pop_long()?;
    let dest_w = parameters.pop_long()?;
    let src_w = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let (sx, sy, _, _) = state.window_screen_bounds(src_w).unwrap_or((0, 0, 0, 0));
    let (dx, dy, _, _) = state.window_screen_bounds(dest_w).unwrap_or((0, 0, 0, 0));
    #[expect(clippy::cast_possible_truncation)]
    let out_x = sx + (src_x as i32) - dx;
    #[expect(clippy::cast_possible_truncation)]
    let out_y = sy + (src_y as i32) - dy;
    write_x11_int(vm.as_ref(), ptr_dest_x, out_x);
    write_x11_int(vm.as_ref(), ptr_dest_y, out_y);
    write_x11_long(vm.as_ref(), child_ptr, 0);
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XUnmapWindow(JJ)V", Any)]
pub fn xunmap_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let wid = state.windows.write().get_mut(&window).and_then(|rec| {
        rec.mapped = false;
        rec.backend_window
    });
    if let Some(wid) = wid
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.set_visible(wid, false);
    }
    state.push_x11_event(QueuedX11Event::UnmapNotify { window });
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sun::awt::display_state::test_support::headful_thread;
    use ristretto_types::VM;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_xlib_window_lifecycle_attributes_and_hierarchy() -> Result<()> {
        let (vm, thread, _backend) = headful_thread().await?;
        let state = AwtDisplayState::for_vm(vm.as_ref())?;

        // Allocate XSetWindowAttributes & XWindowChanges scratch buffers
        let attrs = alloc_x11_zeroed(vm.as_ref(), 128);
        let changes = alloc_x11_zeroed(vm.as_ref(), 64);
        let out_ints = alloc_x11_zeroed(vm.as_ref(), 64);
        let out_longs = alloc_x11_zeroed(vm.as_ref(), 64);

        // Create parent and child windows with event_mask (bit 11 = 1 << 11)
        write_x11_long(vm.as_ref(), attrs + 88, 0x0FFF);
        let parent = xcreate_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(VIRTUAL_ROOT_WINDOW),
                Value::Int(10),
                Value::Int(20),
                Value::Int(100),
                Value::Int(80),
                Value::Int(0),
                Value::Int(24),
                Value::Long(1),
                Value::Long(0),
                Value::Long(1 << 11),
                Value::Long(attrs),
            ]),
        )?
        .expect("parent")
        .as_i64()?;
        let child = xcreate_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Int(5),
                Value::Int(5),
                Value::Int(30),
                Value::Int(20),
                Value::Int(0),
                Value::Int(24),
                Value::Long(1),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        )?
        .expect("child")
        .as_i64()?;

        // XChangeWindowAttributes: background (1<<1), override_redirect (1<<9), event_mask (1<<11)
        write_x11_long(vm.as_ref(), attrs + 8, 0x11_22_33);
        write_x11_int(vm.as_ref(), attrs + 72, 1);
        write_x11_long(vm.as_ref(), attrs + 88, 0xFFFF);
        xchange_window_attributes(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Long((1 << 1) | (1 << 9) | (1 << 11)),
                Value::Long(attrs),
            ]),
        )?;

        // XConfigureWindow: ptr == 0, unknown window, and full x/y/w/h resize
        xconfigure_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Long(0xF),
                Value::Long(0),
            ]),
        )?;
        xconfigure_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(999_999),
                Value::Long(0xF),
                Value::Long(changes),
            ]),
        )?;
        write_x11_int(vm.as_ref(), changes, 15);
        write_x11_int(vm.as_ref(), changes + 4, 25);
        write_x11_int(vm.as_ref(), changes + 8, 120);
        write_x11_int(vm.as_ref(), changes + 12, 90);
        xconfigure_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Long(0xF),
                Value::Long(changes),
            ]),
        )?;

        // XMapRaised / XMapWindow (parent has child -> covers descendants loop!), XIconifyWindow,
        // XLowerWindow, XMoveResizeWindow, XResizeWindow, XSetWindowBackground, XReparentWindow
        xmap_raised(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(parent)]),
        )?;
        xiconify_window(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(parent), Value::Long(0)]),
        )?;
        xlower_window(
            thread.clone(),
            Parameters::new(vec![Value::Long(0), Value::Long(parent)]),
        )?;
        xmove_resize_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Int(20),
                Value::Int(30),
                Value::Int(140),
                Value::Int(100),
            ]),
        )?;
        xresize_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Int(150),
                Value::Int(110),
            ]),
        )?;
        xset_window_background(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(parent),
                Value::Long(0x44_55_66),
            ]),
        )?;
        xreparent_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(child),
                Value::Long(parent),
                Value::Int(2),
                Value::Int(3),
            ]),
        )?;
        // XGetGeometry for unknown window hits primary_screen fallback (lines 289-290)
        xget_geometry(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(999_999),
                Value::Long(out_longs),
                Value::Long(out_ints),
                Value::Long(out_ints + 4),
                Value::Long(out_ints + 8),
                Value::Long(out_ints + 12),
                Value::Long(out_ints + 16),
                Value::Long(out_ints + 20),
            ]),
        )?;
        // XDestroyWindow on parent (with backend_window)
        xdestroy_window(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(parent)]),
        )?;
        assert!(!state.windows.read().contains_key(&parent));

        for p in [attrs, changes, out_ints, out_longs] {
            vm.native_memory().free(p);
        }
        Ok(())
    }
}
