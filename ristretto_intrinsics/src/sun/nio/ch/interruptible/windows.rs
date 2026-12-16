use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::IO::CancelSynchronousIo;
use windows_sys::Win32::System::Threading::{GetCurrentThreadId, OpenThread, THREAD_TERMINATE};

#[derive(Clone, Copy)]
pub(super) struct Target(u32);

impl Target {
    #[expect(unsafe_code)]
    pub(super) fn current() -> Self {
        // SAFETY: GetCurrentThreadId takes no arguments.
        Self(unsafe { GetCurrentThreadId() })
    }

    #[expect(unsafe_code)]
    pub(super) fn interrupt(self) {
        // SAFETY: the caller holds the registration lock so this is still
        // the same thread. CancelSynchronousIo requires THREAD_TERMINATE.
        unsafe {
            let handle = OpenThread(THREAD_TERMINATE, 0, self.0);
            if !handle.is_null() {
                CancelSynchronousIo(handle);
                CloseHandle(handle);
            }
        }
    }
}
