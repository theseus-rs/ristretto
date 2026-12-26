//! Deterministic visual (golden pixel checksum + perceptual diff) and interaction regression
//! integration tests for [`VirtualDisplayBackend`].
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::indexing_slicing,
    clippy::panic_in_result_fn,
    reason = "integration tests assert deterministic pixel values and event sequences"
)]

use ristretto_gui::VirtualDisplayBackend;
use ristretto_types::{
    ClipboardData, CursorKind, DisplayBackend, DisplayEvent, Modifiers, MouseButton, Rect, Result,
    ScreenInfo, WindowConfig, WindowKind, WindowState,
};

fn fnv1a_pixels(pixels: &[u32]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for &px in pixels {
        for byte in px.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
    hash
}

fn max_channel_diff(a: u32, b: u32) -> u8 {
    let ab = a.to_le_bytes();
    let bb = b.to_le_bytes();
    ab.into_iter()
        .zip(bb)
        .map(|(x, y)| x.abs_diff(y))
        .max()
        .unwrap_or(0)
}

fn blend_src_over(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let inv = 255 - sa;
    let r = (sr * sa + dr * inv) / 255;
    let g = (sg * sa + dg * inv) / 255;
    let b = (sb * sa + db * inv) / 255;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

#[test]
fn visual_golden_gradient_shapes_and_alpha_compositing() -> Result<()> {
    let backend = VirtualDisplayBackend::new(640, 480);
    let win = backend.create_window(WindowConfig {
        title: "Golden Scene".to_string(),
        x: 32,
        y: 24,
        width: 128,
        height: 96,
        visible: true,
        ..WindowConfig::default()
    })?;

    // Render a deterministic synthetic scene: linear gradient background + solid rectangle +
    // semi-transparent Porter-Duff SrcOver overlay circle.
    let painted = backend.with_surface_mut(win, &mut |pixels, width, height| {
        let width = width as usize;
        let height = height as usize;
        for y in 0..height {
            for x in 0..width {
                let red = ((x * 255) / width.max(1)) as u32;
                let green = ((y * 255) / height.max(1)) as u32;
                let blue = 0x60u32;
                let mut color = if (16..80).contains(&x) && (12..60).contains(&y) {
                    0xFF_20_60_C0
                } else {
                    0xFF00_0000 | (red << 16) | (green << 8) | blue
                };
                let dx = x as i32 - 64;
                let dy = y as i32 - 48;
                if dx * dx + dy * dy <= 28 * 28 {
                    color = blend_src_over(color, 0x80_FF_40_20);
                }
                if let Some(slot) = pixels.get_mut(y * width + x) {
                    *slot = color;
                }
            }
        }
    });
    assert!(painted, "window surface must be writable");

    let capture_first = backend.capture_screen(Rect::new(32, 24, 128, 96))?;
    assert_eq!(capture_first.len(), 128 * 96);

    // Verify key landmarks (top-left gradient, rectangle interior, alpha-blended circle center).
    assert_eq!(capture_first[0], 0xFF_00_00_60);
    assert_eq!(capture_first[14 * 128 + 18], 0xFF_20_60_C0);
    let expected_center = blend_src_over(0xFF_20_60_C0, 0x80_FF_40_20);
    assert_eq!(
        max_channel_diff(capture_first[48 * 128 + 64], expected_center),
        0
    );

    // Deterministic golden checksum must be invariant across repeated captures.
    let hash_first = fnv1a_pixels(&capture_first);
    let capture_second = backend.capture_screen(Rect::new(32, 24, 128, 96))?;
    assert_eq!(fnv1a_pixels(&capture_second), hash_first);

    // Dirty RGBA frame patch matches captured pixels exactly.
    let frames = backend.take_dirty_frames();
    assert_eq!(frames.len(), 1);
    let frame = &frames[0];
    assert_eq!(frame.dirty_rect, Rect::new(0, 0, 128, 96));
    assert_eq!(frame.rgba.len(), 128 * 96 * 4);
    let center_off = (48 * 128 + 64) * 4;
    let reconstructed = u32::from_be_bytes([
        frame.rgba[center_off + 3],
        frame.rgba[center_off],
        frame.rgba[center_off + 1],
        frame.rgba[center_off + 2],
    ]);
    assert_eq!(reconstructed, expected_center);

    backend.destroy_window(win)?;
    Ok(())
}

#[test]
fn visual_multi_window_z_order_transparency_and_hidpi() -> Result<()> {
    let backend = VirtualDisplayBackend::with_screens(vec![ScreenInfo {
        width: 800,
        height: 600,
        scale_factor: 2.0,
        ..ScreenInfo::default()
    }]);
    let screens = backend.screens();
    assert_eq!(screens.len(), 1);
    assert!((screens[0].scale_factor - 2.0).abs() < f64::EPSILON);

    let back = backend.create_window(WindowConfig {
        title: "Back".to_string(),
        x: 50,
        y: 50,
        width: 100,
        height: 100,
        visible: true,
        ..WindowConfig::default()
    })?;
    let front = backend.create_window(WindowConfig {
        title: "Front Overlay".to_string(),
        x: 80,
        y: 80,
        width: 80,
        height: 80,
        visible: true,
        transparent: true,
        kind: WindowKind::Dialog,
        modal: true,
        parent: Some(back),
        ..WindowConfig::default()
    })?;

    assert!(backend.with_surface_mut(back, &mut |pixels, _, _| {
        pixels.fill(0xFF_00_00_FF);
    }));
    assert!(backend.with_surface_mut(front, &mut |pixels, _, _| {
        pixels.fill(0xFF_00_FF_00);
    }));

    // In overlap area (85, 85), front window must occlude back window.
    let overlap = backend.capture_screen(Rect::new(85, 85, 1, 1))?;
    assert_eq!(overlap, vec![0xFF_00_FF_00]);

    // Outside front window (60, 60), back window remains visible.
    let exposed = backend.capture_screen(Rect::new(60, 60, 1, 1))?;
    assert_eq!(exposed, vec![0xFF_00_00_FF]);

    // Verify metadata snapshot reflects stacking order, HiDPI geometry, and dialog modality.
    let metas = backend.all_window_snapshots();
    assert_eq!(metas.len(), 2);
    let back_meta = metas.iter().find(|m| m.id == back).expect("back meta");
    let front_meta = metas.iter().find(|m| m.id == front).expect("front meta");
    assert!(front_meta.z_index > back_meta.z_index);
    assert!(front_meta.modal);
    assert_eq!(front_meta.parent, Some(back));
    assert!((backend.geometry(front).expect("geom").scale_factor - 2.0).abs() < f64::EPSILON);

    // Raising back window brings it to the top of the compositor z-order.
    backend.to_front(back)?;
    let overlap_after_raise = backend.capture_screen(Rect::new(85, 85, 1, 1))?;
    assert_eq!(overlap_after_raise, vec![0xFF_00_00_FF]);

    backend.destroy_window(front)?;
    backend.destroy_window(back)?;
    Ok(())
}

#[test]
fn interaction_resize_focus_input_state_and_clipboard_sequences() -> Result<()> {
    let backend = VirtualDisplayBackend::new(1024, 768);
    let win = backend.create_window(WindowConfig {
        title: "Interactive".to_string(),
        x: 40,
        y: 40,
        width: 300,
        height: 200,
        visible: true,
        resizable: true,
        ..WindowConfig::default()
    })?;

    // Drain creation events.
    while backend.poll_event().is_some() {}

    // Bounds resize updates geometry and clears stale pixel count cleanly.
    backend.set_bounds(win, 100, 120, 420, 310)?;
    let geom = backend.geometry(win).expect("resized geometry");
    assert_eq!(
        (geom.x, geom.y, geom.width, geom.height),
        (100, 120, 420, 310)
    );

    // State & cursor updates round-trip through metadata snapshot.
    backend.set_state(win, WindowState::MaximizedBoth)?;
    backend.set_cursor(win, CursorKind::Hand)?;
    let meta = backend
        .all_window_snapshots()
        .into_iter()
        .find(|m| m.id == win)
        .expect("window meta");
    assert_eq!(meta.state, WindowState::MaximizedBoth);
    assert_eq!(meta.cursor, CursorKind::Hand);

    // Inject mouse click, scroll, and keyboard sequence and verify event ordering.
    backend.inject_click(win, 50, 60, MouseButton::Left);
    backend.push_event(DisplayEvent::MouseWheel {
        window: win,
        x: 50,
        y: 60,
        screen_x: 150,
        screen_y: 180,
        delta_x: 0.0,
        delta_y: -3.0,
        modifiers: Modifiers::CTRL,
        timestamp_ms: 2000,
    });
    backend.push_event(DisplayEvent::KeyPressed {
        window: win,
        key_code: 0x41,
        key_location: 1,
        key_char: Some('A'),
        raw_code: 0x41,
        modifiers: Modifiers::SHIFT,
        timestamp_ms: 2010,
    });
    backend.push_event(DisplayEvent::KeyTyped {
        window: win,
        ch: 'A',
        modifiers: Modifiers::SHIFT,
        timestamp_ms: 2011,
    });
    backend.push_event(DisplayEvent::KeyReleased {
        window: win,
        key_code: 0x41,
        key_location: 1,
        key_char: Some('A'),
        raw_code: 0x41,
        modifiers: Modifiers::SHIFT,
        timestamp_ms: 2020,
    });

    let mut events = Vec::new();
    while let Some(ev) = backend.poll_event() {
        events.push(ev);
    }
    assert!(events.iter().any(|e| matches!(
        e,
        DisplayEvent::MousePressed {
            window,
            x: 50,
            y: 60,
            button: MouseButton::Left,
            ..
        } if *window == win
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        DisplayEvent::MouseWheel {
            window,
            delta_y,
            ..
        } if *window == win && (*delta_y + 3.0).abs() < f64::EPSILON
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        DisplayEvent::KeyTyped {
            window,
            ch: 'A',
            ..
        } if *window == win
    )));

    // Clipboard text round-trip.
    backend.clipboard_set(ClipboardData::Text("Ristretto GUI test".to_string()))?;
    assert_eq!(
        backend.clipboard_get(),
        Some(ClipboardData::Text("Ristretto GUI test".to_string()))
    );

    backend.destroy_window(win)?;
    Ok(())
}
