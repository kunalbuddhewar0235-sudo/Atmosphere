//! Small, explicit model of Horizon kernel session-object lifetime.
//!
//! A session owns one client endpoint and one server endpoint. Closing either
//! endpoint changes the observable session state and releases exactly one
//! reference. The object may be finalized only after both endpoint references
//! have been released.

use core::fmt;

pub const MAXIMUM_QUEUED_SESSION_REQUESTS: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KernelSessionRequest {
    pub request_id: u64,
    pub client_thread_id: u64,
    pub asynchronous: bool,
}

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
    InvalidRequestId,
    InvalidClientThreadId,
    RequestQueueFull,
    RequestAlreadyInFlight,
    NoPendingRequest,
    WrongRequestId,
    PendingRequests,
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
            Self::InvalidRequestId => "kernel session request ID must be nonzero",
            Self::InvalidClientThreadId => "kernel session client thread ID must be nonzero",
            Self::RequestQueueFull => "kernel session request queue is full",
            Self::RequestAlreadyInFlight => "kernel session already has an in-flight request",
            Self::NoPendingRequest => "kernel session has no pending request",
            Self::WrongRequestId => "kernel session completion request ID does not match",
            Self::PendingRequests => "kernel session still owns pending requests",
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
    request_queue: [Option<KernelSessionRequest>; MAXIMUM_QUEUED_SESSION_REQUESTS],
    request_head: usize,
    request_count: usize,
    in_flight: Option<KernelSessionRequest>,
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
            request_queue: [None; MAXIMUM_QUEUED_SESSION_REQUESTS],
            request_head: 0,
            request_count: 0,
            in_flight: None,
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

    /// Add a client request to the bounded FIFO.
    pub fn enqueue_request(
        &mut self,
        request: KernelSessionRequest,
    ) -> Result<(), KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        if !self.client_endpoint_open {
            return Err(KernelError::ClientEndpointClosed);
        }
        if !self.server_endpoint_open {
            return Err(KernelError::ServerEndpointClosed);
        }
        if request.request_id == 0 {
            return Err(KernelError::InvalidRequestId);
        }
        if request.client_thread_id == 0 {
            return Err(KernelError::InvalidClientThreadId);
        }
        if self.request_count == MAXIMUM_QUEUED_SESSION_REQUESTS {
            return Err(KernelError::RequestQueueFull);
        }
        if self.in_flight.is_some_and(|active| active.request_id == request.request_id)
            || self.request_queue.iter().flatten()
                .any(|queued| queued.request_id == request.request_id)
        {
            return Err(KernelError::InvalidRequestId);
        }
        let tail = (self.request_head + self.request_count)
            % MAXIMUM_QUEUED_SESSION_REQUESTS;
        if self.request_queue[tail].is_some() {
            return Err(KernelError::RequestQueueFull);
        }
        self.request_queue[tail] = Some(request);
        self.request_count += 1;
        Ok(())
    }

    /// Move the oldest queued request into the single server in-flight slot.
    pub fn begin_next_request(
        &mut self,
    ) -> Result<Option<KernelSessionRequest>, KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        if !self.server_endpoint_open {
            return Err(KernelError::ServerEndpointClosed);
        }
        if !self.client_endpoint_open {
            return Err(KernelError::ClientEndpointClosed);
        }
        if self.in_flight.is_some() {
            return Err(KernelError::RequestAlreadyInFlight);
        }
        if self.request_count == 0 {
            return Ok(None);
        }
        let request = self.request_queue[self.request_head]
            .take()
            .ok_or(KernelError::NoPendingRequest)?;
        self.request_head = (self.request_head + 1) % MAXIMUM_QUEUED_SESSION_REQUESTS;
        self.request_count -= 1;
        self.in_flight = Some(request);
        Ok(Some(request))
    }

    /// Complete exactly the active request; later requests remain FIFO queued.
    pub fn complete_request(&mut self, request_id: u64) -> Result<(), KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        let Some(active) = self.in_flight else {
            return Err(KernelError::NoPendingRequest);
        };
        if active.request_id != request_id {
            return Err(KernelError::WrongRequestId);
        }
        self.in_flight = None;
        Ok(())
    }

    pub const fn queued_request_count(&self) -> usize {
        self.request_count
    }

    pub const fn has_in_flight_request(&self) -> bool {
        self.in_flight.is_some()
    }

    pub const fn pending_request_count(&self) -> usize {
        self.request_count + if self.in_flight.is_some() { 1 } else { 0 }
    }

    /// Mirrors KServerSession::IsSignaledImpl.
    pub const fn server_is_signaled(&self) -> bool {
        !self.client_endpoint_open
            || (self.request_count != 0 && self.in_flight.is_none())
    }

    /// Cancel pending work during server-session teardown.
    /// The runtime must publish SessionClosed to any client waiters.
    pub fn cancel_pending_requests(&mut self) -> usize {
        let cancelled = self.pending_request_count();
        self.request_queue.fill(None);
        self.request_head = 0;
        self.request_count = 0;
        self.in_flight = None;
        cancelled
    }

    /// Reset a session object only after both endpoint references and all
    /// queued/in-flight requests have been released.
    pub fn finalize(&mut self) -> Result<(), KernelError> {
        if !self.initialized {
            return Err(KernelError::NotInitialized);
        }
        if self.pending_request_count() != 0 {
            return Err(KernelError::PendingRequests);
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
            && MAXIMUM_QUEUED_SESSION_REQUESTS == 8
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
    fn request_queue_preserves_fifo_and_single_in_flight_semantics() {
        let mut session = KernelSessionObject::create(11, 0x77).unwrap();
        let first = KernelSessionRequest { request_id: 1, client_thread_id: 0xA1, asynchronous: false };
        let second = KernelSessionRequest { request_id: 2, client_thread_id: 0xA2, asynchronous: true };
        session.enqueue_request(first).unwrap();
        session.enqueue_request(second).unwrap();
        assert_eq!(session.queued_request_count(), 2);
        assert!(session.server_is_signaled());
        assert_eq!(session.begin_next_request(), Ok(Some(first)));
        assert_eq!(session.queued_request_count(), 1);
        assert!(session.has_in_flight_request());
        assert!(!session.server_is_signaled());
        assert_eq!(session.begin_next_request(), Err(KernelError::RequestAlreadyInFlight));
        assert_eq!(session.complete_request(99), Err(KernelError::WrongRequestId));
        session.complete_request(1).unwrap();
        assert!(session.server_is_signaled());
        assert_eq!(session.begin_next_request(), Ok(Some(second)));
        session.complete_request(2).unwrap();
        assert_eq!(session.pending_request_count(), 0);
        assert!(!session.server_is_signaled());
    }

    #[test]
    fn request_queue_is_bounded_and_finalization_waits_for_teardown() {
        let mut session = KernelSessionObject::create(12, 0x88).unwrap();
        for id in 1..=MAXIMUM_QUEUED_SESSION_REQUESTS as u64 {
            session.enqueue_request(KernelSessionRequest { request_id: id, client_thread_id: id + 100, asynchronous: false }).unwrap();
        }
        assert_eq!(session.queued_request_count(), MAXIMUM_QUEUED_SESSION_REQUESTS);
        assert_eq!(session.enqueue_request(KernelSessionRequest { request_id: 99, client_thread_id: 199, asynchronous: true }), Err(KernelError::RequestQueueFull));
        session.on_client_closed().unwrap();
        assert!(session.server_is_signaled());
        session.on_server_closed().unwrap();
        assert_eq!(session.finalize(), Err(KernelError::PendingRequests));
        assert_eq!(session.cancel_pending_requests(), MAXIMUM_QUEUED_SESSION_REQUESTS);
        assert_eq!(session.pending_request_count(), 0);
        session.finalize().unwrap();
        assert!(!session.is_initialized());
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
