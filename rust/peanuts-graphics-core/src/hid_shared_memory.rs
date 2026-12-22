//! Switch HID shared-memory ring publication.
//!
//! Layout follows the Atmosphère/Ryujinx-compatible 0x40000 SharedMemory:
//! TouchScreen RingLifo at 0x400 and Npad[0].InternalState FullKey/SystemExt
//! ring buffers at 0x9A28 and 0xAE08. Only changed ring ranges are copied into
//! each mapped guest view, never the full 256 KiB block per frame.

use crate::guest_memory::{GuestMemory, MemoryError};
use crate::hid_input::{HidInputSnapshot, MAXIMUM_TOUCH_POINTS};

pub const HID_SHARED_MEMORY_SIZE: usize = 0x40000;
pub const HID_TOUCH_RING_OFFSET: usize = 0x0400;
pub const HID_TOUCH_RING_SIZE: usize = 0x2C38;
pub const HID_NPAD_ARRAY_OFFSET: usize = 0x9A00;
pub const HID_NPAD_STATE_SIZE: usize = 0x5000;
pub const HID_NPAD_FULL_KEY_RING_OFFSET: usize = HID_NPAD_ARRAY_OFFSET + 0x0028;
pub const HID_NPAD_SYSTEM_EXT_RING_OFFSET: usize = HID_NPAD_ARRAY_OFFSET + 0x1408;
pub const HID_NPAD_RING_SIZE: usize = 0x0350;
pub const HID_NPAD_COUNT: usize = 10;

const RING_HEADER_SIZE: usize = 0x20;
const NPAD_STYLE_FULL_KEY: u32 = 1 << 0;
const NPAD_JOY_ASSIGNMENT_DUAL: u32 = 0;
const NPAD_COMMON_RING_OFFSETS: [usize; 7] = [
    0x0028, // FullKey
    0x0378, // Handheld
    0x06C8, // JoyDual
    0x0A18, // JoyLeft
    0x0D68, // JoyRight
    0x10B8, // Palma
    0x1408, // SystemExt
];
const RING_CAPACITY: u64 = 16;
const TOUCH_STORAGE_SIZE: usize = 0x298;
const NPAD_STORAGE_SIZE: usize = 0x030;
const TOUCH_STATE_SIZE: usize = 0x028;
const TOUCH_START: u32 = 1;
const TOUCH_END: u32 = 2;
const NPAD_CONNECTED: u32 = 1;
const BUTTON_ZL: u64 = 1 << 8;
const BUTTON_ZR: u64 = 1 << 9;
const BUTTON_L_STICK_LEFT: u64 = 1 << 16;
const BUTTON_L_STICK_UP: u64 = 1 << 17;
const BUTTON_L_STICK_RIGHT: u64 = 1 << 18;
const BUTTON_L_STICK_DOWN: u64 = 1 << 19;
const BUTTON_R_STICK_LEFT: u64 = 1 << 20;
const BUTTON_R_STICK_UP: u64 = 1 << 21;
const BUTTON_R_STICK_RIGHT: u64 = 1 << 22;
const BUTTON_R_STICK_DOWN: u64 = 1 << 23;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HidSharedMemoryError {
    InvalidArgument,
    InvalidPermission,
    InvalidAddress,
    InvalidMapping,
    MappingLimit,
    AllocationFailure,
    Memory(MemoryError),
}

impl From<MemoryError> for HidSharedMemoryError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

/// Process-owned backing store and guest mappings for the fixed Switch HID
/// shared-memory object. The backing is allocated once, then ring entries are
/// updated in-place only when the host input sample changes.
pub struct HidSharedMemory {
    object_id: u64,
    bytes: Vec<u8>,
    mapped_bases: [u64; 4],
    mapped_count: usize,
    last_sample_number: u64,
    touch_active: bool,
    npad_active: bool,
    touch_width: u32,
    touch_height: u32,
    npad_state_index: usize,
    touch_clear_pending: bool,
    dirty: bool,
}

impl HidSharedMemory {
    pub fn new(object_id: u64) -> Result<Self, HidSharedMemoryError> {
        if object_id == 0 {
            return Err(HidSharedMemoryError::InvalidArgument);
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(HID_SHARED_MEMORY_SIZE)
            .map_err(|_| HidSharedMemoryError::AllocationFailure)?;
        bytes.resize(HID_SHARED_MEMORY_SIZE, 0);
        let mut value = Self {
            object_id,
            bytes,
            mapped_bases: [0; 4],
            mapped_count: 0,
            last_sample_number: 0,
            touch_active: false,
            npad_active: false,
            touch_width: 1280,
            touch_height: 720,
            npad_state_index: 0,
            touch_clear_pending: false,
            dirty: true,
        };
        value.initialize_layout();
        Ok(value)
    }

    pub fn object_id(&self) -> u64 {
        self.object_id
    }

    pub fn touch_active(&self) -> bool {
        self.touch_active
    }

    pub fn npad_active(&self) -> bool {
        self.npad_active
    }

    pub fn set_touch_active(&mut self, active: bool) {
        if self.touch_active != active {
            if !active {
                self.touch_clear_pending = true;
            }
            self.touch_active = active;
            self.dirty = true;
        }
    }

    pub fn set_npad_active(&mut self, active: bool) {
        if self.npad_active != active {
            self.npad_active = active;
            let npad_base = self.npad_base();
            write_u32(
                &mut self.bytes,
                npad_base,
                if active { NPAD_STYLE_FULL_KEY } else { 0 },
            );
            self.dirty = true;
        }
    }

    pub fn set_npad_state_index(&mut self, index: usize) -> bool {
        if index >= HID_NPAD_COUNT {
            return false;
        }
        if self.npad_state_index != index {
            let previous_base = self.npad_base();
            write_u32(&mut self.bytes, previous_base, 0);
            self.npad_state_index = index;
            let current_base = self.npad_base();
            write_u32(
                &mut self.bytes,
                current_base,
                if self.npad_active { NPAD_STYLE_FULL_KEY } else { 0 },
            );
            self.dirty = true;
        }
        true
    }

    fn npad_base(&self) -> usize {
        HID_NPAD_ARRAY_OFFSET + self.npad_state_index * HID_NPAD_STATE_SIZE
    }

    fn npad_full_key_ring(&self) -> usize {
        self.npad_base() + 0x0028
    }

    fn npad_system_ext_ring(&self) -> usize {
        self.npad_base() + 0x1408
    }

    pub fn set_touch_resolution(&mut self, width: u32, height: u32) -> bool {
        if width == 0 || height == 0 || width > 8192 || height > 8192 {
            return false;
        }
        if self.touch_width != width || self.touch_height != height {
            self.touch_width = width;
            self.touch_height = height;
            self.dirty = true;
        }
        true
    }

    fn initialize_layout(&mut self) {
        self.initialize_ring(HID_TOUCH_RING_OFFSET);
        // NpadState::Create initializes all seven common-input rings for each
        // of the ten Npad IDs, not only Npad[0].
        for npad_index in 0..HID_NPAD_COUNT {
            let npad_base = HID_NPAD_ARRAY_OFFSET + npad_index * HID_NPAD_STATE_SIZE;
            write_u32(&mut self.bytes, npad_base, 0); // NpadStyleTag::None
            write_u32(&mut self.bytes, npad_base + 4, NPAD_JOY_ASSIGNMENT_DUAL);
            for ring_offset in NPAD_COMMON_RING_OFFSETS {
                self.initialize_ring(npad_base + ring_offset);
            }
        }
    }

    fn initialize_ring(&mut self, offset: usize) {
        write_u64(&mut self.bytes, offset + 8, RING_CAPACITY);
        write_u64(&mut self.bytes, offset + 16, 0);
        write_u64(&mut self.bytes, offset + 24, 0);
    }

    pub fn map_into(
        &mut self,
        memory: &mut GuestMemory,
        address: u64,
        size: usize,
        permission: u32,
    ) -> Result<(), HidSharedMemoryError> {
        if size != HID_SHARED_MEMORY_SIZE || address == 0 {
            return Err(HidSharedMemoryError::InvalidArgument);
        }
        if address % 0x1000 != 0 {
            return Err(HidSharedMemoryError::InvalidAddress);
        }
        // Horizon's HID shared-memory object is created with guest/user
        // permission Read (not ReadWrite). Accepting permission 3 would let
        // a guest title modify kernel-owned controller state and violate the
        // KSharedMemory permission contract.
        if permission != 1 {
            return Err(HidSharedMemoryError::InvalidPermission);
        }
        if self.mapped_bases[..self.mapped_count].contains(&address) {
            return Err(HidSharedMemoryError::InvalidMapping);
        }
        if self.mapped_count >= self.mapped_bases.len() {
            return Err(HidSharedMemoryError::MappingLimit);
        }
        memory.map(
            address,
            size,
            crate::guest_memory::Permissions::READ,
            Some(&self.bytes),
        )?;
        self.mapped_bases[self.mapped_count] = address;
        self.mapped_count += 1;
        Ok(())
    }

    pub fn unmap_from(
        &mut self,
        memory: &mut GuestMemory,
        address: u64,
        size: usize,
    ) -> Result<(), HidSharedMemoryError> {
        if size != HID_SHARED_MEMORY_SIZE || address == 0 || address % 0x1000 != 0 {
            return Err(HidSharedMemoryError::InvalidArgument);
        }
        let Some(position) = self.mapped_bases[..self.mapped_count]
            .iter()
            .position(|base| *base == address)
        else {
            return Err(HidSharedMemoryError::InvalidMapping);
        };
        memory.unmap(address)?;
        for index in position..self.mapped_count - 1 {
            self.mapped_bases[index] = self.mapped_bases[index + 1];
        }
        self.mapped_count -= 1;
        self.mapped_bases[self.mapped_count] = 0;
        Ok(())
    }

    /// Publish one host input sample. It writes only the two relevant ring
    /// regions into mapped guest memory, avoiding a 256 KiB copy every frame.
    pub fn publish_input(
        &mut self,
        memory: &mut GuestMemory,
        snapshot: &HidInputSnapshot,
    ) -> Result<bool, HidSharedMemoryError> {
        if !self.dirty && snapshot.sample_number == self.last_sample_number {
            return Ok(false);
        }

        let sample_number = snapshot.sample_number.max(self.last_sample_number.saturating_add(1)).max(1);
        let publish_touch = self.touch_active || self.touch_clear_pending;
        if publish_touch {
            if self.touch_clear_pending && !self.touch_active {
                self.write_touch_sample(&HidInputSnapshot::default(), sample_number);
            } else {
                self.write_touch_sample(snapshot, sample_number);
            }
        }
        let publish_npad = self.npad_active || self.dirty;
        let npad_base = self.npad_base();
        let npad_rings = [self.npad_full_key_ring(), self.npad_system_ext_ring()];
        if publish_npad {
            self.write_npad_sample(snapshot, sample_number, self.npad_active);
        }

        for &base in &self.mapped_bases[..self.mapped_count] {
            if publish_touch {
                let ring = HID_TOUCH_RING_OFFSET;
                let target = read_u64(&self.bytes, ring + 16) as usize;
                let entry = ring + RING_HEADER_SIZE + target * TOUCH_STORAGE_SIZE;
                memory.initialize(
                    base + entry as u64,
                    &self.bytes[entry..entry + TOUCH_STORAGE_SIZE],
                )?;
                memory.initialize(
                    base + (ring + 16) as u64,
                    &self.bytes[ring + 16..ring + 32],
                )?;
            }
            if publish_npad {
                for ring in npad_rings {
                    let target = read_u64(&self.bytes, ring + 16) as usize;
                    let entry = ring + RING_HEADER_SIZE + target * NPAD_STORAGE_SIZE;
                    memory.initialize(
                        base + entry as u64,
                        &self.bytes[entry..entry + NPAD_STORAGE_SIZE],
                    )?;
                    // Copy RingLifo's buffer-size, current-index and count
                    // words together. This also initializes newly selected
                    // Npad[1..9] ring headers when a game changes its NpadIdType.
                    memory.initialize(
                        base + (ring + 8) as u64,
                        &self.bytes[ring + 8..ring + 32],
                    )?;
                }
                memory.initialize(
                    base + npad_base as u64,
                    &self.bytes[npad_base..npad_base + 8],
                )?;
            }
        }

        self.last_sample_number = sample_number;
        self.touch_clear_pending = false;
        self.dirty = false;
        Ok(true)
    }

    fn write_touch_sample(&mut self, snapshot: &HidInputSnapshot, sample_number: u64) {
        let ring = HID_TOUCH_RING_OFFSET;
        let index = read_u64(&self.bytes, ring + 16);
        let count = read_u64(&self.bytes, ring + 24);
        let target = (index + 1) % RING_CAPACITY;
        let storage = ring + RING_HEADER_SIZE + target as usize * TOUCH_STORAGE_SIZE;

        write_u64(&mut self.bytes, storage, sample_number);
        let state = storage + 8;
        write_u64(&mut self.bytes, state, sample_number);
        let touch_count = (snapshot.touch_count as usize).min(MAXIMUM_TOUCH_POINTS);
        write_u32(&mut self.bytes, state + 8, touch_count as u32);
        write_u32(&mut self.bytes, state + 12, 0);

        for index in 0..MAXIMUM_TOUCH_POINTS {
            let touch_offset = state + 16 + index * TOUCH_STATE_SIZE;
            if index < touch_count {
                let point = snapshot.touches[index];
                let attribute = if point.started {
                    TOUCH_START
                } else if !point.active {
                    TOUCH_END
                } else {
                    0
                };
                let x = (u32::from(point.x) * self.touch_width / u32::from(u16::MAX))
                    .min(self.touch_width);
                let y = (u32::from(point.y) * self.touch_height / u32::from(u16::MAX))
                    .min(self.touch_height);
                write_u64(&mut self.bytes, touch_offset, sample_number);
                write_u32(&mut self.bytes, touch_offset + 8, attribute);
                write_u32(&mut self.bytes, touch_offset + 12, point.pointer_id);
                write_u32(&mut self.bytes, touch_offset + 16, x);
                write_u32(&mut self.bytes, touch_offset + 20, y);
                let diameter = if point.active { 90 } else { 10 };
                write_u32(&mut self.bytes, touch_offset + 24, diameter);
                write_u32(&mut self.bytes, touch_offset + 28, diameter);
                write_u32(&mut self.bytes, touch_offset + 32, 0);
                write_u32(&mut self.bytes, touch_offset + 36, 0);
            } else {
                self.bytes[touch_offset..touch_offset + TOUCH_STATE_SIZE].fill(0);
            }
        }

        write_u64(&mut self.bytes, ring + 16, target);
        write_u64(&mut self.bytes, ring + 24, count.saturating_add(1).min(RING_CAPACITY - 1));
    }

    fn write_npad_sample(
        &mut self,
        snapshot: &HidInputSnapshot,
        sample_number: u64,
        connected: bool,
    ) {
        let mut buttons = snapshot.buttons;
        if snapshot.left_trigger > 16383 {
            buttons |= BUTTON_ZL;
        }
        if snapshot.right_trigger > 16383 {
            buttons |= BUTTON_ZR;
        }
        if snapshot.left_stick_x < -16384 { buttons |= BUTTON_L_STICK_LEFT; }
        if snapshot.left_stick_y > 16384 { buttons |= BUTTON_L_STICK_UP; }
        if snapshot.left_stick_x > 16384 { buttons |= BUTTON_L_STICK_RIGHT; }
        if snapshot.left_stick_y < -16384 { buttons |= BUTTON_L_STICK_DOWN; }
        if snapshot.right_stick_x < -16384 { buttons |= BUTTON_R_STICK_LEFT; }
        if snapshot.right_stick_y > 16384 { buttons |= BUTTON_R_STICK_UP; }
        if snapshot.right_stick_x > 16384 { buttons |= BUTTON_R_STICK_RIGHT; }
        if snapshot.right_stick_y < -16384 { buttons |= BUTTON_R_STICK_DOWN; }

        let full_key_ring = self.npad_full_key_ring();
        let system_ext_ring = self.npad_system_ext_ring();
        let npad_base = self.npad_base();
        self.write_npad_ring(full_key_ring, snapshot, buttons, sample_number, connected);
        self.write_npad_ring(system_ext_ring, snapshot, buttons, sample_number, connected);

        write_u32(
            &mut self.bytes,
            npad_base,
            if connected { NPAD_STYLE_FULL_KEY } else { 0 },
        );
    }

    fn write_npad_ring(
        &mut self,
        ring: usize,
        snapshot: &HidInputSnapshot,
        buttons: u64,
        sample_number: u64,
        connected: bool,
    ) {
        let index = read_u64(&self.bytes, ring + 16);
        let count = read_u64(&self.bytes, ring + 24);
        let target = (index + 1) % RING_CAPACITY;
        let storage = ring + RING_HEADER_SIZE + target as usize * NPAD_STORAGE_SIZE;
        let state = storage + 8;

        write_u64(&mut self.bytes, storage, sample_number);
        write_u64(&mut self.bytes, state, sample_number);
        write_u64(&mut self.bytes, state + 8, buttons);
        write_u32(&mut self.bytes, state + 16, snapshot.left_stick_x as i32 as u32);
        write_u32(&mut self.bytes, state + 20, snapshot.left_stick_y as i32 as u32);
        write_u32(&mut self.bytes, state + 24, snapshot.right_stick_x as i32 as u32);
        write_u32(&mut self.bytes, state + 28, snapshot.right_stick_y as i32 as u32);
        write_u32(
            &mut self.bytes,
            state + 32,
            if connected { NPAD_CONNECTED } else { 0 },
        );
        write_u32(&mut self.bytes, state + 36, 0);

        write_u64(&mut self.bytes, ring + 16, target);
        write_u64(&mut self.bytes, ring + 24, count.saturating_add(1).min(RING_CAPACITY - 1));
    }

    pub fn reset(&mut self) {
        self.mapped_bases = [0; 4];
        self.mapped_count = 0;
        self.last_sample_number = 0;
        self.touch_active = false;
        self.npad_active = false;
        self.npad_state_index = 0;
        self.touch_clear_pending = false;
        self.dirty = true;
        self.bytes.fill(0);
        self.initialize_layout();
    }

    pub fn abi_self_check() -> bool {
        HID_SHARED_MEMORY_SIZE == 0x40000
            && HID_TOUCH_RING_OFFSET == 0x400
            && HID_TOUCH_RING_SIZE == 0x2C38
            && HID_NPAD_ARRAY_OFFSET == 0x9A00
            && HID_NPAD_STATE_SIZE == 0x5000
            && HID_NPAD_FULL_KEY_RING_OFFSET == 0x9A28
            && HID_NPAD_SYSTEM_EXT_RING_OFFSET == 0xAE08
            && RING_HEADER_SIZE == 0x20
            && TOUCH_STORAGE_SIZE == 0x298
            && NPAD_STORAGE_SIZE == 0x30
            && TOUCH_STATE_SIZE == 0x28
            && HID_NPAD_COUNT == 10
            && NPAD_COMMON_RING_OFFSETS[0] == 0x0028
            && NPAD_COMMON_RING_OFFSETS[1] == 0x0378
            && NPAD_COMMON_RING_OFFSETS[2] == 0x06C8
            && NPAD_COMMON_RING_OFFSETS[3] == 0x0A18
            && NPAD_COMMON_RING_OFFSETS[4] == 0x0D68
            && NPAD_COMMON_RING_OFFSETS[5] == 0x10B8
            && NPAD_COMMON_RING_OFFSETS[6] == 0x1408
    }
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// Module-level production ABI guard used by the core initialization check.
pub fn abi_self_check() -> bool {
    HidSharedMemory::abi_self_check()
}
