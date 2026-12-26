//! Rust-owned process identity registry.
//!
//! This is the first migration slice of the legacy process-manager registry.
//! It owns monotonically allocated process IDs and validates manager-scoped
//! tokens. It does not yet own GuestProcessSession, schedulers, or sync runtimes;
//! cross-process lifecycle notification fan-out is a separate integration step.

use std::cell::Cell;
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT_MANAGER_IDENTITY: AtomicU64 = AtomicU64::new(1);

/// Lifecycle states tracked by the process identity registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestProcessManagerState {
    Created = 0,
    Running = 1,
    Exited = 2,
}

/// A move-only capability identifying one process in one manager instance.
///
/// The manager identity prevents a token from becoming valid in a replacement
/// manager even if that manager reuses the same process ID. Fields are private
/// so callers cannot forge or retarget a token.
#[derive(Debug, Default)]
pub struct GuestProcessToken {
    manager_identity: u64,
    process_id: u64,
    // A token has one mutable owner; unlike the C++ token it needs no internal
    // mutex because Rust borrowing serializes release against token access.
    _not_sync: PhantomData<Cell<()>>,
}

impl GuestProcessToken {
    pub fn is_valid(&self) -> bool {
        self.manager_identity != 0 && self.process_id != 0
    }

    /// Stable identity of the manager instance that created this token.
    /// Paired with process_id to scope device-side guest resource caches.
    pub fn manager_identity(&self) -> u64 {
        self.manager_identity
    }

    pub fn process_id(&self) -> u64 {
        self.process_id
    }
}

#[derive(Default)]
struct ProcessManagerState {
    processes: HashMap<u64, GuestProcessManagerState>,
    next_process_id: u64,
}

/// Thread-safe registry for process identities and coarse lifecycle state.
///
/// This is deliberately not yet the multi-process execution/session owner.
/// It is the Rust port of the legacy manager's identity-safe registry and is
/// intended to become the identity layer used by that future owner.
pub struct GuestProcessManager {
    identity: u64,
    state: Mutex<ProcessManagerState>,
}

impl Default for GuestProcessManager {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestProcessManager {
    // Keep fetch_update for the crate's Rust 1.89 MSRV.
    #[allow(deprecated)]
    pub fn new() -> Self {
        Self {
            identity: Self::allocate_identity(),
            state: Mutex::new(ProcessManagerState {
                next_process_id: 1,
                ..ProcessManagerState::default()
            }),
        }
    }

    /// Allocate one never-reused manager identity. Zero is reserved for an
    /// exhausted allocator and causes the new manager to fail closed.
    #[allow(deprecated)] // fetch_update remains available on the crate's Rust 1.89 MSRV.
    fn allocate_identity() -> u64 {
        NEXT_MANAGER_IDENTITY
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                if current == 0 {
                    None
                } else {
                    Some(current.wrapping_add(1))
                }
            })
            .unwrap_or(0)
    }

    fn lock_state(&self) -> MutexGuard<'_, ProcessManagerState> {
        // All mutations are small, private state transitions with no user
        // callbacks. Recovering the guard preserves registry availability if
        // an unrelated caller panics while holding the lock.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Create a process and initialize an empty output token.
    ///
    /// Returns false without changing the token if the manager/token is invalid,
    /// the token is already occupied, memory reservation fails, or IDs are
    /// exhausted.
    pub fn create_process(&self, out_token: &mut GuestProcessToken) -> bool {
        if self.identity == 0 || out_token.is_valid() || out_token.manager_identity != 0
            || out_token.process_id != 0
        {
            return false;
        }

        let mut state = self.lock_state();
        if state.processes.try_reserve(1).is_err() {
            return false;
        }

        while state.next_process_id != 0 {
            let candidate = state.next_process_id;
            state.next_process_id = candidate.checked_add(1).unwrap_or(0);
            if state.processes.contains_key(&candidate) {
                continue;
            }

            state
                .processes
                .insert(candidate, GuestProcessManagerState::Created);
            out_token.manager_identity = self.identity;
            out_token.process_id = candidate;
            return true;
        }
        false
    }

    /// Transition Created -> Running exactly once.
    pub fn start_process(&self, token: &GuestProcessToken) -> bool {
        if !self.owns_token(token) {
            return false;
        }
        let mut state = self.lock_state();
        let Some(process_state) = state.processes.get_mut(&token.process_id) else {
            return false;
        };
        if *process_state != GuestProcessManagerState::Created {
            return false;
        }
        *process_state = GuestProcessManagerState::Running;
        true
    }

    /// Transition Created/Running -> Exited exactly once.
    pub fn terminate_process(&self, token: &GuestProcessToken) -> bool {
        if !self.owns_token(token) {
            return false;
        }
        let mut state = self.lock_state();
        let Some(process_state) = state.processes.get_mut(&token.process_id) else {
            return false;
        };
        if *process_state == GuestProcessManagerState::Exited {
            return false;
        }
        *process_state = GuestProcessManagerState::Exited;
        true
    }

    /// Release only an exited process and invalidate its token atomically.
    pub fn release_process(&self, token: &mut GuestProcessToken) -> bool {
        if !self.owns_token(token) {
            return false;
        }
        let mut state = self.lock_state();
        if state.processes.get(&token.process_id)
            != Some(&GuestProcessManagerState::Exited)
        {
            return false;
        }
        if state.processes.remove(&token.process_id).is_none() {
            return false;
        }
        token.manager_identity = 0;
        token.process_id = 0;
        true
    }

    pub fn process_state(&self, process_id: u64) -> Option<GuestProcessManagerState> {
        if process_id == 0 {
            return None;
        }
        self.lock_state().processes.get(&process_id).copied()
    }

    pub fn process_count(&self) -> usize {
        self.lock_state().processes.len()
    }

    /// Resolve a live manager-scoped token to its process ID for internal
    /// coordinator use. A released or foreign token is rejected.
    pub(crate) fn process_id_for_token(&self, token: &GuestProcessToken) -> Option<u64> {
        if !self.owns_token(token) {
            return None;
        }
        let state = self.lock_state();
        state.processes.contains_key(&token.process_id).then_some(token.process_id)
    }

    /// Internal lifecycle transition used by the session coordinator after
    /// observing the first successfully started guest thread.
    pub(crate) fn start_process_id(&self, process_id: u64) -> bool {
        if process_id == 0 {
            return false;
        }
        let mut state = self.lock_state();
        let Some(process_state) = state.processes.get_mut(&process_id) else {
            return false;
        };
        if *process_state != GuestProcessManagerState::Created {
            return false;
        }
        *process_state = GuestProcessManagerState::Running;
        true
    }

    /// Internal terminal transition used after a GuestProcessSession reaches
    /// Stopped/Faulted. Created processes may terminate without ever starting.
    pub(crate) fn terminate_process_id(&self, process_id: u64) -> bool {
        if process_id == 0 {
            return false;
        }
        let mut state = self.lock_state();
        let Some(process_state) = state.processes.get_mut(&process_id) else {
            return false;
        };
        if *process_state == GuestProcessManagerState::Exited {
            return false;
        }
        *process_state = GuestProcessManagerState::Exited;
        true
    }

    fn owns_token(&self, token: &GuestProcessToken) -> bool {
        self.identity != 0
            && token.manager_identity == self.identity
            && token.process_id != 0
    }

    pub fn abi_self_check() -> bool {
        GuestProcessManagerState::Created as u8 == 0
            && GuestProcessManagerState::Running as u8 == 1
            && GuestProcessManagerState::Exited as u8 == 2
            && !GuestProcessToken::default().is_valid()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn lifecycle_requires_valid_manager_scoped_token_and_expected_state() {
        let manager = GuestProcessManager::new();
        let mut token = GuestProcessToken::default();
        assert!(!token.is_valid());
        assert!(!manager.start_process(&token));
        assert!(!manager.terminate_process(&token));
        assert!(!manager.release_process(&mut token));

        assert!(manager.create_process(&mut token));
        let process_id = token.process_id();
        assert_ne!(process_id, 0);
        assert!(token.is_valid());
        assert_eq!(
            manager.process_state(process_id),
            Some(GuestProcessManagerState::Created)
        );
        assert!(manager.start_process(&token));
        assert!(!manager.start_process(&token));
        assert_eq!(
            manager.process_state(process_id),
            Some(GuestProcessManagerState::Running)
        );
        assert!(!manager.release_process(&mut token));
        assert!(manager.terminate_process(&token));
        assert!(!manager.terminate_process(&token));
        assert_eq!(
            manager.process_state(process_id),
            Some(GuestProcessManagerState::Exited)
        );
        assert!(manager.release_process(&mut token));
        assert!(!token.is_valid());
        assert_eq!(token.process_id(), 0);
        assert_eq!(manager.process_state(process_id), None);
        assert_eq!(manager.process_count(), 0);
    }

    #[test]
    fn created_process_can_be_terminated_without_starting() {
        let manager = GuestProcessManager::new();
        let mut token = GuestProcessToken::default();
        assert!(manager.create_process(&mut token));
        assert!(manager.terminate_process(&token));
        assert_eq!(
            manager.process_state(token.process_id()),
            Some(GuestProcessManagerState::Exited)
        );
        assert!(manager.release_process(&mut token));
    }

    #[test]
    fn creation_rejects_nonempty_output_token_without_mutating_registry() {
        let manager = GuestProcessManager::new();
        let mut token = GuestProcessToken::default();
        assert!(manager.create_process(&mut token));
        let original_id = token.process_id();
        assert!(!manager.create_process(&mut token));
        assert_eq!(token.process_id(), original_id);
        assert_eq!(manager.process_count(), 1);
    }

    #[test]
    fn managers_with_reused_process_ids_reject_foreign_tokens() {
        let first = GuestProcessManager::new();
        let second = GuestProcessManager::new();
        let mut first_token = GuestProcessToken::default();
        let mut second_token = GuestProcessToken::default();
        assert!(first.create_process(&mut first_token));
        assert!(second.create_process(&mut second_token));
        assert_eq!(first_token.process_id(), second_token.process_id());
        assert!(!second.start_process(&first_token));
        assert!(!second.terminate_process(&first_token));
        assert!(!second.release_process(&mut first_token));
        assert_eq!(second.process_count(), 1);
    }

    #[test]
    fn stale_token_cannot_authorize_replacement_manager() {
        let stale_token = {
            let original = GuestProcessManager::new();
            let mut token = GuestProcessToken::default();
            assert!(original.create_process(&mut token));
            token
        };
        let replacement = GuestProcessManager::new();
        let mut replacement_token = GuestProcessToken::default();
        assert!(replacement.create_process(&mut replacement_token));
        assert_eq!(stale_token.process_id(), replacement_token.process_id());
        assert!(!replacement.start_process(&stale_token));
        assert!(!replacement.terminate_process(&stale_token));
    }

    #[test]
    fn released_ids_are_not_reused_and_exhaustion_fails_closed() {
        let manager = GuestProcessManager::new();
        let mut first = GuestProcessToken::default();
        assert!(manager.create_process(&mut first));
        let first_id = first.process_id();
        assert!(manager.terminate_process(&first));
        assert!(manager.release_process(&mut first));

        let mut second = GuestProcessToken::default();
        assert!(manager.create_process(&mut second));
        assert!(second.process_id() > first_id);

        {
            let mut state = manager.lock_state();
            state.next_process_id = u64::MAX;
        }
        let mut last = GuestProcessToken::default();
        assert!(manager.create_process(&mut last));
        assert_eq!(last.process_id(), u64::MAX);
        let mut exhausted = GuestProcessToken::default();
        assert!(!manager.create_process(&mut exhausted));
        assert!(!exhausted.is_valid());
    }

    #[test]
    fn repeated_create_start_exit_release_cycles_do_not_leak_or_reuse_ids() {
        let manager = GuestProcessManager::new();
        let mut previous_id = 0;
        for _ in 0..2048 {
            let mut token = GuestProcessToken::default();
            assert!(manager.create_process(&mut token));
            assert!(token.process_id() > previous_id);
            previous_id = token.process_id();
            assert_eq!(manager.process_count(), 1);
            assert!(manager.start_process(&token));
            assert!(manager.terminate_process(&token));
            assert!(manager.release_process(&mut token));
            assert_eq!(manager.process_count(), 0);
        }
    }

    #[test]
    fn concurrent_registry_operations_allocate_unique_ids() {
        let manager = Arc::new(GuestProcessManager::new());
        let mut workers = Vec::new();
        for _ in 0..8 {
            let manager = Arc::clone(&manager);
            workers.push(thread::spawn(move || {
                let mut ids = Vec::new();
                for _ in 0..64 {
                    let mut token = GuestProcessToken::default();
                    assert!(manager.create_process(&mut token));
                    ids.push(token.process_id());
                    assert!(manager.start_process(&token));
                    assert!(manager.terminate_process(&token));
                    assert!(manager.release_process(&mut token));
                }
                ids
            }));
        }

        let mut all_ids = Vec::new();
        for worker in workers {
            all_ids.extend(worker.join().unwrap());
        }
        let unique_ids = all_ids.iter().copied().collect::<BTreeSet<_>>();
        assert_eq!(unique_ids.len(), 8 * 64);
        assert_eq!(manager.process_count(), 0);
    }

    #[test]
    fn zero_process_id_is_never_queryable() {
        let manager = GuestProcessManager::new();
        assert_eq!(manager.process_state(0), None);
        assert_eq!(manager.process_count(), 0);
    }

    #[test]
    fn manager_reports_its_stable_state_abi() {
        assert!(GuestProcessManager::abi_self_check());
    }
}
