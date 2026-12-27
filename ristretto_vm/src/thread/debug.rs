use super::{StackEntry, Thread};
use crate::{Frame, Result};
use ristretto_classloader::Value;
use std::sync::Arc;

/// Control-flow outcome returned by [`Thread::debug_before_instruction`].
pub(super) enum DebugStepOutcome {
    Continue,
    ForceEarlyReturn(Option<Value>),
    PopFrames(usize),
    Throw(Value),
}

impl Thread {
    /// Returns the number of call frames currently on this thread's stack.
    pub(crate) fn debug_frame_count(&self) -> usize {
        self.stack.read().materialized_frame_count()
    }

    /// Returns `(stack_depth, method_ptr, bci, line_number)` for the top frame (or zeros if empty).
    pub(crate) fn debug_top_location(&self) -> (usize, usize, usize, usize) {
        let stack = self.stack.read();
        let depth = stack.entries.len();
        let Some(top) = stack.entries.last() else {
            return (0, 0, 0, 0);
        };
        let bci = top.frame.program_counter();
        let method = top.frame.method();
        let line = method.line_number(bci);
        let method_ptr = Arc::as_ptr(method) as usize;
        (depth, method_ptr, bci, line)
    }

    /// Reads local variable `slot` from frame `depth` (0 = top frame) for JVMTI/JDWP inspection.
    pub(crate) fn debug_get_local(
        &self,
        depth: usize,
        slot: usize,
    ) -> crate::jvmti::JvmtiResult<Value> {
        let stack = self.stack.read();
        let total = stack.entries.len();
        if depth >= total {
            return Err(crate::jvmti::JvmtiError::NoMoreFrames);
        }
        let idx = total - 1 - depth;
        let entry = stack
            .entries
            .get(idx)
            .ok_or(crate::jvmti::JvmtiError::NoMoreFrames)?;
        let state = entry
            .state
            .as_ref()
            .ok_or(crate::jvmti::JvmtiError::OpaqueFrame)?;
        state
            .locals
            .get(slot)
            .map_err(|_| crate::jvmti::JvmtiError::InvalidSlot)
    }

    /// Writes `value` into local variable `slot` of frame `depth` (0 = top frame) for JVMTI/JDWP.
    pub(crate) fn debug_set_local(
        &self,
        depth: usize,
        slot: usize,
        value: Value,
    ) -> crate::jvmti::JvmtiResult<()> {
        let mut stack = self.stack.write();
        let total = stack.entries.len();
        if depth >= total {
            return Err(crate::jvmti::JvmtiError::NoMoreFrames);
        }
        let idx = total - 1 - depth;
        let entry = stack
            .entries
            .get_mut(idx)
            .ok_or(crate::jvmti::JvmtiError::NoMoreFrames)?;
        let state = entry
            .state
            .as_mut()
            .ok_or(crate::jvmti::JvmtiError::OpaqueFrame)?;
        let is_wide = matches!(value, Value::Long(_) | Value::Double(_));
        if state.locals.get(slot).is_err() {
            return Err(crate::jvmti::JvmtiError::InvalidSlot);
        }
        if is_wide && state.locals.get(slot + 1).is_err() {
            return Err(crate::jvmti::JvmtiError::InvalidSlot);
        }
        state
            .locals
            .set(slot, value)
            .map_err(|_| crate::jvmti::JvmtiError::InvalidSlot)?;
        if is_wide {
            let _ = state.locals.set(slot + 1, Value::Unused);
        }
        Ok(())
    }

    /// Reads the `this` object (local slot 0) for non-static frame `depth` (0 = top frame).
    pub(crate) fn debug_get_this(&self, depth: usize) -> crate::jvmti::JvmtiResult<Value> {
        let stack = self.stack.read();
        let total = stack.entries.len();
        if depth >= total {
            return Err(crate::jvmti::JvmtiError::NoMoreFrames);
        }
        let idx = total - 1 - depth;
        let entry = stack
            .entries
            .get(idx)
            .ok_or(crate::jvmti::JvmtiError::NoMoreFrames)?;
        if entry.frame.method().is_static() || entry.frame.method().is_native() {
            return Ok(Value::Object(None));
        }
        let state = entry
            .state
            .as_ref()
            .ok_or(crate::jvmti::JvmtiError::OpaqueFrame)?;
        state
            .locals
            .get(0)
            .map_err(|_| crate::jvmti::JvmtiError::InvalidSlot)
    }

    /// Scans the active call stack to locate the first exception handler catching `throwable`,
    /// without mutating frame state or invoking Java code.
    pub(crate) fn find_catch_location(
        &self,
        _current_frame: &Frame,
        throwable: &Value,
    ) -> Option<crate::jvmti::JvmtiLocation> {
        let throwable_class = throwable.as_object_ref().ok()?.class().clone();
        let frames = self.frames().ok()?;
        for frame in frames.iter().rev() {
            let exception_table = frame.method().exception_table();
            if exception_table.is_empty() {
                continue;
            }
            let Ok(pc) = u16::try_from(frame.program_counter()) else {
                continue;
            };
            let cp = frame.constant_pool();
            for entry in exception_table {
                if !entry.range_pc.contains(&pc) {
                    continue;
                }
                let matches_type = if entry.catch_type == 0 {
                    true
                } else if let Ok(catch_name) = cp.try_get_class(entry.catch_type) {
                    let mut cur = Some(throwable_class.clone());
                    let mut found = false;
                    while let Some(cls) = cur {
                        if cls.java_name() == catch_name {
                            found = true;
                            break;
                        }
                        cur = cls.parent().ok().flatten();
                    }
                    found
                } else {
                    false
                };
                if matches_type {
                    return Some(crate::jvmti::JvmtiLocation {
                        class: frame.class().clone(),
                        method: frame.method().clone(),
                        bci: usize::from(entry.handler_pc),
                    });
                }
            }
        }
        None
    }

    /// Evaluates suspension, breakpoints, and single-stepping before executing the next bytecode.
    pub(super) async fn debug_before_instruction(
        &self,
        base_depth: usize,
    ) -> Result<DebugStepOutcome> {
        let jvmti = self.vm()?.jvmti_manager().clone();
        let thread_state = jvmti.thread_state(self.id);

        // 1. Service any existing suspension or queued debugger action first.
        match self.service_debug_suspend(&jvmti, base_depth).await? {
            DebugStepOutcome::Continue => {}
            outcome => return Ok(outcome),
        }

        // If a watchpoint just yielded before executing the watched instruction, do not re-fire
        // breakpoints or single-step at the same PC before letting the instruction execute.
        if thread_state.is_skip_watch_once() {
            return Ok(DebugStepOutcome::Continue);
        }

        let top_info = {
            let stack = self.stack.read();
            let depth = stack.entries.len();
            stack.entries.last().map(|entry| {
                let class = entry.frame.class().clone();
                let method = entry.frame.method().clone();
                let bci = entry.frame.program_counter();
                (depth, class, method, bci)
            })
        };

        let Some((stack_depth, class, method, bci)) = top_info else {
            return Ok(DebugStepOutcome::Continue);
        };

        // 2. Check bytecode breakpoint at (class, method, bci).
        if jvmti.has_breakpoint_at(&class, &method, bci) {
            jvmti.fire_event(&crate::jvmti::JvmtiEventData::Breakpoint {
                thread_id: self.id,
                location: crate::jvmti::JvmtiLocation {
                    class: class.clone(),
                    method: method.clone(),
                    bci,
                },
            });
        }

        // 3. Check single-stepping for this thread (unless a breakpoint already suspended it).
        if !thread_state.should_suspend() && jvmti.has_single_step() {
            let line = method.line_number(bci);
            let method_ptr = Arc::as_ptr(&method) as usize;
            if thread_state.check_step(stack_depth, method_ptr, bci, line) {
                jvmti.fire_event(&crate::jvmti::JvmtiEventData::SingleStep {
                    thread_id: self.id,
                    location: crate::jvmti::JvmtiLocation { class, method, bci },
                });
            }
        }

        // 4. If a Breakpoint or SingleStep event suspended this thread, park BEFORE executing
        //    the instruction at `bci`. Upon resume, return `Continue` so the instruction executes.
        self.service_debug_suspend(&jvmti, base_depth).await
    }

    /// Parks this thread while suspended, servicing `InvokeMethod` / `NewInstance` /
    /// `ForceEarlyReturn` / `PopFrames` / `AsyncStop` actions cleanly.
    async fn service_debug_suspend(
        &self,
        jvmti: &Arc<crate::jvmti::JvmtiManager>,
        _base_depth: usize,
    ) -> Result<DebugStepOutcome> {
        struct ParkedGuard<'a>(&'a crate::jvmti::ThreadDebugState);
        impl Drop for ParkedGuard<'_> {
            fn drop(&mut self) {
                self.0.set_parked(false);
            }
        }

        struct InvokeDepthGuard<'a>(&'a crate::jvmti::ThreadDebugState);
        impl Drop for InvokeDepthGuard<'_> {
            fn drop(&mut self) {
                self.0.exit_invoke();
            }
        }

        let state = jvmti.thread_state(self.id);
        if !state.should_suspend() && !state.has_pending_action() {
            return Ok(DebugStepOutcome::Continue);
        }

        let _parked_guard = ParkedGuard(&state);

        loop {
            if let Some(code) = self.vm().ok().and_then(|vm| vm.exit_code()) {
                return Err(crate::Error::Exit(code));
            }
            if jvmti.is_shutting_down() {
                return Ok(DebugStepOutcome::Continue);
            }

            while let Some(action) = state.pop_action() {
                match action {
                    crate::jvmti::PendingThreadAction::AsyncStop(throwable) => {
                        return Ok(DebugStepOutcome::Throw(throwable));
                    }
                    crate::jvmti::PendingThreadAction::ForceEarlyReturn(value) => {
                        return Ok(DebugStepOutcome::ForceEarlyReturn(value));
                    }
                    crate::jvmti::PendingThreadAction::PopFrames(count) => {
                        return Ok(DebugStepOutcome::PopFrames(count));
                    }
                    crate::jvmti::PendingThreadAction::Invoke(request) => {
                        state.set_parked(false);
                        let resumed_others = if request.single_threaded {
                            Vec::new()
                        } else {
                            let all_ids: Vec<u64> = {
                                let vm = self.vm()?;
                                vm.thread_handles().read().await.keys().copied().collect()
                            };
                            let mut resumed = Vec::new();
                            for tid in all_ids {
                                if tid != self.id
                                    && let Some(other) = jvmti.try_thread_state(tid)
                                    && other.decrement_suspend() > 0
                                {
                                    resumed.push(tid);
                                }
                            }
                            resumed
                        };

                        let response = {
                            state.enter_invoke();
                            let _invoke_guard = InvokeDepthGuard(&state);
                            match Box::pin(self.execute(
                                &request.class,
                                &request.method,
                                &request.arguments,
                            ))
                            .await
                            {
                                Ok(val) => Ok(val),
                                Err(crate::Error::Throwable(exc)) => {
                                    Err(crate::jvmti::SuspendedInvokeError::Exception(exc))
                                }
                                Err(err) => Err(crate::jvmti::SuspendedInvokeError::Internal(
                                    err.to_string(),
                                )),
                            }
                        };

                        for tid in resumed_others {
                            jvmti.thread_state(tid).increment_suspend();
                        }
                        let _ = request.reply.send(response);
                    }
                }
            }

            if !state.should_suspend() {
                return Ok(DebugStepOutcome::Continue);
            }

            state.set_parked(true);
            let notified = state.wake_notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !state.should_suspend()
                || state.has_pending_action()
                || jvmti.is_shutting_down()
                || self.vm().ok().and_then(|vm| vm.exit_code()).is_some()
            {
                continue;
            }
            notified.await;
        }
    }

    /// Parks this thread while suspended outside the interpreter bytecode loop (e.g. at `VMStart`,
    /// `ClassPrepare`, or `Exception` boundaries).
    pub(crate) async fn service_debug_suspend_simple(&self) -> Result<()> {
        if self.debug_exempt {
            return Ok(());
        }
        let jvmti = {
            let Ok(vm) = self.vm() else {
                return Ok(());
            };
            if !vm.is_debug_active() {
                return Ok(());
            }
            vm.jvmti_manager().clone()
        };
        match self.service_debug_suspend(&jvmti, 0).await? {
            DebugStepOutcome::Continue
            | DebugStepOutcome::ForceEarlyReturn(_)
            | DebugStepOutcome::PopFrames(_) => Ok(()),
            DebugStepOutcome::Throw(throwable) => Err(crate::Error::Throwable(throwable)),
        }
    }

    /// Pops `count` interpreted frames above `base_depth` and restores the invoking call's
    /// arguments onto the caller's operand stack so execution re-enters the popped method.
    pub(super) fn debug_pop_frames_for_reinvoke(
        &self,
        base_depth: usize,
        count: usize,
    ) -> Result<()> {
        let mut saved_args = None;
        for _ in 0..count {
            let mut stack = self.stack.write();
            if stack.entries.len() <= base_depth + 1 {
                break;
            }
            let Some(StackEntry {
                frame,
                state,
                mut monitor,
                pop_frame_args,
                ..
            }) = stack.pop()
            else {
                break;
            };
            saved_args = pop_frame_args;
            stack.recycle(frame, state);
            drop(stack);
            let _ = monitor.release();
        }

        if let Some(args) = saved_args {
            let mut stack = self.stack.write();
            if let Some(caller) = stack.entries.last_mut()
                && let Some(state) = caller.state.as_mut()
            {
                for arg in args {
                    state.stack.push(arg)?;
                }
            }
        }
        Ok(())
    }
}
