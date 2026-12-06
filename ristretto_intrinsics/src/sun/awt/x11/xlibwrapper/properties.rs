use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/X11/XlibWrapper.GetProperty(JJJ)Ljava/lang/String;", Any)]
pub fn get_property<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _atom = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.GetProperty(JJJ)Ljava/lang/String;".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.InternAtom(JLjava/lang/String;I)J", Any)]
pub fn intern_atom<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ife = parameters.pop_int()?;
    let _jstr = parameters.pop_reference()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.InternAtom(JLjava/lang/String;I)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.SetProperty(JJJLjava/lang/String;)V", Any)]
pub fn set_property<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _jstr = parameters.pop_reference()?;
    let _atom = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.SetProperty(JJJLjava/lang/String;)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XAllocSizeHints()J", Any)]
pub fn xalloc_size_hints<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XAllocSizeHints()J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XAllocWMHints()J", Any)]
pub fn xalloc_wmhints<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XAllocWMHints()J".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XChangePropertyImpl(JJJJIIJI)V", Any)]
pub fn xchange_property_impl<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _nelements = parameters.pop_int()?;
    let _data = parameters.pop_long()?;
    let _mode = parameters.pop_int()?;
    let _format = parameters.pop_int()?;
    let _type_ = parameters.pop_long()?;
    let _atom = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XChangePropertyImpl(JJJJIIJI)V".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XChangePropertyS(JJJJIILjava/lang/String;)V",
    Any
)]
pub fn xchange_property_s<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _value = parameters.pop_reference()?;
    let _mode = parameters.pop_int()?;
    let _format = parameters.pop_int()?;
    let _type_ = parameters.pop_long()?;
    let _property = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XChangePropertyS(JJJJIILjava/lang/String;)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XConvertSelection(JJJJJJ)V", Any)]
pub fn xconvert_selection<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _requestor = parameters.pop_long()?;
    let _property = parameters.pop_long()?;
    let _target = parameters.pop_long()?;
    let _selection = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XConvertSelection(JJJJJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XDeleteProperty(JJJ)V", Any)]
pub fn xdelete_property<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _atom = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XDeleteProperty(JJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetAtomName(JJ)Ljava/lang/String;", Any)]
pub fn xget_atom_name<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _atom = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetAtomName(JJ)Ljava/lang/String;".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetIconSizes(JJJJ)I", Any)]
pub fn xget_icon_sizes<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ret_count = parameters.pop_long()?;
    let _ret_sizes = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XGetIconSizes(JJJJ)I".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetSelectionOwner(JJ)J", Any)]
pub fn xget_selection_owner<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _selection = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetSelectionOwner(JJ)J".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWMHints(JJJ)V", Any)]
pub fn xget_wmhints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _wmhints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XGetWMHints(JJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWMNormalHints(JJJJ)I", Any)]
pub fn xget_wmnormal_hints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _supplied_return = parameters.pop_long()?;
    let _hints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetWMNormalHints(JJJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XGetWindowProperty(JJJJJJJJJJJJ)I", Any)]
pub fn xget_window_property<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _data_ptr = parameters.pop_long()?;
    let _bytes_after = parameters.pop_long()?;
    let _nitems_ptr = parameters.pop_long()?;
    let _actualy_format = parameters.pop_long()?;
    let _actualy_type = parameters.pop_long()?;
    let _req_type = parameters.pop_long()?;
    let _delete = parameters.pop_long()?;
    let _long_length = parameters.pop_long()?;
    let _long_offset = parameters.pop_long()?;
    let _atom = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XGetWindowProperty(JJJJJJJJJJJJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XInternAtoms(J[Ljava/lang/String;ZJ)I", Any)]
pub fn xintern_atoms<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _atoms = parameters.pop_long()?;
    let _only_if_exists = parameters.pop_bool()?;
    let _names_arr = parameters.pop_reference()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XInternAtoms(J[Ljava/lang/String;ZJ)I".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetMinMaxHints(JJIIIIJ)V", Any)]
pub fn xset_min_max_hints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _flags = parameters.pop_long()?;
    let _height = parameters.pop_int()?;
    let _width = parameters.pop_int()?;
    let _y = parameters.pop_int()?;
    let _x = parameters.pop_int()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetMinMaxHints(JJIIIIJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetSelectionOwner(JJJJ)V", Any)]
pub fn xset_selection_owner<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _time = parameters.pop_long()?;
    let _owner = parameters.pop_long()?;
    let _selection = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetSelectionOwner(JJJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWMHints(JJJ)V", Any)]
pub fn xset_wmhints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _wmhints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(
        JavaError::UnsatisfiedLinkError("sun/awt/X11/XlibWrapper.XSetWMHints(JJJ)V".to_string())
            .into(),
    )
}

#[intrinsic_method("sun/awt/X11/XlibWrapper.XSetWMNormalHints(JJJ)V", Any)]
pub fn xset_wmnormal_hints<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _hints = parameters.pop_long()?;
    let _window = parameters.pop_long()?;
    let _display = parameters.pop_long()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XSetWMNormalHints(JJJ)V".to_string(),
    )
    .into())
}

#[intrinsic_method(
    "sun/awt/X11/XlibWrapper.XTextPropertyToStringList([BJ)[Ljava/lang/String;",
    Any
)]
pub fn xtext_property_to_string_list<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _encoding_atom = parameters.pop_long()?;
    let _bytes = parameters.pop_reference()?;
    Err(JavaError::UnsatisfiedLinkError(
        "sun/awt/X11/XlibWrapper.XTextPropertyToStringList([BJ)[Ljava/lang/String;".to_string(),
    )
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_get_property() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = get_property(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.GetProperty(JJJ)Ljava/lang/String;",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_intern_atom() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = intern_atom(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Object(None), Value::Int(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.InternAtom(JLjava/lang/String;I)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_set_property() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = set_property(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Object(None),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.SetProperty(JJJLjava/lang/String;)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xalloc_size_hints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xalloc_size_hints(thread, Parameters::default());
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XAllocSizeHints()J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xalloc_wmhints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xalloc_wmhints(thread, Parameters::default());
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XAllocWMHints()J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xchange_property_impl() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xchange_property_impl(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
                Value::Int(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XChangePropertyImpl(JJJJIIJI)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xchange_property_s() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xchange_property_s(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Object(None),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XChangePropertyS(JJJJIILjava/lang/String;)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xconvert_selection() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xconvert_selection(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XConvertSelection(JJJJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xdelete_property() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xdelete_property(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XDeleteProperty(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_atom_name() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_atom_name(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetAtomName(JJ)Ljava/lang/String;",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_icon_sizes() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_icon_sizes(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetIconSizes(JJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_selection_owner() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_selection_owner(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetSelectionOwner(JJ)J",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_wmhints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_wmhints(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetWMHints(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_wmnormal_hints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_wmnormal_hints(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetWMNormalHints(JJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xget_window_property() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xget_window_property(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XGetWindowProperty(JJJJJJJJJJJJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xintern_atoms() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xintern_atoms(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Object(None),
                Value::from(false),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XInternAtoms(J[Ljava/lang/String;ZJ)I",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_min_max_hints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_min_max_hints(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Int(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetMinMaxHints(JJIIIIJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_selection_owner() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_selection_owner(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
                Value::Long(0),
            ]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetSelectionOwner(JJJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_wmhints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_wmhints(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetWMHints(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xset_wmnormal_hints() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xset_wmnormal_hints(
            thread,
            Parameters::new(vec![Value::Long(0), Value::Long(0), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XSetWMNormalHints(JJJ)V",
            result.unwrap_err().to_string()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn test_xtext_property_to_string_list() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let result = xtext_property_to_string_list(
            thread,
            Parameters::new(vec![Value::Object(None), Value::Long(0)]),
        );
        assert_eq!(
            "sun/awt/X11/XlibWrapper.XTextPropertyToStringList([BJ)[Ljava/lang/String;",
            result.unwrap_err().to_string()
        );
    }
}
