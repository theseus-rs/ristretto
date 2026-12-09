#[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
use ristretto_types::handles::FileModeFlags;
use ristretto_types::handles::{FileHandle, HandleManager};
#[cfg(target_os = "wasi")]
use std::io::{Read, Seek, Write};
#[cfg(not(target_family = "wasm"))]
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

#[cfg_attr(
    all(target_family = "wasm", not(target_os = "wasi")),
    expect(
        clippy::needless_pass_by_ref_mut,
        reason = "shared cross-platform read signature takes &mut [u8] for non-wasm backends"
    )
)]
pub(crate) async fn read(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.read(buf).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.read(buf)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &[u8],
) -> std::io::Result<usize> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.write(buf).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.write(buf)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write_all(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &[u8],
) -> std::io::Result<()> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.write_all(buf).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.write_all(buf)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = buf;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn metadata(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<std::fs::Metadata> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        // Tokio may accept a write into its internal buffer before the backing
        // file's metadata reflects the new length. Java FileChannel.size must
        // observe all writes completed through this managed handle.
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush().await?;
        }
        file_handle.file.metadata().await
    }

    #[cfg(target_os = "wasi")]
    {
        if file_handle.mode != FileModeFlags::READ_ONLY {
            file_handle.file.flush()?;
        }
        file_handle.file.metadata()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn seek(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    pos: std::io::SeekFrom,
) -> std::io::Result<u64> {
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    let mut file_handle = file_handles
        .get_mut(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.seek(pos).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.seek(pos)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = pos;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn sync_all(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.sync_all().await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.sync_all()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn sync_data(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.sync_data().await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.sync_data()
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn set_len(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    size: u64,
) -> std::io::Result<()> {
    let file_handle = file_handles
        .get(&fd)
        .await
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;

    #[cfg(not(target_family = "wasm"))]
    {
        file_handle.file.set_len(size).await
    }

    #[cfg(target_os = "wasi")]
    {
        file_handle.file.set_len(size)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        drop(file_handle);
        let _ = size;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn read_at(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &mut [u8],
    offset: u64,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        let mut buf_clone = buf.to_vec();
        let result = tokio::task::spawn_blocking(move || {
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                std_file
                    .read_at(&mut buf_clone, offset)
                    .map(|n| (n, buf_clone))
            }
            #[cfg(target_family = "windows")]
            {
                use std::io::{Seek, SeekFrom};
                use std::os::windows::fs::FileExt;
                let mut std_file = std_file;
                let saved_pos = std_file.stream_position()?;
                let n = std_file.seek_read(&mut buf_clone, offset)?;
                std_file.seek(SeekFrom::Start(saved_pos))?;
                Ok::<_, std::io::Error>((n, buf_clone))
            }
        })
        .await
        .map_err(std::io::Error::other)??;
        let destination = buf
            .get_mut(..result.0)
            .ok_or_else(|| std::io::Error::other("read_at destination buffer too small"))?;
        let source = result
            .1
            .get(..result.0)
            .ok_or_else(|| std::io::Error::other("read_at source buffer too small"))?;
        destination.copy_from_slice(source);
        Ok(result.0)
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::SeekFrom;
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let saved = file_handle.file.stream_position()?;
        file_handle.file.seek(SeekFrom::Start(offset))?;
        let n = file_handle.file.read(buf)?;
        file_handle.file.seek(SeekFrom::Start(saved))?;
        Ok(n)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn write_at(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    buf: &[u8],
    offset: u64,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        let buf_clone = buf.to_vec();
        tokio::task::spawn_blocking(move || {
            #[cfg(target_family = "unix")]
            {
                use std::os::unix::fs::FileExt;
                std_file.write_at(&buf_clone, offset)
            }
            #[cfg(target_family = "windows")]
            {
                use std::io::{Seek, SeekFrom};
                use std::os::windows::fs::FileExt;
                let mut std_file = std_file;
                let saved_pos = std_file.stream_position()?;
                let n = std_file.seek_write(&buf_clone, offset)?;
                std_file.seek(SeekFrom::Start(saved_pos))?;
                Ok(n)
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::SeekFrom;
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let saved = file_handle.file.stream_position()?;
        file_handle.file.seek(SeekFrom::Start(offset))?;
        let n = file_handle.file.write(buf)?;
        file_handle.file.seek(SeekFrom::Start(saved))?;
        Ok(n)
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, buf, offset);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

pub(crate) async fn readv(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    #[cfg_attr(
        all(target_family = "wasm", not(target_os = "wasi")),
        expect(unused_mut)
    )]
    mut chunks: Vec<Vec<u8>>,
) -> std::io::Result<(usize, Vec<Vec<u8>>)> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        tokio::task::spawn_blocking(move || {
            use std::io::Read;
            let mut std_file = std_file;

            #[cfg(target_family = "unix")]
            let total = {
                use std::io::IoSliceMut;
                let mut buffers = chunks
                    .iter_mut()
                    .map(|chunk| IoSliceMut::new(chunk))
                    .collect::<Vec<_>>();
                loop {
                    match std_file.read_vectored(&mut buffers) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        result => break result?,
                    }
                }
            };

            // Windows has no general-purpose file readv operation. Read once into a
            // contiguous staging buffer so pipes retain single-operation semantics,
            // then scatter only the bytes actually returned by the host.
            #[cfg(windows)]
            let total = {
                let capacity = chunks.iter().try_fold(0usize, |total, chunk| {
                    total.checked_add(chunk.len()).ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            "readv buffer size overflow",
                        )
                    })
                })?;
                let mut buffer = vec![0; capacity];
                let total = loop {
                    match std_file.read(&mut buffer) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        result => break result?,
                    }
                };
                let mut copied = 0;
                for chunk in &mut chunks {
                    let remaining = total.saturating_sub(copied);
                    let to_copy = remaining.min(chunk.len());
                    if to_copy == 0 {
                        break;
                    }
                    let destination = chunk.get_mut(..to_copy).ok_or_else(|| {
                        std::io::Error::other("readv destination range out of bounds")
                    })?;
                    let source = buffer
                        .get(copied..copied + to_copy)
                        .ok_or_else(|| std::io::Error::other("readv source range out of bounds"))?;
                    destination.copy_from_slice(source);
                    copied += to_copy;
                }
                total
            };
            Ok((total, chunks))
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::IoSliceMut;
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let total = {
            let mut buffers = chunks
                .iter_mut()
                .map(|chunk| IoSliceMut::new(chunk))
                .collect::<Vec<_>>();
            loop {
                match file_handle.file.read_vectored(&mut buffers) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    result => break result?,
                }
            }
        };
        Ok((total, chunks))
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, chunks);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

#[cfg_attr(
    all(not(test), target_family = "wasm", not(target_os = "wasi")),
    expect(clippy::unused_async)
)]
pub(crate) async fn writev(
    file_handles: &HandleManager<i64, FileHandle>,
    fd: i64,
    chunks: Vec<Vec<u8>>,
) -> std::io::Result<usize> {
    #[cfg(not(target_family = "wasm"))]
    {
        let file_handle = file_handles
            .get(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let std_file = file_handle.file.try_clone().await?.into_std().await;
        drop(file_handle);
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            let mut std_file = std_file;

            #[cfg(target_family = "unix")]
            let buffers = chunks
                .iter()
                .map(|chunk| std::io::IoSlice::new(chunk))
                .collect::<Vec<_>>();

            // Windows has no general-purpose file writev operation. Coalescing the
            // slices preserves a single host write for pipes and its partial count.
            #[cfg(windows)]
            let buffer = chunks.concat();
            #[cfg(windows)]
            let buffers = [std::io::IoSlice::new(&buffer)];

            loop {
                match std_file.write_vectored(&buffers) {
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    result => break result,
                }
            }
        })
        .await
        .map_err(std::io::Error::other)?
    }

    #[cfg(target_os = "wasi")]
    {
        use std::io::IoSlice;
        let mut file_handle = file_handles
            .get_mut(&fd)
            .await
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "bad fd"))?;
        let buffers = chunks
            .iter()
            .map(|chunk| IoSlice::new(chunk))
            .collect::<Vec<_>>();
        loop {
            match file_handle.file.write_vectored(&buffers) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => break result,
            }
        }
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    {
        let _ = (file_handles, fd, chunks);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "file I/O not supported on this platform",
        ))
    }
}

#[cfg(target_os = "windows")]
pub(crate) async fn read_at_file(
    file: tokio::fs::File,
    mut buffer: Vec<u8>,
    offset: u64,
) -> std::io::Result<(usize, Vec<u8>)> {
    let std_file = file.into_std().await;
    tokio::task::spawn_blocking(move || {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::FileExt;
        let mut std_file = std_file;
        let saved_pos = std_file.stream_position()?;
        let bytes_read = std_file.seek_read(&mut buffer, offset)?;
        std_file.seek(SeekFrom::Start(saved_pos))?;
        Ok((bytes_read, buffer))
    })
    .await
    .map_err(std::io::Error::other)?
}

#[cfg(target_os = "windows")]
pub(crate) async fn write_at_file(
    file: tokio::fs::File,
    data: Vec<u8>,
    offset: u64,
) -> std::io::Result<usize> {
    let std_file = file.into_std().await;
    tokio::task::spawn_blocking(move || {
        use std::io::{Seek, SeekFrom};
        use std::os::windows::fs::FileExt;
        let mut std_file = std_file;
        let saved_pos = std_file.stream_position()?;
        let bytes_written = std_file.seek_write(&data, offset)?;
        std_file.seek(SeekFrom::Start(saved_pos))?;
        Ok(bytes_written)
    })
    .await
    .map_err(std::io::Error::other)?
}
