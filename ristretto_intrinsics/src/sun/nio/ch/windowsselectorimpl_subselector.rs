use ristretto_classfile::VersionSpecification::Any;
use ristretto_classloader::Value;
use ristretto_macros::intrinsic_method;
use ristretto_types::Error::InternalError;
use ristretto_types::JavaError;
use ristretto_types::Thread;
use ristretto_types::{Parameters, Result, VM};
use std::sync::Arc;
use windows_sys::Win32::Networking::WinSock::{
    FD_SET, POLLIN, POLLOUT, SOCKET, SOCKET_ERROR, TIMEVAL, WSAGetLastError, select,
};

const JAVA_POLLIN: i16 = POLLIN;
const JAVA_POLLOUT: i16 = POLLOUT;
const MAX_SELECTABLE_FDS: usize = 1024;
const POLLFD_SIZE: i64 = 8;
const POLLFD_EVENTS_OFFSET: i64 = 4;

// Winsock's fd_set layout has a caller-defined FD_SETSIZE. OpenJDK uses 1024 sockets
// per subselector, whereas the Windows bindings use the header default of 64.
#[repr(C)]
struct DescriptorSet {
    count: u32,
    sockets: [SOCKET; MAX_SELECTABLE_FDS],
}

impl DescriptorSet {
    fn empty() -> Self {
        Self {
            count: 0,
            sockets: [0; MAX_SELECTABLE_FDS],
        }
    }

    fn insert(&mut self, socket: SOCKET) -> Result<()> {
        let slot = self
            .sockets
            .get_mut(usize::try_from(self.count)?)
            .ok_or_else(|| io_exception("select", "too many sockets"))?;
        *slot = socket;
        self.count += 1;
        Ok(())
    }

    fn contains(&self, socket: SOCKET) -> bool {
        self.sockets
            .get(..self.count as usize)
            .is_some_and(|ready| ready.contains(&socket))
    }
}

fn io_exception(operation: &str, error: impl std::fmt::Display) -> ristretto_types::Error {
    JavaError::IoException(format!("{operation} failed: {error}")).into()
}

fn set_fd_array(array: &Value, descriptors: &[i32]) -> Result<()> {
    let mut values = array.as_int_vec_mut()?;
    let required = descriptors
        .len()
        .checked_add(1)
        .ok_or_else(|| InternalError("selector descriptor count overflow".to_string()))?;
    if values.len() < required {
        return Err(InternalError(format!(
            "selector result array too small: need {required}, have {}",
            values.len()
        )));
    }
    let (count, values) = values
        .split_first_mut()
        .ok_or_else(|| InternalError("selector result array is empty".to_string()))?;
    *count = i32::try_from(descriptors.len())?;
    let destination = values.get_mut(..descriptors.len()).ok_or_else(|| {
        InternalError("selector result array changed while filling results".to_string())
    })?;
    destination.copy_from_slice(descriptors);
    Ok(())
}

#[expect(unsafe_code)]
fn select_sockets(
    sockets: &[(i32, i16, SOCKET)],
    timeout: i64,
) -> Result<(Vec<i32>, Vec<i32>, Vec<i32>)> {
    let mut read = DescriptorSet::empty();
    let mut write = DescriptorSet::empty();
    let mut except = DescriptorSet::empty();
    for &(_, interests, socket) in sockets {
        if interests & JAVA_POLLIN != 0 {
            read.insert(socket)?;
        }
        if interests & JAVA_POLLOUT != 0 {
            write.insert(socket)?;
        }
        except.insert(socket)?;
    }
    let interval = TIMEVAL {
        tv_sec: i32::try_from(timeout / 1000).unwrap_or(i32::MAX),
        tv_usec: i32::try_from(timeout % 1000)? * 1000,
    };
    let timeout_ptr = if timeout < 0 {
        std::ptr::null()
    } else {
        &raw const interval
    };
    // SAFETY: each set has the Winsock fd_set header and room for every registered
    // socket. select reads and writes those sets only for the duration of this call.
    let result = unsafe {
        select(
            0,
            (&raw mut read).cast::<FD_SET>(),
            (&raw mut write).cast::<FD_SET>(),
            (&raw mut except).cast::<FD_SET>(),
            timeout_ptr,
        )
    };
    if result == SOCKET_ERROR {
        // SAFETY: reads the calling thread's Winsock error immediately after select.
        let error = unsafe { WSAGetLastError() };
        return Err(io_exception(
            "select",
            std::io::Error::from_raw_os_error(error),
        ));
    }
    let mut readable = Vec::new();
    let mut writable = Vec::new();
    let mut exceptional = Vec::new();
    for &(fd, _, socket) in sockets {
        if read.contains(socket) {
            readable.push(fd);
        }
        if write.contains(socket) {
            writable.push(fd);
        }
        if except.contains(socket) {
            exceptional.push(fd);
        }
    }
    Ok((readable, writable, exceptional))
}

#[intrinsic_method("sun/nio/ch/WindowsSelectorImpl$SubSelector.poll0(JI[I[I[IJJ)I", Any)]
pub async fn poll0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let _fds_buffer = parameters.pop_long()?;
    let timeout = parameters.pop_long()?;
    let except_fds = Value::Object(parameters.pop_reference()?);
    let write_fds = Value::Object(parameters.pop_reference()?);
    let read_fds = Value::Object(parameters.pop_reference()?);
    let num_fds = parameters.pop_int()?;
    let poll_address = parameters.pop_long()?;
    if num_fds < 0 || usize::try_from(num_fds)? > MAX_SELECTABLE_FDS {
        return Err(io_exception("select", "invalid descriptor count"));
    }
    if num_fds == 0 {
        set_fd_array(&read_fds, &[])?;
        set_fd_array(&write_fds, &[])?;
        set_fd_array(&except_fds, &[])?;
        return Ok(Some(Value::Int(0)));
    }

    let vm = thread.vm()?;
    let mut sockets = Vec::with_capacity(usize::try_from(num_fds)?);
    for index in 0..num_fds {
        let entry_address = poll_address
            .checked_add(i64::from(index) * POLLFD_SIZE)
            .ok_or_else(|| InternalError("selector poll address overflow".to_string()))?;
        let fd = vm
            .native_memory()
            .read_i32(entry_address)
            .ok_or_else(|| io_exception("select", "invalid poll array"))?;
        let events = vm
            .native_memory()
            .read_i16(entry_address + POLLFD_EVENTS_OFFSET)
            .ok_or_else(|| io_exception("select", "invalid poll array"))?;
        let handle = vm
            .socket_handles()
            .get(&fd)
            .await
            .ok_or_else(|| io_exception("select", format!("invalid socket {fd}")))?;
        sockets.push((
            fd,
            events,
            usize::try_from(handle.socket_type.raw_socket())?,
        ));
    }

    let (readable, writable, exceptional) =
        tokio::task::spawn_blocking(move || select_sockets(&sockets, timeout))
            .await
            .map_err(|error| InternalError(format!("select worker failed: {error}")))??;
    set_fd_array(&read_fds, &readable)?;
    set_fd_array(&write_fds, &writable)?;
    set_fd_array(&except_fds, &exceptional)?;
    Ok(Some(Value::Int(0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_classloader::Reference;
    use ristretto_types::handles::{SocketHandle, SocketType};
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn test_poll0() {
        let (vm, thread) = crate::test::thread().await.expect("thread");
        let new_array =
            || Value::new_object(vm.garbage_collector(), Reference::IntArray(vec![99; 1]));
        let read = new_array();
        let write = new_array();
        let except = new_array();
        let result = poll0(
            thread,
            Parameters::new(vec![
                Value::Long(0),
                Value::Int(0),
                read.clone(),
                write.clone(),
                except.clone(),
                Value::Long(0),
                Value::Long(0),
            ]),
        )
        .await
        .expect("poll0");
        assert_eq!(Some(Value::Int(0)), result);
        assert_eq!(&[0], read.as_int_vec_ref().expect("read").as_ref());
        assert_eq!(&[0], write.as_int_vec_ref().expect("write").as_ref());
        assert_eq!(&[0], except.as_int_vec_ref().expect("except").as_ref());
    }

    #[tokio::test]
    async fn test_poll0_reports_readable_socket() -> Result<()> {
        let (vm, thread) = crate::test::thread().await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let connect = tokio::spawn(tokio::net::TcpStream::connect(address));
        let (accepted, _) = listener.accept().await?;
        let accepted = Arc::new(accepted);
        let mut client = connect.await.map_err(std::io::Error::other)??;
        let fd = 4_242;
        vm.socket_handles()
            .insert(
                fd,
                SocketHandle::new(SocketType::TcpStream(accepted.clone())),
            )
            .await?;
        client.write_all(b"ready").await?;
        client.shutdown().await?;

        let poll_address = vm
            .native_memory()
            .allocate(8)
            .expect("native memory allocation");
        vm.native_memory().write_i32(poll_address, fd);
        vm.native_memory()
            .write_i16(poll_address + POLLFD_EVENTS_OFFSET, JAVA_POLLIN);
        let new_array =
            || Value::new_object(vm.garbage_collector(), Reference::IntArray(vec![0; 2]));
        let read = new_array();
        let write = new_array();
        let except = new_array();
        // An orderly shutdown remains readable after all queued bytes have been consumed.
        for expected in [b"ready".as_slice(), b"".as_slice()] {
            let result = poll0(
                thread.clone(),
                Parameters::new(vec![
                    Value::Long(poll_address),
                    Value::Int(1),
                    read.clone(),
                    write.clone(),
                    except.clone(),
                    Value::Long(5_000),
                    Value::Long(0),
                ]),
            )
            .await?;
            assert_eq!(Some(Value::Int(0)), result);
            assert_eq!(&[1, fd], read.as_int_vec_ref()?.as_ref());
            assert_eq!(&[0, 0], write.as_int_vec_ref()?.as_ref());
            assert_eq!(&[0, 0], except.as_int_vec_ref()?.as_ref());
            accepted.readable().await?;
            let mut buffer = [0; 5];
            let count = accepted.try_read(&mut buffer)?;
            assert_eq!(buffer.get(..count), Some(expected));
        }
        vm.native_memory().free(poll_address);
        Ok(())
    }
}
