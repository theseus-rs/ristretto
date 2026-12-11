pub(crate) mod introspection;
pub(crate) mod loading;
pub(crate) mod members;
pub(crate) mod metadata;
#[cfg(test)]
mod tests;

pub use introspection::*;
pub use loading::*;
pub use members::*;
pub use metadata::*;

use ristretto_classfile::JavaStr;
use ristretto_classloader::{Class, FlatObjectView, Value};
use ristretto_types::JavaError::{ClassNotFoundException, NoClassDefFoundError};
use ristretto_types::{Assignable, ClassRegistry, JavaObject, Result, Thread};
use std::sync::Arc;

/// Read the internal name represented by a Class mirror.
///
/// Only mirror names may translate the hidden `/0x` suffix: an ordinary internal
/// name can legally end in the same text, while its binary mirror name uses dots.
pub(crate) fn get_class_name(class: &FlatObjectView<'_>) -> Result<String> {
    let name = class.value("name")?.as_string()?;
    Ok(internal_name_from_mirror(name))
}

fn internal_name_from_mirror(mut name: String) -> String {
    let component_end = if name.starts_with('[') && name.ends_with(';') {
        name.len() - 1
    } else {
        name.len()
    };
    // A hidden suffix has a fixed width. Check its only possible position rather
    // than searching ordinary mirror names for a marker that they cannot contain.
    if let Some(separator) = component_end.checked_sub(19)
        && name.as_bytes().get(separator..separator + 3) == Some(b"/0x")
        && name
            .as_bytes()
            .get(separator + 3..component_end)
            .is_some_and(|suffix| suffix.iter().all(u8::is_ascii_hexdigit))
    {
        name.replace_range(separator..=separator, "+");
    }
    // Reuse the mirror string allocation. Replacing single-byte ASCII preserves
    // UTF-8, including supplementary characters in class and package names.
    #[expect(unsafe_code, reason = "only ASCII dots are replaced by ASCII slashes")]
    // SAFETY: Only single-byte ASCII '.' is replaced by ASCII '/', preserving UTF-8 validity.
    for byte in unsafe { name.as_bytes_mut() } {
        if *byte == b'.' {
            *byte = b'/';
        }
    }
    name
}

/// Get the class of an object, handling special cases for `java/lang/Class`.
/// This WILL initialize the class if not already initialized.
///
/// # Errors
/// Returns an error if the class cannot be loaded or the object is invalid.
pub async fn get_class<T: Thread + 'static>(thread: &T, object: &Value) -> Result<Arc<Class>> {
    let vm = thread.vm()?;
    if let Some(class) = ClassRegistry::for_vm(&*vm)?.class(object) {
        return thread.resolve_class(&class, true).await;
    }
    {
        let object = object.as_object_ref()?;
        let class = object.class();
        if class.name() != "java/lang/Class" {
            return Ok(Arc::clone(class));
        }
    }

    let class_name = {
        let object = object.as_object_ref()?;
        get_class_name(&object)?
    };
    thread.class(class_name.as_str()).await
}

/// Get the class of an object WITHOUT initializing it.
/// This is used for reflection methods like `getSuperclass()` that should NOT trigger class
/// initialization per JVM specification.
///
/// # Errors
/// Returns an error if the class cannot be loaded or the object is invalid.
pub async fn get_class_no_init<T: Thread + 'static>(
    thread: &T,
    object: &Value,
) -> Result<Arc<Class>> {
    let vm = thread.vm()?;
    if let Some(class) = ClassRegistry::for_vm(&*vm)?.class(object) {
        return thread.resolve_class(&class, false).await;
    }
    {
        let object = object.as_object_ref()?;
        let class = object.class();
        if class.name() != "java/lang/Class" {
            return Ok(Arc::clone(class));
        }
    }

    let class_name = {
        let object = object.as_object_ref()?;
        get_class_name(&object)?
    };
    let class_name = JavaStr::cow_from_str(class_name.as_str());
    thread.load_and_link_class(&class_name).await
}

/// Resolves a class referenced symbolically by `caller`, wrapping any `ClassNotFoundException`
/// into `NoClassDefFoundError` (with the original `ClassNotFoundException` as cause when thrown as
/// a Java `Throwable`).
///
/// # Errors
/// Returns `NoClassDefFoundError` when the referenced class cannot be found, or propagates any
/// other loading/linking error.
pub(crate) async fn resolve_referenced_class<T: Thread + 'static>(
    thread: &Arc<T>,
    caller: &Arc<Class>,
    name: &JavaStr,
) -> Result<Arc<Class>> {
    match thread.load_referenced_class(caller, name).await {
        Ok(class) => Ok(class),
        Err(
            ristretto_types::Error::ClassLoaderError(ristretto_classloader::Error::ClassNotFound(
                message,
            ))
            | ristretto_types::Error::JavaError(ClassNotFoundException(message)),
        ) => Err(NoClassDefFoundError(message).into()),
        Err(ristretto_types::Error::Throwable(cause)) => {
            let cause_class = cause.as_object_ref()?.class().clone();
            let cnfe = thread.class("java/lang/ClassNotFoundException").await?;
            if cnfe.is_assignable_from(&**thread, &cause_class).await? {
                let error = thread
                    .object(
                        "java/lang/NoClassDefFoundError",
                        "Ljava/lang/String;",
                        &[name.to_object(&**thread).await?],
                    )
                    .await?;
                let error = thread
                    .try_invoke(
                        "java/lang/Throwable",
                        "initCause(Ljava/lang/Throwable;)Ljava/lang/Throwable;",
                        &[error, cause],
                    )
                    .await?;
                return Err(ristretto_types::Error::Throwable(error));
            }
            Err(ristretto_types::Error::Throwable(cause))
        }
        Err(error) => Err(error),
    }
}
