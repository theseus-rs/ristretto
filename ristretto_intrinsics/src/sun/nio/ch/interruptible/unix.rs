use parking_lot::Mutex;
use std::io;

#[derive(Clone, Copy)]
pub(super) struct Target(libc::pthread_t, i32);

#[expect(unsafe_code)]
// SAFETY: this opaque id is used only while the thread holds its registration.
unsafe impl Send for Target {}

impl Target {
    #[expect(unsafe_code)]
    pub(super) fn interrupt(self) {
        // SAFETY: the caller holds the worker registration lock until return.
        unsafe {
            libc::pthread_kill(self.0, self.1);
        }
    }
}

impl WakeSignal {
    #[expect(unsafe_code)]
    pub(super) fn target(&self) -> Target {
        // SAFETY: pthread_self identifies the current live thread.
        Target(unsafe { libc::pthread_self() }, self.number)
    }
}

// Share one non-restarting disposition among live blocking channel workers.
// Preserve both the embedding process's disposition and each worker's mask.
struct Disposition {
    number: i32,
    original: libc::sigaction,
    users: usize,
}

static ACTIVE: Mutex<Option<Disposition>> = Mutex::new(None);

pub(super) struct WakeSignal {
    number: i32,
    previous_mask: libc::sigset_t,
}

extern "C" fn wake(_: i32) {}

impl Disposition {
    #[expect(unsafe_code)]
    fn candidates() -> impl Iterator<Item = (i32, libc::sigaction)> {
        // Never replace application handlers or alter explicit child reaping.
        // SIGCONT can wake a running worker without terminating the process
        // if the embedder owns the usual default-ignored dispositions.
        [libc::SIGURG, libc::SIGWINCH, libc::SIGCHLD, libc::SIGCONT]
            .into_iter()
            .filter_map(|number| {
                // SAFETY: query the disposition into an initialized C struct.
                unsafe {
                    let mut original: libc::sigaction = std::mem::zeroed();
                    if libc::sigaction(number, std::ptr::null(), &raw mut original) != 0
                        || (original.sa_sigaction != libc::SIG_DFL
                            && (number == libc::SIGCHLD || original.sa_sigaction != libc::SIG_IGN))
                        || (number == libc::SIGCHLD
                            && (original.sa_flags & (libc::SA_NOCLDWAIT | libc::SA_NOCLDSTOP)) != 0)
                    {
                        return None;
                    }
                    Some((number, original))
                }
            })
    }

    #[expect(unsafe_code)]
    fn install() -> io::Result<Self> {
        for (number, original) in Self::candidates() {
            // SAFETY: the empty handler is async-signal-safe and deliberately
            // omits SA_RESTART so a channel close can interrupt the syscall.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = wake as *const () as usize;
                libc::sigemptyset(&raw mut action.sa_mask);
                if libc::sigaction(number, &raw const action, std::ptr::null_mut()) == 0 {
                    return Ok(Self {
                        number,
                        original,
                        users: 0,
                    });
                }
            }
        }
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no available channel wake signal",
        ))
    }
}

impl Drop for Disposition {
    #[expect(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: restore the saved disposition only if still owned by us.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            if libc::sigaction(self.number, std::ptr::null(), &raw mut action) == 0
                && action.sa_sigaction == wake as *const () as usize
            {
                libc::sigaction(self.number, &raw const self.original, std::ptr::null_mut());
            }
        }
    }
}

impl WakeSignal {
    pub(super) fn available() -> bool {
        ACTIVE.lock().is_some() || Disposition::candidates().next().is_some()
    }

    #[expect(unsafe_code)]
    pub(super) fn acquire() -> io::Result<Self> {
        let mut active = ACTIVE.lock();
        let handler = match &mut *active {
            Some(handler) => handler,
            None => active.insert(Disposition::install()?),
        };
        let number = handler.number;
        // SAFETY: the calling thread owns both signal sets and is the only
        // thread whose mask is changed. Drop runs on this same worker.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            let mut previous_mask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            libc::sigaddset(&raw mut set, number);
            let error =
                libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const set, &raw mut previous_mask);
            if error != 0 {
                if handler.users == 0 {
                    *active = None;
                }
                return Err(io::Error::from_raw_os_error(error));
            }
            handler.users += 1;
            Ok(Self {
                number,
                previous_mask,
            })
        }
    }
}

impl Drop for WakeSignal {
    #[expect(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: previous_mask was saved on this thread during acquisition.
        unsafe {
            libc::pthread_sigmask(
                libc::SIG_SETMASK,
                &raw const self.previous_mask,
                std::ptr::null_mut(),
            );
        }
        let mut active = ACTIVE.lock();
        if let Some(handler) = active.as_mut() {
            handler.users -= 1;
            if handler.users == 0 {
                *active = None;
            }
        }
    }
}
