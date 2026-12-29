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

/// Linux `TIOCGWINSZ` ioctl request constant declared on `CLibrary`.
const JAVA_TIOCGWINSZ: i32 = 21_523;
/// Linux `TIOCSWINSZ` ioctl request constant declared on `CLibrary`.
const JAVA_TIOCSWINSZ: i32 = 21_524;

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

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/linux/CLibraryImpl.initIDs()V",
    Equal(JAVA_21)
)]
pub fn init_ids<T: Thread + 'static>(
    _thread: Arc<T>,
    _parameters: Parameters,
) -> Result<Option<Value>> {
    Ok(None)
}

#[intrinsic_method(
    "jdk/internal/org/jline/terminal/impl/jna/linux/CLibraryImpl.ioctl0(IILjdk/internal/org/jline/terminal/impl/jna/linux/CLibrary$winsize;)V",
    Equal(JAVA_21)
)]
pub async fn ioctl0<T: Thread + 'static>(
    thread: Arc<T>,
    mut parameters: Parameters,
) -> Result<Option<Value>> {
    let winsize = parameters.pop()?;
    let cmd = parameters.pop_int()?;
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
    "jdk/internal/org/jline/terminal/impl/jna/linux/CLibraryImpl.isatty(I)I",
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
    "jdk/internal/org/jline/terminal/impl/jna/linux/CLibraryImpl.tcgetattr(ILjdk/internal/org/jline/terminal/impl/jna/linux/CLibrary$termios;)V",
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
    let (
        input_flags,
        output_flags,
        control_flags,
        local_flags,
        line_discipline,
        in_speed,
        out_speed,
    ) = (
        tio.c_iflag as i32,
        tio.c_oflag as i32,
        tio.c_cflag as i32,
        tio.c_lflag as i32,
        tio.c_line as i8,
        in_baud as i32,
        out_baud as i32,
    );

    let needs_c_cc_array = {
        let object = termios.as_object_ref()?;
        object.value("c_cc")?.is_null()
    };
    let allocated_c_cc = if needs_c_cc_array {
        let vm = thread.vm()?;
        Some(
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 32]))
                .await?,
        )
    } else {
        None
    };

    let c_cc_value = {
        let mut object = termios.as_object_mut()?;
        object.set_value("c_iflag", Value::Int(input_flags))?;
        object.set_value("c_oflag", Value::Int(output_flags))?;
        object.set_value("c_cflag", Value::Int(control_flags))?;
        object.set_value("c_lflag", Value::Int(local_flags))?;
        object.set_value("c_line", Value::from(line_discipline))?;
        object.set_value("c_ispeed", Value::Int(in_speed))?;
        object.set_value("c_ospeed", Value::Int(out_speed))?;
        if let Some(c_cc) = allocated_c_cc {
            object.set_value("c_cc", c_cc.clone())?;
            c_cc
        } else {
            object.value("c_cc")?
        }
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
    "jdk/internal/org/jline/terminal/impl/jna/linux/CLibraryImpl.tcsetattr(IILjdk/internal/org/jline/terminal/impl/jna/linux/CLibrary$termios;)V",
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

    let (
        input_flags,
        output_flags,
        control_flags,
        local_flags,
        line_discipline,
        c_cc_value,
        in_speed,
        out_speed,
    ) = {
        let object = termios.as_object_ref()?;
        (
            object.value("c_iflag")?.as_i32()?,
            object.value("c_oflag")?.as_i32()?,
            object.value("c_cflag")?.as_i32()?,
            object.value("c_lflag")?.as_i32()?,
            object.value("c_line")?.as_i8()?,
            object.value("c_cc")?,
            object.value("c_ispeed")?.as_i32()?,
            object.value("c_ospeed")?.as_i32()?,
        )
    };

    #[expect(unsafe_code)]
    // SAFETY: `libc::termios` is a plain C struct whose zeroed representation is valid.
    let mut tio = unsafe { MaybeUninit::<libc::termios>::zeroed().assume_init() };
    #[expect(clippy::cast_sign_loss)]
    {
        tio.c_iflag = input_flags as libc::tcflag_t;
        tio.c_oflag = output_flags as libc::tcflag_t;
        tio.c_cflag = control_flags as libc::tcflag_t;
        tio.c_lflag = local_flags as libc::tcflag_t;
        tio.c_line = line_discipline as libc::cc_t;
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
    "jdk/internal/org/jline/terminal/impl/jna/linux/CLibraryImpl.ttyname_r(I[BI)V",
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
            // SAFETY: Standard POSIX PTY allocation sequence (`posix_openpt` / `grantpt` /
            // `unlockpt` / `ptsname` / `open`).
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
    async fn test_ioctl0_round_trip_and_errors() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let null_result = ioctl0(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(JAVA_TIOCGWINSZ),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(null_result.is_err());

        let winsize = thread
            .object(
                "jdk.internal.org.jline.terminal.impl.jna.linux.CLibrary$winsize",
                "",
                &[] as &[Value],
            )
            .await?;

        let invalid_cmd = ioctl0(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(-1), Value::Int(0), winsize.clone()]),
        )
        .await;
        assert!(invalid_cmd.is_err());

        let invalid_fd = ioctl0(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Int(-1),
                Value::Int(JAVA_TIOCGWINSZ),
                winsize.clone(),
            ]),
        )
        .await;
        assert!(matches!(
            invalid_fd,
            Err(ristretto_types::Error::Throwable(_))
        ));

        if let Some(pty) = PtyPair::open() {
            {
                let mut ws = winsize.as_object_mut()?;
                ws.set_value("ws_row", Value::from(42i16))?;
                ws.set_value("ws_col", Value::from(132i16))?;
                ws.set_value("ws_xpixel", Value::from(0i16))?;
                ws.set_value("ws_ypixel", Value::from(0i16))?;
            }
            ioctl0(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Int(pty.slave),
                    Value::Int(JAVA_TIOCSWINSZ),
                    winsize.clone(),
                ]),
            )
            .await?;

            let read_back = thread
                .object(
                    "jdk.internal.org.jline.terminal.impl.jna.linux.CLibrary$winsize",
                    "",
                    &[] as &[Value],
                )
                .await?;
            ioctl0(
                thread,
                Parameters::new(vec![
                    Value::Int(pty.slave),
                    Value::Int(JAVA_TIOCGWINSZ),
                    read_back.clone(),
                ]),
            )
            .await?;

            let ws = read_back.as_object_ref()?;
            assert_eq!(42i16, ws.value("ws_row")?.as_i16()?);
            assert_eq!(132i16, ws.value("ws_col")?.as_i16()?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_tcgetattr_and_tcsetattr() -> Result<()> {
        let (_vm, thread) = crate::test::java21_thread().await.expect("thread");
        let null_result = tcgetattr(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(0), Value::Object(None)]),
        )
        .await;
        assert!(null_result.is_err());

        let termios = thread
            .object(
                "jdk.internal.org.jline.terminal.impl.jna.linux.CLibrary$termios",
                "",
                &[] as &[Value],
            )
            .await?;

        let invalid_fd = tcgetattr(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(-1), termios.clone()]),
        )
        .await;
        assert!(matches!(
            invalid_fd,
            Err(ristretto_types::Error::Throwable(_))
        ));

        if let Some(pty) = PtyPair::open() {
            tcgetattr(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(pty.slave), termios.clone()]),
            )
            .await?;

            let original_lflag = termios.as_object_ref()?.value("c_lflag")?.as_i32()?;
            #[expect(clippy::cast_possible_wrap)]
            let echo_bit = libc::ECHO as i32;
            let toggled = original_lflag ^ echo_bit;
            termios
                .as_object_mut()?
                .set_value("c_lflag", Value::Int(toggled))?;

            tcsetattr(
                Arc::clone(&thread),
                Parameters::new(vec![
                    Value::Int(pty.slave),
                    Value::Int(libc::TCSANOW),
                    termios.clone(),
                ]),
            )
            .await?;

            let verify = thread
                .object(
                    "jdk.internal.org.jline.terminal.impl.jna.linux.CLibrary$termios",
                    "",
                    &[] as &[Value],
                )
                .await?;
            tcgetattr(
                thread,
                Parameters::new(vec![Value::Int(pty.slave), verify.clone()]),
            )
            .await?;
            let updated_lflag = verify.as_object_ref()?.value("c_lflag")?.as_i32()?;
            assert_eq!(toggled & echo_bit, updated_lflag & echo_bit);
        }
        Ok(())
    }

    #[tokio::test]
    async fn test_ttyname_r() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await.expect("thread");
        let null_result = ttyname_r(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(0), Value::Object(None), Value::Int(64)]),
        )
        .await;
        assert!(null_result.is_err());

        let buffer =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 64]))
                .await?;
        let invalid_fd = ttyname_r(
            Arc::clone(&thread),
            Parameters::new(vec![Value::Int(-1), buffer.clone(), Value::Int(64)]),
        )
        .await;
        assert!(matches!(
            invalid_fd,
            Err(ristretto_types::Error::Throwable(_))
        ));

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

    #[tokio::test]
    async fn test_termios_and_ttyname_r_extra_error_and_null_c_cc_paths() -> Result<()> {
        let (vm, thread) = crate::test::java21_thread().await.expect("thread");

        // tcsetattr null termios => NPE
        let null_set = tcsetattr(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Int(0),
                Value::Int(libc::TCSANOW),
                Value::Object(None),
            ]),
        )
        .await;
        assert!(null_set.is_err());

        // tcsetattr invalid fd with speeds set => Throwable
        let termios = thread
            .object(
                "jdk.internal.org.jline.terminal.impl.jna.linux.CLibrary$termios",
                "",
                &[] as &[Value],
            )
            .await?;
        {
            let mut obj = termios.as_object_mut()?;
            obj.set_value("c_cc", Value::Object(None))?;
            obj.set_value("c_ispeed", Value::Int(9600))?;
            obj.set_value("c_ospeed", Value::Int(9600))?;
        }
        let bad_fd_set = tcsetattr(
            Arc::clone(&thread),
            Parameters::new(vec![
                Value::Int(-1),
                Value::Int(libc::TCSANOW),
                termios.clone(),
            ]),
        )
        .await;
        assert!(matches!(
            bad_fd_set,
            Err(ristretto_types::Error::Throwable(_))
        ));

        // tcgetattr when c_cc is null allocates new byte[32]
        if let Some(pty) = PtyPair::open() {
            tcgetattr(
                Arc::clone(&thread),
                Parameters::new(vec![Value::Int(pty.slave), termios.clone()]),
            )
            .await?;
            assert!(!termios.as_object_ref()?.value("c_cc")?.is_null());
        }

        // ttyname_r with negative length => IllegalArgumentException
        let buffer =
            Value::try_new_object_async(vm.garbage_collector(), Reference::from(vec![0i8; 8]))
                .await?;
        let neg_len = ttyname_r(
            thread,
            Parameters::new(vec![Value::Int(0), buffer, Value::Int(-1)]),
        )
        .await;
        assert!(neg_len.is_err());
        Ok(())
    }
}
