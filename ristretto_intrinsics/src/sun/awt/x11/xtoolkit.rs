use crate::sun::awt::display_state::{AwtDisplayState, VIRTUAL_COLORMAP_ID};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaObject;
use ristretto_types::Thread;
use ristretto_types::{DEFAULT_SYSTEM_COLORS, Parameters, Result, VM};
use std::sync::Arc;
use std::time::Duration;

#[intrinsic_method("sun/awt/X11/XToolkit.awt_output_flush()V", Any)]
pub fn awt_output_flush<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.flush(None);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XToolkit.awt_toolkit_init()V", Any)]
pub async fn awt_toolkit_init<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let _ = AwtDisplayState::for_vm(vm.as_ref())?;
    // Ensure SunHints.<clinit> populates SunHints$Value.ValueObjects before AWT peers query
    // SunGraphics2D.getFontRenderContext() (e.g., XMenuItemPeer.calcTextMetrics).
    let _ = thread.class("sun/awt/SunHints").await;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XToolkit.getDefaultXColormap()J", Any)]
pub fn get_default_xcolormap<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(VIRTUAL_COLORMAP_ID)))
}

#[intrinsic_method(
    "sun/awt/X11/XToolkit.getEnv(Ljava/lang/String;)Ljava/lang/String;",
    Any
)]
pub async fn get_env<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let key_val = parameters.pop()?;
    if key_val.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let key = key_val.as_string()?;
    if key == "DISPLAY" {
        let vm = thread.vm()?;
        if AwtDisplayState::is_headful(vm.as_ref()) {
            let val = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_string());
            return Ok(Some(val.to_object(&thread).await?));
        }
    }
    match std::env::var(&key) {
        Ok(val) => Ok(Some(val.to_object(&thread).await?)),
        Err(_) => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/awt/X11/XToolkit.getNumberOfButtonsImpl()I", Any)]
pub fn get_number_of_buttons_impl<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Int(5)))
}

#[intrinsic_method("sun/awt/X11/XToolkit.getTrayIconDisplayTimeout()J", Any)]
pub fn get_tray_icon_display_timeout<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(Some(Value::Long(2000)))
}

#[intrinsic_method("sun/awt/X11/XToolkit.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XToolkit.nativeLoadSystemColors([I)V", Any)]
pub fn native_load_system_colors<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let arr = parameters.pop()?;
    if arr.is_null() {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let colors =
        AwtDisplayState::backend(vm.as_ref()).map_or(DEFAULT_SYSTEM_COLORS, |b| b.system_colors());
    let mut vec = arr.as_int_vec_mut()?;
    for (dst, &src) in vec.iter_mut().zip(colors.iter()) {
        *dst = src.cast_signed();
    }
    Ok(None)
}

/// Releases `SunToolkit.awtLock()` if the current Java thread holds it, returning whether it was held.
pub(crate) async fn awt_unlock_for_wait<T: Thread + 'static>(thread: &Arc<T>) -> bool {
    let held = thread
        .invoke("sun/awt/SunToolkit", "isAWTLockHeldByCurrentThread()Z", &[])
        .await
        .ok()
        .flatten()
        .and_then(|v| v.as_bool().ok())
        .unwrap_or(false);
    if held {
        let _ = thread
            .invoke("sun/awt/SunToolkit", "awtUnlock()V", &[])
            .await;
    }
    held
}

/// Re-acquires `SunToolkit.awtLock()` if it was released by [`awt_unlock_for_wait`].
pub(crate) async fn awt_relock_after_wait<T: Thread + 'static>(thread: &Arc<T>, was_held: bool) {
    if was_held {
        let _ = thread.invoke("sun/awt/SunToolkit", "awtLock()V", &[]).await;
    }
}

/// Event-driven wait for either a synthetic X11 event (`state.x11_event_notify`) or an OS
/// `DisplayBackend` event (`backend.event_notify()`), bounded by `max_wait`.
///
/// Registers both `Notify` futures *before* re-checking the event queues so wakeups occurring
/// concurrently with queue checks are never lost.
pub(crate) async fn wait_for_x11_or_backend_event<V: VM + ?Sized>(
    vm: &V,
    state: &AwtDisplayState,
    max_wait: Duration,
) {
    let x11_wait = state.x11_event_notify.notified();
    tokio::pin!(x11_wait);
    x11_wait.as_mut().enable();

    let backend = AwtDisplayState::backend(vm);
    let backend_notify = backend.as_ref().and_then(|b| b.event_notify());

    if let Some(bn) = backend_notify {
        let backend_wait = bn.notified();
        tokio::pin!(backend_wait);
        backend_wait.as_mut().enable();

        if !state.x11_events.read().is_empty() {
            return;
        }
        if let Some(b) = &backend
            && let Some(ev) = b.poll_event()
        {
            if !matches!(ev, ristretto_types::DisplayEvent::Wakeup) {
                state.sync_record_from_display_event(&ev);
                state.push_x11_event(crate::sun::awt::display_state::QueuedX11Event::Display(ev));
            }
            return;
        }
        tokio::select! {
            () = &mut x11_wait => {}
            () = &mut backend_wait => {}
            () = tokio::time::sleep(max_wait) => {}
        }
    } else {
        if !state.x11_events.read().is_empty() {
            return;
        }
        if let Some(b) = &backend
            && let Some(ev) = b.poll_event()
        {
            if !matches!(ev, ristretto_types::DisplayEvent::Wakeup) {
                state.sync_record_from_display_event(&ev);
                state.push_x11_event(crate::sun::awt::display_state::QueuedX11Event::Display(ev));
            }
            return;
        }
        tokio::select! {
            () = &mut x11_wait => {}
            () = tokio::time::sleep(max_wait) => {}
        }
    }
}

#[intrinsic_method("sun/awt/X11/XToolkit.waitForEvents(J)V", Any)]
pub async fn wait_for_events<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let next_task_time = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if !state.x11_events.read().is_empty() {
        return Ok(None);
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(ev) = backend.poll_event()
    {
        if !matches!(ev, ristretto_types::DisplayEvent::Wakeup) {
            state.sync_record_from_display_event(&ev);
            state.push_x11_event(crate::sun::awt::display_state::QueuedX11Event::Display(ev));
        }
        return Ok(None);
    }
    // OpenJDK's XToolkit.run() holds SunToolkit.awtLock() when calling waitForEvents().
    // Just like HotSpot's XToolkit.c (AWT_NOFLUSH_UNLOCK / AWT_LOCK), we MUST release
    // awtLock before waiting and re-acquire it afterwards so other AWT/Swing threads
    // never deadlock!
    let held = awt_unlock_for_wait(&thread).await;
    let has_event_notify = AwtDisplayState::backend(vm.as_ref())
        .and_then(|b| b.event_notify())
        .is_some();
    let max_wait_ms = if next_task_time > 0 {
        let cap = if has_event_notify { 5_000 } else { 50 };
        u64::try_from(next_task_time).unwrap_or(cap).clamp(1, cap)
    } else if has_event_notify {
        5_000
    } else {
        50
    };
    wait_for_x11_or_backend_event(vm.as_ref(), &state, Duration::from_millis(max_wait_ms)).await;
    awt_relock_after_wait(&thread, held).await;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XToolkit.wakeup_poll()V", Any)]
pub fn wakeup_poll<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref()) {
        state.x11_event_notify.notify_waiters();
    }
    if let Some(backend) = AwtDisplayState::backend(vm.as_ref()) {
        backend.wakeup();
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_xtoolkit_basics() -> Result<()> {
        use crate::sun::awt::display_state::test_support::headful_thread;
        use ristretto_types::{DisplayBackend, DisplayEvent, WindowId};

        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(init_ids(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            awt_toolkit_init(thread.clone(), Parameters::default()).await?,
            None
        );
        assert_eq!(
            get_number_of_buttons_impl(thread.clone(), Parameters::default())?,
            Some(Value::Int(5))
        );
        assert_eq!(
            get_default_xcolormap(thread.clone(), Parameters::default())?,
            Some(Value::Long(VIRTUAL_COLORMAP_ID))
        );

        // awt_output_flush, wakeup_poll, get_env (DISPLAY + PATH + missing), wait_for_events
        let (hvm, hthread, backend) = headful_thread().await?;
        assert_eq!(
            awt_output_flush(hthread.clone(), Parameters::default())?,
            None
        );
        let disp_key = "DISPLAY".to_object(&hthread).await?;
        let disp_val = get_env(hthread.clone(), Parameters::new(vec![disp_key])).await?;
        assert!(disp_val.is_some());
        let path_key = "PATH".to_object(&hthread).await?;
        let _ = get_env(hthread.clone(), Parameters::new(vec![path_key])).await?;
        let miss_key = "RISTRETTO_DEFINITELY_MISSING_ENV_XYZ"
            .to_object(&hthread)
            .await?;
        assert_eq!(
            get_env(hthread.clone(), Parameters::new(vec![miss_key])).await?,
            Some(Value::Object(None))
        );

        // awt_unlock_for_wait & awt_relock_after_wait (when lock is held vs not held)
        let held0 = awt_unlock_for_wait(&hthread).await;
        awt_relock_after_wait(&hthread, held0).await;
        let _ = hthread
            .invoke("sun/awt/SunToolkit", "awtLock()V", &[])
            .await;
        let held1 = awt_unlock_for_wait(&hthread).await;
        awt_relock_after_wait(&hthread, held1).await;
        if held1 {
            let _ = hthread
                .invoke("sun/awt/SunToolkit", "awtUnlock()V", &[])
                .await;
        }

        let state = AwtDisplayState::for_vm(hvm.as_ref())?;
        // Non-empty x11_events fast return (lines 160, 213)
        backend.push_event(DisplayEvent::WindowFocused {
            window: WindowId(1),
            focused: true,
        });
        assert_eq!(
            wait_for_events(hthread.clone(), Parameters::new(vec![Value::Long(5)])).await?,
            None
        );
        // Empty queue + backend event drained inside wait_for_x11_or_backend_event (lines 165-169)
        state.x11_events.write().clear();
        backend.push_event(DisplayEvent::WindowFocused {
            window: WindowId(1),
            focused: false,
        });
        wait_for_x11_or_backend_event(hvm.as_ref(), &state, Duration::from_millis(5)).await;
        // Already non-empty x11_events in wait_for_x11_or_backend_event (line 160)
        wait_for_x11_or_backend_event(hvm.as_ref(), &state, Duration::from_millis(5)).await;
        // Headless wait_for_x11_or_backend_event (no event_notify -> else branch lines 177-191)
        let hstate = AwtDisplayState::for_vm(thread.vm()?.as_ref())?;
        wait_for_x11_or_backend_event(thread.vm()?.as_ref(), &hstate, Duration::from_millis(2))
            .await;
        hstate.push_x11_event(
            crate::sun::awt::display_state::QueuedX11Event::UnmapNotify { window: 1 },
        );
        wait_for_x11_or_backend_event(thread.vm()?.as_ref(), &hstate, Duration::from_millis(2))
            .await;
        hstate.x11_events.write().clear();
        assert_eq!(
            wait_for_events(thread.clone(), Parameters::new(vec![Value::Long(5)])).await?,
            None
        );
        assert_eq!(
            wait_for_events(thread, Parameters::new(vec![Value::Long(0)])).await?,
            None
        );
        // wakeup_poll
        assert_eq!(wakeup_poll(hthread, Parameters::default())?, None);
        Ok(())
    }
}
