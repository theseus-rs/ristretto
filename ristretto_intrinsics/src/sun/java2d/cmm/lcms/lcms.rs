//! Pure-Rust implementation of `sun.java2d.cmm.lcms.LCMS` (all 14 intrinsics across JDK 8–25).

#![forbid(unsafe_code)]

use crate::sun::java2d::cmm::lcms::engine::ColorTransform;
use crate::sun::java2d::cmm::lcms::format::{LCMS_DOSWAP_BIT, PixelFormat};
use crate::sun::java2d::cmm::lcms::icc::{IC_SIG_HEAD, IccProfile};
use parking_lot::RwLock;
use portable_atomic::{AtomicI64, Ordering};
use ristretto_classfile::VersionSpecification::{
    Any, Equal, GreaterThan, GreaterThanOrEqual, LessThanOrEqual,
};
use ristretto_classfile::{JAVA_8, JAVA_11, JAVA_17, JAVA_21};
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::IllegalArgumentException;
use ristretto_types::{Error, JavaObject, Parameters, Result, Thread, VM};
use std::collections::HashMap;
use std::sync::Arc;

// `LCMSImageLayout` data type constants
const DT_BYTE: i32 = 0;
const DT_SHORT: i32 = 1;
const DT_INT: i32 = 2;
const DT_DOUBLE: i32 = 3;

#[derive(Debug)]
struct LcmsState {
    next_id: AtomicI64,
    profiles: RwLock<HashMap<i64, Arc<RwLock<IccProfile>>>>,
    transforms: RwLock<HashMap<i64, Arc<ColorTransform>>>,
}

impl Default for LcmsState {
    fn default() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            profiles: RwLock::new(HashMap::new()),
            transforms: RwLock::new(HashMap::new()),
        }
    }
}

impl LcmsState {
    fn alloc_id(&self) -> i64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn insert_profile(&self, profile: IccProfile) -> i64 {
        let id = self.alloc_id();
        self.profiles
            .write()
            .insert(id, Arc::new(RwLock::new(profile)));
        id
    }

    fn get_profile(&self, id: i64) -> Option<Arc<RwLock<IccProfile>>> {
        if id <= 0 {
            return None;
        }
        self.profiles.read().get(&id).cloned()
    }

    fn insert_transform(&self, transform: ColorTransform) -> i64 {
        let id = self.alloc_id();
        self.transforms.write().insert(id, Arc::new(transform));
        id
    }

    fn get_transform(&self, id: i64) -> Option<Arc<ColorTransform>> {
        if id <= 0 {
            return None;
        }
        self.transforms.read().get(&id).cloned()
    }

    fn remove_transform(&self, id: i64) {
        if id > 0 {
            self.transforms.write().remove(&id);
        }
    }
}

fn state<T: Thread + 'static>(thread: &T) -> Result<Arc<LcmsState>> {
    thread
        .vm()?
        .resource_manager()
        .get_or_init(LcmsState::default)
}

async fn cmm_exception<T: Thread + 'static>(thread: &Arc<T>, message: &str) -> Error {
    let built: Result<Value> = async {
        let msg = message.to_object(thread).await?;
        thread
            .object("java/awt/color/CMMException", "Ljava/lang/String;", &[msg])
            .await
    }
    .await;
    match built {
        Ok(ex) => Error::Throwable(ex),
        Err(err) => err,
    }
}

fn bytes_to_signed(bytes: &[u8]) -> Vec<i8> {
    bytes.iter().map(|&b| b.cast_signed()).collect()
}

fn signed_to_bytes(bytes: &[i8]) -> Vec<u8> {
    bytes.iter().map(|&b| b.cast_unsigned()).collect()
}

async fn create_transform_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    profile_ids_val: &Value,
    rendering_intent: i32,
    in_formatter: i32,
    out_formatter: i32,
) -> Result<Option<Value>> {
    if profile_ids_val.is_null() {
        return Err(cmm_exception(thread, "Profile ID array is null").await);
    }
    let ids = profile_ids_val.as_long_vec_ref()?.to_vec();
    if ids.is_empty() {
        return Err(cmm_exception(thread, "Empty profile list").await);
    }

    let lcms = state(thread.as_ref())?;
    let mut snapshots = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(entry) = lcms.get_profile(id) else {
            return Err(cmm_exception(thread, "Invalid profile ID").await);
        };
        snapshots.push(entry.read().clone());
    }

    let in_fmt = PixelFormat::from_raw(in_formatter.cast_unsigned());
    let out_fmt = PixelFormat::from_raw(out_formatter.cast_unsigned());
    let transform = match ColorTransform::compile(&snapshots, rendering_intent, in_fmt, out_fmt) {
        Ok(t) => t,
        Err(msg) => return Err(cmm_exception(thread, msg).await),
    };
    let handle = lcms.insert_transform(transform);
    Ok(Some(Value::Long(handle)))
}

struct ImageLayoutInfo {
    width: i32,
    height: i32,
    offset: i32,
    next_row_offset: i32,
    data_array: Value,
    data_type: i32,
}

fn extract_layout(layout_val: &Value) -> Result<ImageLayoutInfo> {
    let obj = layout_val.as_object_ref()?;
    Ok(ImageLayoutInfo {
        width: obj.value("width")?.as_i32()?,
        height: obj.value("height")?.as_i32()?,
        offset: obj.value("offset")?.as_i32()?,
        next_row_offset: obj.value("nextRowOffset")?.as_i32()?,
        data_array: obj.value("dataArray")?,
        data_type: obj.value("dataType")?.as_i32()?,
    })
}

fn read_array_row(
    array: &Value,
    data_type: i32,
    byte_offset: usize,
    byte_len: usize,
    out: &mut [u8],
) -> std::result::Result<(), &'static str> {
    match data_type {
        DT_BYTE => {
            let guard = array.as_byte_vec_ref().map_err(|_| "Expected byte[]")?;
            let end = byte_offset
                .checked_add(byte_len)
                .ok_or("Source offset overflow")?;
            let slice = guard
                .get(byte_offset..end)
                .ok_or("Source byte[] out of bounds")?;
            for (dst, &src) in out.iter_mut().zip(slice.iter()) {
                *dst = src.cast_unsigned();
            }
            Ok(())
        }
        DT_SHORT => {
            if !byte_offset.is_multiple_of(2) || !byte_len.is_multiple_of(2) {
                return Err("Unaligned short[] byte offset");
            }
            let guard = array.as_short_vec_ref().map_err(|_| "Expected short[]")?;
            let start = byte_offset / 2;
            let count = byte_len / 2;
            let end = start.checked_add(count).ok_or("Source offset overflow")?;
            let slice = guard
                .get(start..end)
                .ok_or("Source short[] out of bounds")?;
            for (i, &val) in slice.iter().enumerate() {
                if let Some(dst) = out.get_mut(i * 2..i * 2 + 2) {
                    dst.copy_from_slice(&val.to_ne_bytes());
                }
            }
            Ok(())
        }
        DT_INT => {
            if !byte_offset.is_multiple_of(4) || !byte_len.is_multiple_of(4) {
                return Err("Unaligned int[] byte offset");
            }
            let guard = array.as_int_vec_ref().map_err(|_| "Expected int[]")?;
            let start = byte_offset / 4;
            let count = byte_len / 4;
            let end = start.checked_add(count).ok_or("Source offset overflow")?;
            let slice = guard.get(start..end).ok_or("Source int[] out of bounds")?;
            for (i, &val) in slice.iter().enumerate() {
                if let Some(dst) = out.get_mut(i * 4..i * 4 + 4) {
                    dst.copy_from_slice(&val.to_ne_bytes());
                }
            }
            Ok(())
        }
        DT_DOUBLE => {
            if !byte_offset.is_multiple_of(8) || !byte_len.is_multiple_of(8) {
                return Err("Unaligned double[] byte offset");
            }
            let guard = array.as_double_vec_ref().map_err(|_| "Expected double[]")?;
            let start = byte_offset / 8;
            let count = byte_len / 8;
            let end = start.checked_add(count).ok_or("Source offset overflow")?;
            let slice = guard
                .get(start..end)
                .ok_or("Source double[] out of bounds")?;
            for (i, &val) in slice.iter().enumerate() {
                if let Some(dst) = out.get_mut(i * 8..i * 8 + 8) {
                    dst.copy_from_slice(&val.to_ne_bytes());
                }
            }
            Ok(())
        }
        _ => Err("Unsupported LCMSImageLayout dataType"),
    }
}

fn write_array_row(
    array: &Value,
    data_type: i32,
    byte_offset: usize,
    byte_len: usize,
    src_bytes: &[u8],
) -> std::result::Result<(), &'static str> {
    match data_type {
        DT_BYTE => {
            let mut guard = array.as_byte_vec_mut().map_err(|_| "Expected byte[]")?;
            let end = byte_offset
                .checked_add(byte_len)
                .ok_or("Destination offset overflow")?;
            let slice = guard
                .get_mut(byte_offset..end)
                .ok_or("Destination byte[] out of bounds")?;
            for (dst, &src) in slice.iter_mut().zip(src_bytes.iter()) {
                *dst = src.cast_signed();
            }
            Ok(())
        }
        DT_SHORT => {
            if !byte_offset.is_multiple_of(2) || !byte_len.is_multiple_of(2) {
                return Err("Unaligned short[] byte offset");
            }
            let mut guard = array.as_short_vec_mut().map_err(|_| "Expected short[]")?;
            let start = byte_offset / 2;
            let count = byte_len / 2;
            let end = start
                .checked_add(count)
                .ok_or("Destination offset overflow")?;
            let slice = guard
                .get_mut(start..end)
                .ok_or("Destination short[] out of bounds")?;
            for (i, dst) in slice.iter_mut().enumerate() {
                let bytes = src_bytes
                    .get(i * 2..i * 2 + 2)
                    .and_then(|s| s.try_into().ok())
                    .unwrap_or([0; 2]);
                *dst = i16::from_ne_bytes(bytes);
            }
            Ok(())
        }
        DT_INT => {
            if !byte_offset.is_multiple_of(4) || !byte_len.is_multiple_of(4) {
                return Err("Unaligned int[] byte offset");
            }
            let mut guard = array.as_int_vec_mut().map_err(|_| "Expected int[]")?;
            let start = byte_offset / 4;
            let count = byte_len / 4;
            let end = start
                .checked_add(count)
                .ok_or("Destination offset overflow")?;
            let slice = guard
                .get_mut(start..end)
                .ok_or("Destination int[] out of bounds")?;
            for (i, dst) in slice.iter_mut().enumerate() {
                let bytes = src_bytes
                    .get(i * 4..i * 4 + 4)
                    .and_then(|s| s.try_into().ok())
                    .unwrap_or([0; 4]);
                *dst = i32::from_ne_bytes(bytes);
            }
            Ok(())
        }
        DT_DOUBLE => {
            if !byte_offset.is_multiple_of(8) || !byte_len.is_multiple_of(8) {
                return Err("Unaligned double[] byte offset");
            }
            let mut guard = array.as_double_vec_mut().map_err(|_| "Expected double[]")?;
            let start = byte_offset / 8;
            let count = byte_len / 8;
            let end = start
                .checked_add(count)
                .ok_or("Destination offset overflow")?;
            let slice = guard
                .get_mut(start..end)
                .ok_or("Destination double[] out of bounds")?;
            for (i, dst) in slice.iter_mut().enumerate() {
                let bytes = src_bytes
                    .get(i * 8..i * 8 + 8)
                    .and_then(|s| s.try_into().ok())
                    .unwrap_or([0; 8]);
                *dst = f64::from_ne_bytes(bytes);
            }
            Ok(())
        }
        _ => Err("Unsupported LCMSImageLayout dataType"),
    }
}

#[expect(clippy::too_many_arguments)]
async fn color_convert_impl<T: Thread + 'static>(
    thread: &Arc<T>,
    trans_id: i64,
    width: i32,
    height: i32,
    src_offset: i32,
    src_next_row_offset: i32,
    dst_offset: i32,
    dst_next_row_offset: i32,
    src_data: &Value,
    dst_data: &Value,
    src_type: i32,
    dst_type: i32,
) -> Result<Option<Value>> {
    if src_data.is_null() || dst_data.is_null() {
        return Err(cmm_exception(thread, "Source or destination data array is null").await);
    }
    if width < 0
        || height < 0
        || src_offset < 0
        || dst_offset < 0
        || src_next_row_offset < 0
        || dst_next_row_offset < 0
    {
        return Err(cmm_exception(thread, "Invalid negative image layout parameter").await);
    }
    let Some(transform) = state(thread.as_ref())?.get_transform(trans_id) else {
        return Err(cmm_exception(thread, "Invalid transform ID").await);
    };
    let w = usize::try_from(width).unwrap_or(0);
    let h = usize::try_from(height).unwrap_or(0);
    if w == 0 || h == 0 {
        return Ok(None);
    }

    let src_off_base = usize::try_from(src_offset).unwrap_or(0);
    let dst_off_base = usize::try_from(dst_offset).unwrap_or(0);
    let src_stride = usize::try_from(src_next_row_offset).unwrap_or(0);
    let dst_stride = usize::try_from(dst_next_row_offset).unwrap_or(0);
    let Some(src_row_bytes) = w.checked_mul(transform.in_format.bytes_per_pixel()) else {
        return Err(cmm_exception(thread, "Source scanline size overflow").await);
    };
    let Some(dst_row_bytes) = w.checked_mul(transform.out_format.bytes_per_pixel()) else {
        return Err(cmm_exception(thread, "Destination scanline size overflow").await);
    };

    let preserve_dst_extra = transform.in_format.extra == 0 && transform.out_format.extra > 0;
    let mut src_row = vec![0u8; src_row_bytes];
    let mut dst_row = vec![0u8; dst_row_bytes];

    for y in 0..h {
        let Some(row_src_off) = y
            .checked_mul(src_stride)
            .and_then(|d| src_off_base.checked_add(d))
        else {
            return Err(cmm_exception(thread, "Source row offset overflow").await);
        };
        let Some(row_dst_off) = y
            .checked_mul(dst_stride)
            .and_then(|d| dst_off_base.checked_add(d))
        else {
            return Err(cmm_exception(thread, "Destination row offset overflow").await);
        };

        // Read source row and drop read guard BEFORE mutably borrowing destination
        // so in-place transforms (`src_data == dst_data`) never deadlock on `GcObject`'s RwLock.
        if let Err(msg) =
            read_array_row(src_data, src_type, row_src_off, src_row_bytes, &mut src_row)
        {
            return Err(cmm_exception(thread, msg).await);
        }
        if preserve_dst_extra
            && let Err(msg) =
                read_array_row(dst_data, dst_type, row_dst_off, dst_row_bytes, &mut dst_row)
        {
            return Err(cmm_exception(thread, msg).await);
        }

        transform.transform_row(&src_row, &mut dst_row, w);

        if let Err(msg) = write_array_row(dst_data, dst_type, row_dst_off, dst_row_bytes, &dst_row)
        {
            return Err(cmm_exception(thread, msg).await);
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.colorConvert(Lsun/java2d/cmm/lcms/LCMSTransform;Lsun/java2d/cmm/lcms/LCMSImageLayout;Lsun/java2d/cmm/lcms/LCMSImageLayout;)V",
    LessThanOrEqual(JAVA_11)
)]
pub async fn color_convert_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dest = Value::Object(parameters.pop_reference()?);
    let src = Value::Object(parameters.pop_reference()?);
    let trans = Value::Object(parameters.pop_reference()?);
    if trans.is_null() || src.is_null() || dest.is_null() {
        return Err(cmm_exception(&thread, "Null transform or image layout").await);
    }
    let trans_id = trans.as_object_ref()?.value("ID")?.as_i64()?;
    let src_layout = extract_layout(&src)?;
    let dst_layout = extract_layout(&dest)?;
    color_convert_impl(
        &thread,
        trans_id,
        src_layout.width,
        src_layout.height,
        src_layout.offset,
        src_layout.next_row_offset,
        dst_layout.offset,
        dst_layout.next_row_offset,
        &src_layout.data_array,
        &dst_layout.data_array,
        src_layout.data_type,
        dst_layout.data_type,
    )
    .await
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.colorConvert(JLsun/java2d/cmm/lcms/LCMSImageLayout;Lsun/java2d/cmm/lcms/LCMSImageLayout;)V",
    Equal(JAVA_17)
)]
pub async fn color_convert_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dest = Value::Object(parameters.pop_reference()?);
    let src = Value::Object(parameters.pop_reference()?);
    let trans_id = parameters.pop_long()?;
    if src.is_null() || dest.is_null() {
        return Err(cmm_exception(&thread, "Null image layout").await);
    }
    let src_layout = extract_layout(&src)?;
    let dst_layout = extract_layout(&dest)?;
    color_convert_impl(
        &thread,
        trans_id,
        src_layout.width,
        src_layout.height,
        src_layout.offset,
        src_layout.next_row_offset,
        dst_layout.offset,
        dst_layout.next_row_offset,
        &src_layout.data_array,
        &dst_layout.data_array,
        src_layout.data_type,
        dst_layout.data_type,
    )
    .await
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.colorConvert(JIIIIIILjava/lang/Object;Ljava/lang/Object;II)V",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn color_convert_2<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let dst_type = parameters.pop_int()?;
    let src_type = parameters.pop_int()?;
    let dst_data = Value::Object(parameters.pop_reference()?);
    let src_data = Value::Object(parameters.pop_reference()?);
    let dst_next_row_offset = parameters.pop_int()?;
    let dst_offset = parameters.pop_int()?;
    let src_next_row_offset = parameters.pop_int()?;
    let src_offset = parameters.pop_int()?;
    let height = parameters.pop_int()?;
    let width = parameters.pop_int()?;
    let trans_id = parameters.pop_long()?;
    color_convert_impl(
        &thread,
        trans_id,
        width,
        height,
        src_offset,
        src_next_row_offset,
        dst_offset,
        dst_next_row_offset,
        &src_data,
        &dst_data,
        src_type,
        dst_type,
    )
    .await
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.createNativeTransform([JIIZIZLjava/lang/Object;)J",
    LessThanOrEqual(JAVA_17)
)]
pub async fn create_native_transform_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _disposer_ref = parameters.pop_reference()?;
    let is_out_int_packed = parameters.pop_bool()?;
    let mut out_formatter = parameters.pop_int()?.cast_unsigned();
    let is_in_int_packed = parameters.pop_bool()?;
    let mut in_formatter = parameters.pop_int()?.cast_unsigned();
    let render_type = parameters.pop_int()?;
    let profile_ids = Value::Object(parameters.pop_reference()?);

    if cfg!(target_endian = "little") {
        if is_in_int_packed {
            in_formatter ^= LCMS_DOSWAP_BIT;
        }
        if is_out_int_packed {
            out_formatter ^= LCMS_DOSWAP_BIT;
        }
    }

    create_transform_impl(
        &thread,
        &profile_ids,
        render_type,
        in_formatter.cast_signed(),
        out_formatter.cast_signed(),
    )
    .await
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.createNativeTransform([JIIILjava/lang/Object;)J",
    GreaterThanOrEqual(JAVA_21)
)]
pub async fn create_native_transform_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _disposer_ref = parameters.pop_reference()?;
    let out_formatter = parameters.pop_int()?;
    let in_formatter = parameters.pop_int()?;
    let rendering_intent = parameters.pop_int()?;
    let profile_ids = Value::Object(parameters.pop_reference()?);
    create_transform_impl(
        &thread,
        &profile_ids,
        rendering_intent,
        in_formatter,
        out_formatter,
    )
    .await
}

#[intrinsic_method("sun/java2d/cmm/lcms/LCMS.freeTransform(J)V", LessThanOrEqual(JAVA_8))]
pub fn free_transform<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let id = parameters.pop_long()?;
    state(thread.as_ref())?.remove_transform(id);
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.getProfileDataNative(J[B)V",
    LessThanOrEqual(JAVA_11)
)]
pub async fn get_profile_data_native_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data = Value::Object(parameters.pop_reference()?);
    let ptr = parameters.pop_long()?;
    if data.is_null() {
        return Err(cmm_exception(&thread, "Destination buffer is null").await);
    }
    let Some(entry) = state(thread.as_ref())?.get_profile(ptr) else {
        return Err(cmm_exception(&thread, "Invalid profile ID").await);
    };
    let bytes = entry.read().to_bytes();
    let too_small = {
        let mut dst = data.as_byte_vec_mut()?;
        if dst.len() < bytes.len() {
            true
        } else {
            for (slot, &b) in dst.iter_mut().zip(bytes.iter()) {
                *slot = b.cast_signed();
            }
            false
        }
    };
    if too_small {
        return Err(cmm_exception(&thread, "Buffer too small for profile data").await);
    }
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.getProfileDataNative(J)[B",
    GreaterThan(JAVA_11)
)]
pub async fn get_profile_data_native_1<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    let Some(entry) = state(thread.as_ref())?.get_profile(ptr) else {
        return Err(cmm_exception(&thread, "Invalid profile ID").await);
    };
    let bytes = entry.read().to_bytes();
    let vm = thread.vm()?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::from(bytes_to_signed(&bytes)),
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.getProfileID(Ljava/awt/color/ICC_Profile;)Lsun/java2d/cmm/lcms/LCMSProfile;",
    LessThanOrEqual(JAVA_17)
)]
pub async fn get_profile_id<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let profile = Value::Object(parameters.pop_reference()?);
    if profile.is_null() {
        return Ok(Some(Value::Object(None)));
    }
    let cmm_profile = profile.as_object_ref()?.value("cmmProfile")?;
    if !cmm_profile.is_null() {
        return Ok(Some(cmm_profile));
    }

    // Handle deferred built-in profile activation across JDK 8, 11, and 17.
    let icc_class = thread.class("java/awt/color/ICC_Profile").await?;
    if let Some(method) = icc_class.method("cmmProfile", "()Lsun/java2d/cmm/Profile;") {
        let activated = thread
            .execute(&icc_class, &method, std::slice::from_ref(&profile))
            .await?;
        return Ok(Some(activated.unwrap_or_else(Value::null)));
    }
    if let Some(method) = icc_class.method("activate", "()V") {
        let _ = thread
            .execute(&icc_class, &method, std::slice::from_ref(&profile))
            .await?;
        return Ok(Some(profile.as_object_ref()?.value("cmmProfile")?));
    }
    if let Some(method) = icc_class.method("activateDeferredProfile", "()V") {
        let _ = thread
            .execute(&icc_class, &method, std::slice::from_ref(&profile))
            .await?;
        return Ok(Some(profile.as_object_ref()?.value("cmmProfile")?));
    }

    Ok(Some(Value::Object(None)))
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.getProfileSizeNative(J)I",
    LessThanOrEqual(JAVA_11)
)]
pub async fn get_profile_size_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let ptr = parameters.pop_long()?;
    let Some(entry) = state(thread.as_ref())?.get_profile(ptr) else {
        return Err(cmm_exception(&thread, "Invalid profile ID").await);
    };
    let size = i32::try_from(entry.read().serialized_size()).unwrap_or(i32::MAX);
    Ok(Some(Value::Int(size)))
}

#[intrinsic_method("sun/java2d/cmm/lcms/LCMS.getTagNative(JI)[B", Any)]
pub async fn get_tag_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let signature = parameters.pop_int()?.cast_unsigned();
    let profile_id = parameters.pop_long()?;
    let Some(entry) = state(thread.as_ref())?.get_profile(profile_id) else {
        return Err(cmm_exception(&thread, "Invalid profile ID").await);
    };
    let Some(tag_bytes) = entry.read().get_tag(signature) else {
        // Must throw CMMException (not return null) so JDK 8-25 `ICC_Profile.getData` returns null cleanly.
        return Err(cmm_exception(&thread, "Tag not found").await);
    };
    let vm = thread.vm()?;
    let arr = Value::try_new_object_async(
        vm.garbage_collector(),
        Reference::from(bytes_to_signed(&tag_bytes)),
    )
    .await?;
    Ok(Some(arr))
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.initLCMS(Ljava/lang/Class;Ljava/lang/Class;Ljava/lang/Class;)V",
    LessThanOrEqual(JAVA_17)
)]
pub fn init_lcms<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _pf = parameters.pop_reference()?;
    let _il = parameters.pop_reference()?;
    let _trans = parameters.pop_reference()?;
    Ok(None)
}

#[intrinsic_method(
    "sun/java2d/cmm/lcms/LCMS.loadProfileNative([BLjava/lang/Object;)J",
    Any
)]
pub async fn load_profile_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _disposer_ref = parameters.pop_reference()?;
    let data = Value::Object(parameters.pop_reference()?);
    if data.is_null() {
        return Err(cmm_exception(&thread, "Invalid profile data").await);
    }
    let raw = signed_to_bytes(&data.as_byte_vec_ref()?);
    let profile = match IccProfile::from_bytes(&raw) {
        Ok(p) => p,
        Err(msg) => return Err(cmm_exception(&thread, msg).await),
    };
    let id = state(thread.as_ref())?.insert_profile(profile);
    Ok(Some(Value::Long(id)))
}

#[intrinsic_method("sun/java2d/cmm/lcms/LCMS.setTagDataNative(JI[B)V", Any)]
pub async fn set_tag_data_native<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let data = Value::Object(parameters.pop_reference()?);
    let tag_signature = parameters.pop_int()?.cast_unsigned();
    let ptr = parameters.pop_long()?;
    if data.is_null() {
        return Err(IllegalArgumentException("Can not write tag data.".to_string()).into());
    }
    let raw = signed_to_bytes(&data.as_byte_vec_ref()?);
    if raw.is_empty() {
        return Err(IllegalArgumentException("Can not write tag data.".to_string()).into());
    }
    let Some(entry) = state(thread.as_ref())?.get_profile(ptr) else {
        return Err(cmm_exception(&thread, "Invalid profile ID").await);
    };
    let write_res = entry.write().set_tag(tag_signature, raw);
    if let Err(msg) = write_res {
        return Err(IllegalArgumentException(format!("Can not write tag data: {msg}")).into());
    }
    let _ = IC_SIG_HEAD;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_gray_icc() -> Vec<u8> {
        // Valid ICC v2.3 monochrome Gray profile with wtpt (D50) and linear kTRC (gamma 1.0).
        let mut header = [0u8; 128];
        header[8] = 2;
        header[9] = 0x30;
        header[12..16].copy_from_slice(b"mntr");
        header[16..20].copy_from_slice(b"GRAY");
        header[20..24].copy_from_slice(b"XYZ ");
        header[36..40].copy_from_slice(b"acsp");

        // wtpt XYZType (20 bytes): D50
        let mut wtpt = Vec::with_capacity(20);
        wtpt.extend_from_slice(b"XYZ ");
        wtpt.extend_from_slice(&0u32.to_be_bytes());
        wtpt.extend_from_slice(&0x0000_F6D6u32.to_be_bytes());
        wtpt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        wtpt.extend_from_slice(&0x0000_D32Du32.to_be_bytes());

        // kTRC curv (14 bytes -> 16 padded): gamma = 1.0 (0x0100)
        let mut ktrc = Vec::with_capacity(14);
        ktrc.extend_from_slice(b"curv");
        ktrc.extend_from_slice(&0u32.to_be_bytes());
        ktrc.extend_from_slice(&1u32.to_be_bytes());
        ktrc.extend_from_slice(&0x0100u16.to_be_bytes());

        let profile = IccProfile {
            header,
            tags: vec![
                (u32::from_be_bytes(*b"wtpt"), wtpt),
                (u32::from_be_bytes(*b"kTRC"), ktrc),
            ],
        };
        profile.to_bytes()
    }

    #[tokio::test]
    async fn test_init_lcms_and_free_transform() -> Result<()> {
        let (_vm, thread) = crate::test::java8_thread().await?;
        let init_res = init_lcms(
            thread.clone(),
            Parameters::new(vec![
                Value::Object(None),
                Value::Object(None),
                Value::Object(None),
            ]),
        )?;
        assert_eq!(init_res, None);
        let free_res = free_transform(thread, Parameters::new(vec![Value::Long(0)]))?;
        assert_eq!(free_res, None);
        Ok(())
    }

    #[tokio::test]
    async fn test_profile_lifecycle_and_tag_editing() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let raw_icc = minimal_gray_icc();
        let data_val = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(bytes_to_signed(&raw_icc)),
        )
        .await?;

        let id = load_profile_native(
            thread.clone(),
            Parameters::new(vec![data_val, Value::Object(None)]),
        )
        .await?
        .expect("profile id")
        .as_i64()?;
        assert!(id > 0);

        let dumped =
            get_profile_data_native_1(thread.clone(), Parameters::new(vec![Value::Long(id)]))
                .await?
                .expect("dumped");
        assert_eq!(signed_to_bytes(&dumped.as_byte_vec_ref()?), raw_icc);

        // Read header pseudo-tag
        let hdr = get_tag_native(
            thread.clone(),
            Parameters::new(vec![Value::Long(id), Value::Int(IC_SIG_HEAD.cast_signed())]),
        )
        .await?
        .expect("header");
        assert_eq!(hdr.as_byte_vec_ref()?.len(), 128);

        // Missing tag must throw CMMException
        let missing = get_tag_native(
            thread.clone(),
            Parameters::new(vec![
                Value::Long(id),
                Value::Int(u32::from_be_bytes(*b"desc").cast_signed()),
            ]),
        )
        .await;
        assert!(matches!(missing, Err(Error::Throwable(_))));

        // Set a new tag and read it back
        let desc_bytes = b"text\0\0\0\0Ristretto\0".to_vec();
        let desc_val = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(bytes_to_signed(&desc_bytes)),
        )
        .await?;
        let desc_sig = u32::from_be_bytes(*b"desc").cast_signed();
        set_tag_data_native(
            thread.clone(),
            Parameters::new(vec![Value::Long(id), Value::Int(desc_sig), desc_val]),
        )
        .await?;
        let read_back = get_tag_native(
            thread.clone(),
            Parameters::new(vec![Value::Long(id), Value::Int(desc_sig)]),
        )
        .await?
        .expect("desc");
        assert_eq!(signed_to_bytes(&read_back.as_byte_vec_ref()?), desc_bytes);

        // Invalid ICC bytes rejected with CMMException
        let bad_val = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(bytes_to_signed(b"not an icc profile")),
        )
        .await?;
        let bad_res =
            load_profile_native(thread, Parameters::new(vec![bad_val, Value::Object(None)])).await;
        assert!(matches!(bad_res, Err(Error::Throwable(_))));
        Ok(())
    }

    #[tokio::test]
    async fn test_color_convert_gray_identity_and_inplace_java25() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let raw_icc = minimal_gray_icc();
        let data_val = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(bytes_to_signed(&raw_icc)),
        )
        .await?;
        let id = load_profile_native(
            thread.clone(),
            Parameters::new(vec![data_val, Value::Object(None)]),
        )
        .await?
        .expect("id")
        .as_i64()?;

        // PT_GRAY_8 = CHANNELS(1) | BYTES(1) = 0x0009
        let pt_gray_8 = 0x0009i32;
        let ids_val =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![id, id]))
                .await?;
        let trans_id = create_native_transform_1(
            thread.clone(),
            Parameters::new(vec![
                ids_val,
                Value::Int(0),
                Value::Int(pt_gray_8),
                Value::Int(pt_gray_8),
                Value::Object(None),
            ]),
        )
        .await?
        .expect("trans")
        .as_i64()?;
        assert!(trans_id > 0);

        // In-place conversion (`src_data == dst_data`) must not deadlock and must preserve pixels
        let pixels = vec![0u8, 64, 128, 192, 255];
        let buf = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(bytes_to_signed(&pixels)),
        )
        .await?;
        color_convert_2(
            thread,
            Parameters::new(vec![
                Value::Long(trans_id),
                Value::Int(5),
                Value::Int(1),
                Value::Int(0),
                Value::Int(5),
                Value::Int(0),
                Value::Int(5),
                buf.clone(),
                buf.clone(),
                Value::Int(DT_BYTE),
                Value::Int(DT_BYTE),
            ]),
        )
        .await?;
        assert_eq!(signed_to_bytes(&buf.as_byte_vec_ref()?), pixels);
        Ok(())
    }

    #[tokio::test]
    async fn gray_scanlines_preserve_padding_across_short_double_and_int_layouts() -> Result<()> {
        const GRAY: i32 = (3 << 16) | (1 << 3);
        const DOUBLE: i32 = GRAY | (1 << 22);
        const PAD: i16 = 1234;
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let profile = IccProfile::from_bytes(&minimal_gray_icc()).expect("gray profile");
        let id = state(thread.as_ref())?.insert_profile(profile);
        let profiles = Value::new_object(gc, Reference::from(vec![id, id]));
        let samples = [PAD, 0, 16384, PAD, -1, i16::MIN, PAD];
        let short = Value::new_object(gc, Reference::from(samples.to_vec()));
        let doubles = Value::new_object(gc, Reference::from(vec![-2.0f64; 7]));
        let ints = Value::new_object(gc, Reference::from(vec![-777i32; 7]));
        let recovered = Value::new_object(gc, Reference::from(vec![PAD; 7]));
        for (src, src_type, src_format, src_bytes, dst, dst_type, dst_format, dst_bytes) in [
            (
                &short,
                DT_SHORT,
                GRAY | 2,
                2,
                &doubles,
                DT_DOUBLE,
                DOUBLE,
                8,
            ),
            (&doubles, DT_DOUBLE, DOUBLE, 8, &ints, DT_INT, GRAY | 4, 4),
            (
                &ints,
                DT_INT,
                GRAY | 4,
                4,
                &recovered,
                DT_SHORT,
                GRAY | 2,
                2,
            ),
        ] {
            let transform = create_transform_impl(&thread, &profiles, 0, src_format, dst_format)
                .await?
                .expect("transform")
                .as_i64()?;
            color_convert_impl(
                &thread,
                transform,
                2,
                2,
                src_bytes,
                3 * src_bytes,
                dst_bytes,
                3 * dst_bytes,
                src,
                dst,
                src_type,
                dst_type,
            )
            .await?;
        }
        let floating = doubles.as_double_vec_ref()?;
        let unsigned = ints.as_int_vec_ref()?;
        for ((sample, floating), &unsigned) in
            samples.iter().zip(floating.iter()).zip(unsigned.iter())
        {
            if *sample == PAD {
                assert!((floating + 2.0).abs() < f64::EPSILON);
                assert_eq!(unsigned, -777);
            } else {
                let normalized = f64::from(sample.cast_unsigned()) / f64::from(u16::MAX);
                assert!((floating - normalized).abs() < 1e-7);
                assert!(
                    (f64::from(unsigned.cast_unsigned()) / f64::from(u32::MAX) - normalized).abs()
                        < 1e-7
                );
            }
        }
        assert_eq!(&*recovered.as_short_vec_ref()?, &samples);
        Ok(())
    }

    #[tokio::test]
    async fn test_java_colorspace_and_icc_profile_java25() -> Result<()> {
        let (vm, _thread) = crate::test::thread().await?;
        // Test real JDK 25 ColorSpace.getInstance(CS_sRGB) -> toCIEXYZ([1, 1, 1]) == D50
        let srgb = vm
            .invoke(
                "java/awt/color/ColorSpace",
                "getInstance(I)Ljava/awt/color/ColorSpace;",
                &[Value::Int(1000)], // CS_sRGB
            )
            .await?
            .expect("sRGB");
        let white = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![1.0f32, 1.0, 1.0]),
        )
        .await?;
        let srgb_class = srgb.as_object_ref()?.class().name().to_string();
        let xyz = vm
            .invoke(srgb_class, "toCIEXYZ([F)[F", &[srgb, white])
            .await?
            .expect("xyz");
        let xyz_vals = xyz.as_float_vec_ref()?;
        assert!((xyz_vals.first().copied().unwrap_or(0.0) - 0.9642).abs() < 0.01);
        assert!((xyz_vals.get(1).copied().unwrap_or(0.0) - 1.0).abs() < 0.01);
        assert!((xyz_vals.get(2).copied().unwrap_or(0.0) - 0.8249).abs() < 0.01);
        Ok(())
    }

    #[tokio::test]
    #[expect(clippy::too_many_lines)]
    async fn test_lcms_error_paths_and_edge_cases() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let gc = vm.garbage_collector();
        let st = state(thread.as_ref())?;

        // get_profile(0), get_transform(0), remove_transform
        assert!(st.get_profile(0).is_none());
        assert!(st.get_transform(0).is_none());
        let id = st.insert_profile(IccProfile::from_bytes(&minimal_gray_icc()).expect("icc"));

        // create_transform_impl error paths: null ids, empty ids, invalid id, compile error
        assert!(
            create_transform_impl(&thread, &Value::Object(None), 0, 0x0009, 0x0009)
                .await
                .is_err()
        );
        let empty_ids = Value::try_new_object_async(gc, Reference::from(Vec::<i64>::new())).await?;
        assert!(
            create_transform_impl(&thread, &empty_ids, 0, 0x0009, 0x0009)
                .await
                .is_err()
        );
        let bad_ids = Value::try_new_object_async(gc, Reference::from(vec![999_999i64])).await?;
        assert!(
            create_transform_impl(&thread, &bad_ids, 0, 0x0009, 0x0009)
                .await
                .is_err()
        );
        let valid_ids = Value::try_new_object_async(gc, Reference::from(vec![id, id])).await?;
        // Mismatched channel count (3ch RGB format for gray profile) -> compile error
        assert!(
            create_transform_impl(&thread, &valid_ids, 0, (4 << 16) | (3 << 3) | 1, 0x0009)
                .await
                .is_err()
        );

        // create_native_transform_0 with packed int flags (lines 547 & 550)
        // GRAY | CHANNELS(1) | BYTES(4) -> 4-byte gray int-packed
        let gray_int_fmt = (3 << 16) | (1 << 3) | 4;
        let trans_id = create_native_transform_0(
            thread.clone(),
            Parameters::new(vec![
                valid_ids.clone(),
                Value::Int(0),
                Value::Int(gray_int_fmt),
                Value::from(true),
                Value::Int(gray_int_fmt),
                Value::from(true),
                Value::Object(None),
            ]),
        )
        .await?
        .expect("trans")
        .as_i64()?;
        assert!(trans_id > 0);

        // read_array_row & write_array_row error paths: unaligned offsets & unsupported dataType
        let short_arr = Value::try_new_object_async(gc, Reference::from(vec![0i16; 4])).await?;
        let int_arr = Value::try_new_object_async(gc, Reference::from(vec![0i32; 4])).await?;
        let double_arr = Value::try_new_object_async(gc, Reference::from(vec![0.0f64; 4])).await?;
        let byte_arr = Value::try_new_object_async(gc, Reference::from(vec![0i8; 4])).await?;
        let mut scratch = vec![0u8; 16];
        assert!(read_array_row(&short_arr, DT_SHORT, 1, 2, &mut scratch).is_err());
        assert!(read_array_row(&int_arr, DT_INT, 1, 4, &mut scratch).is_err());
        assert!(read_array_row(&double_arr, DT_DOUBLE, 1, 8, &mut scratch).is_err());
        assert!(read_array_row(&byte_arr, 99, 0, 1, &mut scratch).is_err());
        assert!(write_array_row(&short_arr, DT_SHORT, 1, 2, &scratch).is_err());
        assert!(write_array_row(&int_arr, DT_INT, 1, 4, &scratch).is_err());
        assert!(write_array_row(&double_arr, DT_DOUBLE, 1, 8, &scratch).is_err());
        assert!(write_array_row(&byte_arr, 99, 0, 1, &scratch).is_err());

        // color_convert_impl edge cases: null, negative, invalid trans, 0 width, read/write err, preserve_dst_extra
        assert!(
            color_convert_impl(
                &thread,
                trans_id,
                1,
                1,
                0,
                4,
                0,
                4,
                &Value::Object(None),
                &int_arr,
                DT_INT,
                DT_INT
            )
            .await
            .is_err()
        );
        assert!(
            color_convert_impl(
                &thread, trans_id, -1, 1, 0, 4, 0, 4, &int_arr, &int_arr, DT_INT, DT_INT
            )
            .await
            .is_err()
        );
        assert!(
            color_convert_impl(
                &thread, 0, 1, 1, 0, 4, 0, 4, &int_arr, &int_arr, DT_INT, DT_INT
            )
            .await
            .is_err()
        );
        assert_eq!(
            color_convert_impl(
                &thread, trans_id, 0, 1, 0, 4, 0, 4, &int_arr, &int_arr, DT_INT, DT_INT
            )
            .await?,
            None
        );
        // Out-of-bounds read error & write error
        assert!(
            color_convert_impl(
                &thread, trans_id, 1, 1, 100, 4, 0, 4, &int_arr, &int_arr, DT_INT, DT_INT
            )
            .await
            .is_err()
        );
        assert!(
            color_convert_impl(
                &thread, trans_id, 1, 1, 0, 4, 100, 4, &int_arr, &int_arr, DT_INT, DT_INT
            )
            .await
            .is_err()
        );

        // preserve_dst_extra (in has 0 extra, out has 1 extra) -> exercises read_array_row on dst
        let gray_no_extra = (3 << 16) | (1 << 3) | 1;
        let gray_with_extra = (3 << 16) | (1 << 7) | (1 << 3) | 1;
        let extra_trans =
            create_transform_impl(&thread, &valid_ids, 0, gray_no_extra, gray_with_extra)
                .await?
                .expect("extra_trans")
                .as_i64()?;
        // dst out-of-bounds hits line 409-413
        assert!(
            color_convert_impl(
                &thread,
                extra_trans,
                1,
                1,
                0,
                1,
                100,
                2,
                &byte_arr,
                &byte_arr,
                DT_BYTE,
                DT_BYTE
            )
            .await
            .is_err()
        );

        // color_convert_0 / color_convert_1 null checks
        assert!(
            color_convert_0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Object(None),
                    Value::Object(None),
                    Value::Object(None)
                ]),
            )
            .await
            .is_err()
        );
        assert!(
            color_convert_1(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(trans_id),
                    Value::Object(None),
                    Value::Object(None)
                ]),
            )
            .await
            .is_err()
        );

        // remove_transform
        st.remove_transform(trans_id);
        st.remove_transform(extra_trans);
        assert!(st.get_transform(trans_id).is_none());

        // Profile native error paths
        assert!(
            get_profile_data_native_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            get_profile_data_native_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), byte_arr.clone()]),
            )
            .await
            .is_err()
        );
        assert!(
            get_profile_data_native_0(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), byte_arr.clone()]),
            )
            .await
            .is_err()
        );
        assert!(
            get_profile_data_native_1(thread.clone(), Parameters::new(vec![Value::Long(0)]),)
                .await
                .is_err()
        );
        assert_eq!(
            get_profile_id(thread.clone(), Parameters::new(vec![Value::Object(None)]),).await?,
            Some(Value::Object(None))
        );
        assert!(
            get_profile_size_native(thread.clone(), Parameters::new(vec![Value::Long(0)]))
                .await
                .is_err()
        );
        assert!(
            get_tag_native(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Int(0)]),
            )
            .await
            .is_err()
        );
        assert!(
            load_profile_native(
                thread.clone(),
                Parameters::new(vec![Value::Object(None), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        assert!(
            set_tag_data_native(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Int(0), Value::Object(None)]),
            )
            .await
            .is_err()
        );
        let empty_bytes =
            Value::try_new_object_async(gc, Reference::from(Vec::<i8>::new())).await?;
        assert!(
            set_tag_data_native(
                thread.clone(),
                Parameters::new(vec![Value::Long(id), Value::Int(0), empty_bytes]),
            )
            .await
            .is_err()
        );
        assert!(
            set_tag_data_native(
                thread.clone(),
                Parameters::new(vec![Value::Long(0), Value::Int(0), byte_arr.clone()]),
            )
            .await
            .is_err()
        );
        // Writing invalid header tag (IC_SIG_HEAD with 4 bytes) triggers set_tag Err
        assert!(
            set_tag_data_native(
                thread,
                Parameters::new(vec![
                    Value::Long(id),
                    Value::Int(IC_SIG_HEAD.cast_signed()),
                    byte_arr,
                ]),
            )
            .await
            .is_err()
        );
        Ok(())
    }
}
