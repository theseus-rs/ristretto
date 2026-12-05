use ristretto_classfile::JAVA_21;
use ristretto_classfile::VersionSpecification::Equal;
use ristretto_classloader::{Reference, Value};
use ristretto_macros::intrinsic_method;
use ristretto_types::JavaError::{
    IllegalArgumentException, NullPointerException, UnsupportedOperationException,
};
use ristretto_types::{Parameters, Result, Thread, VM};
use std::io::Error;
use std::mem::MaybeUninit;
use std::sync::Arc;

/// macOS `TIOCGWINSZ` ioctl request constant declared on `CLibrary`.
const JAVA_TIOCGWINSZ: i64 = 0x4008_7468;
/// macOS `TIOCSWINSZ` ioctl request constant declared on `CLibrary`.
const JAVA_TIOCSWINSZ: i64 = 0x8008_7467;
/// Control character array length on macOS (`NCCS`).
const OSX_NCCS: usize = 20;

fn last_errno() -> i32 {
    Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

async fn throw_last_error<T: Thread + 'static>(
    thread: &Arc<T>,
    errno: i32,
) -> ristretto_types::Error {
    match thread
        .object(
            "jdk.internal.org.jline.terminal.impl.jna.LastErrorException",
            "J",
            &[Value::Long(i64::from(errno))],
        )
        .await
    {
        Ok(exception) => ristretto_types::Error::Throwable(exception),
        Err(error) => error,
    }
}

async fn set_native_long_field<T: Thread + 'static>(
    thread: &Arc<T>,
    termios: &Value,
    field_name: &str,
    value: i64,
) -> Result<()> {
    let existing = {
        let object = termios.as_object_ref()?;
        object.value(field_name)?
    };
    if existing.is_null() {
        let native_long = thread
            .object(
                "jdk.internal.org.jline.terminal.impl.jna.osx.NativeLong",
                "J",
                &[Value::Long(value)],
            )
            .await?;
        let mut object = termios.as_object_mut()?;
        object.set_value(field_name, native_long)?;
    } else {
        let mut native_long = existing.as_object_mut()?;
        native_long.set_value("value", Value::Long(value))?;
    }
    Ok(())
}

fn get_native_long_field(termios: &Value, field_name: &str) -> Result<i64> {
    let field = {
        let object = termios.as_object_ref()?;
        object.value(field_name)?
    };
    if field.is_null() {
        return Ok(0);
    }
    let native_long = field.as_object_ref()?;
    Ok(native_long.value("value")?.as_i64()?)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/osx/CLibraryImpl.initIDs()V",
    Equal(JAVA_21)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/osx/CLibraryImpl.ioctl0(IJLjdk/internal/org/jline/terminal/impl/jna/osx/CLibrary$winsize;)V",
    Equal(JAVA_21)
)]
pub async fn ioctl_0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let winsize = parameters.pop()?;
    let cmd = parameters.pop_long()?;
    let fd = parameters.pop_int()?;

    if winsize.is_null() {
        return Err(NullPointerException(Some("winsize is null".to_string())).into());
    }

    match cmd {
        JAVA_TIOCGWINSZ => {
            let mut ws = MaybeUninit::<libc::winsize>::zeroed();
            #[expect(unsafe_code)]
            // SAFETY: `ws` points to valid writable `libc::winsize` storage for `TIOCGWINSZ`.
            let rc = unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, ws.as_mut_ptr()) };
            if rc != 0 {
                return Err(throw_last_error(&thread, last_errno()).await);
            }
            #[expect(unsafe_code)]
            // SAFETY: `ioctl(TIOCGWINSZ)` succeeded and initialized `ws`.
            let ws = unsafe { ws.assume_init() };
            #[expect(clippy::cast_possible_wrap)]
            let (rows, cols, pixel_width, pixel_height) = (
                ws.ws_row as i16,
                ws.ws_col as i16,
                ws.ws_xpixel as i16,
                ws.ws_ypixel as i16,
            );
            let mut object = winsize.as_object_mut()?;
            object.set_value("ws_row", Value::from(rows))?;
            object.set_value("ws_col", Value::from(cols))?;
            object.set_value("ws_xpixel", Value::from(pixel_width))?;
            object.set_value("ws_ypixel", Value::from(pixel_height))?;
            Ok(None)
        }
        JAVA_TIOCSWINSZ => {
            let (rows, cols, pixel_width, pixel_height) = {
                let object = winsize.as_object_ref()?;
                (
                    object.value("ws_row")?.as_i16()?,
                    object.value("ws_col")?.as_i16()?,
                    object.value("ws_xpixel")?.as_i16()?,
                    object.value("ws_ypixel")?.as_i16()?,
                )
            };
            #[expect(clippy::cast_sign_loss)]
            let ws = libc::winsize {
                ws_row: rows as u16,
                ws_col: cols as u16,
                ws_xpixel: pixel_width as u16,
                ws_ypixel: pixel_height as u16,
            };
            #[expect(unsafe_code)]
            // SAFETY: `&raw const ws` points to a valid initialized `libc::winsize` for `TIOCSWINSZ`.
            let rc = unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &raw const ws) };
            if rc != 0 {
                return Err(throw_last_error(&thread, last_errno()).await);
            }
            Ok(None)
        }
        _ => Err(UnsupportedOperationException(format!("Command: {cmd}, not supported.")).into()),
    }
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/osx/CLibraryImpl.isatty(I)I",
    Equal(JAVA_21)
)]
pub fn isatty<T: Thread + 'static>(
    _thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let fd = parameters.pop_int()?;
    #[expect(unsafe_code)]
    // SAFETY: `libc::isatty` is safe to call with any integer file descriptor.
    let result = unsafe { libc::isatty(fd) };
    Ok(Some(Value::Int(result)))
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/osx/CLibraryImpl.tcgetattr(ILjdk/internal/org/jline/terminal/impl/jna/osx/CLibrary$termios;)V",
    Equal(JAVA_21)
)]
pub async fn tcgetattr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let termios = parameters.pop()?;
    let fd = parameters.pop_int()?;

    if termios.is_null() {
        return Err(NullPointerException(Some("termios is null".to_string())).into());
    }

    let mut tio = MaybeUninit::<libc::termios>::zeroed();
    #[expect(unsafe_code)]
    // SAFETY: `tio` points to valid writable `libc::termios` storage.
    let rc = unsafe { libc::tcgetattr(fd, tio.as_mut_ptr()) };
    if rc != 0 {
        return Err(throw_last_error(&thread, last_errno()).await);
    }
    #[expect(unsafe_code)]
    // SAFETY: `tcgetattr` succeeded and initialized `tio`.
    let tio = unsafe { tio.assume_init() };
    #[expect(unsafe_code)]
    // SAFETY: `tio` is an initialized `libc::termios`.
    let (in_baud, out_baud) = unsafe {
        (
            libc::cfgetispeed(&raw const tio),
            libc::cfgetospeed(&raw const tio),
        )
    };

    #[expect(clippy::cast_possible_wrap)]
    let (input_flags, output_flags, control_flags, local_flags, in_speed, out_speed) = (
        tio.c_iflag as i64,
        tio.c_oflag as i64,
        tio.c_cflag as i64,
        tio.c_lflag as i64,
        in_baud as i64,
        out_baud as i64,
    );

    set_native_long_field(&thread, &termios, "c_iflag", input_flags).await?;
    set_native_long_field(&thread, &termios, "c_oflag", output_flags).await?;
    set_native_long_field(&thread, &termios, "c_cflag", control_flags).await?;
    set_native_long_field(&thread, &termios, "c_lflag", local_flags).await?;
    set_native_long_field(&thread, &termios, "c_ispeed", in_speed).await?;
    set_native_long_field(&thread, &termios, "c_ospeed", out_speed).await?;

    let needs_c_cc_array = {
        let object = termios.as_object_ref()?;
        object.value("c_cc")?.is_null()
    };
    let c_cc_value = if needs_c_cc_array {
        let vm = thread.vm()?;
        let array = Value::try_new_object_async(
            vm.garbage_collector(),
            Reference::from(vec![0i8; OSX_NCCS]),
        )
        .await?;
        termios.as_object_mut()?.set_value("c_cc", array.clone())?;
        array
    } else {
        termios.as_object_ref()?.value("c_cc")?
    };

    let mut c_cc_bytes = c_cc_value.as_byte_vec_mut()?;
    for (dst, src) in c_cc_bytes.iter_mut().zip(tio.c_cc.iter()) {
        #[expect(clippy::cast_possible_wrap)]
        {
            *dst = *src as i8;
        }
    }

    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/osx/CLibraryImpl.tcsetattr(IILjdk/internal/org/jline/terminal/impl/jna/osx/CLibrary$termios;)V",
    Equal(JAVA_21)
)]
pub async fn tcsetattr<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let termios = parameters.pop()?;
    let cmd = parameters.pop_int()?;
    let fd = parameters.pop_int()?;

    if termios.is_null() {
        return Err(NullPointerException(Some("termios is null".to_string())).into());
    }

    let input_flags = get_native_long_field(&termios, "c_iflag")?;
    let output_flags = get_native_long_field(&termios, "c_oflag")?;
    let control_flags = get_native_long_field(&termios, "c_cflag")?;
    let local_flags = get_native_long_field(&termios, "c_lflag")?;
    let in_speed = get_native_long_field(&termios, "c_ispeed")?;
    let out_speed = get_native_long_field(&termios, "c_ospeed")?;
    let c_cc_value = termios.as_object_ref()?.value("c_cc")?;

    #[expect(unsafe_code)]
    // SAFETY: `libc::termios` is a plain C struct whose zeroed representation is valid.
    let mut tio = unsafe { MaybeUninit::<libc::termios>::zeroed().assume_init() };
    #[expect(clippy::cast_sign_loss)]
    {
        tio.c_iflag = input_flags as libc::tcflag_t;
        tio.c_oflag = output_flags as libc::tcflag_t;
        tio.c_cflag = control_flags as libc::tcflag_t;
        tio.c_lflag = local_flags as libc::tcflag_t;
    }

    if !c_cc_value.is_null() {
        let c_cc_bytes = c_cc_value.as_byte_vec_ref()?;
        for (dst, src) in tio.c_cc.iter_mut().zip(c_cc_bytes.iter()) {
            #[expect(clippy::cast_sign_loss)]
            {
                *dst = *src as libc::cc_t;
            }
        }
    }

    #[expect(clippy::cast_sign_loss)]
    {
        if in_speed != 0 {
            #[expect(unsafe_code)]
            // SAFETY: `tio` is an initialized `libc::termios`.
            let _ = unsafe { libc::cfsetispeed(&raw mut tio, in_speed as libc::speed_t) };
        }
        if out_speed != 0 {
            #[expect(unsafe_code)]
            // SAFETY: `tio` is an initialized `libc::termios`.
            let _ = unsafe { libc::cfsetospeed(&raw mut tio, out_speed as libc::speed_t) };
        }
    }

    #[expect(unsafe_code)]
    // SAFETY: `&raw const tio` points to a valid initialized `libc::termios`.
    let rc = unsafe { libc::tcsetattr(fd, cmd, &raw const tio) };
    if rc != 0 {
        return Err(throw_last_error(&thread, last_errno()).await);
    }
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/osx/CLibraryImpl.ttyname_r(I[BI)V",
    Equal(JAVA_21)
)]
pub async fn ttyname_r<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let len = parameters.pop_int()?;
    let buf = parameters.pop()?;
    let fd = parameters.pop_int()?;

    if buf.is_null() {
        return Err(NullPointerException(Some("buf is null".to_string())).into());
    }
    let Ok(len) = usize::try_from(len) else {
        return Err(IllegalArgumentException(format!("Negative buffer length: {len}")).into());
    };

    let buf_len = {
        let bytes = buf.as_byte_vec_ref()?;
        bytes.len()
    };
    let effective_len = len.min(buf_len);
    let mut raw_buf = vec![0u8; effective_len];

    #[expect(unsafe_code)]
    // SAFETY: `raw_buf` provides `effective_len` writable bytes for `libc::ttyname_r`.
    let rc = unsafe {
        libc::ttyname_r(
            fd,
            raw_buf.as_mut_ptr().cast::<libc::c_char>(),
            effective_len,
        )
    };
    if rc != 0 {
        return Err(throw_last_error(&thread, rc).await);
    }

    let mut bytes = buf.as_byte_vec_mut()?;
    for (dst, src) in bytes.iter_mut().zip(raw_buf.iter()) {
        #[expect(clippy::cast_possible_wrap)]
        {
            *dst = *src as i8;
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    struct PtyPair {
        master: i32,
        slave: i32,
    }

    impl PtyPair {
        #[expect(unsafe_code)]
        fn open() -> Option<Self> {
            // SAFETY: Standard POSIX PTY allocation sequence.
            unsafe {
                let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
                if master < 0 {
                    return None;
                }
                if libc::grantpt(master) != 0 || libc::unlockpt(master) != 0 {
                    libc::close(master);
                    return None;
                }
                let name = libc::ptsname(master);
                if name.is_null() {
                    libc::close(master);
                    return None;
                }
                let slave = libc::open(name, libc::O_RDWR | libc::O_NOCTTY);
                if slave < 0 {
                    libc::close(master);
                    return None;
                }
                Some(Self { master, slave })
            }
        }
    }

    impl Drop for PtyPair {
        #[expect(unsafe_code)]
        fn drop(&mut self) {
            // SAFETY: Both descriptors were opened in `PtyPair::open` and are owned by `self`.
            unsafe {
                libc::close(self.slave);
                libc::close(self.master);
            }
        }
    }

    #[tokio::test]
    async fn test_init_ids() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let result = init_ids(thread, Parameters::default())?;
        assert_eq!(None, result);
        Ok(())
    }

    #[tokio::test]
    async fn test_isatty() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let invalid = isatty(Arc::clone(&thread), Parameters::new(vec![Value::Int(-1)]))?
            .expect("isatty")
            .as_i32()?;
        assert_eq!(0, invalid);

        if let Some(pty) = PtyPair::open() {
            let valid = isatty(thread, Parameters::new(vec![Value::Int(pty.slave)]))?
                .expect("isatty")
                .as_i32()?;
            assert_eq!(1, valid);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ioctl_0() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let winsize = thread
            .object(
                "jdk.internal.org.jline.terminal.impl.jna.osx.CLibrary$winsize",
                "",
                &[] as &[Value],
            )
            .await?;

        let invalid = ioctl_0(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Int(-1),
                Value::Long(JAVA_TIOCGWINSZ),
                winsize.clone(),
            ]),
        )
        .await;
        assert!(matches!(invalid, Err(ristretto_types::Error::Throwable(_))));

        if let Some(pty) = PtyPair::open() {
            {
                let mut ws = winsize.as_object_mut()?;
                ws.set_value("ws_row", Value::from(30i16))?;
                ws.set_value("ws_col", Value::from(100i16))?;
            }
            ioctl_0(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Int(pty.slave),
                    Value::Long(JAVA_TIOCSWINSZ),
                    winsize.clone(),
                ]),
            )
            .await?;

            let read_back = thread
                .object(
                    "jdk.internal.org.jline.terminal.impl.jna.osx.CLibrary$winsize",
                    "",
                    &[] as &[Value],
                )
                .await?;
            ioctl_0(
                thread,
                Parameters::new(vec![
                    Value::Int(pty.slave),
                    Value::Long(JAVA_TIOCGWINSZ),
                    read_back.clone(),
                ]),
            )
            .await?;

            let ws = read_back.as_object_ref()?;
            assert_eq!(30i16, ws.value("ws_row")?.as_i16()?);
            assert_eq!(100i16, ws.value("ws_col")?.as_i16()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_tcgetattr_and_tcsetattr() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let termios = thread
            .object(
                "jdk.internal.org.jline.terminal.impl.jna.osx.CLibrary$termios",
                "",
                &[] as &[Value],
            )
            .await?;

        let invalid = tcgetattr(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(-1), termios.clone()]),
        )
        .await;
        assert!(matches!(invalid, Err(ristretto_types::Error::Throwable(_))));

        if let Some(pty) = PtyPair::open() {
            tcgetattr(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(pty.slave), termios.clone()]),
            )
            .await?;
            tcsetattr(
                thread,
                Parameters::new(vec![
                    Value::Int(pty.slave),
                    Value::Int(libc::TCSANOW),
                    termios,
                ]),
            )
            .await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ttyname_r() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await.expect("thread");
        let buffer =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 64]))
                .await?;
        let invalid = ttyname_r(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(-1), buffer.clone(), Value::Int(64)]),
        )
        .await;
        assert!(matches!(invalid, Err(ristretto_types::Error::Throwable(_))));

        if let Some(pty) = PtyPair::open() {
            ttyname_r(
                thread,
                Parameters::new(vec![Value::Int(pty.slave), buffer.clone(), Value::Int(64)]),
            )
            .await?;
            let bytes = buffer.as_byte_vec_ref()?;
            #[expect(clippy::cast_sign_loss)]
            let raw: Vec<u8> = bytes.iter().map(|b| *b as u8).collect();
            let name = CStr::from_bytes_until_nul(&raw)
                .expect("cstr")
                .to_str()
                .expect("utf8");
            assert!(name.starts_with("/dev/"), "unexpected ttyname: {name}");
        }
        Ok(())
    }
}
