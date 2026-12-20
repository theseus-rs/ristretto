use crate::sun::awt::windows::wobjectpeer::{Win32AwtState, Win32PrinterState};
use ristretto_classfile::JAVA_11;
use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{JavaObject, Parameters, Result, Thread};
use std::sync::Arc;

const DEFAULT_DPI: i32 = 600;
const LETTER_WIDTH_PTS: f64 = 612.0;
const LETTER_HEIGHT_PTS: f64 = 792.0;
const DEFAULT_MARGIN_PTS: f64 = 72.0;
const DEFAULT_IMAGEABLE_WIDTH_PTS: f64 = LETTER_WIDTH_PTS - DEFAULT_MARGIN_PTS - DEFAULT_MARGIN_PTS;
const DEFAULT_IMAGEABLE_HEIGHT_PTS: f64 =
    LETTER_HEIGHT_PTS - DEFAULT_MARGIN_PTS - DEFAULT_MARGIN_PTS;
const MIN_MARGIN_PTS: f64 = 18.0;
const DMPAPER_LETTER: i32 = 1;
const GM_ADVANCED: i32 = 2;

/// Reads or allocates the printer DC handle from `this.handleRecord.mPrintDC` and
/// ensures a `Win32PrinterState` entry exists in `Win32AwtState.printers`.
fn ensure_printer_dc(win_state: &Win32AwtState, this: &Value) -> i64 {
    let existing_dc = if !this.is_null()
        && let Ok(obj) = this.as_object_ref()
        && let Ok(hr_val) = obj.value("handleRecord")
        && !hr_val.is_null()
        && let Ok(hr) = hr_val.as_object_ref()
        && let Ok(dc) = hr.value("mPrintDC").and_then(|v| v.as_i64())
    {
        dc
    } else {
        0
    };

    if existing_dc != 0 {
        win_state
            .printers
            .write()
            .entry(existing_dc)
            .or_insert_with(|| Win32PrinterState {
                dc_handle: existing_dc,
                ..Win32PrinterState::default()
            });
        return existing_dc;
    }

    // If we have a real WPrinterJob instance with a handleRecord, allocate non-zero handles.
    if !this.is_null()
        && let Ok(obj) = this.as_object_ref()
        && let Ok(hr_val) = obj.value("handleRecord")
        && !hr_val.is_null()
        && let Ok(mut hr) = hr_val.as_object_mut()
    {
        let dc = win_state.next_handle();
        let devmode = win_state.next_handle();
        let devnames = win_state.next_handle();
        let _ = hr.set_value("mPrintDC", Value::Long(dc));
        let _ = hr.set_value("mPrintHDevMode", Value::Long(devmode));
        let _ = hr.set_value("mPrintHDevNames", Value::Long(devnames));
        win_state.printers.write().insert(
            dc,
            Win32PrinterState {
                dc_handle: dc,
                devmode_handle: devmode,
                devnames_handle: devnames,
                ..Win32PrinterState::default()
            },
        );
        return dc;
    }

    // Fallback default virtual printer slot (e.g. when called without a receiver in tests).
    win_state.printers.write().entry(0).or_default();
    0
}

fn populate_printer_metrics(this: &Value, state: &Win32PrinterState) {
    if this.is_null() {
        return;
    }
    if let Ok(mut obj) = this.as_object_mut() {
        let x_res = state.x_res.max(72);
        let y_res = state.y_res.max(72);
        #[expect(clippy::cast_possible_truncation)]
        let page_w = ((state.page_width_pts / 72.0) * f64::from(x_res)).round() as i32;
        #[expect(clippy::cast_possible_truncation)]
        let page_h = ((state.page_height_pts / 72.0) * f64::from(y_res)).round() as i32;
        let phys_x = x_res / 4; // 0.25 in hardware margin
        let phys_y = y_res / 4;
        let print_w = (page_w - 2 * phys_x).max(1);
        let print_h = (page_h - 2 * phys_y).max(1);
        let _ = obj.set_value("mPrintPaperSize", Value::Int(DMPAPER_LETTER));
        let _ = obj.set_value("mPrintXRes", Value::Int(x_res));
        let _ = obj.set_value("mPrintYRes", Value::Int(y_res));
        let _ = obj.set_value("mPrintPhysX", Value::Int(phys_x));
        let _ = obj.set_value("mPrintPhysY", Value::Int(phys_y));
        let _ = obj.set_value("mPrintWidth", Value::Int(print_w));
        let _ = obj.set_value("mPrintHeight", Value::Int(print_h));
        let _ = obj.set_value("mPageWidth", Value::Int(page_w));
        let _ = obj.set_value("mPageHeight", Value::Int(page_h));
        let _ = obj.set_value("noDefaultPrinter", Value::from(false));
    }
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob._startDoc(Ljava/lang/String;Ljava/lang/String;)Z",
    Any
)]
pub fn start_doc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let job_name_val = parameters.pop_reference()?;
    let dest_val = parameters.pop_reference()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let dest = dest_val
        .map(|gc| Value::Object(Some(gc)))
        .and_then(|v| v.as_string().ok())
        .filter(|s| !s.is_empty());
    let job_name = job_name_val
        .map(|gc| Value::Object(Some(gc)))
        .and_then(|v| v.as_string().ok())
        .unwrap_or_default();
    let mut printers = win_state.printers.write();
    let entry = printers.entry(dc).or_default();
    entry.in_doc = true;
    entry.in_page = false;
    entry.doc_name = job_name;
    entry.output_file = dest;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.abortDoc()V", Any)]
pub fn abort_doc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let mut printers = win_state.printers.write();
    let entry = printers.entry(dc).or_default();
    entry.in_doc = false;
    entry.in_page = false;
    entry.in_path = false;
    entry.path_points.clear();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.beginPath(J)V", Any)]
pub fn begin_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.in_path = true;
    entry.path_points.clear();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.closeFigure(J)V", Any)]
pub fn close_figure<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    if let Some(entry) = printers.get_mut(&print_dc)
        && let Some(&first) = entry.path_points.first()
    {
        entry.path_points.push(first);
        entry.pen_x = first.0;
        entry.pen_y = first.1;
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.deleteDC(JJJ)V", Any)]
pub fn delete_dc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _devnames = parameters.pop_long()?;
    let _devmode = parameters.pop_long()?;
    let dc = parameters.pop_long()?;
    if dc != 0 {
        let vm = thread.vm()?;
        let win_state = Win32AwtState::for_vm(vm.as_ref())?;
        win_state.printers.write().remove(&dc);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.deviceEndPage(Ljava/awt/print/PageFormat;Ljava/awt/print/Printable;I)V",
    Any
)]
pub fn device_end_page<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _page_index = parameters.pop_int()?;
    let _painter = parameters.pop_reference()?;
    let _format = parameters.pop_reference()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let mut printers = win_state.printers.write();
    let entry = printers.entry(dc).or_default();
    entry.in_page = false;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.deviceStartPage(Ljava/awt/print/PageFormat;Ljava/awt/print/Printable;IZ)V",
    Any
)]
pub fn device_start_page<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _page_changed = parameters.pop_bool()?;
    let page_index = parameters.pop_int()?;
    let _painter = parameters.pop_reference()?;
    let format = parameters.pop_reference()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let (page_w, page_h) = format
        .map(|gc| Value::Object(Some(gc)))
        .and_then(|f| {
            let obj = f.as_object_ref().ok()?;
            let paper = obj.value("mPaper").ok()?;
            let p_obj = paper.as_object_ref().ok()?;
            let w = p_obj.value("mWidth").ok()?.as_f64().ok()?;
            let h = p_obj.value("mHeight").ok()?.as_f64().ok()?;
            Some((w, h))
        })
        .unwrap_or((LETTER_WIDTH_PTS, LETTER_HEIGHT_PTS));
    let snapshot = {
        let mut printers = win_state.printers.write();
        let entry = printers.entry(dc).or_default();
        entry.in_page = true;
        entry.page_index = page_index;
        if page_w > 0.0 && page_h > 0.0 {
            entry.page_width_pts = page_w;
            entry.page_height_pts = page_h;
        }
        entry.clone()
    };
    populate_printer_metrics(&this, &snapshot);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.drawDIBImage(J[BFFFFFFFFI[B)V", Any)]
pub fn draw_dibimage<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _bmi_colors_array = parameters.pop_reference()?;
    let _bit_count = parameters.pop_int()?;
    let _src_height = parameters.pop_float()?;
    let _src_width = parameters.pop_float()?;
    let _src_y = parameters.pop_float()?;
    let _src_x = parameters.pop_float()?;
    let _dest_height = parameters.pop_float()?;
    let _dest_width = parameters.pop_float()?;
    let dest_y = parameters.pop_float()?;
    let dest_x = parameters.pop_float()?;
    let _image = parameters.pop_reference()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_x = dest_x;
    entry.pen_y = dest_y;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.endDoc()V", Any)]
pub fn end_doc<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let mut printers = win_state.printers.write();
    let entry = printers.entry(dc).or_default();
    entry.in_doc = false;
    entry.in_page = false;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.endPath(J)V", Any)]
pub fn end_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.in_path = false;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.fillPath(J)V", Any)]
pub fn fill_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.in_path = false;
    entry.path_points.clear();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.fillRect(JFFFFIII)V", Any)]
pub fn fill_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let blue = parameters.pop_int()?;
    let green = parameters.pop_int()?;
    let red = parameters.pop_int()?;
    let _height = parameters.pop_float()?;
    let _width = parameters.pop_float()?;
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.brush_rgb = (red, green, blue);
    entry.pen_x = x;
    entry.pen_y = y;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.frameRect(JFFFF)V", Any)]
pub fn frame_rect<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height = parameters.pop_float()?;
    let _width = parameters.pop_float()?;
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_x = x;
    entry.pen_y = y;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.getDefaultPage(Ljava/awt/print/PageFormat;)V",
    Any
)]
pub fn get_default_page<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let page = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    if let Some(page_gc) = page {
        let page_val = Value::Object(Some(page_gc));
        if let Ok(mut page_obj) = page_val.as_object_mut() {
            // PageFormat.PORTRAIT = 1
            let _ = page_obj.set_value("mOrientation", Value::Int(1));
            if let Ok(paper_val) = page_obj.value("mPaper")
                && !paper_val.is_null()
                && let Ok(mut paper_obj) = paper_val.as_object_mut()
            {
                let _ = paper_obj.set_value("mWidth", Value::Double(LETTER_WIDTH_PTS));
                let _ = paper_obj.set_value("mHeight", Value::Double(LETTER_HEIGHT_PTS));
                if let Ok(rect_val) = paper_obj.value("mImageableArea")
                    && !rect_val.is_null()
                    && let Ok(mut rect_obj) = rect_val.as_object_mut()
                {
                    let _ = rect_obj.set_value("x", Value::Double(DEFAULT_MARGIN_PTS));
                    let _ = rect_obj.set_value("y", Value::Double(DEFAULT_MARGIN_PTS));
                    let _ = rect_obj.set_value("width", Value::Double(DEFAULT_IMAGEABLE_WIDTH_PTS));
                    let _ =
                        rect_obj.set_value("height", Value::Double(DEFAULT_IMAGEABLE_HEIGHT_PTS));
                }
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.getGDIAdvance(JLjava/lang/String;)I", Any)]
pub fn get_gdiadvance<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let text_ref = parameters.pop_reference()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let text = text_ref
        .map(|gc| Value::Object(Some(gc)))
        .and_then(|v| v.as_string().ok())
        .unwrap_or_default();
    if text.is_empty() {
        return Ok(Some(Value::Int(0)));
    }
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let font_size = win_state
        .printers
        .read()
        .get(&print_dc)
        .map_or(12.0, |p| p.font_size.max(1.0));
    #[expect(clippy::cast_precision_loss)]
    let char_count = text.chars().count() as f32;
    #[expect(clippy::cast_possible_truncation)]
    let advance = (char_count * font_size * 0.6).round() as i32;
    Ok(Some(Value::Int(advance.max(1))))
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.getNativePrintService()Ljava/lang/String;",
    Any
)]
pub async fn get_native_print_service<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let name = win_state
        .printers
        .read()
        .get(&dc)
        .map_or_else(String::new, |p| p.service_name.clone());
    if name.is_empty() {
        Ok(Some(Value::Object(None)))
    } else {
        let jstr = name.to_object(&thread).await?;
        Ok(Some(jstr))
    }
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.getPenX(J)I", Any)]
pub fn get_pen_x<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let x = win_state
        .printers
        .read()
        .get(&print_dc)
        .map_or(0.0, |p| p.pen_x);
    #[expect(clippy::cast_possible_truncation)]
    Ok(Some(Value::Int(x.round() as i32)))
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.getPenY(J)I", Any)]
pub fn get_pen_y<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let y = win_state
        .printers
        .read()
        .get(&print_dc)
        .map_or(0.0, |p| p.pen_y);
    #[expect(clippy::cast_possible_truncation)]
    Ok(Some(Value::Int(y.round() as i32)))
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.getWorldTransform(J[D)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn get_world_transform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let transform_ref = parameters.pop_reference()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let matrix = win_state
        .printers
        .read()
        .get(&print_dc)
        .map_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0], |p| p.world_transform);
    if let Some(arr_gc) = transform_ref {
        let arr_val = Value::Object(Some(arr_gc));
        if let Ok(mut slice) = arr_val.as_double_vec_mut() {
            for (dst, &src) in slice.iter_mut().zip(matrix.iter()) {
                *dst = src;
            }
        }
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.initIDs()V", Any)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.initPrinter()V", Any)]
pub fn init_printer<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let snapshot = {
        let mut printers = win_state.printers.write();
        let entry = printers.entry(dc).or_default();
        if entry.x_res <= 0 {
            entry.x_res = DEFAULT_DPI;
        }
        if entry.y_res <= 0 {
            entry.y_res = DEFAULT_DPI;
        }
        entry.clone()
    };
    populate_printer_metrics(&this, &snapshot);
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.jobSetup(Ljava/awt/print/Pageable;Z)Z",
    Any
)]
pub fn job_setup<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _allow_print_to_file = parameters.pop_bool()?;
    let _doc = parameters.pop_reference()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let snapshot = win_state
        .printers
        .read()
        .get(&dc)
        .cloned()
        .unwrap_or_default();
    populate_printer_metrics(&this, &snapshot);
    // Native OS PrintDlg cannot be presented here; return false (user canceled) cleanly.
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.lineTo(JFF)V", Any)]
pub fn line_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_x = x;
    entry.pen_y = y;
    if entry.in_path {
        entry.path_points.push((x, y));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.moveTo(JFF)V", Any)]
pub fn move_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_x = x;
    entry.pen_y = y;
    if entry.in_path {
        entry.path_points.push((x, y));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.polyBezierTo(JFFFFFF)V", Any)]
pub fn poly_bezier_to<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let end_y = parameters.pop_float()?;
    let end_x = parameters.pop_float()?;
    let _control2y = parameters.pop_float()?;
    let _control2x = parameters.pop_float()?;
    let _control1y = parameters.pop_float()?;
    let _control1x = parameters.pop_float()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_x = end_x;
    entry.pen_y = end_y;
    if entry.in_path {
        entry.path_points.push((end_x, end_y));
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.printBand([BIIII)V", Any)]
pub fn print_band<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _image_array = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.scale(JDD)V", GreaterThanOrEqual(JAVA_11))]
pub fn scale<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let scale_y = parameters.pop_double()?;
    let scale_x = parameters.pop_double()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.world_transform[0] *= scale_x;
    entry.world_transform[1] *= scale_x;
    entry.world_transform[2] *= scale_y;
    entry.world_transform[3] *= scale_y;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.selectClipPath(J)V", Any)]
pub fn select_clip_path<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.in_path = false;
    entry.path_points.clear();
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.selectPen(JFIII)V", Any)]
pub fn select_pen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let blue = parameters.pop_int()?;
    let green = parameters.pop_int()?;
    let red = parameters.pop_int()?;
    let width = parameters.pop_float()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_width = width;
    entry.pen_rgb = (red, green, blue);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.selectSolidBrush(JIII)V", Any)]
pub fn select_solid_brush<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let blue = parameters.pop_int()?;
    let green = parameters.pop_int()?;
    let red = parameters.pop_int()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.brush_rgb = (red, green, blue);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.selectStylePen(JJJFIII)Z", Any)]
pub fn select_style_pen<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let blue = parameters.pop_int()?;
    let green = parameters.pop_int()?;
    let red = parameters.pop_int()?;
    let width = parameters.pop_float()?;
    let join = parameters.pop_long()?;
    let cap = parameters.pop_long()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_cap = cap;
    entry.pen_join = join;
    entry.pen_width = width;
    entry.pen_rgb = (red, green, blue);
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.setAdvancedGraphicsMode(J)I",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_advanced_graphics_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    let prev = entry.graphics_mode;
    entry.graphics_mode = GM_ADVANCED;
    Ok(Some(Value::Int(prev)))
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.setFont(JLjava/lang/String;FZZIF)Z", Any)]
pub fn set_font<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let aw_scale = parameters.pop_float()?;
    let rotation = parameters.pop_int()?;
    let is_italic = parameters.pop_bool()?;
    let is_bold = parameters.pop_bool()?;
    let font_size = parameters.pop_float()?;
    let font_name_ref = parameters.pop_reference()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let font_name = font_name_ref
        .map(|gc| Value::Object(Some(gc)))
        .and_then(|v| v.as_string().ok())
        .unwrap_or_else(|| "Arial".to_string());
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.font_name = font_name;
    entry.font_size = font_size;
    entry.font_bold = is_bold;
    entry.font_italic = is_italic;
    entry.font_rotation = rotation;
    entry.font_aw_scale = aw_scale;
    Ok(Some(Value::from(true)))
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.setGraphicsMode(JI)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_graphics_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let mode = parameters.pop_int()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.graphics_mode = mode;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.setNativeCopies(I)V", Any)]
pub fn set_native_copies<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let copies = parameters.pop_int()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let mut printers = win_state.printers.write();
    let entry = printers.entry(dc).or_default();
    entry.copies = copies.max(1);
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.setNativePrintService(Ljava/lang/String;)V",
    Any
)]
pub fn set_native_print_service<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let printer_ref = parameters.pop_reference()?;
    let this = parameters.pop().ok().unwrap_or_else(Value::null);
    let printer_name = printer_ref
        .map(|gc| Value::Object(Some(gc)))
        .and_then(|v| v.as_string().ok())
        .unwrap_or_default();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let dc = ensure_printer_dc(&win_state, &this);
    let snapshot = {
        let mut printers = win_state.printers.write();
        let entry = printers.entry(dc).or_default();
        entry.service_name = printer_name;
        entry.clone()
    };
    populate_printer_metrics(&this, &snapshot);
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.setPolyFillMode(JI)V", Any)]
pub fn set_poly_fill_mode<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fill_rule = parameters.pop_int()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.poly_fill_mode = fill_rule;
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.setTextColor(JIII)V", Any)]
pub fn set_text_color<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let blue = parameters.pop_int()?;
    let green = parameters.pop_int()?;
    let red = parameters.pop_int()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.text_rgb = (red, green, blue);
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.setWorldTransform(J[D)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn set_world_transform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let transform_ref = parameters.pop_reference()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if let Some(arr_gc) = transform_ref {
        let arr_val = Value::Object(Some(arr_gc));
        if let Ok(slice) = arr_val.as_double_vec_ref() {
            let vm = thread.vm()?;
            let win_state = Win32AwtState::for_vm(vm.as_ref())?;
            let mut printers = win_state.printers.write();
            let entry = printers.entry(print_dc).or_default();
            for (dst, &src) in entry.world_transform.iter_mut().zip(slice.iter()) {
                *dst = src;
            }
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.showDocProperties(JLjavax/print/attribute/PrintRequestAttributeSet;ISSSSSSSSS)Z",
    Any
)]
pub fn show_doc_properties<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _yres = parameters.pop_int()?;
    let _xres_quality = parameters.pop_int()?;
    let _bin = parameters.pop_int()?;
    let _paper = parameters.pop_int()?;
    let _orient = parameters.pop_int()?;
    let _duplex = parameters.pop_int()?;
    let _color = parameters.pop_int()?;
    let _collate = parameters.pop_int()?;
    let _copies = parameters.pop_int()?;
    let _dm_fields = parameters.pop_int()?;
    let _attr_set = parameters.pop_reference()?;
    let _h_wnd_parent = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    crate::sandbox::check_print(vm.as_ref())?;
    Ok(Some(Value::from(false)))
}

#[intrinsic_method("sun/awt/windows/WPrinterJob.textOut(JLjava/lang/String;IZFF[F)V", Any)]
pub fn text_out<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _positions = parameters.pop_reference()?;
    let y = parameters.pop_float()?;
    let x = parameters.pop_float()?;
    let _glyph_codes = parameters.pop_bool()?;
    let _str_len = parameters.pop_int()?;
    let _text = parameters.pop_reference()?;
    let print_dc = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let win_state = Win32AwtState::for_vm(vm.as_ref())?;
    let mut printers = win_state.printers.write();
    let entry = printers.entry(print_dc).or_default();
    entry.pen_x = x;
    entry.pen_y = y;
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/windows/WPrinterJob.validatePaper(Ljava/awt/print/Paper;Ljava/awt/print/Paper;)V",
    Any
)]
pub fn validate_paper<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let new_paper_ref = parameters.pop_reference()?;
    let orig_paper_ref = parameters.pop_reference()?;
    let _this = parameters.pop().ok();
    let (Some(orig_gc), Some(new_gc)) = (orig_paper_ref, new_paper_ref) else {
        return Ok(None);
    };
    let orig_val = Value::Object(Some(orig_gc));
    let new_val = Value::Object(Some(new_gc));
    let (mut width, mut height, mut ix, mut iy, mut iw, mut ih) = (
        LETTER_WIDTH_PTS,
        LETTER_HEIGHT_PTS,
        DEFAULT_MARGIN_PTS,
        DEFAULT_MARGIN_PTS,
        DEFAULT_IMAGEABLE_WIDTH_PTS,
        DEFAULT_IMAGEABLE_HEIGHT_PTS,
    );
    if let Ok(orig) = orig_val.as_object_ref() {
        if let Ok(w) = orig.value("mWidth").and_then(|v| v.as_f64())
            && w > 0.0
        {
            width = w;
        }
        if let Ok(h) = orig.value("mHeight").and_then(|v| v.as_f64())
            && h > 0.0
        {
            height = h;
        }
        if let Ok(rect_val) = orig.value("mImageableArea")
            && !rect_val.is_null()
            && let Ok(rect) = rect_val.as_object_ref()
        {
            ix = rect
                .value("x")
                .and_then(|v| v.as_f64())
                .unwrap_or(MIN_MARGIN_PTS);
            iy = rect
                .value("y")
                .and_then(|v| v.as_f64())
                .unwrap_or(MIN_MARGIN_PTS);
            iw = rect
                .value("width")
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|_| (width - MIN_MARGIN_PTS - MIN_MARGIN_PTS).max(1.0));
            ih = rect
                .value("height")
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|_| (height - MIN_MARGIN_PTS - MIN_MARGIN_PTS).max(1.0));
        }
    }
    let min_x = MIN_MARGIN_PTS.min(width * 0.25);
    let min_y = MIN_MARGIN_PTS.min(height * 0.25);
    let clamped_x = ix.clamp(min_x, (width - min_x).max(min_x));
    let clamped_y = iy.clamp(min_y, (height - min_y).max(min_y));
    let max_w = (width - clamped_x - min_x).max(1.0);
    let max_h = (height - clamped_y - min_y).max(1.0);
    let clamped_w = iw.clamp(1.0, max_w);
    let clamped_h = ih.clamp(1.0, max_h);

    if let Ok(mut target) = new_val.as_object_mut() {
        let _ = target.set_value("mWidth", Value::Double(width));
        let _ = target.set_value("mHeight", Value::Double(height));
        if let Ok(rect_val) = target.value("mImageableArea")
            && !rect_val.is_null()
            && let Ok(mut rect) = rect_val.as_object_mut()
        {
            let _ = rect.set_value("x", Value::Double(clamped_x));
            let _ = rect.set_value("y", Value::Double(clamped_y));
            let _ = rect.set_value("width", Value::Double(clamped_w));
            let _ = rect.set_value("height", Value::Double(clamped_h));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_start_doc() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = start_doc(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .expect("start_doc");
        assert_eq!(result, Some(Value::from(true)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_abort_doc() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = abort_doc(thread, Parameters::default()).expect("abort_doc");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_begin_path() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = begin_path(thread, Parameters::new(vec![Value::Long(1)])).expect("begin_path");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_close_figure() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            close_figure(thread, Parameters::new(vec![Value::Long(1)])).expect("close_figure");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_delete_dc() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = delete_dc(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Long(2), Value::Long(3)]),
        )
        .expect("delete_dc");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_device_end_page() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = device_end_page(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
            ]),
        )
        .expect("device_end_page");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_device_start_page() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = device_start_page(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Int(0),
                Value::from(false),
            ]),
        )
        .expect("device_start_page");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_draw_dibimage() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = draw_dibimage(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Object(None),
                Value::Float(10.0),
                Value::Float(20.0),
                Value::Float(100.0),
                Value::Float(100.0),
                Value::Float(0.0),
                Value::Float(0.0),
                Value::Float(100.0),
                Value::Float(100.0),
                Value::Int(24),
                Value::Object(None),
            ]),
        )
        .expect("draw_dibimage");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_end_doc() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = end_doc(thread, Parameters::default()).expect("end_doc");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_end_path() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = end_path(thread, Parameters::new(vec![Value::Long(1)])).expect("end_path");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_fill_path() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fill_path(thread, Parameters::new(vec![Value::Long(1)])).expect("fill_path");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_fill_rect() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = fill_rect(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Float(5.0),
                Value::Float(10.0),
                Value::Float(50.0),
                Value::Float(25.0),
                Value::Int(255),
                Value::Int(0),
                Value::Int(128),
            ]),
        )
        .expect("fill_rect");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_frame_rect() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = frame_rect(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Float(0.0),
                Value::Float(0.0),
                Value::Float(10.0),
                Value::Float(10.0),
            ]),
        )
        .expect("frame_rect");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_default_page() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            get_default_page(thread, Parameters::new(vec![Value::Object(None)])).expect("page");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_gdiadvance() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_gdiadvance(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Object(None)]),
        )
        .expect("get_gdiadvance");
        assert_eq!(result, Some(Value::Int(0)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_native_print_service() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_native_print_service(thread, Parameters::default())
            .await
            .expect("get_native_print_service");
        assert!(result.is_some());
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_pen_x_and_y() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let _ = move_to(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(42),
                Value::Float(12.0),
                Value::Float(34.0),
            ]),
        )
        .expect("move_to");
        let x = get_pen_x(thread.clone(), Parameters::new(vec![Value::Long(42)])).expect("pen_x");
        let y = get_pen_y(thread, Parameters::new(vec![Value::Long(42)])).expect("pen_y");
        assert_eq!(x, Some(Value::Int(12)));
        assert_eq!(y, Some(Value::Int(34)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_get_world_transform() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_world_transform(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Object(None)]),
        )
        .expect("get_world_transform");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_init_ids() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default()).expect("init_ids");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_init_printer() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = init_printer(thread, Parameters::default()).expect("init_printer");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_job_setup() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = job_setup(
            thread,
            Parameters::new(vec![Value::Object(None), Value::from(false)]),
        )
        .expect("job_setup");
        assert_eq!(result, Some(Value::from(false)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_line_to() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = line_to(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Float(5.0), Value::Float(6.0)]),
        )
        .expect("line_to");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_poly_bezier_to() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = poly_bezier_to(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Float(1.0),
                Value::Float(2.0),
                Value::Float(3.0),
                Value::Float(4.0),
                Value::Float(5.0),
                Value::Float(6.0),
            ]),
        )
        .expect("poly_bezier_to");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_print_band() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = print_band(
            thread,
            Parameters::new(vec![
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(100),
                Value::Int(100),
            ]),
        )
        .expect("print_band");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_scale() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = scale(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Double(2.0), Value::Double(2.0)]),
        )
        .expect("scale");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_select_clip_path() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            select_clip_path(thread, Parameters::new(vec![Value::Long(1)])).expect("clip_path");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_select_pen() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = select_pen(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Float(2.0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .expect("select_pen");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_select_solid_brush() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = select_solid_brush(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Int(10),
                Value::Int(20),
                Value::Int(30),
            ]),
        )
        .expect("select_solid_brush");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_select_style_pen() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = select_style_pen(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Long(0),
                Value::Long(0),
                Value::Float(1.0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .expect("select_style_pen");
        assert_eq!(result, Some(Value::from(true)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_advanced_graphics_mode() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_advanced_graphics_mode(thread, Parameters::new(vec![Value::Long(1)]))
            .expect("set_advanced_graphics_mode");
        assert_eq!(result, Some(Value::Int(1)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_font() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_font(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Object(None),
                Value::Float(12.0),
                Value::from(false),
                Value::from(false),
                Value::Int(0),
                Value::Float(1.0),
            ]),
        )
        .expect("set_font");
        assert_eq!(result, Some(Value::from(true)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_graphics_mode() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            set_graphics_mode(thread, Parameters::new(vec![Value::Long(1), Value::Int(2)]))
                .expect("set_graphics_mode");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_native_copies() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            set_native_copies(thread, Parameters::new(vec![Value::Int(2)])).expect("copies");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_native_print_service() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_native_print_service(thread, Parameters::new(vec![Value::Object(None)]))
            .expect("set_native_print_service");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_poly_fill_mode() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result =
            set_poly_fill_mode(thread, Parameters::new(vec![Value::Long(1), Value::Int(2)]))
                .expect("set_poly_fill_mode");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_text_color() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_text_color(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .expect("set_text_color");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_set_world_transform() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_world_transform(
            thread,
            Parameters::new(vec![Value::Long(1), Value::Object(None)]),
        )
        .expect("set_world_transform");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_show_doc_properties() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = show_doc_properties(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
            ]),
        )
        .expect("show_doc_properties");
        assert_eq!(result, Some(Value::from(false)));
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_text_out() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = text_out(
            thread,
            Parameters::new(vec![
                Value::Long(1),
                Value::Object(None),
                Value::Int(0),
                Value::from(false),
                Value::Float(0.0),
                Value::Float(0.0),
                Value::Object(None),
            ]),
        )
        .expect("text_out");
        assert_eq!(result, None);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_validate_paper() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = validate_paper(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Object(None)]),
        )
        .expect("validate_paper");
        assert_eq!(result, None);
    }
}
