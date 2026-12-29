use crate::{Error, Result};
use ahash::AHashMap;
use portable_atomic::AtomicU64;
use ristretto_classloader::Value;
use ristretto_gc::sync::Mutex;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, Semaphore};

/// Virtual thread state constants matching JDK 25 `java.lang.VirtualThread`.
const VT_STATE_BLOCKED: i32 = 13;
const VT_STATE_WAITING: i32 = 15;
const VT_STATE_WAIT: i32 = 16;
const VT_STATE_TIMED_WAITING: i32 = 17;
const VT_STATE_TIMED_WAIT: i32 = 18;

/// Atomically compare-and-set an integer or boolean field on a Java object.
fn cas_object_field(
    target: &Value,
    field_name: &str,
    expected: &Value,
    replacement: Value,
) -> bool {
    let Ok(object) = target.as_object_ref() else {
        return false;
    };
    let Ok(slot) = object.class().object_field_offset(field_name) else {
        return false;
    };
    object
        .compare_exchange_slot(slot, expected, replacement)
        .is_ok_and(|(_, swapped)| swapped)
}

/// Queue of unblocked `java.lang.VirtualThread` instances waiting for `VirtualThread-unblocker`
/// (JDK 25 JEP 491).
#[derive(Debug, Default)]
pub struct VirtualThreadUnblockQueue {
    queue: Mutex<VecDeque<Value>>,
    notify: Notify,
}

impl VirtualThreadUnblockQueue {
    /// Create a new empty unblock queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a virtual thread for unblocking if it is not already queued.
    pub fn enqueue(&self, virtual_thread: Value) {
        if !cas_object_field(
            &virtual_thread,
            "onWaitingList",
            &Value::Int(0),
            Value::Int(1),
        ) {
            return;
        }
        self.queue.lock().push_back(virtual_thread);
        self.notify.notify_one();
    }

    /// Wait asynchronously until one or more virtual threads are queued, link them through their
    /// `next` field, and return the head of the singly-linked list.
    pub async fn take_list(&self) -> Value {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let drained: Vec<Value> = {
                let mut queue = self.queue.lock();
                if queue.is_empty() {
                    Vec::new()
                } else {
                    queue.drain(..).collect()
                }
            };
            if !drained.is_empty() {
                let mut head = Value::Object(None);
                for vt in drained.into_iter().rev() {
                    if let Ok(mut obj) = vt.as_object_mut() {
                        let _ = obj.set_value("next", head);
                    }
                    head = vt;
                }
                return head;
            }
            notified.await;
        }
    }

    /// Drop all queued virtual thread references (called during VM shutdown).
    pub fn clear(&self) {
        self.queue.lock().clear();
    }
}

/// Owner thread and re-entrant entry count protected by a single monitor state lock.
#[derive(Debug, Default)]
struct MonitorState {
    owner: Option<u64>,
    entry_count: usize,
}

/// RAII guard decrementing an atomic waiter counter even on cancellation or panic.
struct WaiterCountGuard<'a>(&'a AtomicUsize);

impl<'a> WaiterCountGuard<'a> {
    #[inline]
    fn enter(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}

impl Drop for WaiterCountGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A monitor is a synchronization mechanism that allows threads to have:
/// 1. Mutual exclusion (via locks)
/// 2. Cooperation (via wait/notify)
#[derive(Debug)]
pub struct Monitor {
    /// The semaphore for mutual exclusion. Capacity 1 acts as a mutex.
    lock: Semaphore,
    /// Current owner thread ID and re-entrant entry count.
    state: Mutex<MonitorState>,
    /// The notification mechanism for wait/notify.
    notify: Notify,
    /// Virtual threads blocked waiting to acquire this monitor (JDK 25 JEP 491).
    vt_entry_waiters: Mutex<VecDeque<Value>>,
    /// Lock-free count of queued virtual thread entry waiters (avoids mutex on fast release).
    vt_entry_waiter_count: AtomicUsize,
    /// Virtual threads waiting in `Object.wait` on this monitor (JDK 25 JEP 491).
    vt_wait_set: Mutex<VecDeque<Value>>,
    /// Count of threads currently blocked in `acquire()` or `wait*()`.
    active_waiters: AtomicUsize,
    /// Latched once `Object.wait` or virtual-thread monitor queuing touches this monitor so
    /// wait/notify/VT-resume paths always observe a stable inflated header.
    has_used_wait_or_vt: AtomicBool,
    /// Last logical thread ID that acquired this heavy monitor (`0` = never acquired).
    last_owner: AtomicU64,
    /// Latched once multiple threads own this monitor, contention occurs, or a biased lock on this
    /// object is revoked so shared monitors remain inflated instead of deflating and re-biasing
    /// into repeated global fence handshakes.
    disallow_deflation: AtomicBool,
    /// Consecutive uncontended releases without waiters; once `>= 2`, eligible for thin deflation.
    uncontended_releases: AtomicU32,
    /// Shared per-VM unblock queue for waking virtual threads.
    unblock_queue: Option<Arc<VirtualThreadUnblockQueue>>,
}

impl Default for Monitor {
    fn default() -> Self {
        Self::new()
    }
}

impl Monitor {
    /// Create a new monitor.
    #[must_use]
    pub fn new() -> Self {
        Self {
            lock: Semaphore::new(1),
            state: Mutex::new(MonitorState::default()),
            notify: Notify::new(),
            vt_entry_waiters: Mutex::new(VecDeque::new()),
            vt_entry_waiter_count: AtomicUsize::new(0),
            vt_wait_set: Mutex::new(VecDeque::new()),
            active_waiters: AtomicUsize::new(0),
            has_used_wait_or_vt: AtomicBool::new(false),
            last_owner: AtomicU64::new(0),
            disallow_deflation: AtomicBool::new(false),
            uncontended_releases: AtomicU32::new(0),
            unblock_queue: None,
        }
    }

    /// Create a new monitor linked to the VM's virtual thread unblock queue.
    #[must_use]
    pub fn with_unblock_queue(unblock_queue: Arc<VirtualThreadUnblockQueue>) -> Self {
        Self {
            lock: Semaphore::new(1),
            state: Mutex::new(MonitorState::default()),
            notify: Notify::new(),
            vt_entry_waiters: Mutex::new(VecDeque::new()),
            vt_entry_waiter_count: AtomicUsize::new(0),
            vt_wait_set: Mutex::new(VecDeque::new()),
            active_waiters: AtomicUsize::new(0),
            has_used_wait_or_vt: AtomicBool::new(false),
            last_owner: AtomicU64::new(0),
            disallow_deflation: AtomicBool::new(false),
            uncontended_releases: AtomicU32::new(0),
            unblock_queue: Some(unblock_queue),
        }
    }

    /// Permanently disables deflation back to unlocked (`00`) on this monitor (e.g. after biased
    /// lock revocation) so shared monitors do not ping-pong through global fence handshakes.
    #[inline]
    pub fn disable_deflation(&self) {
        self.disallow_deflation.store(true, Ordering::Release);
        self.uncontended_releases.store(0, Ordering::Relaxed);
    }

    #[inline]
    fn record_acquire_owner(&self, thread_id: u64) {
        let prev = self.last_owner.swap(thread_id, Ordering::AcqRel);
        if prev != 0 && prev != thread_id {
            self.disallow_deflation.store(true, Ordering::Release);
        }
    }

    #[inline]
    fn wake_one_vt_entry_waiter(&self) {
        if self.vt_entry_waiter_count.load(Ordering::Acquire) == 0 {
            return;
        }
        let next = {
            let mut waiters = self.vt_entry_waiters.lock();
            let popped = waiters.pop_front();
            if popped.is_some() {
                self.vt_entry_waiter_count.fetch_sub(1, Ordering::AcqRel);
            }
            popped
        };
        if let (Some(vt), Some(queue)) = (next, &self.unblock_queue) {
            queue.enqueue(vt);
        }
    }

    /// Attempt to acquire the monitor lock without blocking, restoring an explicit recursion count
    /// (used when a virtual thread resumes from `Object.wait`).
    ///
    /// # Errors
    /// Returns an error if the monitor semaphore has been closed.
    pub fn try_acquire_with_count(&self, thread_id: u64, saved_count: usize) -> Result<bool> {
        let count_to_set = saved_count.max(1);
        match self.lock.try_acquire() {
            Ok(permit) => {
                permit.forget();
                self.record_acquire_owner(thread_id);
                let mut state = self.state.lock();
                state.owner = Some(thread_id);
                state.entry_count = count_to_set;
                Ok(true)
            }
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                self.disable_deflation();
                Ok(false)
            }
            Err(tokio::sync::TryAcquireError::Closed) => {
                Err(Error::InternalError("Monitor semaphore closed".into()))
            }
        }
    }

    /// Register a virtual thread waiting to enter this monitor (JDK 25 JEP 491).
    pub fn enqueue_vt_entry_waiter(&self, virtual_thread: Value) {
        self.has_used_wait_or_vt.store(true, Ordering::Release);
        self.uncontended_releases.store(0, Ordering::Relaxed);
        let mut waiters = self.vt_entry_waiters.lock();
        waiters.push_back(virtual_thread);
        self.vt_entry_waiter_count.fetch_add(1, Ordering::AcqRel);
    }

    /// Release the monitor for a virtual thread entering `Object.wait`, atomically registering it
    /// in the monitor's wait-set before releasing ownership so notifications cannot be lost.
    ///
    /// # Errors
    /// Returns `IllegalMonitorStateException` if `thread_id` does not own the monitor.
    pub fn release_for_wait_vt(&self, thread_id: u64, virtual_thread: Value) -> Result<usize> {
        self.has_used_wait_or_vt.store(true, Ordering::Release);
        self.uncontended_releases.store(0, Ordering::Relaxed);
        let saved_count = {
            let mut state = self.state.lock();
            if state.owner != Some(thread_id) {
                return Err(crate::JavaError::IllegalMonitorStateException(
                    "Current thread does not own the monitor".into(),
                )
                .into());
            }
            let saved = state.entry_count;
            self.vt_wait_set.lock().push_back(virtual_thread);
            state.owner = None;
            state.entry_count = 0;
            self.lock.add_permits(1);
            saved
        };
        self.wake_one_vt_entry_waiter();
        Ok(saved_count)
    }

    /// Returns the logical thread ID currently owning this monitor, if any.
    #[must_use]
    pub fn owner_thread_id(&self) -> Option<u64> {
        self.state.lock().owner
    }

    /// Clear any retained virtual thread references during VM shutdown.
    pub fn clear(&self) {
        self.vt_entry_waiters.lock().clear();
        self.vt_entry_waiter_count.store(0, Ordering::Release);
        self.vt_wait_set.lock().clear();
    }

    /// Acquire the monitor lock.
    /// Handles reentrancy: if the current thread already owns the monitor, it increments the count.
    ///
    /// # Errors
    /// if the lock cannot be acquired.
    pub async fn acquire(&self, thread_id: u64) -> Result<()> {
        {
            let mut state = self.state.lock();
            if state.owner == Some(thread_id) {
                state.entry_count += 1;
                return Ok(());
            }
        }

        let permit = match self.lock.try_acquire() {
            Ok(permit) => permit,
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                self.disable_deflation();
                let _waiter_guard = WaiterCountGuard::enter(&self.active_waiters);
                self.lock
                    .acquire()
                    .await
                    .map_err(|_| Error::InternalError("Monitor semaphore closed".into()))?
            }
            Err(tokio::sync::TryAcquireError::Closed) => {
                return Err(Error::InternalError("Monitor semaphore closed".into()));
            }
        };
        permit.forget();
        self.record_acquire_owner(thread_id);

        {
            let mut state = self.state.lock();
            state.owner = Some(thread_id);
            state.entry_count = 1;
        }

        Ok(())
    }

    /// Attempt to acquire the monitor lock without blocking.
    ///
    /// Handles reentrancy: if the current thread already owns the monitor, increments the entry
    /// count and returns `Ok(true)`. Returns `Ok(false)` if another thread currently holds the
    /// monitor.
    ///
    /// # Errors
    /// Returns an error if the monitor semaphore has been closed.
    pub fn try_acquire(&self, thread_id: u64) -> Result<bool> {
        {
            let mut state = self.state.lock();
            if state.owner == Some(thread_id) {
                state.entry_count += 1;
                return Ok(true);
            }
        }

        match self.lock.try_acquire() {
            Ok(permit) => {
                permit.forget();
                self.record_acquire_owner(thread_id);
                let mut state = self.state.lock();
                state.owner = Some(thread_id);
                state.entry_count = 1;
                Ok(true)
            }
            Err(tokio::sync::TryAcquireError::NoPermits) => {
                self.disable_deflation();
                Ok(false)
            }
            Err(tokio::sync::TryAcquireError::Closed) => {
                Err(Error::InternalError("Monitor semaphore closed".into()))
            }
        }
    }

    /// Release the monitor lock.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub fn release(&self, thread_id: u64) -> Result<bool> {
        self.release_inner(thread_id, None::<fn()>)
    }

    /// Release the monitor lock and, when the monitor has been uncontended across consecutive
    /// releases with zero waiters and no `Object.wait`/virtual-thread activity, invoke `on_deflate`
    /// while still holding the semaphore so the object header can safely deflate back to unlocked
    /// (`00`) for zero-FFI JIT thin locking.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub fn release_and_try_deflate(
        &self,
        thread_id: u64,
        on_deflate: impl FnOnce(),
    ) -> Result<bool> {
        self.release_inner(thread_id, Some(on_deflate))
    }

    fn release_inner(&self, thread_id: u64, on_deflate: Option<impl FnOnce()>) -> Result<bool> {
        let released = {
            let mut state = self.state.lock();
            if state.owner != Some(thread_id) {
                return Err(crate::JavaError::IllegalMonitorStateException(
                    "Current thread does not own the monitor".into(),
                )
                .into());
            }

            state.entry_count -= 1;

            if state.entry_count == 0 {
                state.owner = None;
                if let Some(deflate) = on_deflate {
                    if !self.has_used_wait_or_vt.load(Ordering::Acquire)
                        && !self.disallow_deflation.load(Ordering::Acquire)
                        && self.active_waiters.load(Ordering::Acquire) == 0
                        && self.vt_entry_waiter_count.load(Ordering::Acquire) == 0
                    {
                        let streak = self.uncontended_releases.fetch_add(1, Ordering::Relaxed) + 1;
                        if streak >= 2 {
                            self.uncontended_releases.store(0, Ordering::Relaxed);
                            deflate();
                        }
                    } else {
                        self.uncontended_releases.store(0, Ordering::Relaxed);
                    }
                }
                self.lock.add_permits(1);
                true
            } else {
                false
            }
        };
        if released {
            self.wake_one_vt_entry_waiter();
        }
        Ok(released)
    }

    /// Wait for notification.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub async fn wait(&self, thread_id: u64) -> Result<()> {
        // Register for notification before releasing the monitor to prevent lost notifications
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let saved_count = self.release_for_wait(thread_id)?;
        notified.await;
        self.reacquire_after_wait(thread_id, saved_count).await
    }

    /// Wait for notification with a timeout.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub async fn wait_timeout(&self, thread_id: u64, duration: Duration) -> Result<bool> {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let saved_count = self.release_for_wait(thread_id)?;
        let result = tokio::time::timeout(duration, notified).await;
        self.reacquire_after_wait(thread_id, saved_count).await?;

        match result {
            Ok(()) => Ok(true),
            Err(_) => Ok(false),
        }
    }

    /// Wait for notification, checking interrupt flag periodically.
    /// Returns true if interrupted, false if notified.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub async fn wait_interruptibly<F>(&self, thread_id: u64, is_interrupted: F) -> Result<bool>
    where
        F: Fn() -> bool,
    {
        // Register for notification before releasing the monitor to prevent lost notifications
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let saved_count = self.release_for_wait(thread_id)?;

        let mut interrupted = false;
        loop {
            if is_interrupted() {
                interrupted = true;
                break;
            }
            if tokio::time::timeout(Duration::from_millis(10), notified.as_mut())
                .await
                .is_ok()
            {
                break; // Notified
            }
        }

        self.reacquire_after_wait(thread_id, saved_count).await?;
        Ok(interrupted)
    }

    /// Wait for notification with timeout, checking interrupt flag periodically.
    /// Returns true if interrupted, false if notified or timed out.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub async fn wait_timeout_interruptibly<F>(
        &self,
        thread_id: u64,
        duration: Duration,
        is_interrupted: F,
    ) -> Result<bool>
    where
        F: Fn() -> bool,
    {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let saved_count = self.release_for_wait(thread_id)?;

        let deadline = tokio::time::Instant::now() + duration;
        let mut interrupted = false;
        loop {
            if is_interrupted() {
                interrupted = true;
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break; // Timed out
            }
            let poll_duration = remaining.min(Duration::from_millis(10));
            if tokio::time::timeout(poll_duration, notified.as_mut()).await == Ok(()) {
                break; // Notified
            }
        }

        self.reacquire_after_wait(thread_id, saved_count).await?;
        Ok(interrupted)
    }

    /// Release the monitor for wait, returning the saved entry count.
    fn release_for_wait(&self, thread_id: u64) -> Result<usize> {
        self.has_used_wait_or_vt.store(true, Ordering::Release);
        self.uncontended_releases.store(0, Ordering::Relaxed);
        let saved_count = {
            let mut state = self.state.lock();
            if state.owner != Some(thread_id) {
                return Err(crate::JavaError::IllegalMonitorStateException(
                    "Current thread does not own the monitor".into(),
                )
                .into());
            }
            let saved = state.entry_count;
            state.owner = None;
            state.entry_count = 0;
            self.lock.add_permits(1);
            saved
        };
        self.wake_one_vt_entry_waiter();

        Ok(saved_count)
    }

    /// Re-acquire the monitor after wait, restoring the saved entry count.
    async fn reacquire_after_wait(&self, thread_id: u64, saved_count: usize) -> Result<()> {
        let permit = self
            .lock
            .acquire()
            .await
            .map_err(|_| Error::InternalError("Monitor semaphore closed".into()))?;
        permit.forget();

        {
            let mut state = self.state.lock();
            state.owner = Some(thread_id);
            state.entry_count = saved_count;
        }

        Ok(())
    }

    /// Check if the monitor is owned by the given thread.
    #[must_use]
    pub fn is_owned_by(&self, thread_id: u64) -> bool {
        self.state.lock().owner == Some(thread_id)
    }

    /// Transition a notified virtual thread waiter from wait-set to entry-waiter list.
    /// Returns `true` if the virtual thread was still waiting and was notified.
    fn promote_notified_vt(&self, vt: Value) -> bool {
        let state = vt
            .as_object_ref()
            .ok()
            .and_then(|obj| obj.value("state").ok())
            .and_then(|v| v.as_i32().ok())
            .unwrap_or(-1);
        if !matches!(
            state,
            VT_STATE_WAITING | VT_STATE_WAIT | VT_STATE_TIMED_WAITING | VT_STATE_TIMED_WAIT
        ) {
            return false;
        }
        if let Ok(mut obj) = vt.as_object_mut() {
            let _ = obj.set_value("notified", Value::from(true));
        }
        if state == VT_STATE_WAIT {
            let _ = cas_object_field(
                &vt,
                "state",
                &Value::Int(VT_STATE_WAIT),
                Value::Int(VT_STATE_BLOCKED),
            );
        } else if state == VT_STATE_TIMED_WAIT {
            let _ = cas_object_field(
                &vt,
                "state",
                &Value::Int(VT_STATE_TIMED_WAIT),
                Value::Int(VT_STATE_BLOCKED),
            );
        }
        let mut waiters = self.vt_entry_waiters.lock();
        waiters.push_back(vt);
        self.vt_entry_waiter_count.fetch_add(1, Ordering::AcqRel);
        true
    }

    /// Notify one waiting thread.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub fn notify(&self, thread_id: u64) -> Result<()> {
        {
            let state = self.state.lock();
            if state.owner != Some(thread_id) {
                return Err(crate::JavaError::IllegalMonitorStateException(
                    "Current thread does not own the monitor".into(),
                )
                .into());
            }
        }
        loop {
            let next_vt = self.vt_wait_set.lock().pop_front();
            let Some(vt) = next_vt else {
                break;
            };
            if self.promote_notified_vt(vt) {
                return Ok(());
            }
        }
        self.notify.notify_one();
        Ok(())
    }

    /// Notify all waiting threads.
    ///
    /// # Errors
    /// if the current thread does not own the monitor.
    pub fn notify_all(&self, thread_id: u64) -> Result<()> {
        {
            let state = self.state.lock();
            if state.owner != Some(thread_id) {
                return Err(crate::JavaError::IllegalMonitorStateException(
                    "Current thread does not own the monitor".into(),
                )
                .into());
            }
        }
        self.notify.notify_waiters();
        let waiters: Vec<Value> = self.vt_wait_set.lock().drain(..).collect();
        for vt in waiters {
            let _ = self.promote_notified_vt(vt);
        }
        Ok(())
    }
}

const MONITOR_SHARDS: usize = 16;

/// Registry to map Object identities to Monitors.
#[derive(Debug)]
pub struct MonitorRegistry {
    shards: [Mutex<AHashMap<i64, Arc<Monitor>>>; MONITOR_SHARDS],
    count: AtomicUsize,
    unblock_queue: Arc<VirtualThreadUnblockQueue>,
}

impl Default for MonitorRegistry {
    fn default() -> Self {
        Self {
            shards: std::array::from_fn(|_| Mutex::new(AHashMap::default())),
            count: AtomicUsize::new(0),
            unblock_queue: Arc::new(VirtualThreadUnblockQueue::new()),
        }
    }
}

impl MonitorRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of live object monitors currently tracked by this registry.
    #[must_use]
    pub fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    /// Returns `true` if no object monitors are currently registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if a monitor is currently registered for `object_id`.
    #[must_use]
    pub fn contains(&self, object_id: i64) -> bool {
        if self.count.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.shard(object_id).lock().contains_key(&object_id)
    }

    #[inline]
    fn shard(&self, object_id: i64) -> &Mutex<AHashMap<i64, Arc<Monitor>>> {
        let hash = object_id
            .cast_unsigned()
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let idx = usize::try_from(hash >> 60).unwrap_or(0) & (MONITOR_SHARDS - 1);
        #[expect(
            clippy::indexing_slicing,
            reason = "idx is masked to 0..MONITOR_SHARDS"
        )]
        &self.shards[idx]
    }

    /// Get the shared virtual thread unblock queue for this VM.
    #[must_use]
    pub fn unblock_queue(&self) -> &Arc<VirtualThreadUnblockQueue> {
        &self.unblock_queue
    }

    /// Get or create a monitor for the given object identifier.
    pub fn monitor(&self, object_id: i64) -> Arc<Monitor> {
        let mut monitors = self.shard(object_id).lock();
        if let Some(existing) = monitors.get(&object_id) {
            return existing.clone();
        }
        let monitor = Arc::new(Monitor::with_unblock_queue(self.unblock_queue.clone()));
        monitors.insert(object_id, monitor.clone());
        self.count.fetch_add(1, Ordering::Release);
        monitor
    }

    /// Cleanup a monitor.
    pub fn remove(&self, object_id: i64) {
        if self.count.load(Ordering::Acquire) == 0 {
            return;
        }
        let removed = {
            let mut monitors = self.shard(object_id).lock();
            let entry = monitors.remove(&object_id);
            if entry.is_some() {
                self.count.fetch_sub(1, Ordering::Release);
            }
            entry
        };
        if let Some(monitor) = removed {
            monitor.clear();
        }
    }

    /// Clear all retained monitor state and queued virtual threads (called on VM shutdown).
    pub fn clear(&self) {
        self.unblock_queue.clear();
        for shard in &self.shards {
            let drained: Vec<Arc<Monitor>> = {
                let mut monitors = shard.lock();
                let drained: Vec<Arc<Monitor>> = monitors.drain().map(|(_, m)| m).collect();
                if !drained.is_empty() {
                    self.count.fetch_sub(drained.len(), Ordering::Release);
                }
                drained
            };
            for monitor in drained {
                monitor.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JavaError;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    static WAIT_INTERRUPT_ON_FIRST: AtomicBool = AtomicBool::new(false);
    static WAIT_INTERRUPT_AFTER_POLL: AtomicBool = AtomicBool::new(false);
    static WAIT_TIMEOUT_INTERRUPT_ON_FIRST: AtomicBool = AtomicBool::new(false);

    fn assert_illegal_monitor_state(result: &Result<impl Sized>) {
        assert!(matches!(
            result,
            Err(Error::JavaError(JavaError::IllegalMonitorStateException(_)))
        ));
    }

    fn never_interrupted() -> bool {
        false
    }

    fn wait_interrupt_on_first_check() -> bool {
        !WAIT_INTERRUPT_ON_FIRST.swap(true, Ordering::SeqCst)
    }

    fn wait_interrupt_after_poll() -> bool {
        WAIT_INTERRUPT_AFTER_POLL.swap(true, Ordering::SeqCst)
    }

    fn wait_timeout_interrupt_on_first_check() -> bool {
        !WAIT_TIMEOUT_INTERRUPT_ON_FIRST.swap(true, Ordering::SeqCst)
    }

    #[tokio::test]
    async fn test_acquire_release_reentrant_and_errors() -> Result<()> {
        let monitor = Monitor::default();
        monitor.acquire(1).await?;
        assert!(monitor.is_owned_by(1));
        monitor.acquire(1).await?;
        assert!(!monitor.release(1)?);
        assert!(monitor.is_owned_by(1));
        assert!(monitor.release(1)?);
        assert!(!monitor.is_owned_by(1));
        assert_illegal_monitor_state(&monitor.release(1));
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_notify_and_notify_errors() -> Result<()> {
        let monitor = Arc::new(Monitor::new());
        assert_illegal_monitor_state(&monitor.notify(1));
        assert_illegal_monitor_state(&monitor.notify_all(1));
        monitor.acquire(1).await?;

        let waiter = monitor.clone();
        let wait_task = tokio::spawn(async move { waiter.wait(1).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        monitor.acquire(2).await?;
        assert!(monitor.is_owned_by(2));
        assert_illegal_monitor_state(&monitor.notify(1));
        monitor.notify(2)?;
        monitor.release(2)?;
        wait_task.await.expect("wait task")?;
        assert!(monitor.is_owned_by(1));
        monitor.release(1)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_timeout_notified_and_timed_out() -> Result<()> {
        let monitor = Arc::new(Monitor::new());
        monitor.acquire(1).await?;
        let waiter = monitor.clone();
        let wait_task =
            tokio::spawn(async move { waiter.wait_timeout(1, Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        monitor.acquire(2).await?;
        monitor.notify_all(2)?;
        monitor.release(2)?;
        assert!(wait_task.await.expect("wait task")?);
        monitor.release(1)?;

        monitor.acquire(3).await?;
        assert!(!monitor.wait_timeout(3, Duration::from_millis(1)).await?);
        monitor.release(3)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_interruptibly_notified_and_interrupted() -> Result<()> {
        let monitor = Arc::new(Monitor::new());
        monitor.acquire(1).await?;
        let waiter = monitor.clone();
        let wait_task = tokio::spawn(async move {
            waiter
                .wait_interruptibly(1, never_interrupted as fn() -> bool)
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        monitor.acquire(2).await?;
        monitor.notify(2)?;
        monitor.release(2)?;
        assert!(!wait_task.await.expect("wait task")?);
        monitor.release(1)?;

        WAIT_INTERRUPT_ON_FIRST.store(false, Ordering::SeqCst);
        monitor.acquire(3).await?;
        assert!(
            monitor
                .wait_interruptibly(3, wait_interrupt_on_first_check as fn() -> bool)
                .await?
        );
        monitor.release(3)?;

        WAIT_INTERRUPT_AFTER_POLL.store(false, Ordering::SeqCst);
        monitor.acquire(4).await?;
        assert!(
            monitor
                .wait_interruptibly(4, wait_interrupt_after_poll as fn() -> bool)
                .await?
        );
        monitor.release(4)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_timeout_interruptibly_paths() -> Result<()> {
        let monitor = Arc::new(Monitor::new());
        monitor.acquire(1).await?;
        assert!(
            !monitor
                .wait_timeout_interruptibly(
                    1,
                    Duration::from_millis(1),
                    never_interrupted as fn() -> bool
                )
                .await?
        );
        monitor.release(1)?;

        WAIT_TIMEOUT_INTERRUPT_ON_FIRST.store(false, Ordering::SeqCst);
        monitor.acquire(2).await?;
        assert!(
            monitor
                .wait_timeout_interruptibly(
                    2,
                    Duration::from_secs(1),
                    wait_timeout_interrupt_on_first_check as fn() -> bool,
                )
                .await?
        );
        monitor.release(2)?;

        monitor.acquire(3).await?;
        let waiter = monitor.clone();
        let wait_task = tokio::spawn(async move {
            waiter
                .wait_timeout_interruptibly(
                    3,
                    Duration::from_secs(5),
                    never_interrupted as fn() -> bool,
                )
                .await
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        monitor.acquire(4).await?;
        monitor.notify(4)?;
        monitor.release(4)?;
        assert!(!wait_task.await.expect("wait task")?);
        monitor.release(3)?;
        Ok(())
    }

    #[tokio::test]
    async fn test_wait_requires_owner() {
        let monitor = Monitor::new();
        let result = monitor.wait(1).await;
        assert_illegal_monitor_state(&result);
        let result = monitor.wait_timeout(1, Duration::from_millis(1)).await;
        assert_illegal_monitor_state(&result);
        let result = monitor
            .wait_interruptibly(1, never_interrupted as fn() -> bool)
            .await;
        assert_illegal_monitor_state(&result);
        let result = monitor
            .wait_timeout_interruptibly(
                1,
                Duration::from_millis(1),
                never_interrupted as fn() -> bool,
            )
            .await;
        assert_illegal_monitor_state(&result);
    }

    #[tokio::test]
    async fn test_closed_semaphore_errors() -> Result<()> {
        let monitor = Monitor::new();
        monitor.lock.close();
        assert!(matches!(
            monitor.acquire(1).await,
            Err(Error::InternalError(_))
        ));

        let monitor = Monitor::new();
        monitor.acquire(1).await?;
        let saved_count = monitor.release_for_wait(1)?;
        monitor.lock.close();
        assert!(matches!(
            monitor.reacquire_after_wait(1, saved_count).await,
            Err(Error::InternalError(_))
        ));
        Ok(())
    }

    #[test]
    fn test_monitor_registry_new_monitor_and_remove() {
        let registry = MonitorRegistry::new();
        let first = registry.monitor(123);
        let second = registry.monitor(123);
        assert!(Arc::ptr_eq(&first, &second));
        registry.remove(123);
        let third = registry.monitor(123);
        assert!(!Arc::ptr_eq(&first, &third));
    }

    #[test]
    fn test_try_acquire_uncontended_reentrant_and_contended() -> Result<()> {
        let monitor = Monitor::new();
        assert!(monitor.try_acquire(1)?);
        assert!(monitor.is_owned_by(1));
        // Reentrant acquisition succeeds and increments entry count.
        assert!(monitor.try_acquire(1)?);
        // Contended acquisition from another thread fails without blocking.
        assert!(!monitor.try_acquire(2)?);
        assert!(monitor.is_owned_by(1));
        // First release decrements reentrant count without freeing monitor.
        assert!(!monitor.release(1)?);
        assert!(!monitor.try_acquire(2)?);
        // Second release frees monitor so thread 2 can acquire it.
        assert!(monitor.release(1)?);
        assert!(monitor.try_acquire(2)?);
        assert!(monitor.is_owned_by(2));
        assert!(monitor.release(2)?);
        Ok(())
    }

    #[test]
    fn test_try_acquire_closed_semaphore_errors() {
        let monitor = Monitor::new();
        monitor.lock.close();
        assert!(matches!(
            monitor.try_acquire(1),
            Err(Error::InternalError(_))
        ));
    }

    #[test]
    fn test_monitor_deflation_disabled_after_multi_thread_contention_or_revocation() -> Result<()> {
        let deflations = AtomicUsize::new(0);
        let on_deflate = || {
            deflations.fetch_add(1, Ordering::Relaxed);
        };

        // 1. Single-threaded consecutive uncontended releases deflate on the 2nd release.
        let single = Monitor::new();
        for _ in 0..2 {
            assert!(single.try_acquire(1)?);
            single.release_and_try_deflate(1, on_deflate)?;
        }
        assert_eq!(deflations.load(Ordering::Relaxed), 1);

        // 2. Once a second distinct thread owns the monitor, deflation is permanently disabled.
        let shared = Monitor::new();
        assert!(shared.try_acquire(1)?);
        shared.release_and_try_deflate(1, on_deflate)?;
        assert!(shared.try_acquire(2)?);
        shared.release_and_try_deflate(2, on_deflate)?;
        for _ in 0..4 {
            assert!(shared.try_acquire(2)?);
            shared.release_and_try_deflate(2, on_deflate)?;
        }
        assert_eq!(deflations.load(Ordering::Relaxed), 1);

        // 3. Once contention occurs, deflation is permanently disabled even for the original owner.
        let contended = Monitor::new();
        assert!(contended.try_acquire(1)?);
        assert!(!contended.try_acquire(2)?);
        contended.release_and_try_deflate(1, on_deflate)?;
        for _ in 0..4 {
            assert!(contended.try_acquire(1)?);
            contended.release_and_try_deflate(1, on_deflate)?;
        }
        assert_eq!(deflations.load(Ordering::Relaxed), 1);

        // 4. Explicit `disable_deflation()` (used on biased-lock revocation) prevents deflation.
        let revoked = Monitor::new();
        revoked.disable_deflation();
        for _ in 0..4 {
            assert!(revoked.try_acquire(1)?);
            revoked.release_and_try_deflate(1, on_deflate)?;
        }
        assert_eq!(deflations.load(Ordering::Relaxed), 1);
        Ok(())
    }

    #[tokio::test]
    async fn test_virtual_thread_monitor_unblock_queue_and_registry() -> Result<()> {
        let gc = ristretto_gc::GarbageCollector::new();
        let vt_class = crate::test_utils::class(
            "java/lang/VirtualThread",
            &[
                ("onWaitingList", "I"),
                ("next", "Ljava/lang/VirtualThread;"),
                ("state", "I"),
                ("notified", "Z"),
            ],
        )?;
        let make_vt = |state: i32| -> Result<Value> {
            let mut obj = ristretto_classloader::Object::new(vt_class.clone())?;
            obj.set_value("onWaitingList", Value::Int(0))?;
            obj.set_value("next", Value::Object(None))?;
            obj.set_value("state", Value::Int(state))?;
            obj.set_value("notified", Value::from(false))?;
            Ok(Value::try_from_object(&gc, obj)?)
        };

        // cas_object_field failure paths: non-object and missing field.
        assert!(!cas_object_field(
            &Value::Int(1),
            "onWaitingList",
            &Value::Int(0),
            Value::Int(1)
        ));
        let plain_class = crate::test_utils::class("example/Plain", &[])?;
        let plain_val =
            Value::try_from_object(&gc, ristretto_classloader::Object::new(plain_class)?)?;
        assert!(!cas_object_field(
            &plain_val,
            "onWaitingList",
            &Value::Int(0),
            Value::Int(1)
        ));

        // VirtualThreadUnblockQueue: enqueue ignores non-object & duplicates, take_list links VTs.
        let queue = Arc::new(VirtualThreadUnblockQueue::new());
        queue.enqueue(Value::Int(0));
        let vt1 = make_vt(VT_STATE_BLOCKED)?;
        let vt2 = make_vt(VT_STATE_BLOCKED)?;
        queue.enqueue(vt1.clone());
        queue.enqueue(vt1.clone()); // duplicate CAS rejected
        queue.enqueue(vt2.clone());
        let list_head = queue.take_list().await;
        assert!(list_head.is_object());
        let next = list_head.as_object_ref()?.value("next")?;
        assert!(next.is_object() && !next.is_null());

        // Async take_list suspends until enqueue wakes it.
        let queue_bg = queue.clone();
        let waiter = tokio::spawn(async move { queue_bg.take_list().await });
        tokio::task::yield_now().await;
        let vt3 = make_vt(VT_STATE_BLOCKED)?;
        queue.enqueue(vt3);
        let woken = waiter.await.expect("take_list task");
        assert!(woken.is_object() && !woken.is_null());
        queue.clear();
        Ok(())
    }

    #[tokio::test]
    async fn test_virtual_thread_monitor_wait_notify_and_registry() -> Result<()> {
        let gc = ristretto_gc::GarbageCollector::new();
        let vt_class = crate::test_utils::class(
            "java/lang/VirtualThread",
            &[
                ("onWaitingList", "I"),
                ("next", "Ljava/lang/VirtualThread;"),
                ("state", "I"),
                ("notified", "Z"),
            ],
        )?;
        let make_vt = |state: i32| -> Result<Value> {
            let mut obj = ristretto_classloader::Object::new(vt_class.clone())?;
            obj.set_value("onWaitingList", Value::Int(0))?;
            obj.set_value("next", Value::Object(None))?;
            obj.set_value("state", Value::Int(state))?;
            obj.set_value("notified", Value::from(false))?;
            Ok(Value::try_from_object(&gc, obj)?)
        };

        // MonitorRegistry metadata, VT wait-set promotion, try_acquire_with_count, contended acquire.
        let registry = MonitorRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(!registry.contains(55));
        registry.remove(55); // fast path on empty registry

        let monitor = registry.monitor(55);
        assert!(!registry.is_empty());
        assert_eq!(registry.len(), 1);
        assert!(registry.contains(55));

        assert_eq!(monitor.owner_thread_id(), None);
        assert!(monitor.try_acquire_with_count(10, 2)?);
        assert_eq!(monitor.owner_thread_id(), Some(10));
        assert!(!monitor.try_acquire_with_count(20, 1)?);

        // release_for_wait_vt error for non-owner, then success for owner.
        let vt_wait = make_vt(VT_STATE_WAIT)?;
        assert_illegal_monitor_state(&monitor.release_for_wait_vt(99, vt_wait.clone()));
        let saved = monitor.release_for_wait_vt(10, vt_wait.clone())?;
        assert_eq!(saved, 2);

        // Add non-waiting VT and timed-wait VT to exercise notify & notify_all promotion loops.
        assert!(monitor.try_acquire(11)?);
        let vt_not_waiting = make_vt(0)?;
        let vt_timed = make_vt(VT_STATE_TIMED_WAIT)?;
        let vt_entry = make_vt(VT_STATE_BLOCKED)?;
        monitor.enqueue_vt_entry_waiter(vt_entry);
        monitor.vt_wait_set.lock().push_front(vt_not_waiting);
        monitor.vt_wait_set.lock().push_back(vt_timed.clone());
        // notify skips non-waiting VT and promotes vt_wait (VT_STATE_WAIT -> VT_STATE_BLOCKED).
        monitor.notify(11)?;
        assert_eq!(
            vt_wait.as_object_ref()?.value("state")?.as_i32()?,
            VT_STATE_BLOCKED
        );
        // notify_all promotes vt_timed (VT_STATE_TIMED_WAIT -> VT_STATE_BLOCKED).
        monitor.notify_all(11)?;
        assert_eq!(
            vt_timed.as_object_ref()?.value("state")?.as_i32()?,
            VT_STATE_BLOCKED
        );

        // Contended async acquire exercises WaiterCountGuard.
        let mon_bg = monitor.clone();
        let acq = tokio::spawn(async move { mon_bg.acquire(12).await });
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(monitor.release(11)?);
        acq.await.expect("acquire task")?;
        assert!(monitor.release(12)?);

        // Drain unblock queue populated by wake_one_vt_entry_waiter on release.
        let unblocked = registry.unblock_queue().take_list().await;
        assert!(unblocked.is_object() && !unblocked.is_null());

        // try_acquire_with_count and acquire on closed semaphore error.
        let closed_mon = Monitor::new();
        closed_mon.lock.close();
        assert!(matches!(
            closed_mon.try_acquire_with_count(1, 1),
            Err(Error::InternalError(_))
        ));
        assert!(matches!(
            closed_mon.acquire(1).await,
            Err(Error::InternalError(_))
        ));

        // Contended acquire wakes up with error when semaphore is closed while waiting.
        let closing_mon = Arc::new(Monitor::new());
        assert!(closing_mon.try_acquire(1)?);
        let closing_bg = closing_mon.clone();
        let waiter_task = tokio::spawn(async move { closing_bg.acquire(2).await });
        tokio::task::yield_now().await;
        closing_mon.lock.close();
        assert!(matches!(
            waiter_task.await.expect("waiter task"),
            Err(Error::InternalError(_))
        ));

        // take_list waits asynchronously when unblock queue is initially empty.
        let q = registry.unblock_queue().clone();
        let taker = tokio::spawn(async move { q.take_list().await });
        tokio::task::yield_now().await;
        let vt_late = make_vt(VT_STATE_BLOCKED)?;
        registry.unblock_queue().enqueue(vt_late);
        assert!(taker.await.expect("take_list").is_object());

        registry.clear();
        assert!(registry.is_empty());
        Ok(())
    }
}
