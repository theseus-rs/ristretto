//! End-to-end headful AWT and Swing integration tests using `VirtualDisplayBackend`.
#![expect(
    clippy::panic_in_result_fn,
    reason = "integration tests use assertions in Result-returning tests"
)]

use super::common;

use ristretto_classloader::{
    JAVA_8_VERSION, JAVA_11_VERSION, JAVA_17_VERSION, JAVA_21_VERSION, JAVA_25_VERSION, Value,
};
use ristretto_types::{DisplayEvent, Modifiers, MouseButton};
use ristretto_vm::{
    ClassPath, ConfigurationBuilder, DisplayBackend, Result, VM, VirtualDisplayBackend,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn compile_gui_fixture() -> Result<PathBuf> {
    static FIXTURE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    let mut guard = FIXTURE_DIR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(dir) = guard.as_ref() {
        return Ok(dir.clone());
    }
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let source = root.join("tests/fixtures/gui");
    // Nextest runs each Java version in a separate process. A shared directory
    // lets javac overwrite Test.class while another VM is loading it.
    let output = root.join(format!("../target/gui-fixtures-{}", std::process::id()));
    let home = common::java::home(JAVA_25_VERSION)?;
    common::java::compile(
        &home,
        &source,
        &output,
        Some("8"),
        false,
        Duration::from_secs(30),
    )?;
    *guard = Some(output.clone());
    Ok(output)
}

fn push_synthetic_click(
    backend: &VirtualDisplayBackend,
    window: ristretto_vm::WindowId,
    cx: i32,
    cy: i32,
) {
    let geom = backend.geometry(window).unwrap_or_default();
    let (sx, sy) = (geom.x + cx, geom.y + cy);
    backend.push_event(DisplayEvent::WindowFocused {
        window,
        focused: true,
    });
    backend.push_event(DisplayEvent::MouseMoved {
        window,
        x: cx,
        y: cy,
        screen_x: sx,
        screen_y: sy,
        modifiers: Modifiers::empty(),
        timestamp_ms: 1000,
    });
    backend.push_event(DisplayEvent::MousePressed {
        window,
        button: MouseButton::Left,
        x: cx,
        y: cy,
        screen_x: sx,
        screen_y: sy,
        click_count: 1,
        modifiers: Modifiers::BUTTON1,
        timestamp_ms: 1010,
    });
    backend.push_event(DisplayEvent::MouseReleased {
        window,
        button: MouseButton::Left,
        x: cx,
        y: cy,
        screen_x: sx,
        screen_y: sy,
        click_count: 1,
        modifiers: Modifiers::empty(),
        timestamp_ms: 1020,
    });
}

async fn wait_for_painted_pixels(
    backend: &VirtualDisplayBackend,
    window: Option<ristretto_vm::WindowId>,
    min_pixels: usize,
) -> usize {
    let mut painted = 0usize;
    for _ in 0..40 {
        painted = match window {
            Some(wid) => backend.window_painted_pixel_count(wid),
            None => backend
                .window_list()
                .iter()
                .map(|&wid| backend.window_painted_pixel_count(wid))
                .sum(),
        };
        if painted > min_pixels {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    painted
}

fn run_headful_gui_suite(java_version: &str) -> Result<()> {
    let output = compile_gui_fixture()?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result: Result<()> = runtime.block_on(async {
        let backend = Arc::new(VirtualDisplayBackend::new(1280, 720));
        let config = ConfigurationBuilder::new()
            .java_version(java_version)
            .class_path(ClassPath::from(std::slice::from_ref(&output)))
            .display_backend(backend.clone())
            .build()?;
        let vm = VM::new(config).await?;

        let dims = vm
            .try_invoke("Test", "checkHeadful()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(dims, 1280 * 10000 + 720);

        let awt_ok = vm
            .try_invoke("Test", "openAwtCanvasAndPaint()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert_eq!(awt_ok, 1);

        let windows = backend.window_list();
        assert!(
            !windows.is_empty(),
            "expected at least one AWT window on Java {java_version}"
        );
        let awt_painted = wait_for_painted_pixels(&backend, None, 500).await;
        assert!(
            awt_painted > 500,
            "expected painted AWT pixels > 500 on Java {java_version}, got {awt_painted}"
        );

        let center_val = vm
            .try_invoke("Test", "openSwingWindow()[I", &[] as &[Value])
            .await?;
        let center: Vec<i32> = center_val.as_int_vec_ref()?.to_vec();
        let [cx, cy] = center.as_slice() else {
            return Err(ristretto_vm::Error::InternalError(format!(
                "expected 2 center coordinates, got {}",
                center.len()
            )));
        };
        let (cx, cy) = (*cx, *cy);

        let swing_wid = backend
            .all_window_snapshots()
            .into_iter()
            .find(|w| w.visible && w.title == "Ristretto Swing Test")
            .or_else(|| {
                backend
                    .all_window_snapshots()
                    .into_iter()
                    .rev()
                    .find(|w| w.visible && w.width >= 100 && w.height >= 100)
            })
            .map(|w| w.id)
            .ok_or_else(|| {
                ristretto_vm::Error::InternalError("expected Swing JFrame window to exist".into())
            })?;
        let swing_painted = wait_for_painted_pixels(&backend, Some(swing_wid), 500).await;
        assert!(
            swing_painted > 500,
            "expected painted Swing pixels > 500 on Java {java_version}, got {swing_painted}"
        );

        // Inject a synthetic click on the JButton and verify ActionListener fires.
        push_synthetic_click(&backend, swing_wid, cx, cy);

        let mut clicks = 0;
        for _ in 0..40 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            clicks = vm
                .try_invoke("Test", "getClickCount()I", &[] as &[Value])
                .await?
                .as_i32()?;
            if clicks > 0 {
                break;
            }
        }
        assert!(
            clicks >= 1,
            "expected Swing JButton click count >= 1 on Java {java_version} at ({cx}, {cy}), got {clicks}"
        );

        vm.invoke("Test", "closeSwingWindow()V", &[] as &[Value])
            .await?;

        let widget_pixels = vm
            .try_invoke("Test", "testSwingWidgetsAndRobot()I", &[] as &[Value])
            .await?
            .as_i32()?;
        assert!(
            widget_pixels > 1000,
            "expected Swing widgets painted pixels > 1000 on Java {java_version}, got {widget_pixels}"
        );

        Ok(())
    });
    runtime.shutdown_background();
    result
}

#[test]
fn headful_gui_java_25() -> Result<()> {
    run_headful_gui_suite(JAVA_25_VERSION)
}

#[test]
fn headful_gui_java_21() -> Result<()> {
    run_headful_gui_suite(JAVA_21_VERSION)
}

#[test]
fn headful_gui_java_17() -> Result<()> {
    run_headful_gui_suite(JAVA_17_VERSION)
}

#[test]
fn headful_gui_java_11() -> Result<()> {
    run_headful_gui_suite(JAVA_11_VERSION)
}

#[test]
fn headful_gui_java_8() -> Result<()> {
    run_headful_gui_suite(JAVA_8_VERSION)
}
