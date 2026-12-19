use crate::sun::awt::display_state::{
    AwtDisplayState, QueuedX11Event, alloc_x11_zeroed, read_x11_int, read_x11_long, write_x11_int,
    write_x11_long, x11_long_size,
};
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::{ClipboardData, JavaObject, Parameters, Result, Thread, VM};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.GetProperty(JJJ)Ljava/lang/String;", Any)]
pub async fn get_property<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let atom = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let val = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.properties.get(&atom))
        .map(|(_, _, bytes)| String::from_utf8_lossy(bytes).into_owned());
    match val {
        Some(s) => Ok(Some(s.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.InternAtom(JLjava/lang/String;I)J", Any)]
pub fn intern_atom<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let only_if_exists = parameters.pop_int()? != 0;
    let name_val = parameters.pop()?;
    let _display = parameters.pop_long()?;
    if name_val.is_null() {
        return Ok(Some(Value::Long(0)));
    }
    let name = name_val.as_string()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    Ok(Some(Value::Long(state.intern_atom(&name, only_if_exists))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetProperty(JJJLjava/lang/String;)V", Any)]
pub fn set_property<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let str_val = parameters.pop()?;
    let atom = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let text = if str_val.is_null() {
        String::new()
    } else {
        str_val.as_string()?
    };
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let atom_name = state.atom_name(atom);
    let wid = state.windows.write().get_mut(&window).and_then(|rec| {
        rec.properties
            .insert(atom, (31, 8, text.as_bytes().to_vec()));
        if matches!(atom_name.as_deref(), Some("WM_NAME" | "_NET_WM_NAME")) {
            rec.title.clone_from(&text);
            rec.backend_window
        } else {
            None
        }
    });
    if let Some(wid) = wid
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.set_title(wid, &text);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XAllocSizeHints()J", Any)]
pub fn xalloc_size_hints<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Long(alloc_x11_zeroed(vm.as_ref(), 80))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XAllocWMHints()J", Any)]
pub fn xalloc_wmhints<T: Thread + 'static>(
    thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    Ok(Some(Value::Long(alloc_x11_zeroed(vm.as_ref(), 56))))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XChangePropertyImpl(JJJJIIJI)V", Any)]
pub fn xchange_property_impl<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let nelements = usize::try_from(parameters.pop_int()?.max(0)).unwrap_or(0);
    let data_ptr = parameters.pop_long()?;
    let _mode = parameters.pop_int()?;
    let format = parameters.pop_int()?;
    let prop_type = parameters.pop_long()?;
    let property = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let elem_bytes = match format {
        16 => 2,
        32 => x11_long_size(vm.as_ref()),
        _ => 1,
    };
    let byte_len = nelements.saturating_mul(elem_bytes);
    let raw = if data_ptr != 0 && byte_len > 0 {
        vm.native_memory().read_bytes(data_ptr, byte_len)
    } else {
        vec![0u8; byte_len]
    };
    let atom_name = state.atom_name(property);
    let wid = state.windows.write().get_mut(&window).and_then(|rec| {
        rec.properties
            .insert(property, (prop_type, format, raw.clone()));
        rec.backend_window
    });
    if let Some(wid) = wid
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        match atom_name.as_deref() {
            Some("WM_NAME" | "_NET_WM_NAME") => {
                let title = String::from_utf8_lossy(&raw)
                    .trim_end_matches('\0')
                    .to_string();
                if let Some(rec) = state.windows.write().get_mut(&window) {
                    rec.title.clone_from(&title);
                }
                let _ = backend.set_title(wid, &title);
            }
            Some("_MOTIF_WM_HINTS") if format == 32 && nelements >= 3 && data_ptr != 0 => {
                let flags = read_x11_long(vm.as_ref(), data_ptr);
                let decorations = read_x11_long(
                    vm.as_ref(),
                    data_ptr + i64::try_from(elem_bytes * 2).unwrap_or(16),
                );
                if (flags & 2) != 0 {
                    let _ = backend.set_decorated(wid, decorations != 0);
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XChangePropertyS(JJJJIILjava/lang/String;)V",
    Any
)]
pub fn xchange_property_s<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let value = parameters.pop()?;
    let _mode = parameters.pop_int()?;
    let format = parameters.pop_int()?;
    let prop_type = parameters.pop_long()?;
    let property = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let text = if value.is_null() {
        String::new()
    } else {
        value.as_string()?
    };
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let atom_name = state.atom_name(property);
    let wid = state.windows.write().get_mut(&window).and_then(|rec| {
        rec.properties
            .insert(property, (prop_type, format, text.as_bytes().to_vec()));
        if matches!(atom_name.as_deref(), Some("WM_NAME" | "_NET_WM_NAME")) {
            rec.title.clone_from(&text);
            rec.backend_window
        } else {
            None
        }
    });
    if let Some(wid) = wid
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let _ = backend.set_title(wid, &text);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XConvertSelection(JJJJJJ)V", Any)]
pub fn xconvert_selection<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let requestor = parameters.pop_long()?;
    let property = parameters.pop_long()?;
    let target = parameters.pop_long()?;
    let selection = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    crate::sandbox::check_clipboard(vm.as_ref())?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let target_name = state.atom_name(target).unwrap_or_default();
    let prop_data = if target_name == "TARGETS" {
        let utf8 = state.intern_atom("UTF8_STRING", false);
        let elem = x11_long_size(vm.as_ref());
        let mut bytes = Vec::with_capacity(elem * 2);
        if elem == 4 {
            #[expect(clippy::cast_possible_truncation)]
            bytes.extend_from_slice(&(utf8 as i32).to_ne_bytes());
            bytes.extend_from_slice(&31i32.to_ne_bytes());
        } else {
            bytes.extend_from_slice(&utf8.to_ne_bytes());
            bytes.extend_from_slice(&31i64.to_ne_bytes());
        }
        Some((4, 32, bytes))
    } else if let Some(backend) = AwtDisplayState::backend(vm.as_ref())
        && let Some(ClipboardData::Text(text)) = backend.clipboard_get()
    {
        Some((target, 8, text.into_bytes()))
    } else {
        None
    };

    let out_prop = if let Some((ty, fmt, bytes)) = prop_data {
        if let Some(rec) = state.windows.write().get_mut(&requestor) {
            rec.properties.insert(property, (ty, fmt, bytes));
        }
        property
    } else {
        0
    };
    state.push_x11_event(QueuedX11Event::SelectionNotify {
        requestor,
        selection,
        target,
        property: out_prop,
    });
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDeleteProperty(JJJ)V", Any)]
pub fn xdelete_property<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let property = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    if let Some(state) = AwtDisplayState::try_for_vm(vm.as_ref())
        && let Some(rec) = state.windows.write().get_mut(&window)
    {
        rec.properties.remove(&property);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetAtomName(JJ)Ljava/lang/String;", Any)]
pub async fn xget_atom_name<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let atom = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    match state.atom_name(atom) {
        Some(name) => Ok(Some(name.to_object(&thread).await?)),
        None => Ok(Some(Value::Object(None))),
    }
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetIconSizes(JJJJ)I", Any)]
pub fn xget_icon_sizes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let count_ptr = parameters.pop_long()?;
    let _sizes_ptr = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    write_x11_int(vm.as_ref(), count_ptr, 0);
    Ok(Some(Value::Int(0)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetSelectionOwner(JJ)J", Any)]
pub fn xget_selection_owner<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let selection = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let owner = state
        .selection_owners
        .read()
        .get(&selection)
        .copied()
        .unwrap_or(0);
    Ok(Some(Value::Long(owner)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWMHints(JJJ)V", Any)]
pub fn xget_wmhints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _hints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWMNormalHints(JJJJ)I", Any)]
pub fn xget_wmnormal_hints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _supplied = parameters.pop_long()?;
    let _hints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWindowProperty(JJJJJJJJJJJJ)I", Any)]
pub fn xget_window_property<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data_ptr_out = parameters.pop_long()?;
    let bytes_after_ptr = parameters.pop_long()?;
    let nitems_ptr = parameters.pop_long()?;
    let actual_format_ptr = parameters.pop_long()?;
    let actual_type_ptr = parameters.pop_long()?;
    let _req_type = parameters.pop_long()?;
    let delete = parameters.pop_long()? != 0;
    let _long_length = parameters.pop_long()?;
    let _long_offset = parameters.pop_long()?;
    let property = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let found = {
        let mut windows = state.windows.write();
        windows.get_mut(&window).and_then(|rec| {
            if delete {
                rec.properties.remove(&property)
            } else {
                rec.properties.get(&property).cloned()
            }
        })
    };
    if let Some((prop_type, format, bytes)) = found {
        let elem_bytes = match format {
            16 => 2,
            32 => x11_long_size(vm.as_ref()),
            _ => 1,
        };
        let nitems = bytes.len() / elem_bytes.max(1);
        let buf = alloc_x11_zeroed(vm.as_ref(), bytes.len() + 1);
        if !bytes.is_empty() {
            vm.native_memory().write_bytes(buf, &bytes);
        }
        write_x11_long(vm.as_ref(), actual_type_ptr, prop_type);
        write_x11_int(vm.as_ref(), actual_format_ptr, format);
        write_x11_long(vm.as_ref(), nitems_ptr, i64::try_from(nitems).unwrap_or(0));
        write_x11_long(vm.as_ref(), bytes_after_ptr, 0);
        write_x11_long(vm.as_ref(), data_ptr_out, buf);
    } else {
        write_x11_long(vm.as_ref(), actual_type_ptr, 0);
        write_x11_int(vm.as_ref(), actual_format_ptr, 0);
        write_x11_long(vm.as_ref(), nitems_ptr, 0);
        write_x11_long(vm.as_ref(), bytes_after_ptr, 0);
        write_x11_long(vm.as_ref(), data_ptr_out, 0);
    }
    Ok(Some(Value::Int(0))) // Success
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XInternAtoms(J[Ljava/lang/String;ZJ)I", Any)]
pub fn xintern_atoms<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let atoms_ptr = parameters.pop_long()?;
    let only_if_exists = parameters.pop_bool()?;
    let names_arr = parameters.pop()?;
    let _display = parameters.pop_long()?;
    if names_arr.is_null() || atoms_ptr == 0 {
        return Ok(Some(Value::Int(0)));
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    let elem = x11_long_size(vm.as_ref());
    let (_cls, names_vec) = names_arr.as_class_vec_ref()?;
    for (idx, val) in names_vec.iter().enumerate() {
        let atom = if val.is_null() {
            0
        } else {
            let s = val.as_string()?;
            state.intern_atom(&s, only_if_exists)
        };
        let off = i64::try_from(idx * elem).unwrap_or(0);
        write_x11_long(vm.as_ref(), atoms_ptr + off, atom);
    }
    Ok(Some(Value::Int(1)))
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetMinMaxHints(JJIIIIJ)V", Any)]
pub fn xset_min_max_hints<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let flags = parameters.pop_long()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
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
        let w = u32::try_from(width.max(1)).unwrap_or(1);
        let h = u32::try_from(height.max(1)).unwrap_or(1);
        let min = ((flags & 16) != 0).then_some((w, h));
        let max = ((flags & 32) != 0).then_some((w, h));
        let _ = backend.set_min_max_size(wid, min, max);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetSelectionOwner(JJJJ)V", Any)]
pub fn xset_selection_owner<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let owner = parameters.pop_long()?;
    let selection = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    state.selection_owners.write().insert(selection, owner);
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWMHints(JJJ)V", Any)]
pub fn xset_wmhints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _hints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWMNormalHints(JJJ)V", Any)]
pub fn xset_wmnormal_hints<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let hints = parameters.pop_long()?;
    let window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    if hints == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let state = AwtDisplayState::for_vm(vm.as_ref())?;
    if let Some(wid) = state
        .windows
        .read()
        .get(&window)
        .and_then(|r| r.backend_window)
        && let Some(backend) = AwtDisplayState::backend(vm.as_ref())
    {
        let flags = read_x11_long(vm.as_ref(), hints);
        let min_w = read_x11_int(vm.as_ref(), hints + 24);
        let min_h = read_x11_int(vm.as_ref(), hints + 28);
        let max_w = read_x11_int(vm.as_ref(), hints + 32);
        let max_h = read_x11_int(vm.as_ref(), hints + 36);
        let min = ((flags & 16) != 0 && min_w > 0 && min_h > 0)
            .then_some((min_w.cast_unsigned(), min_h.cast_unsigned()));
        let max = ((flags & 32) != 0 && max_w > 0 && max_h > 0)
            .then_some((max_w.cast_unsigned(), max_h.cast_unsigned()));
        let _ = backend.set_min_max_size(wid, min, max);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XTextPropertyToStringList([BJ)[Ljava/lang/String;",
    Any
)]
pub async fn xtext_property_to_string_list<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _encoding = parameters.pop_long()?;
    let bytes_val = parameters.pop()?;
    let vm = thread.vm()?;
    let mut strings = Vec::new();
    if !bytes_val.is_null() {
        let raw: Vec<u8> = bytes_val
            .as_byte_vec_ref()?
            .iter()
            .map(|&b| b.cast_unsigned())
            .collect();
        for part in raw.split(|&b| b == 0) {
            if !part.is_empty() {
                let s = String::from_utf8_lossy(part);
                strings.push(s.as_ref().to_object(&thread).await?);
            }
        }
    }
    let str_arr_class = vm.class("[Ljava/lang/String;").await?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::try_from((str_arr_class, strings))?,
    )
    .await?;
    Ok(Some(arr))
}
