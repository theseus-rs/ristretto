//! Real OS memory-mapped file backing (`mmap` on Unix, `MapViewOfFile` on Windows) for
//! [`ristretto_types::NativeMemory`].

use crate::java::nio::mapped_regions::MapMode;
use ristretto_types::NativeBacking;
use std::io;
#[cfg(target_has_atomic = "64")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, Ordering};

/// Returns the operating system's memory-mapping allocation granularity in bytes (OS page size on
/// Unix, `dwAllocationGranularity` on Windows).
#[must_use]
pub(crate) fn allocation_granularity() -> usize {
    #[cfg(unix)]
    {
        #[expect(unsafe_code, reason = "query OS memory page size via POSIX sysconf")]
        // SAFETY: `sysconf(_SC_PAGESIZE)` takes no pointers and is thread-safe.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(page_size)
            .ok()
            .filter(|&size| size > 0)
            .unwrap_or(4096)
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
        let mut info = std::mem::MaybeUninit::<SYSTEM_INFO>::zeroed();
        #[expect(
            unsafe_code,
            reason = "query Windows allocation granularity via GetSystemInfo"
        )]
        // SAFETY: `info.as_mut_ptr()` points to writable `SYSTEM_INFO` storage.
        unsafe {
            GetSystemInfo(info.as_mut_ptr());
        }
        #[expect(unsafe_code, reason = "read SYSTEM_INFO initialized by GetSystemInfo")]
        // SAFETY: `GetSystemInfo` initialized all fields of `info`.
        let info = unsafe { info.assume_init() };
        usize::try_from(info.dwAllocationGranularity)
            .ok()
            .filter(|&size| size > 0)
            .unwrap_or(65536)
    }

    #[cfg(not(any(unix, windows)))]
    {
        4096
    }
}

/// An active OS file memory mapping owned by [`ristretto_types::NativeMemory`].
pub(crate) struct OsMapping {
    /// Granularity-aligned base pointer returned by `mmap` or `MapViewOfFile`.
    base_ptr: *mut u8,
    /// Total byte length mapped starting at `base_ptr` (always `>= 1`).
    mapped_len: usize,
    /// Offset from `base_ptr` to the logical start of the requested mapping (`0` when aligned).
    view_offset: usize,
    /// Logical byte length requested by the caller.
    view_len: usize,
    /// Number of bytes starting at `view_offset` safely backed by the OS mapping without risking
    /// SIGBUS beyond EOF (equal to `view_len` for all valid JDK mappings).
    backed_len: usize,
    /// Protection / sharing mode.
    mode: MapMode,
    /// File mapping kernel handle on Windows (closed after `UnmapViewOfFile` in `Drop`).
    #[cfg(windows)]
    mapping_handle: windows_sys::Win32::Foundation::HANDLE,
}

#[expect(
    unsafe_code,
    reason = "OS virtual address mappings are process-wide and synchronized by NativeMemory locks"
)]
// SAFETY: An OS virtual memory mapping is valid across all threads in the process until unmapped
// in `Drop`, and all reads/writes/unmaps are synchronized by `NativeMemory`'s locks.
unsafe impl Send for OsMapping {}

#[expect(
    unsafe_code,
    reason = "OS virtual address mappings are process-wide and accessed via atomic/volatile ops"
)]
// SAFETY: Concurrent reads and writes to `OsMapping` use atomic/volatile pointer operations and
// never construct aliased Rust references to mapped bytes.
unsafe impl Sync for OsMapping {}

impl std::fmt::Debug for OsMapping {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsMapping")
            .field("base_address", &self.base_address())
            .field("mapped_len", &self.mapped_len)
            .field("view_offset", &self.view_offset)
            .field("view_len", &self.view_len)
            .field("backed_len", &self.backed_len)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl Drop for OsMapping {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            #[expect(unsafe_code, reason = "release OS memory mapping via POSIX munmap")]
            // SAFETY: `base_ptr` and `mapped_len` were returned by a successful `libc::mmap` call
            // and this `Drop` runs at most once after removal from `NativeMemory`.
            let _ = unsafe { libc::munmap(self.base_ptr.cast(), self.mapped_len) };
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};

            #[expect(unsafe_code, reason = "unmap Windows file view via UnmapViewOfFile")]
            // SAFETY: `base_ptr` was returned by `MapViewOfFile` and has not been unmapped.
            let _ = unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.base_ptr.cast(),
                })
            };
            #[expect(
                unsafe_code,
                reason = "close Windows file mapping handle via CloseHandle"
            )]
            // SAFETY: `mapping_handle` was created by `CreateFileMappingW` and is uniquely owned.
            let _ = unsafe { CloseHandle(self.mapping_handle) };
        }
    }
}

impl OsMapping {
    /// Creates a new OS memory mapping over `[position, position + len)` of `file`.
    ///
    /// # Errors
    /// Returns an I/O error if the OS mapping syscall fails or parameters cannot be represented.
    pub(crate) fn map_file(
        file: &std::fs::File,
        mode: MapMode,
        position: u64,
        len: usize,
    ) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot create zero-length OS mapping",
            ));
        }
        let granularity = allocation_granularity();
        let gran_u64 = u64::try_from(granularity)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid page granularity"))?;
        let aligned_pos = position - (position % gran_u64);
        let view_offset = usize::try_from(position - aligned_pos)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mapping offset overflow"))?;
        let mapped_len = view_offset.checked_add(len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "mapping length overflow")
        })?;

        #[cfg(unix)]
        {
            Self::map_unix(
                file,
                mode,
                position,
                len,
                aligned_pos,
                view_offset,
                mapped_len,
                gran_u64,
            )
        }

        #[cfg(windows)]
        {
            Self::map_windows(file, mode, len, aligned_pos, view_offset, mapped_len)
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = (file, mode, aligned_pos, view_offset, mapped_len);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "OS memory mapping is not supported on this platform",
            ))
        }
    }

    #[cfg(unix)]
    #[expect(clippy::too_many_arguments)]
    fn map_unix(
        file: &std::fs::File,
        mode: MapMode,
        position: u64,
        len: usize,
        aligned_pos: u64,
        view_offset: usize,
        mapped_len: usize,
        page_size_u64: u64,
    ) -> io::Result<Self> {
        use std::os::fd::AsRawFd;

        let len_u64 = u64::try_from(len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mapping length overflow"))?;
        let required_end = position.checked_add(len_u64).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "mapping position + length overflow",
            )
        })?;
        let mut file_len = file.metadata()?.len();
        if matches!(mode, MapMode::ReadWrite) && file_len < required_end {
            // Mirror JDK FileChannelImpl.map: writable mappings extend the backing file when
            // invoked directly through the native intrinsic. Ignore errors here so read-only fds
            // still fail cleanly in `mmap` with `EACCES`.
            if file.set_len(required_end).is_ok() {
                file_len = required_end;
            }
        }

        let (prot, flags) = match mode {
            MapMode::ReadOnly => (libc::PROT_READ, libc::MAP_SHARED),
            MapMode::ReadWrite => (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED),
            MapMode::Private => (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE),
        };
        let offset_off_t = libc::off_t::try_from(aligned_pos).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "mapping offset exceeds off_t")
        })?;

        #[expect(unsafe_code, reason = "create OS file memory mapping via POSIX mmap")]
        // SAFETY: `file` is a live open file descriptor, `mapped_len >= 1`, `offset_off_t` is
        // page-aligned, and `null_mut()` requests an OS-chosen address.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                mapped_len,
                prot,
                flags,
                file.as_raw_fd(),
                offset_off_t,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }

        let base_ptr = ptr.cast::<u8>();
        let view_addr = base_ptr.wrapping_add(view_offset).expose_provenance();
        if i64::try_from(view_addr).is_err() {
            #[expect(unsafe_code, reason = "release mmap whose address cannot fit in i64")]
            // SAFETY: `ptr` was just returned by `libc::mmap` with length `mapped_len`.
            let _ = unsafe { libc::munmap(ptr, mapped_len) };
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "mapped address cannot be represented as signed 64-bit integer",
            ));
        }

        // On POSIX, pages overlapping the file are zero-filled to the end of the last page;
        // pages strictly past that would raise SIGBUS if read.
        let file_backed_end = if file_len == 0 {
            0
        } else {
            file_len
                .div_ceil(page_size_u64)
                .saturating_mul(page_size_u64)
        };
        let backed_len = usize::try_from(file_backed_end.saturating_sub(position))
            .unwrap_or(usize::MAX)
            .min(len);

        Ok(Self {
            base_ptr,
            mapped_len,
            view_offset,
            view_len: len,
            backed_len,
            mode,
        })
    }

    #[cfg(windows)]
    fn windows_map_params(
        file_len: u64,
        mode: MapMode,
        len: usize,
        aligned_pos: u64,
        view_offset: usize,
        mapped_len: usize,
        max_size: u64,
    ) -> io::Result<(u32, u32, u64, usize, usize)> {
        use windows_sys::Win32::System::Memory::{
            FILE_MAP_ALL_ACCESS, FILE_MAP_COPY, FILE_MAP_READ, PAGE_READONLY, PAGE_READWRITE,
            PAGE_WRITECOPY,
        };

        match mode {
            MapMode::ReadWrite => Ok((
                PAGE_READWRITE,
                FILE_MAP_ALL_ACCESS,
                max_size,
                mapped_len,
                len,
            )),
            MapMode::ReadOnly => {
                if file_len <= aligned_pos {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot map read-only past end of file",
                    ));
                }
                let avail = usize::try_from(file_len - aligned_pos).unwrap_or(usize::MAX);
                let actual_map = mapped_len.min(avail);
                let backed = actual_map.saturating_sub(view_offset).min(len);
                Ok((PAGE_READONLY, FILE_MAP_READ, 0u64, actual_map, backed))
            }
            MapMode::Private => {
                if file_len <= aligned_pos {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "cannot map copy-on-write past end of file",
                    ));
                }
                let avail = usize::try_from(file_len - aligned_pos).unwrap_or(usize::MAX);
                let actual_map = mapped_len.min(avail);
                let backed = actual_map.saturating_sub(view_offset).min(len);
                Ok((PAGE_WRITECOPY, FILE_MAP_COPY, 0u64, actual_map, backed))
            }
        }
    }

    #[cfg(windows)]
    fn map_windows(
        file: &std::fs::File,
        mode: MapMode,
        len: usize,
        aligned_pos: u64,
        view_offset: usize,
        mapped_len: usize,
    ) -> io::Result<Self> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, UnmapViewOfFile,
        };

        let file_len = file.metadata()?.len();
        let mapped_len_u64 = u64::try_from(mapped_len)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "mapping length overflow"))?;
        let max_size = aligned_pos
            .checked_add(mapped_len_u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "mapping end overflow"))?;

        let (fl_protect, desired_access, map_max_size, view_map_len, backed_len) =
            Self::windows_map_params(
                file_len,
                mode,
                len,
                aligned_pos,
                view_offset,
                mapped_len,
                max_size,
            )?;

        let max_size_high = (map_max_size >> 32) as u32;
        #[expect(clippy::cast_possible_truncation)]
        let max_size_low = map_max_size as u32;

        #[expect(
            unsafe_code,
            reason = "create Windows file mapping object via CreateFileMappingW"
        )]
        // SAFETY: `file.as_raw_handle()` is a valid open file handle; null pointers request
        // default security attributes and an unnamed mapping object.
        let mapping_handle = unsafe {
            CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                fl_protect,
                max_size_high,
                max_size_low,
                std::ptr::null(),
            )
        };
        if mapping_handle.is_null() {
            return Err(io::Error::last_os_error());
        }

        let offset_high = (aligned_pos >> 32) as u32;
        #[expect(clippy::cast_possible_truncation)]
        let offset_low = aligned_pos as u32;

        #[expect(
            unsafe_code,
            reason = "map file view into address space via MapViewOfFile"
        )]
        // SAFETY: `mapping_handle` is a valid mapping handle and `aligned_pos` is aligned to
        // `dwAllocationGranularity`.
        let view_ptr = unsafe {
            MapViewOfFile(
                mapping_handle,
                desired_access,
                offset_high,
                offset_low,
                view_map_len,
            )
            .Value
        };
        if view_ptr.is_null() {
            let err = io::Error::last_os_error();
            #[expect(
                unsafe_code,
                reason = "close file mapping handle after MapViewOfFile failure"
            )]
            // SAFETY: `mapping_handle` is non-null and uniquely owned.
            let _ = unsafe { CloseHandle(mapping_handle) };
            return Err(err);
        }

        let base_ptr = view_ptr.cast::<u8>();
        let view_addr = base_ptr.wrapping_add(view_offset).expose_provenance();
        if i64::try_from(view_addr).is_err() {
            #[expect(unsafe_code, reason = "unmap view whose address cannot fit in i64")]
            // SAFETY: `view_ptr` was just returned by `MapViewOfFile`.
            let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: view_ptr }) };
            #[expect(unsafe_code, reason = "close mapping handle after address overflow")]
            // SAFETY: `mapping_handle` is uniquely owned.
            let _ = unsafe { CloseHandle(mapping_handle) };
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "mapped address cannot be represented as signed 64-bit integer",
            ));
        }

        Ok(Self {
            base_ptr,
            mapped_len: view_map_len,
            view_offset,
            view_len: len,
            backed_len,
            mode,
            mapping_handle,
        })
    }

    fn view_ptr(&self) -> *mut u8 {
        self.base_ptr.wrapping_add(self.view_offset)
    }

    fn is_writable(&self) -> bool {
        !matches!(self.mode, MapMode::ReadOnly)
    }

    #[cfg(unix)]
    fn page_aligned_span(&self, offset: usize, len: usize) -> Option<(*mut u8, usize)> {
        if len == 0 || offset >= self.backed_len {
            return None;
        }
        let clamped_len = len.min(self.backed_len - offset);
        let start_in_map = self.view_offset.checked_add(offset)?;
        let page_size = allocation_granularity();
        let aligned_start = start_in_map - (start_in_map % page_size);
        let delta = start_in_map - aligned_start;
        let aligned_len = delta
            .checked_add(clamped_len)?
            .min(self.mapped_len.saturating_sub(aligned_start));
        if aligned_len == 0 {
            return None;
        }
        Some((self.base_ptr.wrapping_add(aligned_start), aligned_len))
    }
}

/// Reads `dst.len()` bytes from a live read-only OS mapping using volatile loads.
fn read_volatile_bytes(src: *const u8, dst: &mut [u8]) {
    let mut i = 0;
    while i < dst.len() && !src.wrapping_add(i).addr().is_multiple_of(8) {
        #[expect(
            unsafe_code,
            reason = "volatile byte load from live read-only OS mapping"
        )]
        // SAFETY: caller verified `src..src + dst.len()` lies within the live OS mapping.
        let byte = unsafe { std::ptr::read_volatile(src.wrapping_add(i)) };
        if let Some(slot) = dst.get_mut(i) {
            *slot = byte;
        }
        i += 1;
    }
    while i + 8 <= dst.len() {
        #[expect(
            unsafe_code,
            clippy::cast_ptr_alignment,
            reason = "aligned volatile 64-bit load from live read-only OS mapping"
        )]
        // SAFETY: `src + i` is 8-byte aligned and `i + 8 <= dst.len()` lies within the mapping.
        let word = unsafe { std::ptr::read_volatile(src.wrapping_add(i).cast::<u64>()) };
        if let Some(chunk) = dst.get_mut(i..i + 8) {
            chunk.copy_from_slice(&word.to_ne_bytes());
        }
        i += 8;
    }
    while i < dst.len() {
        #[expect(
            unsafe_code,
            reason = "volatile byte load from live read-only OS mapping"
        )]
        // SAFETY: caller verified `src..src + dst.len()` lies within the live OS mapping.
        let byte = unsafe { std::ptr::read_volatile(src.wrapping_add(i)) };
        if let Some(slot) = dst.get_mut(i) {
            *slot = byte;
        }
        i += 1;
    }
}

/// Reads `dst.len()` bytes from a live writable OS mapping using relaxed atomic loads.
fn read_atomic_bytes(src: *mut u8, dst: &mut [u8]) {
    let mut i = 0;
    #[cfg(target_has_atomic = "64")]
    {
        while i < dst.len() && !src.wrapping_add(i).addr().is_multiple_of(8) {
            #[expect(unsafe_code, reason = "atomic byte load from live writable OS mapping")]
            // SAFETY: `src + i` lies within a live writable OS mapping.
            let atom = unsafe { AtomicU8::from_ptr(src.wrapping_add(i)) };
            if let Some(slot) = dst.get_mut(i) {
                *slot = atom.load(Ordering::Relaxed);
            }
            i += 1;
        }
        while i + 8 <= dst.len() {
            #[expect(
                unsafe_code,
                clippy::cast_ptr_alignment,
                reason = "aligned atomic 64-bit load from live writable OS mapping"
            )]
            // SAFETY: `src + i` is 8-byte aligned and `i + 8 <= dst.len()` lies within the mapping.
            let atom = unsafe { AtomicU64::from_ptr(src.wrapping_add(i).cast::<u64>()) };
            if let Some(chunk) = dst.get_mut(i..i + 8) {
                chunk.copy_from_slice(&atom.load(Ordering::Relaxed).to_ne_bytes());
            }
            i += 8;
        }
    }
    while i < dst.len() {
        #[expect(unsafe_code, reason = "atomic byte load from live writable OS mapping")]
        // SAFETY: `src + i` lies within a live writable OS mapping.
        let atom = unsafe { AtomicU8::from_ptr(src.wrapping_add(i)) };
        if let Some(slot) = dst.get_mut(i) {
            *slot = atom.load(Ordering::Relaxed);
        }
        i += 1;
    }
}

/// Writes `src` into a live writable OS mapping using relaxed atomic stores.
fn write_atomic_bytes(dst: *mut u8, src: &[u8]) {
    let mut i = 0;
    #[cfg(target_has_atomic = "64")]
    {
        while i < src.len() && !dst.wrapping_add(i).addr().is_multiple_of(8) {
            if let Some(&byte) = src.get(i) {
                #[expect(unsafe_code, reason = "atomic byte store to live writable OS mapping")]
                // SAFETY: `dst + i` lies within a live writable OS mapping.
                let atom = unsafe { AtomicU8::from_ptr(dst.wrapping_add(i)) };
                atom.store(byte, Ordering::Relaxed);
            }
            i += 1;
        }
        while i + 8 <= src.len() {
            if let Some(chunk) = src.get(i..i + 8)
                && let Ok(word_bytes) = <[u8; 8]>::try_from(chunk)
            {
                #[expect(
                    unsafe_code,
                    clippy::cast_ptr_alignment,
                    reason = "aligned atomic 64-bit store to live writable OS mapping"
                )]
                // SAFETY: `dst + i` is 8-byte aligned and `i + 8 <= src.len()` lies within the mapping.
                let atom = unsafe { AtomicU64::from_ptr(dst.wrapping_add(i).cast::<u64>()) };
                atom.store(u64::from_ne_bytes(word_bytes), Ordering::Relaxed);
            }
            i += 8;
        }
    }
    while i < src.len() {
        if let Some(&byte) = src.get(i) {
            #[expect(unsafe_code, reason = "atomic byte store to live writable OS mapping")]
            // SAFETY: `dst + i` lies within a live writable OS mapping.
            let atom = unsafe { AtomicU8::from_ptr(dst.wrapping_add(i)) };
            atom.store(byte, Ordering::Relaxed);
        }
        i += 1;
    }
}

/// Fills `len` bytes in a live writable OS mapping with `value` using relaxed atomic stores.
fn fill_atomic_bytes(dst: *mut u8, len: usize, value: u8) {
    let mut i = 0;
    #[cfg(target_has_atomic = "64")]
    {
        let fill_word = u64::from_ne_bytes([value; 8]);
        while i < len && !dst.wrapping_add(i).addr().is_multiple_of(8) {
            #[expect(unsafe_code, reason = "atomic byte store to live writable OS mapping")]
            // SAFETY: `dst + i` lies within a live writable OS mapping.
            let atom = unsafe { AtomicU8::from_ptr(dst.wrapping_add(i)) };
            atom.store(value, Ordering::Relaxed);
            i += 1;
        }
        while i + 8 <= len {
            #[expect(
                unsafe_code,
                clippy::cast_ptr_alignment,
                reason = "aligned atomic 64-bit store to live writable OS mapping"
            )]
            // SAFETY: `dst + i` is 8-byte aligned and `i + 8 <= len` lies within the mapping.
            let atom = unsafe { AtomicU64::from_ptr(dst.wrapping_add(i).cast::<u64>()) };
            atom.store(fill_word, Ordering::Relaxed);
            i += 8;
        }
    }
    while i < len {
        #[expect(unsafe_code, reason = "atomic byte store to live writable OS mapping")]
        // SAFETY: `dst + i` lies within a live writable OS mapping.
        let atom = unsafe { AtomicU8::from_ptr(dst.wrapping_add(i)) };
        atom.store(value, Ordering::Relaxed);
        i += 1;
    }
}

impl NativeBacking for OsMapping {
    fn base_address(&self) -> i64 {
        i64::try_from(self.view_ptr().expose_provenance()).unwrap_or(0)
    }

    fn len(&self) -> usize {
        self.view_len
    }

    fn backing_len(&self) -> usize {
        self.mapped_len
            .saturating_sub(self.view_offset)
            .max(self.view_len)
    }

    fn is_writable(&self) -> bool {
        Self::is_writable(self)
    }

    fn fast_direct_len(&self) -> usize {
        self.backed_len.min(self.view_len)
    }

    fn host_ptr(&self) -> *const u8 {
        self.view_ptr().cast_const()
    }

    fn copy_to(&self, offset: usize, dst: &mut [u8]) -> Option<()> {
        let end = offset.checked_add(dst.len())?;
        if end > self.view_len {
            return None;
        }
        let mapped_count = self.backed_len.saturating_sub(offset).min(dst.len());
        if mapped_count > 0 {
            let mapped_dst = dst.get_mut(..mapped_count)?;
            let ptr = self.view_ptr().wrapping_add(offset);
            if self.is_writable() {
                read_atomic_bytes(ptr, mapped_dst);
            } else {
                read_volatile_bytes(ptr.cast_const(), mapped_dst);
            }
        }
        if mapped_count < dst.len() {
            dst.get_mut(mapped_count..)?.fill(0);
        }
        Some(())
    }

    fn copy_from(&self, offset: usize, src: &[u8]) -> Option<()> {
        if !self.is_writable() {
            return None;
        }
        let end = offset.checked_add(src.len())?;
        if end > self.backed_len {
            return None;
        }
        write_atomic_bytes(self.view_ptr().wrapping_add(offset), src);
        Some(())
    }

    fn fill(&self, offset: usize, len: usize, value: u8) -> Option<()> {
        if !self.is_writable() {
            return None;
        }
        let end = offset.checked_add(len)?;
        if end > self.backed_len {
            return None;
        }
        fill_atomic_bytes(self.view_ptr().wrapping_add(offset), len, value);
        Some(())
    }

    fn compare_exchange_atomic(
        &self,
        offset: usize,
        expected: &[u8],
        replacement: &[u8],
        previous: &mut [u8],
    ) -> Option<()> {
        if !self.is_writable() {
            return None;
        }
        let width = expected.len();
        if replacement.len() != width || previous.len() != width {
            return None;
        }
        let end = offset.checked_add(width)?;
        if end > self.backed_len {
            return None;
        }
        let ptr = self.view_ptr().wrapping_add(offset);
        if !ptr.addr().is_multiple_of(width) {
            return None;
        }
        match width {
            1 => {
                let exp = *expected.first()?;
                let rep = *replacement.first()?;
                #[expect(unsafe_code, reason = "atomic 8-bit CAS on live writable OS mapping")]
                // SAFETY: `ptr` is valid for reads and writes inside the live mapping.
                let atom = unsafe { AtomicU8::from_ptr(ptr) };
                let prev = atom
                    .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                    .unwrap_or_else(|observed| observed);
                *previous.first_mut()? = prev;
                Some(())
            }
            2 => {
                let exp = u16::from_ne_bytes(<[u8; 2]>::try_from(expected).ok()?);
                let rep = u16::from_ne_bytes(<[u8; 2]>::try_from(replacement).ok()?);
                #[expect(
                    unsafe_code,
                    clippy::cast_ptr_alignment,
                    reason = "aligned atomic 16-bit CAS on live writable OS mapping"
                )]
                // SAFETY: `ptr` is 2-byte aligned and valid for reads and writes inside the mapping.
                let atom = unsafe { AtomicU16::from_ptr(ptr.cast::<u16>()) };
                let prev = atom
                    .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                    .unwrap_or_else(|observed| observed);
                previous.copy_from_slice(&prev.to_ne_bytes());
                Some(())
            }
            4 => {
                let exp = u32::from_ne_bytes(<[u8; 4]>::try_from(expected).ok()?);
                let rep = u32::from_ne_bytes(<[u8; 4]>::try_from(replacement).ok()?);
                #[expect(
                    unsafe_code,
                    clippy::cast_ptr_alignment,
                    reason = "aligned atomic 32-bit CAS on live writable OS mapping"
                )]
                // SAFETY: `ptr` is 4-byte aligned and valid for reads and writes inside the mapping.
                let atom = unsafe { AtomicU32::from_ptr(ptr.cast::<u32>()) };
                let prev = atom
                    .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                    .unwrap_or_else(|observed| observed);
                previous.copy_from_slice(&prev.to_ne_bytes());
                Some(())
            }
            #[cfg(target_has_atomic = "64")]
            8 => {
                let exp = u64::from_ne_bytes(<[u8; 8]>::try_from(expected).ok()?);
                let rep = u64::from_ne_bytes(<[u8; 8]>::try_from(replacement).ok()?);
                #[expect(
                    unsafe_code,
                    clippy::cast_ptr_alignment,
                    reason = "aligned atomic 64-bit CAS on live writable OS mapping"
                )]
                // SAFETY: `ptr` is 8-byte aligned and valid for reads and writes inside the mapping.
                let atom = unsafe { AtomicU64::from_ptr(ptr.cast::<u64>()) };
                let prev = atom
                    .compare_exchange(exp, rep, Ordering::SeqCst, Ordering::SeqCst)
                    .unwrap_or_else(|observed| observed);
                previous.copy_from_slice(&prev.to_ne_bytes());
                Some(())
            }
            _ => None,
        }
    }

    fn read_cstring(&self, offset: usize) -> Option<Vec<u8>> {
        if offset > self.view_len {
            return None;
        }
        let mut result = Vec::new();
        let limit = self.backed_len;
        let mut pos = offset;
        while pos < limit {
            let ptr = self.view_ptr().wrapping_add(pos);
            let byte = if self.is_writable() {
                #[expect(unsafe_code, reason = "atomic byte load from live writable OS mapping")]
                // SAFETY: `pos < self.backed_len` lies within the live writable OS mapping.
                let atom = unsafe { AtomicU8::from_ptr(ptr) };
                atom.load(Ordering::Relaxed)
            } else {
                #[expect(
                    unsafe_code,
                    reason = "volatile byte load from live read-only OS mapping"
                )]
                // SAFETY: `pos < self.backed_len` lies within the live read-only OS mapping.
                unsafe {
                    std::ptr::read_volatile(ptr.cast_const())
                }
            };
            if byte == 0 {
                return Some(result);
            }
            result.try_reserve(1).ok()?;
            result.push(byte);
            pos += 1;
        }
        Some(result)
    }

    fn sync(&self, offset: usize, len: usize) -> io::Result<()> {
        if !matches!(self.mode, MapMode::ReadWrite) || len == 0 {
            return Ok(());
        }

        #[cfg(unix)]
        {
            let Some((ptr, sync_len)) = self.page_aligned_span(offset, len) else {
                return Ok(());
            };
            #[expect(
                unsafe_code,
                reason = "flush dirty mapped pages to storage via POSIX msync"
            )]
            // SAFETY: `ptr` is page-aligned and `[ptr, ptr + sync_len)` lies within the live mapping.
            let rc = unsafe { libc::msync(ptr.cast(), sync_len, libc::MS_SYNC) };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Memory::FlushViewOfFile;

            if offset >= self.backed_len {
                return Ok(());
            }
            let flush_len = len.min(self.backed_len - offset);
            if flush_len == 0 {
                return Ok(());
            }
            let ptr = self.view_ptr().wrapping_add(offset);
            #[expect(
                unsafe_code,
                reason = "flush dirty Windows mapped view via FlushViewOfFile"
            )]
            // SAFETY: `[ptr, ptr + flush_len)` lies within the live mapped view.
            let ok = unsafe { FlushViewOfFile(ptr.cast(), flush_len) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = (offset, len);
            Ok(())
        }
    }

    fn is_loaded(&self, offset: usize, len: usize) -> bool {
        #[cfg(unix)]
        {
            let Some((ptr, check_len)) = self.page_aligned_span(offset, len) else {
                return true;
            };
            let page_size = allocation_granularity();
            let num_pages = check_len.div_ceil(page_size);
            let mut vec = vec![0u8; num_pages];
            #[expect(
                unsafe_code,
                reason = "query page residency via POSIX/BSD/Linux mincore"
            )]
            // SAFETY: `ptr` is page-aligned, `[ptr, ptr + check_len)` lies within the live mapping,
            // and `vec` has `ceil(check_len / page_size)` writable bytes.
            let rc = unsafe { libc::mincore(ptr.cast(), check_len, vec.as_mut_ptr().cast()) };
            rc == 0 && vec.iter().all(|&byte| (byte & 1) != 0)
        }

        #[cfg(not(unix))]
        {
            // OpenJDK's Windows MappedMemoryUtils.isLoaded0 unconditionally returns false.
            let _ = (offset, len);
            false
        }
    }

    fn advise(&self, offset: usize, len: usize, will_need: bool) {
        #[cfg(unix)]
        {
            let Some((ptr, adv_len)) = self.page_aligned_span(offset, len) else {
                return;
            };
            if will_need {
                #[expect(unsafe_code, reason = "advise OS to prefetch mapped pages via madvise")]
                // SAFETY: `ptr` is page-aligned and `[ptr, ptr + adv_len)` lies within the live mapping.
                let _ = unsafe { libc::madvise(ptr.cast(), adv_len, libc::MADV_WILLNEED) };
            } else {
                #[cfg(not(target_os = "android"))]
                {
                    #[expect(
                        unsafe_code,
                        reason = "advise OS that mapped pages are not needed via posix_madvise"
                    )]
                    // SAFETY: `ptr` is page-aligned, `[ptr, ptr + adv_len)` lies within the live
                    // mapping, and `POSIX_MADV_DONTNEED` is advisory without discarding dirty pages.
                    let _ = unsafe {
                        libc::posix_madvise(ptr.cast(), adv_len, libc::POSIX_MADV_DONTNEED)
                    };
                }
            }
        }

        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Memory::{
                PrefetchVirtualMemory, WIN32_MEMORY_RANGE_ENTRY,
            };
            use windows_sys::Win32::System::Threading::GetCurrentProcess;

            if !will_need || offset >= self.backed_len {
                return;
            }

            let prefetch_len = len.min(self.backed_len - offset);
            if prefetch_len == 0 {
                return;
            }
            let entry = WIN32_MEMORY_RANGE_ENTRY {
                VirtualAddress: self.view_ptr().wrapping_add(offset).cast(),
                NumberOfBytes: prefetch_len,
            };
            #[expect(
                unsafe_code,
                reason = "advise Windows to prefetch mapped view via PrefetchVirtualMemory"
            )]
            // SAFETY: `entry` describes a valid slice of the live mapped view.
            let _ = unsafe { PrefetchVirtualMemory(GetCurrentProcess(), 1, &raw const entry, 0) };
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = (offset, len, will_need);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ristretto_types::NativeMemory;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_os_mapping_shared_live_visibility_and_private_cow() -> io::Result<()> {
        let mut tmp = NamedTempFile::new()?;
        let initial = vec![b'A'; 8192];
        tmp.write_all(&initial)?;
        tmp.flush()?;

        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path())?;
        let mem = NativeMemory::new();

        let rw1 = OsMapping::map_file(&file, MapMode::ReadWrite, 0, 8192)?;
        let rw2 = OsMapping::map_file(&file, MapMode::ReadWrite, 0, 8192)?;
        let ro = OsMapping::map_file(&file, MapMode::ReadOnly, 0, 8192)?;
        let priv_map = OsMapping::map_file(&file, MapMode::Private, 0, 8192)?;

        let addr_rw1 = mem.register_backing(Box::new(rw1)).expect("rw1");
        let addr_rw2 = mem.register_backing(Box::new(rw2)).expect("rw2");
        let addr_ro = mem.register_backing(Box::new(ro)).expect("ro");
        let addr_priv = mem.register_backing(Box::new(priv_map)).expect("priv");

        // Writing through rw1 is immediately visible in rw2, ro, and std::fs::read without sync().
        assert!(mem.try_write_bytes(addr_rw1 + 16, b"LIVE_MMAP_TEST"));
        assert_eq!(mem.read_bytes(addr_rw2 + 16, 14), b"LIVE_MMAP_TEST");
        assert_eq!(mem.read_bytes(addr_ro + 16, 14), b"LIVE_MMAP_TEST");
        let disk = std::fs::read(tmp.path())?;
        assert_eq!(disk.get(16..30), Some(b"LIVE_MMAP_TEST".as_slice()));

        // Writing to ReadOnly mapping is refused safely without SIGSEGV.
        assert!(!mem.try_write_bytes(addr_ro + 16, b"FAIL"));
        assert_eq!(mem.read_bytes(addr_ro + 16, 14), b"LIVE_MMAP_TEST");

        // Private mapping isolates writes via copy-on-write and sync() does not write back.
        assert!(mem.try_write_bytes(addr_priv + 16, b"COW_ONLY_BYTES"));
        assert_eq!(mem.read_bytes(addr_priv + 16, 14), b"COW_ONLY_BYTES");
        assert!(matches!(mem.sync_external(addr_priv, 8192), Some(Ok(()))));
        assert_eq!(mem.read_bytes(addr_rw1 + 16, 14), b"LIVE_MMAP_TEST");
        let disk_after_cow = std::fs::read(tmp.path())?;
        assert_eq!(
            disk_after_cow.get(16..30),
            Some(b"LIVE_MMAP_TEST".as_slice())
        );

        // sync, advise, and is_loaded work on live mappings.
        assert!(matches!(mem.sync_external(addr_rw1, 8192), Some(Ok(()))));
        assert!(mem.advise_external(addr_rw1, 8192, true));
        let _ = mem.read_bytes(addr_rw1, 8192);
        #[cfg(unix)]
        assert_eq!(mem.is_external_loaded(addr_rw1, 8192), Some(true));
        #[cfg(windows)]
        assert_eq!(mem.is_external_loaded(addr_rw1, 8192), Some(false));

        // Hardware atomic CAS works across shared mappings.
        let prev = mem
            .compare_exchange(addr_rw1 + 4096, *b"AAAA", *b"ZZZZ")
            .expect("cas");
        assert_eq!(prev, *b"AAAA");
        assert_eq!(mem.read_bytes(addr_rw2 + 4096, 4), b"ZZZZ");

        // Unmapping immediately releases the mappings cleanly.
        mem.free(addr_rw1);
        mem.free(addr_rw2);
        mem.free(addr_ro);
        mem.free(addr_priv);
        assert!(!mem.contains(addr_rw1));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_os_mapping_unaligned_io_fill_cstring_and_errors() -> io::Result<()> {
        let tmp = NamedTempFile::new()?;
        let rw_file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path())?;

        // Zero-length mapping is rejected.
        assert!(OsMapping::map_file(&rw_file, MapMode::ReadWrite, 0, 0).is_err());

        // Mapping empty file read-only exercises file_len == 0 and zero-fill beyond backed_len.
        let empty_ro = OsMapping::map_file(&rw_file, MapMode::ReadOnly, 0, 16)?;
        assert!(format!("{empty_ro:?}").contains("OsMapping"));
        assert!(!empty_ro.host_ptr().is_null());
        assert!(empty_ro.backing_len() >= 16);
        let mut zeros = [0xFFu8; 16];
        assert_eq!(empty_ro.copy_to(0, &mut zeros), Some(()));
        assert_eq!(zeros, [0u8; 16]);
        assert_eq!(empty_ro.copy_to(1, &mut zeros), None);
        assert_eq!(empty_ro.copy_from(0, &[1]), None);
        assert_eq!(empty_ro.fill(0, 1, 0), None);
        assert!(empty_ro.sync(0, 16).is_ok());
        assert!(empty_ro.is_loaded(0, 0));
        empty_ro.advise(0, 0, true);
        empty_ro.advise(0, 16, false);

        // Read-only fd mapped ReadWrite fails with MAP_FAILED.
        let ro_fd = std::fs::File::open(tmp.path())?;
        assert!(OsMapping::map_file(&ro_fd, MapMode::ReadWrite, 0, 64).is_err());

        // ReadWrite mapping auto-extends file and supports unaligned position/offsets.
        let rw = OsMapping::map_file(&rw_file, MapMode::ReadWrite, 3, 64)?;
        let ro = OsMapping::map_file(&rw_file, MapMode::ReadOnly, 3, 64)?;
        let payload = b"0123456789abcdefghijk"; // 21 bytes: head + aligned u64 + tail
        assert_eq!(rw.copy_from(1, payload), Some(()));
        assert_eq!(rw.copy_from(60, payload), None);

        let mut writable_buf = [0u8; 21];
        let mut readonly_buf = [0u8; 21];
        assert_eq!(rw.copy_to(1, &mut writable_buf), Some(()));
        assert_eq!(ro.copy_to(1, &mut readonly_buf), Some(()));
        assert_eq!(&writable_buf, payload);
        assert_eq!(&readonly_buf, payload);

        // Fill across unaligned head, 8-byte body, and tail; check OOB rejection.
        assert_eq!(rw.fill(1, 21, b'Z'), Some(()));
        assert_eq!(rw.fill(60, 10, b'Z'), None);
        assert_eq!(ro.copy_to(1, &mut readonly_buf), Some(()));
        assert_eq!(readonly_buf, [b'Z'; 21]);

        // read_cstring on writable & read-only mappings (NUL-terminated, EOF, and OOB).
        assert_eq!(rw.copy_from(0, b"hello\0world"), Some(()));
        assert_eq!(rw.read_cstring(0), Some(b"hello".to_vec()));
        assert_eq!(ro.read_cstring(0), Some(b"hello".to_vec()));
        assert_eq!(rw.fill(0, 64, b'X'), Some(()));
        assert_eq!(rw.read_cstring(60), Some(vec![b'X'; 4]));
        assert_eq!(ro.read_cstring(60), Some(vec![b'X'; 4]));
        assert_eq!(rw.read_cstring(65), None);

        // sync / advise(false) / is_loaded on backed span.
        assert!(rw.sync(0, 0).is_ok());
        assert!(rw.sync(0, 64).is_ok());
        rw.advise(0, 64, true);
        rw.advise(0, 64, false);
        let _ = rw.is_loaded(0, 64);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_os_mapping_atomic_cas_all_widths_and_guards() -> io::Result<()> {
        let mut tmp = NamedTempFile::new()?;
        tmp.write_all(&[0u8; 64])?;
        tmp.flush()?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path())?;
        let rw = OsMapping::map_file(&file, MapMode::ReadWrite, 0, 64)?;
        let ro = OsMapping::map_file(&file, MapMode::ReadOnly, 0, 64)?;

        // Guard checks: read-only, length mismatch, OOB, misaligned, unsupported width.
        let mut prev1 = [0u8; 1];
        assert_eq!(ro.compare_exchange_atomic(0, &[0], &[1], &mut prev1), None);
        assert_eq!(
            rw.compare_exchange_atomic(0, &[0], &[1, 2], &mut prev1),
            None
        );
        assert_eq!(rw.compare_exchange_atomic(64, &[0], &[1], &mut prev1), None);
        let mut prev2 = [0u8; 2];
        assert_eq!(
            rw.compare_exchange_atomic(1, &[0, 0], &[1, 1], &mut prev2),
            None
        );
        let mut prev3 = [0u8; 3];
        assert_eq!(
            rw.compare_exchange_atomic(0, &[0; 3], &[1; 3], &mut prev3),
            None
        );

        // Width 1, 2, 4, 8: success and mismatch paths.
        assert_eq!(
            rw.compare_exchange_atomic(0, &[0], &[0x11], &mut prev1),
            Some(())
        );
        assert_eq!(prev1, [0]);
        assert_eq!(
            rw.compare_exchange_atomic(0, &[0], &[0x22], &mut prev1),
            Some(())
        );
        assert_eq!(prev1, [0x11]);

        assert_eq!(
            rw.compare_exchange_atomic(8, &[0, 0], &[1, 2], &mut prev2),
            Some(())
        );
        assert_eq!(
            rw.compare_exchange_atomic(8, &[0, 0], &[3, 4], &mut prev2),
            Some(())
        );
        assert_eq!(prev2, [1, 2]);

        let mut prev4 = [0u8; 4];
        assert_eq!(
            rw.compare_exchange_atomic(16, &[0; 4], &[1, 2, 3, 4], &mut prev4),
            Some(())
        );
        assert_eq!(
            rw.compare_exchange_atomic(16, &[0; 4], &[5, 6, 7, 8], &mut prev4),
            Some(())
        );
        assert_eq!(prev4, [1, 2, 3, 4]);

        let mut prev8 = [0u8; 8];
        assert_eq!(
            rw.compare_exchange_atomic(24, &[0; 8], &[1, 2, 3, 4, 5, 6, 7, 8], &mut prev8),
            Some(())
        );
        assert_eq!(
            rw.compare_exchange_atomic(24, &[0; 8], &[9; 8], &mut prev8),
            Some(())
        );
        assert_eq!(prev8, [1, 2, 3, 4, 5, 6, 7, 8]);

        // Aligned unsupported width (16 divides page size 4096) reaches `_ => None`.
        let mut prev16 = [0u8; 16];
        assert_eq!(
            rw.compare_exchange_atomic(0, &[0; 16], &[1; 16], &mut prev16),
            None
        );

        // sync/is_loaded/advise with offset past backed_len hit `page_aligned_span == None`.
        assert!(rw.sync(rw.backed_len + 16, 16).is_ok());
        assert!(rw.is_loaded(rw.backed_len + 16, 16));
        rw.advise(rw.backed_len + 16, 16, true);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn test_os_mapping_overflow_guards() -> io::Result<()> {
        let tmp = NamedTempFile::new()?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(tmp.path())?;

        // view_offset + len overflow
        assert!(OsMapping::map_file(&file, MapMode::ReadOnly, 1, usize::MAX).is_err());
        // position + len overflow in map_unix
        assert!(OsMapping::map_file(&file, MapMode::ReadOnly, u64::MAX - 8, 16).is_err());
        // aligned_pos exceeds libc::off_t (i64::MAX)
        let huge_pos = u64::try_from(i64::MAX).unwrap_or(0).saturating_add(8192);
        assert!(OsMapping::map_file(&file, MapMode::ReadOnly, huge_pos, 16).is_err());
        Ok(())
    }
}
