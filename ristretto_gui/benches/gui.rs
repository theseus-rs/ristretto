//! Criterion benchmarks for `ristretto_gui` software framebuffer compositing, dirty-rect RGBA
//! swizzling, and multi-window screen capture.
#![expect(
    clippy::expect_used,
    reason = "benchmarks must fail fast on backend errors"
)]

use criterion::{Criterion, criterion_group, criterion_main};
use ristretto_gui::VirtualDisplayBackend;
use ristretto_types::{DisplayBackend, Rect, WindowConfig};
use std::hint::black_box;
use std::time::Duration;

fn bench_gui(criterion: &mut Criterion) {
    let backend = VirtualDisplayBackend::new(1280, 720);
    let win_main = backend
        .create_window(WindowConfig {
            title: "Main".to_string(),
            x: 0,
            y: 0,
            width: 1280,
            height: 720,
            visible: true,
            ..WindowConfig::default()
        })
        .expect("create main window");
    let win_overlay = backend
        .create_window(WindowConfig {
            title: "Overlay".to_string(),
            x: 160,
            y: 90,
            width: 640,
            height: 480,
            visible: true,
            transparent: true,
            ..WindowConfig::default()
        })
        .expect("create overlay window");

    let _ = backend.with_surface_mut(win_main, &mut |pixels, _, _| {
        pixels.fill(0xFF_20_40_80);
    });
    let _ = backend.with_surface_mut(win_overlay, &mut |pixels, _, _| {
        pixels.fill(0x80_C0_40_20);
    });
    let _ = backend.take_dirty_frames();

    let mut group = criterion.benchmark_group("ristretto_gui");
    group.bench_function("full_frame_720p_fill_and_rgba_swizzle", |b| {
        b.iter(|| {
            let _ = backend.with_surface_mut(win_main, &mut |pixels, _, _| {
                pixels.fill(black_box(0xFF_33_66_99));
            });
            let frames = backend.take_dirty_frames();
            black_box(frames.iter().map(|f| f.rgba.len()).sum::<usize>())
        });
    });

    group.bench_function("dirty_subrect_128x128_rgba_swizzle", |b| {
        let dirty = Rect::new(64, 64, 128, 128);
        b.iter(|| {
            let _ = backend.with_surface_mut_dirty(win_main, Some(dirty), &mut |pixels, w, _| {
                let stride = w as usize;
                for y in 64..192usize {
                    for x in 64..192usize {
                        if let Some(slot) = pixels.get_mut(y * stride + x) {
                            *slot = black_box(0xFF_AA_BB_CC);
                        }
                    }
                }
            });
            let frames = backend.take_dirty_frames();
            black_box(frames.iter().map(|f| f.rgba.len()).sum::<usize>())
        });
    });

    group.bench_function("multi_window_capture_screen_640x480", |b| {
        let region = Rect::new(160, 90, 640, 480);
        b.iter(|| {
            let captured = backend.capture_screen(black_box(region)).expect("capture");
            black_box(captured.len())
        });
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_millis(300))
        .measurement_time(Duration::from_secs(2));
    targets = bench_gui
}
criterion_main!(benches);
