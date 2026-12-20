use crate::sun::awt::windows::wobjectpeer::Win32AwtState;
use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result};
use std::sync::Arc;

#[intrinsic_method("sun/awt/windows/WDropTargetContextPeerIStream.Available(J)I", Any)]
pub fn available<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let istream = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    let rem = Win32AwtState::try_for_vm(vm.as_ref())
        .and_then(|ws| {
            ws.istreams
                .read()
                .get(&istream)
                .map(|(buf, pos)| i32::try_from(buf.len().saturating_sub(*pos)).unwrap_or(0))
        })
        .unwrap_or(0);
    Ok(Some(Value::Int(rem)))
}

#[intrinsic_method("sun/awt/windows/WDropTargetContextPeerIStream.Close(J)V", Any)]
pub fn close<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let istream = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref()) {
        ws.istreams.write().remove(&istream);
    }
    Ok(None)
}

#[intrinsic_method("sun/awt/windows/WDropTargetContextPeerIStream.Read(J)I", Any)]
pub fn read<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let istream = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some((buf, pos)) = ws.istreams.write().get_mut(&istream)
        && let Some(&byte) = buf.get(*pos)
    {
        *pos += 1;
        return Ok(Some(Value::Int(i32::from(byte))));
    }
    Ok(Some(Value::Int(-1)))
}

#[intrinsic_method("sun/awt/windows/WDropTargetContextPeerIStream.ReadBytes(J[BII)I", Any)]
pub fn read_bytes<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let off = parameters.pop_int()?;
    let buf_val = parameters.pop()?;
    let istream = parameters.pop_long()?;
    let _this = parameters.pop().ok();
    if buf_val.is_null() || len <= 0 || off < 0 {
        return Ok(Some(Value::Int(0)));
    }
    let vm = thread.vm()?;
    if let Some(ws) = Win32AwtState::try_for_vm(vm.as_ref())
        && let Some((src, pos)) = ws.istreams.write().get_mut(&istream)
    {
        let avail = src.len().saturating_sub(*pos);
        if avail == 0 {
            return Ok(Some(Value::Int(-1)));
        }
        let mut dst = buf_val.as_byte_vec_mut()?;
        let start = usize::try_from(off).unwrap_or(0).min(dst.len());
        let want = usize::try_from(len).unwrap_or(0).min(dst.len() - start);
        let n = avail.min(want);
        if let (Some(src_slice), Some(dst_slice)) =
            (src.get(*pos..*pos + n), dst.get_mut(start..start + n))
        {
            for (d, &s) in dst_slice.iter_mut().zip(src_slice.iter()) {
                *d = s.cast_signed();
            }
            *pos += n;
            return Ok(Some(Value::Int(i32::try_from(n).unwrap_or(0))));
        }
    }
    Ok(Some(Value::Int(-1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn test_wdroptargetcontextpeeristream_methods() -> Result<()> {
        let (_vm, thread) = crate::test::thread().await?;
        assert_eq!(
            available(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Int(0))
        );
        assert_eq!(
            read(thread.clone(), Parameters::new(vec![Value::Long(0)]))?,
            Some(Value::Int(-1))
        );
        assert_eq!(
            read_bytes(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(0),
                    Value::Object(None),
                    Value::Int(0),
                    Value::Int(0),
                ]),
            )?,
            Some(Value::Int(0))
        );
        assert_eq!(close(thread, Parameters::new(vec![Value::Long(0)]))?, None);
        Ok(())
    }
}
