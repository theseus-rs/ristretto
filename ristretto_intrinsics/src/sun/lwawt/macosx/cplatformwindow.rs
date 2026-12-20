use crate::sun::awt::display_state::{AwtDisplayState, ManagedWindowRecord, VIRTUAL_ROOT_WINDOW};
use crate::sun::lwawt::macosx::lwctoolkit::{MacOsAwtState, NsWindowRecord};
use ahash::AHashMap;
use portable_atomic::Ordering;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread, WindowConfig, WindowKind, WindowState};
use std::sync::Arc;

const STYLE_DECORATED: i32 = 2;
const STYLE_UTILITY: i32 = 16;
const STYLE_RESIZABLE: i32 = 512;
const STYLE_ALWAYS_ON_TOP: i32 = 32_768;
const STYLE_IS_DIALOG: i32 = 33_554_432;
const STYLE_IS_MODAL: i32 = 67_108_864;
const STYLE_IS_POPUP: i32 = 134_217_728;

#[expect(clippy::cast_possible_truncation)]
fn f64_to_i32(v: f64) -> i32 {
    if !v.is_finite() {
        return 0;
    }
    v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

#[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn f64_to_u32_clamped(v: f64, min_val: u32) -> u32 {
    if !v.is_finite() || v <= 0.0 {
        return min_val;
    }
    (v.round().clamp(f64::from(min_val), f64::from(u32::MAX)) as u32).max(min_val)
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow._toggleFullScreenMode(J)V", Any)]
pub fn toggle_full_screen_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let model = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let target = {
        let mut wins = mac.ns_windows.write();
        wins.get_mut(&model).map(|rec| {
            rec.fullscreen = !rec.fullscreen;
            (rec.backend_window, rec.fullscreen)
        })
    };
    if let Some((Some(wid), fs)) = target
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.set_state(
            wid,
            if fs {
                WindowState::Fullscreen
            } else {
                WindowState::Normal
            },
        );
    }
    Ok(None)
}

struct WindowGeometryInit {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    style_bits: i32,
    owner_ptr: i64,
    ns_view_ptr: i64,
    kind: WindowKind,
}

fn register_window_records(
    awt: &AwtDisplayState,
    mac: &MacOsAwtState,
    ns_window_ptr: i64,
    backend_window: Option<ristretto_types::WindowId>,
    init: &WindowGeometryInit,
    platform_window: Option<Value>,
) {
    awt.windows.write().insert(
        ns_window_ptr,
        ManagedWindowRecord {
            backend_window,
            parent: VIRTUAL_ROOT_WINDOW,
            children: Vec::new(),
            x: init.x,
            y: init.y,
            width: init.width,
            height: init.height,
            mapped: false,
            override_redirect: init.kind == WindowKind::Popup,
            background: 0xFF_EE_EE_EE,
            event_mask: 0,
            properties: AHashMap::new(),
            back_buffer: None,
            title: String::new(),
            widget_label: String::new(),
            widget_checked: false,
        },
    );

    if init.ns_view_ptr != 0
        && let Some(vrec) = mac.ns_views.write().get_mut(&init.ns_view_ptr)
    {
        vrec.ns_window_ptr = ns_window_ptr;
        if vrec.width <= 1 {
            vrec.width = init.width;
        }
        if vrec.height <= 1 {
            vrec.height = init.height;
        }
    }

    mac.ns_windows.write().insert(
        ns_window_ptr,
        NsWindowRecord {
            backend_window,
            ns_view_ptr: init.ns_view_ptr,
            owner_ptr: init.owner_ptr,
            style_bits: init.style_bits,
            title: String::new(),
            x: init.x,
            y: init.y,
            width: init.width,
            height: init.height,
            visible: false,
            enabled: true,
            zoomed: false,
            iconified: false,
            fullscreen: false,
            opaque: true,
            alpha: 1.0,
            background_argb: 0xFF_EE_EE_EE,
            level: 0,
            min_size: None,
            max_size: None,
            represented_filename: String::new(),
            menu_bar_ptr: 0,
            children: Vec::new(),
            first_responder: init.ns_view_ptr,
            platform_window,
        },
    );
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativeCreateNSWindow(JJJDDDD)J", Any)]
pub fn native_create_ns_window<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let style_bits_long = parameters.pop_long()?;
    let owner_ptr = parameters.pop_long()?;
    let ns_view_ptr = parameters.pop_long()?;
    let this = parameters.pop().ok().filter(|v| !v.is_null());

    #[expect(clippy::cast_possible_truncation)]
    let style_bits = style_bits_long as i32;
    let kind = if (style_bits & STYLE_IS_POPUP) != 0 {
        WindowKind::Popup
    } else if (style_bits & STYLE_IS_DIALOG) != 0 {
        WindowKind::Dialog
    } else if (style_bits & STYLE_UTILITY) != 0 {
        WindowKind::Utility
    } else {
        WindowKind::Normal
    };
    let init = WindowGeometryInit {
        x: f64_to_i32(x),
        y: f64_to_i32(y),
        width: f64_to_u32_clamped(w, 1),
        height: f64_to_u32_clamped(h, 1),
        style_bits,
        owner_ptr,
        ns_view_ptr,
        kind,
    };

    let vm = thread.vm()?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let ns_window_ptr = awt.next_handle();

    let parent_backend = if owner_ptr != 0 {
        mac.ns_windows
            .read()
            .get(&owner_ptr)
            .and_then(|r| r.backend_window)
    } else {
        None
    };

    let backend_window = if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        let cfg = WindowConfig {
            title: String::new(),
            x: init.x,
            y: init.y,
            width: init.width,
            height: init.height,
            resizable: (style_bits & STYLE_RESIZABLE) != 0,
            decorated: (style_bits & STYLE_DECORATED) != 0,
            always_on_top: (style_bits & STYLE_ALWAYS_ON_TOP) != 0,
            visible: false,
            modal: (style_bits & STYLE_IS_MODAL) != 0,
            transparent: false,
            parent: parent_backend,
            kind,
        };
        let wid = backend.create_window(cfg)?;
        awt.backend_to_native.write().insert(wid, ns_window_ptr);
        awt.peer_windows.write().insert(ns_window_ptr, wid);
        mac.backend_to_ns_window.write().insert(wid, ns_window_ptr);
        Some(wid)
    } else {
        None
    };

    register_window_records(&awt, &mac, ns_window_ptr, backend_window, &init, this);
    Ok(Some(Value::Long(ns_window_ptr)))
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativeDispose(J)V", Any)]
pub fn native_dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    if ns_window_ptr == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let wid = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let rec = mac.ns_windows.write().remove(&ns_window_ptr);
        if let Some(r) = &rec
            && let Some(w) = r.backend_window
        {
            mac.backend_to_ns_window.write().remove(&w);
        }
        rec.and_then(|r| r.backend_window)
    } else {
        None
    };
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        awt.windows.write().remove(&ns_window_ptr);
        awt.peer_windows.write().remove(&ns_window_ptr);
        if let Some(w) = wid {
            awt.backend_to_native.write().remove(&w);
        }
    }
    if let Some(w) = wid
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.destroy_window(w);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativeEnterFullScreenMode(J)V", Any)]
pub fn native_enter_full_screen_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&ns_window_ptr).and_then(|r| {
                r.fullscreen = true;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(w, WindowState::Fullscreen);
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativeExitFullScreenMode(J)V", Any)]
pub fn native_exit_full_screen_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&ns_window_ptr).and_then(|r| {
                r.fullscreen = false;
                r.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_state(w, WindowState::Normal);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeGetNSWindowInsets(J)Ljava/awt/Insets;",
    Any
)]
pub async fn native_get_ns_window_insets<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let (top, left, bottom, right) = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.read().get(&ns_window_ptr).cloned()
    {
        if let Some(wid) = rec.backend_window
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
            && let Some(geom) = backend.geometry(wid)
        {
            (
                geom.inset_top,
                geom.inset_left,
                geom.inset_bottom,
                geom.inset_right,
            )
        } else if (rec.style_bits & STYLE_DECORATED) != 0 {
            (28, 0, 0, 0)
        } else {
            (0, 0, 0, 0)
        }
    } else {
        (0, 0, 0, 0)
    };
    let insets = thread
        .object(
            "java/awt/Insets",
            "IIII",
            &[
                Value::Int(top),
                Value::Int(left),
                Value::Int(bottom),
                Value::Int(right),
            ],
        )
        .await?;
    Ok(Some(insets))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeGetTopmostPlatformWindowUnderMouse()Lsun/lwawt/macosx/CPlatformWindow;",
    Any
)]
pub fn native_get_topmost_platform_window_under_mouse<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) else {
        return Ok(Some(Value::Object(None)));
    };
    let (px, py) = AwtDisplayState::backend(vm.as_ref()).map_or_else(
        || {
            AwtDisplayState::try_for_vm(vm.as_ref()).map_or((0, 0), |s| {
                let (x, y, _) = *s.last_pointer.read();
                (x, y)
            })
        },
        |b| b.pointer_position(),
    );
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        for wid in backend.window_list().into_iter().rev() {
            if let Some(ns_ptr) = mac.backend_to_ns_window.read().get(&wid).copied()
                && let Some(rec) = mac.ns_windows.read().get(&ns_ptr)
                && rec.visible
            {
                let (wx, wy, ww, wh) = backend
                    .geometry(wid)
                    .map_or((rec.x, rec.y, rec.width, rec.height), |g| {
                        (g.x, g.y, g.width, g.height)
                    });
                if px >= wx
                    && py >= wy
                    && px < wx.saturating_add(ww.cast_signed())
                    && py < wy.saturating_add(wh.cast_signed())
                {
                    return Ok(Some(
                        rec.platform_window.clone().unwrap_or(Value::Object(None)),
                    ));
                }
            }
        }
    }
    Ok(Some(Value::Object(None)))
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativePushNSWindowToBack(J)V", Any)]
pub fn native_push_ns_window_to_back<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(wid) = mac
            .ns_windows
            .read()
            .get(&ns_window_ptr)
            .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.to_back(wid);
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativePushNSWindowToFront(J)V", Any)]
pub fn native_push_ns_window_to_front<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(wid) = mac
            .ns_windows
            .read()
            .get(&ns_window_ptr)
            .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.to_front(wid);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeRevalidateNSWindowShadow(J)V",
    Any
)]
pub fn native_revalidate_ns_window_shadow<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(wid) = mac
            .ns_windows
            .read()
            .get(&ns_window_ptr)
            .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        backend.flush(Some(wid));
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetAllowAutomaticTabbingProperty(Z)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn native_set_allow_automatic_tabbing_property<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let allow = parameters.pop_bool()?;
    let vm = thread.vm()?;
    MacOsAwtState::for_vm(vm.as_ref())?
        .allow_automatic_tabbing
        .store(allow, Ordering::Release);
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativeSetEnabled(JZ)V", Any)]
pub fn native_set_enabled<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let is_enabled = parameters.pop_bool()?;
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&ns_window_ptr)
    {
        rec.enabled = is_enabled;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowBounds(JDDDD)V",
    Any
)]
pub async fn native_set_ns_window_bounds<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let ns_window_ptr = parameters.pop_long()?;
    let xi = f64_to_i32(x);
    let yi = f64_to_i32(y);
    let wu = f64_to_u32_clamped(w, 1);
    let hu = f64_to_u32_clamped(h, 1);

    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(rec) = awt.windows.write().get_mut(&ns_window_ptr)
    {
        rec.x = xi;
        rec.y = yi;
        rec.width = wu;
        rec.height = hu;
    }
    let platform_window = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let (wid, view_ptr, platform_window) = {
            let mut wins = mac.ns_windows.write();
            if let Some(rec) = wins.get_mut(&ns_window_ptr) {
                rec.x = xi;
                rec.y = yi;
                rec.width = wu;
                rec.height = hu;
                (
                    rec.backend_window,
                    rec.ns_view_ptr,
                    rec.platform_window.clone(),
                )
            } else {
                (None, 0, None)
            }
        };
        if view_ptr != 0
            && let Some(vrec) = mac.ns_views.write().get_mut(&view_ptr)
            && vrec.auto_resizable
        {
            vrec.width = wu;
            vrec.height = hu;
        }
        if let Some(wid) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_bounds(wid, xi, yi, wu, hu);
        }
        platform_window
    } else {
        None
    };
    if let Some(pw) = platform_window {
        let _ = thread
            .invoke(
                "sun/lwawt/macosx/CPlatformWindow",
                "deliverMoveResizeEvent(IIIIZ)V",
                &[
                    pw,
                    Value::Int(xi),
                    Value::Int(yi),
                    Value::Int(wu.cast_signed()),
                    Value::Int(hu.cast_signed()),
                    Value::from(true),
                ],
            )
            .await;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowLocationByPlatform(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub async fn native_set_ns_window_location_by_platform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    let updated = if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let cascade = i32::try_from((mac.ns_windows.read().len() % 10) * 24 + 80).unwrap_or(80);
        let info = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&ns_window_ptr).map(|rec| {
                rec.x = cascade;
                rec.y = cascade;
                (
                    rec.backend_window,
                    rec.width,
                    rec.height,
                    rec.platform_window.clone(),
                )
            })
        };
        if let Some((Some(w), width, height, _)) = &info
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_bounds(*w, cascade, cascade, *width, *height);
        }
        info.map(|(_, width, height, pw)| (cascade, width, height, pw))
    } else {
        None
    };
    if let Some((cascade, width, height, Some(pw))) = updated {
        let _ = thread
            .invoke(
                "sun/lwawt/macosx/CPlatformWindow",
                "deliverMoveResizeEvent(IIIIZ)V",
                &[
                    pw,
                    Value::Int(cascade),
                    Value::Int(cascade),
                    Value::Int(width.cast_signed()),
                    Value::Int(height.cast_signed()),
                    Value::from(true),
                ],
            )
            .await;
    }
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowMenuBar(JJ)V", Any)]
pub fn native_set_ns_window_menu_bar<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let menu_bar_ptr = parameters.pop_long()?;
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&ns_window_ptr)
    {
        rec.menu_bar_ptr = menu_bar_ptr;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowMinMax(JDDDD)V",
    Any
)]
pub fn native_set_ns_window_min_max<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let max_h = parameters.pop_double()?;
    let max_w = parameters.pop_double()?;
    let min_h = parameters.pop_double()?;
    let min_w = parameters.pop_double()?;
    let ns_window_ptr = parameters.pop_long()?;

    let min_size = (min_w > 0.0 && min_h > 0.0)
        .then(|| (f64_to_u32_clamped(min_w, 1), f64_to_u32_clamped(min_h, 1)));
    let max_size = (max_w > 0.0 && max_h > 0.0 && max_w < 1e8 && max_h < 1e8)
        .then(|| (f64_to_u32_clamped(max_w, 1), f64_to_u32_clamped(max_h, 1)));

    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&ns_window_ptr).and_then(|rec| {
                rec.min_size = min_size;
                rec.max_size = max_size;
                rec.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_min_max_size(w, min_size, max_size);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowMinimizedIcon(JJ)V",
    Any
)]
pub fn native_set_ns_window_minimized_icon<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ns_image = parameters.pop_long()?;
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(wid) = mac
            .ns_windows
            .read()
            .get(&ns_window_ptr)
            .and_then(|r| r.backend_window)
        && let Some(img) = mac.images.read().get(&ns_image).cloned()
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let mut rgba = Vec::with_capacity(img.pixels.len().saturating_mul(4));
        for px in img.pixels {
            rgba.push(((px >> 16) & 0xFF) as u8);
            rgba.push(((px >> 8) & 0xFF) as u8);
            rgba.push((px & 0xFF) as u8);
            rgba.push(((px >> 24) & 0xFF) as u8);
        }
        let _ = backend.set_icon(wid, img.width, img.height, &rgba);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowRepresentedFilename(JLjava/lang/String;)V",
    Any
)]
pub fn native_set_ns_window_represented_filename<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let filename = parameters.pop()?;
    let window_ptr = parameters.pop_long()?;
    let name = if filename.is_null() {
        String::new()
    } else {
        filename.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&window_ptr)
    {
        rec.represented_filename = name;
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowStandardFrame(JDDDD)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn native_set_ns_window_standard_frame<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let h = parameters.pop_double()?;
    let w = parameters.pop_double()?;
    let y = parameters.pop_double()?;
    let x = parameters.pop_double()?;
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref())
        && let Some(rec) = mac.ns_windows.write().get_mut(&ns_window_ptr)
        && rec.zoomed
    {
        rec.x = f64_to_i32(x);
        rec.y = f64_to_i32(y);
        rec.width = f64_to_u32_clamped(w, 1);
        rec.height = f64_to_u32_clamped(h, 1);
        if let Some(wid) = rec.backend_window
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_bounds(wid, rec.x, rec.y, rec.width, rec.height);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowStyleBits(JII)V",
    Any
)]
pub fn native_set_ns_window_style_bits<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data = parameters.pop_int()?;
    let mask = parameters.pop_int()?;
    let ns_window_ptr = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let updated = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&ns_window_ptr).map(|rec| {
                rec.style_bits = (rec.style_bits & !mask) | (data & mask);
                (rec.backend_window, rec.style_bits)
            })
        };
        if let Some((Some(wid), bits)) = updated
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            if (mask & STYLE_DECORATED) != 0 {
                let _ = backend.set_decorated(wid, (bits & STYLE_DECORATED) != 0);
            }
            if (mask & STYLE_RESIZABLE) != 0 {
                let _ = backend.set_resizable(wid, (bits & STYLE_RESIZABLE) != 0);
            }
            if (mask & STYLE_ALWAYS_ON_TOP) != 0 {
                let _ = backend.set_always_on_top(wid, (bits & STYLE_ALWAYS_ON_TOP) != 0);
            }
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSetNSWindowTitle(JLjava/lang/String;)V",
    Any
)]
pub fn native_set_ns_window_title<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let jtitle = parameters.pop()?;
    let window_ptr = parameters.pop_long()?;
    let title = if jtitle.is_null() {
        String::new()
    } else {
        jtitle.as_string()?
    };
    let vm = thread.vm()?;
    if let Some(awt) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(rec) = awt.windows.write().get_mut(&window_ptr)
    {
        rec.title.clone_from(&title);
    }
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        let wid = {
            let mut wins = mac.ns_windows.write();
            wins.get_mut(&window_ptr).and_then(|rec| {
                rec.title.clone_from(&title);
                rec.backend_window
            })
        };
        if let Some(w) = wid
            && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        {
            let _ = backend.set_title(w, &title);
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSynthesizeMouseEnteredExitedEvents()V",
    Any
)]
pub fn native_synthesize_mouse_entered_exited_events_1<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPlatformWindow.nativeSynthesizeMouseEnteredExitedEvents(JI)V",
    Any
)]
pub fn native_synthesize_mouse_entered_exited_events_2<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _event_type = parameters.pop_int()?;
    let _ns_window_ptr = parameters.pop_long()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_window_lifecycle_and_properties() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(win)) = native_create_ns_window(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(i64::from(STYLE_DECORATED | STYLE_RESIZABLE)),
                Value::Double(10.0),
                Value::Double(20.0),
                Value::Double(640.0),
                Value::Double(480.0),
            ]),
        )?
        else {
            panic!("expected window handle");
        };
        assert_ne!(win, 0);

        assert_eq!(
            native_set_ns_window_bounds(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(win),
                    Value::Double(50.0),
                    Value::Double(60.0),
                    Value::Double(800.0),
                    Value::Double(600.0),
                ]),
            )
            .await?,
            None
        );
        assert_eq!(
            native_set_ns_window_title(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            native_set_ns_window_style_bits(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Int(512), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            native_set_ns_window_min_max(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(win),
                    Value::Double(100.0),
                    Value::Double(100.0),
                    Value::Double(1000.0),
                    Value::Double(1000.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_set_ns_window_standard_frame(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(win),
                    Value::Double(0.0),
                    Value::Double(0.0),
                    Value::Double(800.0),
                    Value::Double(600.0),
                ]),
            )?,
            None
        );
        assert_eq!(
            native_set_ns_window_location_by_platform(
                thread.clone(),
                Parameters::new(vec![Value::Long(win)]),
            )
            .await?,
            None
        );
        assert_eq!(
            native_set_ns_window_menu_bar(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            native_set_ns_window_minimized_icon(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(
            native_set_ns_window_represented_filename(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            native_set_allow_automatic_tabbing_property(
                thread.clone(),
                Parameters::new(vec![Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            native_set_enabled(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::from(true)]),
            )?,
            None
        );
        assert_eq!(
            native_push_ns_window_to_front(
                thread.clone(),
                Parameters::new(vec![Value::Long(win)])
            )?,
            None
        );
        assert_eq!(
            native_push_ns_window_to_back(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            native_revalidate_ns_window_shadow(
                thread.clone(),
                Parameters::new(vec![Value::Long(win)]),
            )?,
            None
        );
        assert_eq!(
            native_enter_full_screen_mode(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            native_exit_full_screen_mode(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        assert_eq!(
            toggle_full_screen_mode(thread.clone(), Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        let insets =
            native_get_ns_window_insets(thread.clone(), Parameters::new(vec![Value::Long(win)]))
                .await?
                .expect("insets");
        assert!(!insets.is_null());
        let under =
            native_get_topmost_platform_window_under_mouse(thread.clone(), Parameters::default())?;
        assert_eq!(under, Some(Value::Object(None)));
        assert_eq!(
            native_synthesize_mouse_entered_exited_events_1(thread.clone(), Parameters::default())?,
            None
        );
        assert_eq!(
            native_synthesize_mouse_entered_exited_events_2(
                thread.clone(),
                Parameters::new(vec![Value::Long(win), Value::Int(0)]),
            )?,
            None
        );
        assert_eq!(
            native_dispose(thread, Parameters::new(vec![Value::Long(win)]))?,
            None
        );
        Ok(())
    }
}
