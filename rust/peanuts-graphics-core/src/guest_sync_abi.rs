//! Rust port of the fixed-layout Horizon synchronization SVC ABI.
//!
//! This module decodes guest arguments and serializes ABI results only. Kernel
//! wait queues, event lifetime, cancellation, and scheduler completion delivery
//! are intentionally implemented in later synchronization-runtime work.

use crate::guest_memory::GuestMemory;
use crate::horizon_svc::GuestSvcContext;

pub const GUEST_SYNC_MAX_WAIT_HANDLES: usize = 0x40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HorizonSyncSvcId {
    SignalEvent = 0x11,
    ClearEvent = 0x12,
    CloseHandle = 0x16,
    ResetSignal = 0x17,
    WaitSynchronization = 0x18,
    CancelSynchronization = 0x19,
    CreateEvent = 0x45,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum GuestSyncSvcResult {
    Success = 0,
    InvalidHandle = 0xE401,
    InvalidPointer = 0xE601,
    TimedOut = 0xEA01,
    Cancelled = 0xEC01,
    OutOfRange = 0xEE01,
    SessionClosed = 0xF601,
    InvalidState = 0xFA01,
    TerminationRequested = 0x7601,
    OutOfHandles = 0xD201,
    OutOfResource = 0xCE01,
    LimitReached = 0x10801,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum GuestSyncDecodeError {
    None = 0,
    OutOfRange = 1,
    InvalidPointer = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestSyncWaitCall {
    pub output_index_address: u64,
    pub handles_address: u64,
    pub handle_count: i32,
    pub timeout_ns: i64,
    pub handles: [u32; GUEST_SYNC_MAX_WAIT_HANDLES],
}

impl Default for GuestSyncWaitCall {
    fn default() -> Self {
        Self {
            output_index_address: 0,
            handles_address: 0,
            handle_count: 0,
            timeout_ns: 0,
            handles: [0; GUEST_SYNC_MAX_WAIT_HANDLES],
        }
    }
}

pub struct GuestSyncSvcAbi;

impl GuestSyncSvcAbi {
    /// Decode X0=output index pointer, X1=handle array pointer,
    /// X2=handle count (signed 32-bit), X3=timeout (signed 64-bit).
    /// Output is assigned only after every range and memory read succeeds.
    pub fn decode_wait_call(
        context: &GuestSvcContext,
        memory: &GuestMemory,
        output: &mut GuestSyncWaitCall,
    ) -> GuestSyncDecodeError {
        let mut decoded = GuestSyncWaitCall {
            output_index_address: context.x[0],
            handles_address: context.x[1],
            handle_count: context.x[2] as u32 as i32,
            timeout_ns: context.x[3] as i64,
            ..GuestSyncWaitCall::default()
        };

        if decoded.handle_count < 0
            || decoded.handle_count as usize > GUEST_SYNC_MAX_WAIT_HANDLES
        {
            return GuestSyncDecodeError::OutOfRange;
        }
        if !memory.validate_write(decoded.output_index_address, core::mem::size_of::<i32>()) {
            return GuestSyncDecodeError::InvalidPointer;
        }

        if decoded.handle_count > 0 {
            let byte_count = decoded.handle_count as usize * core::mem::size_of::<u32>();
            let mut bytes = [0u8; GUEST_SYNC_MAX_WAIT_HANDLES * core::mem::size_of::<u32>()];
            if memory.read(decoded.handles_address, &mut bytes[..byte_count]).is_err() {
                return GuestSyncDecodeError::InvalidPointer;
            }
            for index in 0..decoded.handle_count as usize {
                let offset = index * core::mem::size_of::<u32>();
                decoded.handles[index] = u32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]);
            }
        }

        *output = decoded;
        GuestSyncDecodeError::None
    }

    pub fn validate_handle_output_pointers(
        memory: &GuestMemory,
        write_handle_address: u64,
        read_handle_address: u64,
    ) -> bool {
        memory.validate_write(write_handle_address, core::mem::size_of::<u32>())
            && memory.validate_write(read_handle_address, core::mem::size_of::<u32>())
    }

    pub fn write_handle(memory: &mut GuestMemory, address: u64, handle: u32) -> bool {
        memory.write(address, &handle.to_le_bytes()).is_ok()
    }

    pub fn write_wait_index(memory: &mut GuestMemory, address: u64, index: i32) -> bool {
        memory.write(address, &index.to_le_bytes()).is_ok()
    }

    pub const fn decode_cancel_handle(context: &GuestSvcContext) -> u32 {
        context.x[0] as u32
    }

    pub const fn normalize_wait_result(result: GuestSyncSvcResult) -> GuestSyncSvcResult {
        match result {
            GuestSyncSvcResult::SessionClosed => GuestSyncSvcResult::Success,
            other => other,
        }
    }

    pub const fn abi_self_check() -> bool {
        GUEST_SYNC_MAX_WAIT_HANDLES == 0x40
            && HorizonSyncSvcId::SignalEvent as u32 == 0x11
            && HorizonSyncSvcId::ClearEvent as u32 == 0x12
            && HorizonSyncSvcId::CloseHandle as u32 == 0x16
            && HorizonSyncSvcId::ResetSignal as u32 == 0x17
            && HorizonSyncSvcId::WaitSynchronization as u32 == 0x18
            && HorizonSyncSvcId::CancelSynchronization as u32 == 0x19
            && HorizonSyncSvcId::CreateEvent as u32 == 0x45
            && GuestSyncSvcResult::InvalidHandle as u32 == 0xE401
            && GuestSyncSvcResult::InvalidPointer as u32 == 0xE601
            && GuestSyncSvcResult::TimedOut as u32 == 0xEA01
            && GuestSyncSvcResult::Cancelled as u32 == 0xEC01
            && GuestSyncSvcResult::OutOfRange as u32 == 0xEE01
            && GuestSyncSvcResult::SessionClosed as u32 == 0xF601
            && GuestSyncSvcResult::OutOfHandles as u32 == 0xD201
            && GuestSyncSvcResult::OutOfResource as u32 == 0xCE01
            && GuestSyncSvcResult::LimitReached as u32 == 0x10801
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::{Permissions, PAGE_SIZE};

    fn memory() -> GuestMemory {
        let mut memory = GuestMemory::new((PAGE_SIZE * 4) as u64).unwrap();
        memory.map(0x1000, PAGE_SIZE, Permissions::READ_WRITE, None).unwrap();
        memory
    }

    #[test]
    fn wait_call_decodes_handles_in_little_endian_and_preserves_signed_timeout() {
        let mut memory = memory();
        memory.write(0x1040, &[0x21, 0, 0, 0, 0x43, 0, 0, 0]).unwrap();
        let context = GuestSvcContext {
            x: [0x1020, 0x1040, 2, u64::MAX, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let mut call = GuestSyncWaitCall::default();

        assert_eq!(
            GuestSyncSvcAbi::decode_wait_call(&context, &memory, &mut call),
            GuestSyncDecodeError::None,
        );
        assert_eq!(call.output_index_address, 0x1020);
        assert_eq!(call.handles_address, 0x1040);
        assert_eq!(call.handle_count, 2);
        assert_eq!(call.timeout_ns, -1);
        assert_eq!(&call.handles[..2], &[0x21, 0x43]);
    }

    #[test]
    fn wait_call_rejects_negative_and_oversized_handle_counts() {
        let memory = memory();
        let mut output = GuestSyncWaitCall {
            output_index_address: 0xDEAD,
            ..GuestSyncWaitCall::default()
        };
        let negative = GuestSvcContext {
            x: [0x1020, 0, (-1i32) as u32 as u64, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            GuestSyncSvcAbi::decode_wait_call(&negative, &memory, &mut output),
            GuestSyncDecodeError::OutOfRange,
        );
        assert_eq!(output.output_index_address, 0xDEAD);

        let oversized = GuestSvcContext {
            x: [
                0x1020,
                0,
                (GUEST_SYNC_MAX_WAIT_HANDLES + 1) as u64,
                0,
                0,
                0,
                0,
                0,
            ],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            GuestSyncSvcAbi::decode_wait_call(&oversized, &memory, &mut output),
            GuestSyncDecodeError::OutOfRange,
        );
        assert_eq!(output.output_index_address, 0xDEAD);
    }

    #[test]
    fn wait_call_validates_output_and_handle_array_pointers() {
        let memory = memory();
        let mut output = GuestSyncWaitCall::default();
        let invalid_output = GuestSvcContext {
            x: [0x9000, 0x1040, 1, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            GuestSyncSvcAbi::decode_wait_call(&invalid_output, &memory, &mut output),
            GuestSyncDecodeError::InvalidPointer,
        );

        let invalid_handles = GuestSvcContext {
            x: [0x1020, 0x9000, 1, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(
            GuestSyncSvcAbi::decode_wait_call(&invalid_handles, &memory, &mut output),
            GuestSyncDecodeError::InvalidPointer,
        );

        assert!(!GuestSyncSvcAbi::validate_handle_output_pointers(
            &memory, 0x1020, 0x9000,
        ));
    }

    #[test]
    fn zero_handle_wait_does_not_dereference_handles_pointer() {
        let memory = memory();
        let context = GuestSvcContext {
            x: [0x1020, 0xFFFF_FFFF_FFFF_F000, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        let mut call = GuestSyncWaitCall::default();
        assert_eq!(
            GuestSyncSvcAbi::decode_wait_call(&context, &memory, &mut call),
            GuestSyncDecodeError::None,
        );
        assert_eq!(call.handle_count, 0);
        assert_eq!(call.handles_address, 0xFFFF_FFFF_FFFF_F000);
    }

    #[test]
    fn handle_and_wait_index_writes_use_little_endian() {
        let mut memory = memory();
        assert!(GuestSyncSvcAbi::write_handle(&mut memory, 0x1000, 0x1234_ABCD));
        assert!(GuestSyncSvcAbi::write_wait_index(&mut memory, 0x1004, -1));
        let mut bytes = [0u8; 8];
        memory.read(0x1000, &mut bytes).unwrap();
        assert_eq!(bytes, [0xCD, 0xAB, 0x34, 0x12, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert!(!GuestSyncSvcAbi::write_handle(&mut memory, 0x9000, 0));
    }

    #[test]
    fn cancel_handle_and_result_normalization_match_native_abi() {
        let context = GuestSvcContext {
            x: [0x1234_5678_ABCD_EF01, 0, 0, 0, 0, 0, 0, 0],
            ..GuestSvcContext::default()
        };
        assert_eq!(GuestSyncSvcAbi::decode_cancel_handle(&context), 0xABCD_EF01);
        assert_eq!(
            GuestSyncSvcAbi::normalize_wait_result(GuestSyncSvcResult::SessionClosed),
            GuestSyncSvcResult::Success,
        );
        assert_eq!(
            GuestSyncSvcAbi::normalize_wait_result(GuestSyncSvcResult::TimedOut),
            GuestSyncSvcResult::TimedOut,
        );
    }

    #[test]
    fn sync_svc_abi_values_are_stable() {
        assert!(GuestSyncSvcAbi::abi_self_check());
        assert_eq!(GuestSyncSvcResult::TerminationRequested as u32, (59 << 9) | 1);
        assert_eq!(GuestSyncSvcResult::InvalidState as u32, (125 << 9) | 1);
        assert_eq!(GuestSyncSvcResult::LimitReached as u32, (132 << 9) | 1);
        assert_eq!(HorizonSyncSvcId::WaitSynchronization as u32, 0x18);
    }
}
