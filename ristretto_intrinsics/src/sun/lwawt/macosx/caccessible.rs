use ristretto_classfile::VersionSpecification::{Any, GreaterThanOrEqual};
use ristretto_classfile::{JAVA_11, JAVA_17};
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::{Parameters, Result, Thread};
use std::sync::Arc;

#[intrinsic_method("sun/lwawt/macosx/CAccessible.menuClosed(J)V", Any)]
pub fn menu_closed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CAccessible.menuItemSelected(J)V", Any)]
pub fn menu_item_selected<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CAccessible.menuOpened(J)V", Any)]
pub fn menu_opened<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CAccessible.selectedCellsChanged(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn selected_cells_changed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CAccessible.selectedTextChanged(J)V", Any)]
pub fn selected_text_changed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CAccessible.selectionChanged(J)V", Any)]
pub fn selection_changed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CAccessible.tableContentCacheClear(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn table_content_cache_clear<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CAccessible.titleChanged(J)V",
    GreaterThanOrEqual(JAVA_11)
)]
pub fn title_changed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CAccessible.treeNodeCollapsed(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn tree_node_collapsed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/lwawt/macosx/CAccessible.treeNodeExpanded(J)V",
    GreaterThanOrEqual(JAVA_17)
)]
pub fn tree_node_expanded<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CAccessible.unregisterFromCocoaAXSystem(J)V", Any)]
pub fn unregister_from_cocoa_ax_system<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[intrinsic_method("sun/lwawt/macosx/CAccessible.valueChanged(J)V", Any)]
pub fn value_changed<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _ptr = parameters.pop_long()?;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_caccessible_notifications() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        let p = || Parameters::new(vec![Value::Long(1)]);
        assert_eq!(menu_closed(thread.clone(), p())?, None);
        assert_eq!(menu_item_selected(thread.clone(), p())?, None);
        assert_eq!(menu_opened(thread.clone(), p())?, None);
        assert_eq!(selected_cells_changed(thread.clone(), p())?, None);
        assert_eq!(selected_text_changed(thread.clone(), p())?, None);
        assert_eq!(selection_changed(thread.clone(), p())?, None);
        assert_eq!(table_content_cache_clear(thread.clone(), p())?, None);
        assert_eq!(title_changed(thread.clone(), p())?, None);
        assert_eq!(tree_node_collapsed(thread.clone(), p())?, None);
        assert_eq!(tree_node_expanded(thread.clone(), p())?, None);
        assert_eq!(unregister_from_cocoa_ax_system(thread.clone(), p())?, None);
        assert_eq!(value_changed(thread, p())?, None);
        Ok(())
    }
}
