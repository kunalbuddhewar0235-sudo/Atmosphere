//! Small, explicit model of Horizon kernel session-object lifetime.
//!
//! A session owns one client endpoint and one server endpoint. Closing either
//! endpoint changes the observable session state and releases exactly one
//! reference. The object may be finalized only after both endpoint references
//! have been released.

use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum KernelSessionState {
    Invalid = 0,
    Normal = 1,
    ClientClosed = 2,
    ServerClosed = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KernelError {
    InvalidSessionId,
    InvalidProcessIdentity,
    AlreadyInitialized,
    NotInitialized,
    ClientEndpointClosed,
    ServerEndpointClosed,
    ReferenceCountUnderflow,
    LiveReferences,
}

impl fmt::Display for KernelError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidSessionId => "session object ID must be nonzero",
            Self::InvalidProcessIdentity => "owning process identity must be nonzero",
            Self::AlreadyInitialized => "kernel session object is already initialized",
            Self::NotInitialized => "kernel session object is not initialized",
            Self::ClientEndpointClosed => "kernel session client endpoint is already closed",
            Self::ServerEndpointClosed => "kernel session server endpoint is already closed",
            Self::ReferenceCountUnderflow => "kernel session reference count underflow",
            Self::LiveReferences => "kernel session object still has live endpoint references",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for KernelError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KernelSessionObject {
    object_id: u64,
    owner_process_identity: u64,
    state: KernelSessionState,
    client_endpoint_open: bool,
    server_endpoint_open: bool,
    reference_count: u32,
    initialized: bool,
}

impl Default for KernelSessionObject {
    fn default() -> Self {
        Self::new()
    }
}

impl KernelSessionObject {
    /// Construct an uninitialized session object, matching the kernel slab
    /// object's pre-initialization state.
    pub const fn new() -> Self {
        Self {
            object_id: 0,
            owner_process_identity: 0,
            state: KernelSessionState::Invalid,
            client_endpoint_open: false,
            server_endpoint_open: false,
            reference_count: 0,
            initialized: false,
        }
    }

    /// Construct and initialize a paired client/server session.
    pub fn create(
        object_id: u64,
        owner_process_identity: u64,
    ) -> Result<Self, KernelError> {
        let mut session = Self::new();
        session.initialize(object_id, owner_process_identity)?;
        Ok(session)
    }

    /// Initialize a fresh object with one reference for each endpoint.
    pub fn initialize(
        &mut self,
        object_id: u64,
        owner_process_identity: u64,
    ) -> Result<(), KernelError> {
        if self.initialized {
            return Err(KernelError::AlreadyInitialized);
        }
        if object_id == 0 {
            return Err(KernelError::InvalidSessionId);
        }
        if owner_process_identity == 0 {
            return Err(KernelError::InvalidProcessIdentity);
        }

        self.object_id = object_id;
        self.owner_process_identity = owner_process_identity;
        self.state = KernelSessionState::Normal;
        self.client_endpoint_open = true;
        self.server_endpoint_open = true;
        self.reference_count = 2;
        self.initialized = true;
        Ok(())
    }

    /// Record client-endpoint destruction. Returns true when no endpoint
    /// references remain and the object is ready to be finalized.
    pub fn on_client_closed(&mut self) -> Result<bool, KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        if !self.client_endpoint_open {
            return Err(KernelError::ClientEndpointClosed);
        }
        let remaining = self.reference_count
            .checked_sub(1)
            .ok_or(KernelError::ReferenceCountUnderflow)?;
        self.client_endpoint_open = false;
        self.reference_count = remaining;
        if self.state == KernelSessionState::Normal {
            self.state = KernelSessionState::ClientClosed;
        }
        Ok(remaining == 0)
    }

    /// Record server-endpoint destruction. Returns true when no endpoint
    /// references remain and the object is ready to be finalized.
    pub fn on_server_closed(&mut self) -> Result<bool, KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        if !self.server_endpoint_open {
            return Err(KernelError::ServerEndpointClosed);
        }
        let remaining = self.reference_count
            .checked_sub(1)
            .ok_or(KernelError::ReferenceCountUnderflow)?;
        self.server_endpoint_open = false;
        self.reference_count = remaining;
        if self.state == KernelSessionState::Normal {
            self.state = KernelSessionState::ServerClosed;
        }
        Ok(remaining == 0)
    }

    /// Reset a session object only after both endpoint references are gone.
    pub fn finalize(&mut self) -> Result<(), KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        if self.reference_count != 0
            || self.client_endpoint_open
            || self.server_endpoint_open
        {
            return Err(KernelError::LiveReferences);
        }
        *self = Self::new();
        Ok(())
    }

    pub const fn object_id(&self) -> Option<u64> {
        if self.initialized { Some(self.object_id) } else { None }
    }

    pub const fn owner_process_identity(&self) -> Option<u64> {
        if self.initialized { Some(self.owner_process_identity) } else { None }
    }

    pub const fn state(&self) -> KernelSessionState {
        self.state
    }

    pub const fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub const fn is_active(&self) -> bool {
        self.initialized
            && matches!(self.state, KernelSessionState::Normal)
            && self.client_endpoint_open
            && self.server_endpoint_open
    }

    pub const fn is_client_endpoint_open(&self) -> bool {
        self.client_endpoint_open
    }

    pub const fn is_server_endpoint_open(&self) -> bool {
        self.server_endpoint_open
    }

    pub const fn reference_count(&self) -> u32 {
        self.reference_count
    }

    pub const fn abi_self_check() -> bool {
        KernelSessionState::Invalid as u8 == 0
            && KernelSessionState::Normal as u8 == 1
            && KernelSessionState::ClientClosed as u8 == 2
            && KernelSessionState::ServerClosed as u8 == 3
            && core::mem::size_of::<KernelSessionState>() == 1
    }
}

pub fn abi_self_check() -> bool {
    KernelSessionObject::abi_self_check()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructor_and_initialization_validate_kernel_identity() {
        let mut session = KernelSessionObject::new();
        assert_eq!(session.state(), KernelSessionState::Invalid);
        assert!(!session.is_initialized());
        assert_eq!(session.reference_count(), 0);

        assert_eq!(
            session.initialize(0, 0x44),
            Err(KernelError::InvalidSessionId),
        );
        assert_eq!(
            session.initialize(7, 0),
            Err(KernelError::InvalidProcessIdentity),
        );
        session.initialize(7, 0x44).unwrap();
        assert_eq!(session.object_id(), Some(7));
        assert_eq!(session.owner_process_identity(), Some(0x44));
        assert_eq!(session.state(), KernelSessionState::Normal);
        assert_eq!(session.reference_count(), 2);
        assert!(session.is_active());
        assert_eq!(
            session.initialize(8, 0x44),
            Err(KernelError::AlreadyInitialized),
        );
    }

    #[test]
    fn endpoint_close_transitions_state_and_releases_exactly_one_reference() {
        let mut session = KernelSessionObject::create(9, 0x55).unwrap();

        assert_eq!(session.on_client_closed(), Ok(false));
        assert_eq!(session.state(), KernelSessionState::ClientClosed);
        assert!(!session.is_client_endpoint_open());
        assert!(session.is_server_endpoint_open());
        assert_eq!(session.reference_count(), 1);
        assert!(!session.is_active());
        assert_eq!(
            session.on_client_closed(),
            Err(KernelError::ClientEndpointClosed),
        );

        assert_eq!(session.on_server_closed(), Ok(true));
        assert_eq!(session.state(), KernelSessionState::ClientClosed);
        assert!(!session.is_server_endpoint_open());
        assert_eq!(session.reference_count(), 0);
        session.finalize().unwrap();
        assert_eq!(session.state(), KernelSessionState::Invalid);
        assert!(!session.is_initialized());
        assert_eq!(session.object_id(), None);
    }

    #[test]
    fn finalize_rejects_live_endpoint_references_and_error_format_is_stable() {
        let mut session = KernelSessionObject::create(10, 0x66).unwrap();
        assert_eq!(session.finalize(), Err(KernelError::LiveReferences));
        assert_eq!(
            KernelError::LiveReferences.to_string(),
            "kernel session object still has live endpoint references",
        );
        session.on_server_closed().unwrap();
        assert_eq!(session.state(), KernelSessionState::ServerClosed);
        session.on_client_closed().unwrap();
        session.finalize().unwrap();
        assert!(abi_self_check());
    }
}
