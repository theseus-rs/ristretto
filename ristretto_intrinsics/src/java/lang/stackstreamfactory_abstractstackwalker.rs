use crate::java::lang::invoke::methodhandlenatives::MemberNameFlags;
use crate::java::lang::thread::is_hidden_continuation_frame;
use parking_lot::Mutex;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::VersionSpecification::{Between, Equal, GreaterThan};
use ristretto_classfile::attributes::Attribute;
use ristretto_classfile::{CONSTRUCTOR_NAME, JAVA_11, JAVA_17, JAVA_21, JAVA_25};
use ristretto_classloader::{Class, FlatReference, FlatReferenceMut, Method, Object, Value};
use ristretto_gc::GarbageCollector;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::{Frame, JavaObject, Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Debug)]
struct FrameData {
    class_mirror: Value,
    member: Value,
    method_name: Value,
    descriptor: Value,
    bytecode_index: i32,
}

/// `StackStreamFactory.SHOW_HIDDEN_FRAMES` mode bit.
const SHOW_HIDDEN_FRAMES: i64 = 32;

#[derive(Debug)]
struct StackWalkSession {
    frames: Vec<FrameData>,
    cursor: usize,
    modern_layout: bool,
    show_hidden: bool,
}

#[derive(Debug)]
struct StackWalkRegistry {
    next_anchor: AtomicI64,
    sessions: Mutex<HashMap<i64, StackWalkSession>>,
}

impl Default for StackWalkRegistry {
    fn default() -> Self {
        Self {
            next_anchor: AtomicI64::new(1),
            sessions: Mutex::new(HashMap::new()),
        }
    }
}

impl StackWalkRegistry {
    fn insert(
        &self,
        frames: Vec<FrameData>,
        cursor: usize,
        modern_layout: bool,
        show_hidden: bool,
    ) -> i64 {
        let anchor = self.next_anchor.fetch_add(1, Ordering::Relaxed);
        self.sessions.lock().insert(
            anchor,
            StackWalkSession {
                frames,
                cursor,
                modern_layout,
                show_hidden,
            },
        );
        anchor
    }

    fn session_flags(&self, anchor: i64) -> Option<(bool, bool)> {
        let sessions = self.sessions.lock();
        sessions
            .get(&anchor)
            .map(|session| (session.modern_layout, session.show_hidden))
    }

    fn replace_frames(&self, anchor: i64, frames: Vec<FrameData>) {
        if let Some(session) = self.sessions.lock().get_mut(&anchor) {
            session.frames = frames;
            session.cursor = 0;
        }
    }

    fn take_batch(&self, anchor: i64, max_count: usize) -> Vec<FrameData> {
        let mut sessions = self.sessions.lock();
        let Some(session) = sessions.get_mut(&anchor) else {
            return Vec::new();
        };
        if session.cursor >= session.frames.len() || max_count == 0 {
            return Vec::new();
        }
        let end = session
            .cursor
            .saturating_add(max_count)
            .min(session.frames.len());
        let batch = session
            .frames
            .get(session.cursor..end)
            .map_or_default(<[FrameData]>::to_vec);
        session.cursor = end;
        batch
    }

    fn remove(&self, anchor: i64) {
        self.sessions.lock().remove(&anchor);
    }
}

struct AnchorGuard {
    registry: Arc<StackWalkRegistry>,
    anchor: i64,
}

impl Drop for AnchorGuard {
    fn drop(&mut self) {
        self.registry.remove(self.anchor);
    }
}

fn registry<V: VM + ?Sized>(vm: &V) -> Result<Arc<StackWalkRegistry>> {
    vm.resource_manager()
        .get_or_init(StackWalkRegistry::default)
}

fn is_stack_walker_impl_frame(class_name: &str) -> bool {
    class_name == "java/lang/StackWalker"
        || class_name.starts_with("java/lang/StackWalker$")
        || class_name == "java/lang/StackStreamFactory"
        || class_name.starts_with("java/lang/StackStreamFactory$")
}

/// Returns `true` if a frame should be hidden from `StackWalker` unless
/// `StackWalker.Option.SHOW_HIDDEN_FRAMES` is enabled.
///
/// Matches `HotSpot` `StackWalk::fill_in_frames`: hidden/VM-anonymous classes (such as `$$Lambda`
/// proxies), `@LambdaForm.Hidden` / `@jdk.internal.vm.annotation.Hidden` methods, and internal
/// Loom continuation frames are hidden by default.
fn is_hidden_stack_frame(class: &Class, method: &Method) -> bool {
    if class.is_hidden() || is_hidden_continuation_frame(class, method) {
        return true;
    }
    let class_file = class.current_class_file();
    let constant_pool = &class_file.constant_pool;
    for attribute in method.attributes() {
        if let Attribute::RuntimeVisibleAnnotations { annotations, .. } = attribute {
            for annotation in annotations {
                if let Ok(ty) = constant_pool.try_get_utf8(annotation.type_index) {
                    let bytes = ty.as_bytes();
                    if bytes == b"Ljava/lang/invoke/LambdaForm$Hidden;"
                        || bytes == b"Ljdk/internal/vm/annotation/Hidden;"
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Builds per-frame data from the filtered VM frames.
async fn build_frame_data<T: Thread + 'static>(
    thread: &Arc<T>,
    gc: &Arc<GarbageCollector>,
    filtered_frames: &[&Arc<T::Frame>],
    modern_layout: bool,
) -> Result<Vec<FrameData>> {
    let member_class = if modern_layout {
        thread.class("java/lang/invoke/ResolvedMethodName").await?
    } else {
        thread.class("java/lang/invoke/MemberName").await?
    };
    let mut frame_data = Vec::with_capacity(filtered_frames.len());
    for frame in filtered_frames {
        let class = frame.class();
        let method = frame.method();
        let pc = frame.program_counter();
        let class_mirror = class.to_object(thread).await?;
        let method_name = method.name().to_object(thread).await?;
        let descriptor = method.descriptor().to_object(thread).await?;

        let mut member =
            Object::new_in_async(thread.vm()?.garbage_collector(), member_class.clone()).await?;
        if modern_layout {
            member.set_value("vmholder", class_mirror.clone())?;
        } else {
            member.set_value("clazz", class_mirror.clone())?;
            member.set_value("name", method_name.clone())?;
            member.set_value("type", descriptor.clone())?;
            let member_kind = if method.name() == CONSTRUCTOR_NAME {
                MemberNameFlags::IS_CONSTRUCTOR
            } else {
                MemberNameFlags::IS_METHOD
            };
            let flags = i32::from(method.access_flags().bits()) | member_kind.bits();
            member.set_value("flags", Value::Int(flags))?;
        }
        let member = Value::try_from_object_async(gc, member).await?;

        let bytecode_index = i32::try_from(pc).unwrap_or(0);
        frame_data.push(FrameData {
            class_mirror,
            member,
            method_name,
            descriptor,
            bytecode_index,
        });
    }
    Ok(frame_data)
}

fn frame_buffer_capacity(frames_value: &Value, start: usize, max_count: usize) -> Result<usize> {
    let frames_guard = frames_value.as_reference()?;
    let FlatReference::Array(elements) = &*frames_guard else {
        return Err(InternalError("frames is not an array".to_string()));
    };
    Ok(elements.len().saturating_sub(start).min(max_count))
}

/// Populates the pre-allocated frame objects in the Java frames array.
///
/// Returns `(end_index, count)` where `end_index` is exclusive and `count` is the number of
/// populated frames.
fn populate_frames(
    frame_data: &[FrameData],
    frames_value: &Value,
    start: usize,
    modern_layout: bool,
) -> Result<(i32, i32)> {
    let frames_guard = frames_value.as_reference()?;
    let FlatReference::Array(elements) = &*frames_guard else {
        return Err(InternalError("frames is not an array".to_string()));
    };
    let is_class_array = elements.class.name() == "[Ljava/lang/Class;";

    let mut end = start;
    for (i, frame) in frame_data.iter().enumerate() {
        let array_idx = start + i;
        let Some(slot) = elements.get(array_idx) else {
            break;
        };
        if is_class_array || matches!(slot, Value::Object(None)) {
            elements.set(array_idx, frame.class_mirror.clone())?;
        } else if let Value::Object(Some(sfi_gc)) = slot {
            let mut sfi = sfi_gc.as_reference_mut()?;
            if let FlatReferenceMut::Object(ref mut obj) = sfi {
                let obj_class_name = obj.class().name().to_string();
                if obj_class_name == "java/lang/ClassFrameInfo" {
                    obj.set_value("classOrMemberName", frame.class_mirror.clone())?;
                } else if modern_layout {
                    // JDK 25 keeps the resolved member and its expanded name and type directly on
                    // StackFrameInfo.
                    obj.set_value("classOrMemberName", frame.member.clone())?;
                    obj.set_value("name", frame.method_name.clone())?;
                    obj.set_value("type", frame.descriptor.clone())?;
                    obj.set_value("bci", Value::Int(frame.bytecode_index))?;
                } else {
                    // JDK 11 through 21 keep all member metadata in MemberName.
                    obj.set_value("memberName", frame.member.clone())?;
                    obj.set_value("bci", Value::Int(frame.bytecode_index))?;
                }
            }
        }
        end = array_idx + 1;
    }
    let count = end.saturating_sub(start);
    Ok((
        i32::try_from(end).unwrap_or(0),
        i32::try_from(count).unwrap_or(0),
    ))
}

/// Shared implementation for all callStackWalk variants.
///
/// Walks the thread's call stack, populates the initial batch of `StackFrameInfo` objects in the
/// pre-allocated frames array, registers the remaining frames under a unique positive anchor for
/// subsequent `fetchStackFrames` calls, and invokes `doStackWalk()` on the `AbstractStackWalker`.
#[expect(clippy::too_many_arguments)]
async fn call_stack_walk_impl<T: Thread + 'static>(
    thread: Arc<T>,
    this: Value,
    mode: i64,
    skip_frames: i32,
    cont_scope: Value,
    continuation: Value,
    batch_size: i32,
    start_index: i32,
    frames_value: Value,
) -> Result<Option<Value>> {
    let vm = thread.vm()?;
    let gc = vm.garbage_collector();
    let modern_layout = vm.java_major_version() >= JAVA_25.java();
    let show_hidden = (mode & SHOW_HIDDEN_FRAMES) != 0;

    let vm_frames = if continuation.is_null() {
        let scope = (!cont_scope.is_null()).then_some(&cont_scope);
        thread.frames_for_current_continuation(scope).await?
    } else {
        thread.continuation_frames(&continuation).await?
    };
    let filtered_frames: Vec<_> = vm_frames
        .iter()
        .rev()
        .filter(|f| {
            !is_stack_walker_impl_frame(f.class().name())
                && (show_hidden || !is_hidden_stack_frame(f.class(), f.method()))
        })
        .skip(usize::try_from(skip_frames).unwrap_or(0))
        .collect();

    let frame_data = build_frame_data(&thread, gc, &filtered_frames, modern_layout).await?;
    let start = usize::try_from(start_index).unwrap_or(0);
    let max_batch = usize::try_from(batch_size).unwrap_or(usize::MAX);
    let capacity = frame_buffer_capacity(&frames_value, start, max_batch)?;
    let initial_count = frame_data.len().min(capacity);
    let initial_slice = frame_data.get(0..initial_count).unwrap_or(&[]);
    let (end_index, populated_count) =
        populate_frames(initial_slice, &frames_value, start, modern_layout)?;

    let walk_registry = registry(vm.as_ref())?;
    let anchor_id = walk_registry.insert(
        frame_data,
        usize::try_from(populated_count).unwrap_or(0),
        modern_layout,
        show_hidden,
    );
    let _anchor_guard = AnchorGuard {
        registry: walk_registry,
        anchor: anchor_id,
    };

    // Pre-load WalkerState so its enum constants are initialized before
    // doStackWalk runs (doStackWalk does `getstatic WalkerState.NEW`).
    let _ = thread
        .class("java/lang/StackStreamFactory$WalkerState")
        .await?;

    // doStackWalk is a private VM callback, bound to AbstractStackWalker.
    let dispatch_class = thread
        .class("java/lang/StackStreamFactory$AbstractStackWalker")
        .await?;
    let do_stack_walk = dispatch_class
        .methods()
        .into_iter()
        .find(|method| method.name() == "doStackWalk")
        .ok_or_else(|| InternalError("doStackWalk method not found".to_string()))?;

    let anchor = Value::Long(anchor_id);
    let params = if do_stack_walk.descriptor().contains("JIIIII") {
        vec![
            this,
            anchor,
            Value::Int(0),
            Value::Int(0),
            Value::Int(populated_count),
            Value::Int(start_index),
            Value::Int(end_index),
        ]
    } else {
        vec![
            this,
            anchor,
            Value::Int(0),
            Value::Int(populated_count),
            Value::Int(start_index),
            Value::Int(end_index),
        ]
    };

    thread
        .execute(&dispatch_class, &do_stack_walk, &params)
        .await
}

#[intrinsic_method(
    "java/lang/StackStreamFactory$AbstractStackWalker.callStackWalk(JIII[Ljava/lang/Object;)Ljava/lang/Object;",
    Between(JAVA_11, JAVA_17)
)]
pub async fn call_stack_walk_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = parameters.pop()?;
    let start_index = parameters.pop_int()?;
    let batch_size = parameters.pop_int()?;
    let skip_frames = parameters.pop_int()?;
    let mode = parameters.pop_long()?;
    let this = parameters.pop()?;

    call_stack_walk_impl(
        thread,
        this,
        mode,
        skip_frames,
        Value::Object(None),
        Value::Object(None),
        batch_size,
        start_index,
        frames,
    )
    .await
}

#[intrinsic_method(
    "java/lang/StackStreamFactory$AbstractStackWalker.callStackWalk(JILjdk/internal/vm/ContinuationScope;Ljdk/internal/vm/Continuation;II[Ljava/lang/Object;)Ljava/lang/Object;",
    Equal(JAVA_21)
)]
pub async fn call_stack_walk_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = parameters.pop()?;
    let start_index = parameters.pop_int()?;
    let batch_size = parameters.pop_int()?;
    let continuation = parameters.pop()?;
    let cont_scope = parameters.pop()?;
    let skip_frames = parameters.pop_int()?;
    let mode = parameters.pop_long()?;
    let this = parameters.pop()?;

    call_stack_walk_impl(
        thread,
        this,
        mode,
        skip_frames,
        cont_scope,
        continuation,
        batch_size,
        start_index,
        frames,
    )
    .await
}

#[intrinsic_method(
    "java/lang/StackStreamFactory$AbstractStackWalker.callStackWalk(IILjdk/internal/vm/ContinuationScope;Ljdk/internal/vm/Continuation;II[Ljava/lang/Object;)Ljava/lang/Object;",
    GreaterThan(JAVA_21)
)]
pub async fn call_stack_walk_2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = parameters.pop()?;
    let start_index = parameters.pop_int()?;
    let batch_size = parameters.pop_int()?;
    let continuation = parameters.pop()?;
    let cont_scope = parameters.pop()?;
    let skip_frames = parameters.pop_int()?;
    let mode = i64::from(parameters.pop_int()?);
    let this = parameters.pop()?;

    call_stack_walk_impl(
        thread,
        this,
        mode,
        skip_frames,
        cont_scope,
        continuation,
        batch_size,
        start_index,
        frames,
    )
    .await
}

#[intrinsic_method(
    "java/lang/StackStreamFactory$AbstractStackWalker.fetchStackFrames(JJII[Ljava/lang/Object;)I",
    Between(JAVA_11, JAVA_21)
)]
pub fn fetch_stack_frames_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = parameters.pop()?;
    let start_index = parameters.pop_int()?;
    let batch_size = parameters.pop_int()?;
    let anchor = parameters.pop_long()?;
    let _mode = parameters.pop_long()?;
    let _this = parameters.pop()?;
    if frames.is_null() {
        return Ok(Some(Value::Int(start_index)));
    }
    let vm = thread.vm()?;
    let start = usize::try_from(start_index).unwrap_or(0);
    let max_batch = usize::try_from(batch_size).unwrap_or(0);
    let capacity = frame_buffer_capacity(&frames, start, max_batch)?;
    let batch = registry(vm.as_ref())?.take_batch(anchor, capacity);
    if batch.is_empty() {
        return Ok(Some(Value::Int(start_index)));
    }
    let (end_index, _count) = populate_frames(&batch, &frames, start, false)?;
    Ok(Some(Value::Int(end_index)))
}

#[intrinsic_method(
    "java/lang/StackStreamFactory$AbstractStackWalker.fetchStackFrames(IJIII[Ljava/lang/Object;)I",
    GreaterThan(JAVA_21)
)]
pub fn fetch_stack_frames_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let frames = parameters.pop()?;
    let start_index = parameters.pop_int()?;
    let batch_size = parameters.pop_int()?;
    let _last_batch_frame_count = parameters.pop_int()?;
    let anchor = parameters.pop_long()?;
    let _mode = parameters.pop_int()?;
    let _this = parameters.pop()?;
    if frames.is_null() {
        return Ok(Some(Value::Int(0)));
    }
    let vm = thread.vm()?;
    let start = usize::try_from(start_index).unwrap_or(0);
    let max_batch = usize::try_from(batch_size).unwrap_or(0);
    let capacity = frame_buffer_capacity(&frames, start, max_batch)?;
    let batch = registry(vm.as_ref())?.take_batch(anchor, capacity);
    if batch.is_empty() {
        return Ok(Some(Value::Int(0)));
    }
    let (_end_index, count) = populate_frames(&batch, &frames, start, true)?;
    Ok(Some(Value::Int(count)))
}

#[intrinsic_method(
    "java/lang/StackStreamFactory$AbstractStackWalker.setContinuation(J[Ljava/lang/Object;Ljdk/internal/vm/Continuation;)V",
    GreaterThan(JAVA_17)
)]
pub async fn set_continuation<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let continuation = parameters.pop()?;
    let _frames = parameters.pop()?;
    let anchor = parameters.pop_long()?;
    let _this = parameters.pop()?;
    if anchor == 0 {
        return Ok(None);
    }
    let vm = thread.vm()?;
    let walk_registry = registry(vm.as_ref())?;
    let Some((modern_layout, show_hidden)) = walk_registry.session_flags(anchor) else {
        return Ok(None);
    };
    let frame_data = if continuation.is_null() {
        Vec::new()
    } else {
        let vm_frames = thread.continuation_frames(&continuation).await?;
        let filtered_frames: Vec<_> = vm_frames
            .iter()
            .rev()
            .filter(|f| {
                !is_stack_walker_impl_frame(f.class().name())
                    && (show_hidden || !is_hidden_stack_frame(f.class(), f.method()))
            })
            .collect();
        build_frame_data(
            &thread,
            vm.garbage_collector(),
            &filtered_frames,
            modern_layout,
        )
        .await?
    };
    walk_registry.replace_frames(anchor, frame_data);
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_fetch_stack_frames_0() {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let params = Parameters::new(vec![
            Value::Object(None), // this
            Value::Long(0),      // mode
            Value::Long(0),      // anchor
            Value::Int(0),       // batchSize
            Value::Int(0),       // startIndex
            Value::Object(None), // frames
        ]);
        let result = fetch_stack_frames_0(thread, params).expect("fetchStackFrames should succeed");
        assert_eq!(Some(Value::Int(0)), result);
    }

    #[tokio::test]
    async fn test_fetch_stack_frames_1() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let params = Parameters::new(vec![
            Value::Object(None), // this
            Value::Int(0),       // mode
            Value::Long(0),      // anchor
            Value::Int(0),       // lastBatchFrameCount
            Value::Int(0),       // batchSize
            Value::Int(0),       // startIndex
            Value::Object(None), // frames
        ]);
        let result = fetch_stack_frames_1(thread, params).expect("fetchStackFrames should succeed");
        assert_eq!(Some(Value::Int(0)), result);
    }

    #[tokio::test]
    async fn test_set_continuation() {
        let (_vm, thread) = crate::test::thread().await.expect("thread");
        let params = Parameters::new(vec![
            Value::Object(None), // this
            Value::Long(0),      // anchor
            Value::Object(None), // frames
            Value::Object(None), // continuation
        ]);
        let result = set_continuation(thread, params)
            .await
            .expect("setContinuation should succeed");
        assert_eq!(None, result);
    }

    #[tokio::test]
    async fn test_is_hidden_stack_frame_annotations() -> Result<()> {
        use ristretto_classfile::attributes::Annotation;

        let (_vm, thread) = crate::test::thread().await?;
        let object_class = thread.class("java/lang/Object").await?;
        let mut class_file = object_class.class_file().clone();
        let rva_name = class_file
            .constant_pool
            .add_utf8("RuntimeVisibleAnnotations")?;
        let lambda_hidden = class_file
            .constant_pool
            .add_utf8("Ljava/lang/invoke/LambdaForm$Hidden;")?;
        let vm_hidden = class_file
            .constant_pool
            .add_utf8("Ljdk/internal/vm/annotation/Hidden;")?;
        let deprecated = class_file
            .constant_pool
            .add_utf8("Ljava/lang/Deprecated;")?;

        for (index, type_index) in [lambda_hidden, vm_hidden, deprecated]
            .into_iter()
            .enumerate()
        {
            if let Some(method) = class_file.methods.get_mut(index) {
                method
                    .attributes
                    .push(Attribute::RuntimeVisibleAnnotations {
                        name_index: rva_name,
                        annotations: vec![Annotation {
                            type_index,
                            elements: Vec::new(),
                        }],
                    });
            }
        }

        let class = Class::from(None, class_file)?;
        let methods = class.methods();
        let [m0, m1, m2, ..] = methods.as_slice() else {
            return Err(InternalError(
                "expected at least 3 methods on Object".to_string(),
            ));
        };
        assert!(is_hidden_stack_frame(&class, m0));
        assert!(is_hidden_stack_frame(&class, m1));
        assert!(!is_hidden_stack_frame(&class, m2));
        let hidden_class =
            Class::from_hidden_with_options(None, class.class_file().clone(), 1, false)?;
        assert!(is_hidden_stack_frame(&hidden_class, m2));
        Ok(())
    }

    #[test]
    fn test_stack_walk_registry_and_predicates() {
        assert!(is_stack_walker_impl_frame("java/lang/StackWalker"));
        assert!(is_stack_walker_impl_frame("java/lang/StackWalker$Option"));
        assert!(is_stack_walker_impl_frame("java/lang/StackStreamFactory"));
        assert!(is_stack_walker_impl_frame(
            "java/lang/StackStreamFactory$AbstractStackWalker"
        ));
        assert!(!is_stack_walker_impl_frame("java/lang/String"));

        let reg = Arc::new(StackWalkRegistry::default());
        let sample = |bci| FrameData {
            class_mirror: Value::Object(None),
            member: Value::Object(None),
            method_name: Value::Object(None),
            descriptor: Value::Object(None),
            bytecode_index: bci,
        };
        let anchor = reg.insert(vec![sample(1), sample(2), sample(3)], 0, true, false);
        assert_eq!(reg.session_flags(anchor), Some((true, false)));
        assert_eq!(reg.session_flags(999), None);
        assert!(reg.take_batch(999, 2).is_empty());
        assert!(reg.take_batch(anchor, 0).is_empty());
        assert_eq!(reg.take_batch(anchor, 2).len(), 2);
        assert_eq!(reg.take_batch(anchor, 2).len(), 1);
        assert!(reg.take_batch(anchor, 2).is_empty());

        reg.replace_frames(anchor, vec![sample(10)]);
        assert_eq!(reg.take_batch(anchor, 5).len(), 1);
        reg.replace_frames(999, vec![sample(20)]);

        {
            let _guard = AnchorGuard {
                registry: reg.clone(),
                anchor,
            };
        }
        assert_eq!(reg.session_flags(anchor), None);
    }

    #[tokio::test]
    async fn test_populate_frames_and_fetch_java21() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await?;
        let gc = vm.garbage_collector();
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let mn_class = thread.class("java/lang/invoke/MemberName").await?;
        let mn =
            Value::try_from_object_async(gc, Object::new_in_async(gc, mn_class).await?).await?;
        let fd = FrameData {
            class_mirror: str_mirror.clone(),
            member: mn,
            method_name: "length".to_object(&thread).await?,
            descriptor: "()I".to_object(&thread).await?,
            bytecode_index: 7,
        };

        // Non-array errors
        let plain = thread
            .object("java/lang/Object", "", &[] as &[Value])
            .await?;
        assert!(frame_buffer_capacity(&plain, 0, 4).is_err());
        assert!(populate_frames(std::slice::from_ref(&fd), &plain, 0, false).is_err());

        // Class[] array + overflow truncation
        let cls_arr_cls = thread.class("[Ljava/lang/Class;").await?;
        let cls_arr = Value::try_new_object_async(
            gc,
            ristretto_classloader::Reference::try_from((cls_arr_cls, vec![Value::Object(None)]))?,
        )
        .await?;
        assert_eq!(
            populate_frames(&[fd.clone(), fd.clone()], &cls_arr, 0, false)?,
            (1, 1)
        );

        // Object[] with StackFrameInfo + null slot on Java 21 (legacy layout)
        let sfi_class = thread.class("java/lang/StackFrameInfo").await?;
        let sfi =
            Value::try_from_object_async(gc, Object::new_in_async(gc, sfi_class).await?).await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let frames_arr = Value::try_new_object_async(
            gc,
            ristretto_classloader::Reference::try_from((
                obj_arr_cls,
                vec![sfi.clone(), Value::Object(None)],
            ))?,
        )
        .await?;
        let reg = registry(vm.as_ref())?;
        let anchor = reg.insert(vec![fd.clone(), fd], 0, false, false);
        let params = Parameters::new(vec![
            Value::Object(None),
            Value::Long(0),
            Value::Long(anchor),
            Value::Int(2),
            Value::Int(0),
            frames_arr.clone(),
        ]);
        assert_eq!(
            fetch_stack_frames_0(thread.clone(), params)?,
            Some(Value::Int(2))
        );
        assert_eq!(sfi.as_object_ref()?.value("bci")?.as_i32()?, 7);

        // Second fetch returns start_index when exhausted
        let params2 = Parameters::new(vec![
            Value::Object(None),
            Value::Long(0),
            Value::Long(anchor),
            Value::Int(2),
            Value::Int(1),
            frames_arr,
        ]);
        assert_eq!(fetch_stack_frames_0(thread, params2)?, Some(Value::Int(1)));
        reg.remove(anchor);
        Ok(())
    }

    #[tokio::test]
    async fn test_populate_frames_fetch_and_set_continuation_java25() -> Result<()> {
        let (vm, thread) = crate::test::java25_thread().await?;
        let gc = vm.garbage_collector();
        let str_mirror = thread
            .class("java/lang/String")
            .await?
            .to_object(&thread)
            .await?;
        let rmn_class = thread.class("java/lang/invoke/ResolvedMethodName").await?;
        let rmn =
            Value::try_from_object_async(gc, Object::new_in_async(gc, rmn_class).await?).await?;
        let fd = FrameData {
            class_mirror: str_mirror,
            member: rmn,
            method_name: "trim".to_object(&thread).await?,
            descriptor: "()Ljava/lang/String;".to_object(&thread).await?,
            bytecode_index: 12,
        };

        let sfi_class = thread.class("java/lang/StackFrameInfo").await?;
        let sfi =
            Value::try_from_object_async(gc, Object::new_in_async(gc, sfi_class).await?).await?;
        let cfi_class = thread.class("java/lang/ClassFrameInfo").await?;
        let cfi =
            Value::try_from_object_async(gc, Object::new_in_async(gc, cfi_class).await?).await?;
        let obj_arr_cls = thread.class("[Ljava/lang/Object;").await?;
        let frames_arr = Value::try_new_object_async(
            gc,
            ristretto_classloader::Reference::try_from((obj_arr_cls, vec![sfi.clone(), cfi]))?,
        )
        .await?;

        let reg = registry(vm.as_ref())?;
        let anchor = reg.insert(vec![fd.clone(), fd], 0, true, true);
        let params = Parameters::new(vec![
            Value::Object(None),
            Value::Int(0),
            Value::Long(anchor),
            Value::Int(0),
            Value::Int(2),
            Value::Int(0),
            frames_arr.clone(),
        ]);
        assert_eq!(
            fetch_stack_frames_1(thread.clone(), params)?,
            Some(Value::Int(2))
        );
        assert_eq!(sfi.as_object_ref()?.value("bci")?.as_i32()?, 12);

        // Exhausted batch returns 0
        let params_empty = Parameters::new(vec![
            Value::Object(None),
            Value::Int(0),
            Value::Long(anchor),
            Value::Int(2),
            Value::Int(2),
            Value::Int(0),
            frames_arr,
        ]);
        assert_eq!(
            fetch_stack_frames_1(thread.clone(), params_empty)?,
            Some(Value::Int(0))
        );

        // set_continuation: unknown anchor, null continuation, and non-null continuation
        for (a, cont) in [
            (99_999, Value::Object(None)),
            (anchor, Value::Object(None)),
            (
                anchor,
                thread
                    .object("java/lang/Object", "", &[] as &[Value])
                    .await?,
            ),
        ] {
            let p = Parameters::new(vec![
                Value::Object(None),
                Value::Long(a),
                Value::Object(None),
                cont,
            ]);
            assert_eq!(set_continuation(thread.clone(), p).await?, None);
        }
        reg.remove(anchor);
        Ok(())
    }

    async fn run_stack_walker_caller<T: Thread + 'static>(thread: &Arc<T>) -> Result<Value> {
        use ristretto_classfile::attributes::Instruction;

        let vm = thread.vm()?;
        let boot = vm.class_loader().read().await.clone();
        let mut cp = ristretto_classfile::ConstantPool::default();
        let this_cls = cp.add_class("com/test/WalkCaller")?;
        let super_cls = cp.add_class("java/lang/Object")?;
        let sw_cls = cp.add_class("java/lang/StackWalker")?;
        let opt_cls = cp.add_class("java/lang/StackWalker$Option")?;
        let f_retain = cp.add_field_ref(
            opt_cls,
            "RETAIN_CLASS_REFERENCE",
            "Ljava/lang/StackWalker$Option;",
        )?;
        let m_get_inst = cp.add_method_ref(
            sw_cls,
            "getInstance",
            "(Ljava/lang/StackWalker$Option;)Ljava/lang/StackWalker;",
        )?;
        let m_get_caller = cp.add_method_ref(sw_cls, "getCallerClass", "()Ljava/lang/Class;")?;
        let code_name = cp.add_utf8("Code")?;
        let outer_name = cp.add_utf8("outer")?;
        let inner_name = cp.add_utf8("inner")?;
        let desc = cp.add_utf8("()Ljava/lang/Class;")?;
        let m_inner_ref = cp.add_method_ref(this_cls, "inner", "()Ljava/lang/Class;")?;

        let code_attr = |code| Attribute::Code {
            name_index: code_name,
            max_stack: 4,
            max_locals: 2,
            code,
            exception_table: Vec::new(),
            attributes: Vec::new(),
        };
        let pub_static = ristretto_classfile::MethodAccessFlags::PUBLIC
            | ristretto_classfile::MethodAccessFlags::STATIC;
        let class_file = ristretto_classfile::ClassFile {
            version: JAVA_17,
            constant_pool: cp,
            access_flags: ristretto_classfile::ClassAccessFlags::PUBLIC,
            this_class: this_cls,
            super_class: super_cls,
            methods: vec![
                ristretto_classfile::Method {
                    access_flags: pub_static,
                    name_index: outer_name,
                    descriptor_index: desc,
                    attributes: vec![code_attr(vec![
                        Instruction::Invokestatic(m_inner_ref),
                        Instruction::Areturn,
                    ])],
                },
                ristretto_classfile::Method {
                    access_flags: pub_static,
                    name_index: inner_name,
                    descriptor_index: desc,
                    attributes: vec![code_attr(vec![
                        Instruction::Getstatic(f_retain),
                        Instruction::Invokestatic(m_get_inst),
                        Instruction::Invokevirtual(m_get_caller),
                        Instruction::Areturn,
                    ])],
                },
            ],
            ..Default::default()
        };
        let cls = Class::from(Some(Arc::downgrade(&boot)), class_file)?;
        boot.register(cls.clone()).await?;
        let outer = cls.method("outer", "()Ljava/lang/Class;").expect("outer");
        Ok(thread
            .execute(&cls, &outer, &[] as &[Value])
            .await?
            .expect("caller class"))
    }

    #[tokio::test]
    async fn test_call_stack_walk_java17_java21_and_java25() -> Result<()> {
        let (_vm17, thread17) = crate::test::java17_thread().await?;
        assert!(!run_stack_walker_caller(&thread17).await?.is_null());

        let (_vm21, thread21) = crate::test::java21_thread().await?;
        assert!(!run_stack_walker_caller(&thread21).await?.is_null());

        let (_vm25, thread25) = crate::test::java25_thread().await?;
        assert!(!run_stack_walker_caller(&thread25).await?.is_null());
        Ok(())
    }
}
