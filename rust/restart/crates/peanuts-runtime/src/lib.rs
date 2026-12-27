//! Explicit ownership and lifecycle contracts for one running Switch title.

use peanuts_memory::GuestMemory;

/// Maximum logical guest-memory budget supported by the app policy.
pub const MAX_GUEST_MEMORY_BUDGET_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Monotonic identity of an authenticated guest title session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionId(u64);

impl SessionId {
    /// Creates a nonzero session identity.
    pub fn new(value: u64) -> Option<Self> {
        (value != 0).then_some(Self(value))
    }

    /// Returns the opaque identity value.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Guest title lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// Metadata and program content have not completed authentication/loading.
    Created,
    /// Package verification and process construction completed.
    Prepared,
    /// Guest execution is permitted.
    Running,
    /// Execution is paused but resources remain owned by the session.
    Paused,
    /// Guest process exited normally.
    Exited,
    /// Session was stopped and all resources must be retired.
    Stopped,
}

/// Invalid session-state transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionError {
    /// A transition is not valid from the current state.
    InvalidTransition,
    /// A program identity must be nonzero.
    InvalidProgramId,
    /// Guest memory exceeds the hard policy ceiling.
    MemoryBudgetExceeded,
}

/// One title's lifecycle and address-space owner.
#[derive(Debug)]
pub struct TitleSession {
    id: SessionId,
    program_id: u64,
    state: SessionState,
    guest_memory: GuestMemory,
}

impl TitleSession {
    /// Creates a session before package authentication begins.
    pub fn new(
        id: SessionId,
        program_id: u64,
        address_limit: u64,
        guest_memory_budget_bytes: u64,
    ) -> Result<Self, SessionError> {
        if program_id == 0 {
            return Err(SessionError::InvalidProgramId);
        }
        if guest_memory_budget_bytes == 0
            || guest_memory_budget_bytes > MAX_GUEST_MEMORY_BUDGET_BYTES
        {
            return Err(SessionError::MemoryBudgetExceeded);
        }
        Ok(Self {
            id,
            program_id,
            state: SessionState::Created,
            guest_memory: GuestMemory::new(address_limit, guest_memory_budget_bytes),
        })
    }

    /// Returns the session identity.
    pub const fn id(&self) -> SessionId {
        self.id
    }

    /// Returns the title program ID.
    pub const fn program_id(&self) -> u64 {
        self.program_id
    }

    /// Returns the current lifecycle state.
    pub const fn state(&self) -> SessionState {
        self.state
    }

    /// Borrows the session-owned guest address space.
    pub fn guest_memory(&self) -> &GuestMemory {
        &self.guest_memory
    }

    /// Mutably borrows the session-owned guest address space.
    pub fn guest_memory_mut(&mut self) -> &mut GuestMemory {
        &mut self.guest_memory
    }

    /// Commits successful package authentication and process preparation.
    pub fn mark_prepared(&mut self) -> Result<(), SessionError> {
        self.transition(SessionState::Created, SessionState::Prepared)
    }

    /// Starts execution only after preparation.
    pub fn start(&mut self) -> Result<(), SessionError> {
        self.transition(SessionState::Prepared, SessionState::Running)
    }

    /// Pauses active guest execution without releasing resources.
    pub fn pause(&mut self) -> Result<(), SessionError> {
        self.transition(SessionState::Running, SessionState::Paused)
    }

    /// Resumes an already-prepared paused guest.
    pub fn resume(&mut self) -> Result<(), SessionError> {
        self.transition(SessionState::Paused, SessionState::Running)
    }

    /// Records a guest-requested process exit.
    pub fn exit(&mut self) -> Result<(), SessionError> {
        self.transition(SessionState::Running, SessionState::Exited)
    }

    /// Stops the session from any non-stopped state.
    pub fn stop(&mut self) -> Result<(), SessionError> {
        if self.state == SessionState::Stopped {
            return Err(SessionError::InvalidTransition);
        }
        self.state = SessionState::Stopped;
        Ok(())
    }

    fn transition(
        &mut self,
        expected: SessionState,
        next: SessionState,
    ) -> Result<(), SessionError> {
        if self.state != expected {
            return Err(SessionError::InvalidTransition);
        }
        self.state = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> TitleSession {
        let id = match SessionId::new(1) {
            Some(id) => id,
            None => panic!("nonzero session ID rejected"),
        };
        match TitleSession::new(id, 0x0100_0000_0000_1000, 1 << 40, 1 << 30) {
            Ok(session) => session,
            Err(_) => panic!("valid title session rejected"),
        }
    }

    #[test]
    fn enforces_authentication_before_execution() {
        let mut title = session();
        assert_eq!(title.start(), Err(SessionError::InvalidTransition));
        assert!(title.mark_prepared().is_ok());
        assert!(title.start().is_ok());
        assert!(title.pause().is_ok());
        assert!(title.resume().is_ok());
        assert!(title.exit().is_ok());
        assert_eq!(title.state(), SessionState::Exited);
        assert!(title.stop().is_ok());
    }

    #[test]
    fn rejects_invalid_program_and_memory_budget() {
        let id = match SessionId::new(2) {
            Some(id) => id,
            None => panic!("nonzero session ID rejected"),
        };
        assert_eq!(
            TitleSession::new(id, 0, 1 << 40, 1 << 30).err(),
            Some(SessionError::InvalidProgramId)
        );
        assert_eq!(
            TitleSession::new(id, 1, 1 << 40, MAX_GUEST_MEMORY_BUDGET_BYTES + 1).err(),
            Some(SessionError::MemoryBudgetExceeded)
        );
    }

    #[test]
    fn rejects_zero_session_id() {
        assert!(SessionId::new(0).is_none());
    }
}
