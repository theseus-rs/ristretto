use crate::sun::awt::display_state::AwtDisplayState;
use crate::sun::lwawt::macosx::lwctoolkit::MacOsAwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CPrinterJob._safePrintLoop(JJ)V", Any)]
pub fn safe_print_loop<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _arg = parameters.pop_long()?;
    let _target = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPrinterJob.abortDoc()V", Any)]
pub fn abort_doc<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPrinterJob.createNSPrintInfo()J", Any)]
pub fn create_ns_print_info<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    let awt = AwtDisplayState::for_vm(vm.as_ref())?;
    let mac = MacOsAwtState::for_vm(vm.as_ref())?;
    let handle = awt.next_handle();
    mac.print_infos.write().insert(handle, ());
    Ok(Some(Value::Long(handle)))
}

#[intrinsic_method("sun/lwawt/macosx/CPrinterJob.dispose(J)V", Any)]
pub fn dispose<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_info = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(mac) = MacOsAwtState::try_for_vm(vm.as_ref()) {
        mac.print_infos.write().remove(&print_info);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPrinterJob.getDefaultPage(Ljava/awt/print/PageFormat;)V",
    Any
)]
pub fn get_default_page<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _page = parameters.pop()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CPrinterJob.printLoop(ZII)Z", Any)]
pub fn print_loop<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _last_page = parameters.pop_int()?;
    let _first_page = parameters.pop_int()?;
    let _wait_until_done = parameters.pop_bool()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method(
    "sun/lwawt/macosx/CPrinterJob.validatePaper(Ljava/awt/print/Paper;Ljava/awt/print/Paper;)V",
    Any
)]
pub fn validate_paper<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_paper = parameters.pop()?;
    let orig_paper = parameters.pop()?;
    let _this = parameters.pop().ok();
    if !orig_paper.is_null() && !new_paper.is_null() {
        let (w, h) = {
            let orig = orig_paper.as_object_ref()?;
            let w = orig
                .value("mWidth")
                .ok()
                .and_then(|v| v.as_f64().ok())
                .unwrap_or(612.0);
            let h = orig
                .value("mHeight")
                .ok()
                .and_then(|v| v.as_f64().ok())
                .unwrap_or(792.0);
            (w.max(72.0), h.max(72.0))
        };
        let mut dst = new_paper.as_object_mut()?;
        let _ = dst.set_value("mWidth", Value::Double(w));
        let _ = dst.set_value("mHeight", Value::Double(h));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_cprinter_job() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let Some(Value::Long(info)) = create_ns_print_info(thread.clone(), Parameters::default())?
        else {
            panic!("expected print info handle");
        };
        assert_ne!(info, 0);
        assert_eq!(
            safe_print_loop(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Long(0)]),
            )?,
            None
        );
        assert_eq!(abort_doc(thread.clone(), Parameters::default())?, None);
        assert_eq!(
            get_default_page(thread.clone(), Parameters::new(vec![Value::Object(None)]))?,
            None
        );
        assert_eq!(
            validate_paper(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )?,
            None
        );
        assert_eq!(
            print_loop(
                thread.clone(),
                Parameters::new(vec![Value::from(false), Value::Int(0), Value::Int(0)]),
            )?,
            Some(Value::from(false))
        );
        assert_eq!(
            dispose(thread, Parameters::new(vec![Value::Long(info)]))?,
            None
        );
        Ok(())
    }
}
