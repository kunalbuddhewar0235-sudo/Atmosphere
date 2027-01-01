//! Switch HID shared-memory ring publication.
//!
//! Layout follows the Atmosphère/Ryujinx-compatible 0x40000 SharedMemory:
//! TouchScreen RingLifo at 0x400 and Npad[0].InternalState FullKey/SystemExt
//! ring buffers at 0x9A28 and 0xAE08. Only changed ring ranges are copied into
//! each mapped guest view, never the full 256 KiB block per frame.

use crate::guest_memory::{GuestMemory, GuestMemorySharedRegion, MemoryError, Permissions};
use crate::guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools, PoolReservation};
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
// The Horizon RingLifo producer wraps over MaxEntries=16. The backing
// Array17 includes an extra storage slot; index 16 is not part of the ring.
const RING_CAPACITY: u64 = 16; // Active Horizon RingLifo slots.
const RING_STORAGE_SLOT_COUNT: usize = 17; // Array17 backing; slot 16 is reserved.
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
    MemoryPool(GuestMemoryPoolError),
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
    /// Persistent accounting for the host-side producer mirror. Shared page
    /// backing carries separate System-core leases on each committed page.
    _bytes_reservation: Option<PoolReservation>,
    shared_region: Option<GuestMemorySharedRegion>,
    mapped_bases: [u64; 4],
    mapped_count: usize,
    last_sample_number: u64,
    touch_active: bool,
    npad_active: bool,
    touch_width: u32,
    touch_height: u32,
    npad_state_index: usize,
    published_npad_state_index: usize,
    published_npad_active: bool,
    touch_clear_pending: bool,
    dirty: bool,
}

impl HidSharedMemory {
    pub fn new(object_id: u64) -> Result<Self, HidSharedMemoryError> {
        Self::new_inner(object_id, None)
    }

    pub(crate) fn new_with_memory_pools(
        object_id: u64,
        memory_pools: GuestMemoryPools,
    ) -> Result<Self, HidSharedMemoryError> {
        Self::new_inner(object_id, Some(memory_pools))
    }

    fn new_inner(
        object_id: u64,
        memory_pools: Option<GuestMemoryPools>,
    ) -> Result<Self, HidSharedMemoryError> {
        if object_id == 0 {
            return Err(HidSharedMemoryError::InvalidArgument);
        }
        let bytes_reservation = memory_pools.as_ref()
            .map(|pools| pools.reserve_system_core(HID_SHARED_MEMORY_SIZE as u64))
            .transpose()
            .map_err(HidSharedMemoryError::MemoryPool)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(HID_SHARED_MEMORY_SIZE)
            .map_err(|_| HidSharedMemoryError::AllocationFailure)?;
        bytes.resize(HID_SHARED_MEMORY_SIZE, 0);
        let mut value = Self {
            object_id,
            bytes,
            _bytes_reservation: bytes_reservation,
            shared_region: None,
            mapped_bases: [0; 4],
            mapped_count: 0,
            last_sample_number: 0,
            touch_active: false,
            npad_active: false,
            touch_width: 1280,
            touch_height: 720,
            npad_state_index: 0,
            published_npad_state_index: 0,
            published_npad_active: false,
            touch_clear_pending: false,
            dirty: true,
        };
        value.initialize_layout();
        value.shared_region = Some(match memory_pools {
            Some(pools) => GuestMemorySharedRegion::try_from_bytes_with_system_core_pool(
                &value.bytes,
                pools,
            ).map_err(HidSharedMemoryError::Memory)?,
            None => GuestMemorySharedRegion::try_from_bytes(&value.bytes)
                .map_err(HidSharedMemoryError::Memory)?,
        });
        Ok(value)
    }

    pub(crate) fn from_shared_region(
        object_id: u64,
        shared_region: GuestMemorySharedRegion,
    ) -> Result<Self, HidSharedMemoryError> {
        Self::from_shared_region_inner(object_id, shared_region, None)
    }

    pub(crate) fn from_shared_region_with_memory_pools(
        object_id: u64,
        shared_region: GuestMemorySharedRegion,
        memory_pools: GuestMemoryPools,
    ) -> Result<Self, HidSharedMemoryError> {
        Self::from_shared_region_inner(object_id, shared_region, Some(memory_pools))
    }

    fn from_shared_region_inner(
        object_id: u64,
        mut shared_region: GuestMemorySharedRegion,
        memory_pools: Option<GuestMemoryPools>,
    ) -> Result<Self, HidSharedMemoryError> {
        if object_id == 0 || shared_region.size() != HID_SHARED_MEMORY_SIZE {
            return Err(HidSharedMemoryError::InvalidArgument);
        }
        let bytes_reservation = memory_pools.as_ref()
            .map(|pools| pools.reserve_system_core(HID_SHARED_MEMORY_SIZE as u64))
            .transpose()
            .map_err(HidSharedMemoryError::MemoryPool)?;
        if let Some(pools) = memory_pools.as_ref() {
            shared_region.use_system_core_pool(pools.clone());
        }
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(HID_SHARED_MEMORY_SIZE)
            .map_err(|_| HidSharedMemoryError::AllocationFailure)?;
        bytes.resize(HID_SHARED_MEMORY_SIZE, 0);
        shared_region.read_into(0, &mut bytes)
            .map_err(HidSharedMemoryError::Memory)?;
        if memory_pools.is_some() {
            // Materialize any sparse imported pages now, so a guest write before
            // the next HID publish cannot commit an unaccounted/Application page.
            shared_region.write_all(&bytes)
                .map_err(HidSharedMemoryError::Memory)?;
        }
        Ok(Self {
            object_id,
            bytes,
            _bytes_reservation: bytes_reservation,
            shared_region: Some(shared_region),
            mapped_bases: [0; 4],
            mapped_count: 0,
            last_sample_number: 0,
            touch_active: false,
            npad_active: false,
            touch_width: 1280,
            touch_height: 720,
            npad_state_index: 0,
            published_npad_state_index: 0,
            published_npad_active: false,
            touch_clear_pending: false,
            dirty: false,
        })
    }

    pub(crate) fn export_shared_region(
        &self,
    ) -> Result<GuestMemorySharedRegion, HidSharedMemoryError> {
        self.shared_region.as_ref().cloned()
            .ok_or(HidSharedMemoryError::InvalidMapping)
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

    fn npad_base_for_index(index: usize) -> usize {
        HID_NPAD_ARRAY_OFFSET + index * HID_NPAD_STATE_SIZE
    }

    fn npad_base(&self) -> usize {
        Self::npad_base_for_index(self.npad_state_index)
    }

    fn npad_full_key_ring_for_index(index: usize) -> usize {
        Self::npad_base_for_index(index) + 0x0028
    }

    fn npad_system_ext_ring_for_index(index: usize) -> usize {
        Self::npad_base_for_index(index) + 0x1408
    }

    fn npad_rings_for_index(index: usize) -> [usize; 2] {
        [
            Self::npad_full_key_ring_for_index(index),
            Self::npad_system_ext_ring_for_index(index),
        ]
    }

    fn npad_full_key_ring(&self) -> usize {
        Self::npad_full_key_ring_for_index(self.npad_state_index)
    }

    fn npad_system_ext_ring(&self) -> usize {
        Self::npad_system_ext_ring_for_index(self.npad_state_index)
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
        let shared_region = self.shared_region.as_ref()
            .ok_or(HidSharedMemoryError::InvalidMapping)?;
        memory.map_shared_region_alias(address, shared_region, Permissions::READ)?;
        self.mapped_bases[self.mapped_count] = address;
        self.mapped_count += 1;
        Ok(())
    }

    pub(crate) fn has_mappings(&self) -> bool {
        self.mapped_count != 0
    }

    /// Retire every process mapping owned by this shared-memory object.
    /// Process teardown uses this even when guest handles were already closed;
    /// the address-space mapping itself keeps the object alive until this point.
    pub(crate) fn unmap_all_from(
        &mut self,
        memory: &mut GuestMemory,
    ) -> Result<(), HidSharedMemoryError> {
        while self.mapped_count != 0 {
            let address = self.mapped_bases[self.mapped_count - 1];
            self.unmap_from(memory, address, HID_SHARED_MEMORY_SIZE)?;
        }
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
        let previous_npad_index = self.published_npad_state_index;
        let current_npad_index = self.npad_state_index;
        // A player-slot change must publish an explicit disconnected sample
        // into the previously visible slot before the new slot is connected.
        let disconnect_previous_npad = self.published_npad_active
            && (previous_npad_index != current_npad_index || !self.npad_active);
        let publish_current_npad = self.npad_active || !disconnect_previous_npad;
        if publish_npad {
            if disconnect_previous_npad {
                self.write_npad_sample_for_index(
                    previous_npad_index,
                    &HidInputSnapshot::default(),
                    sample_number,
                    false,
                );
            }
            if publish_current_npad {
                self.write_npad_sample_for_index(
                    current_npad_index,
                    snapshot,
                    sample_number,
                    self.npad_active,
                );
            }
        }

        for &base in &self.mapped_bases[..self.mapped_count] {
            if publish_touch {
                let ring = HID_TOUCH_RING_OFFSET;
                let target = read_ring_target(&self.bytes, ring)
                    .ok_or(HidSharedMemoryError::InvalidMapping)?;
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
                let mut output_indices = [None; 2];
                let mut output_count = 0usize;
                if disconnect_previous_npad {
                    output_indices[output_count] = Some(previous_npad_index);
                    output_count += 1;
                }
                if publish_current_npad
                    && (!disconnect_previous_npad || current_npad_index != previous_npad_index)
                {
                    output_indices[output_count] = Some(current_npad_index);
                    output_count += 1;
                }

                for npad_index in output_indices[..output_count].iter().flatten().copied() {
                    for ring in Self::npad_rings_for_index(npad_index) {
                        let target = read_ring_target(&self.bytes, ring)
                            .ok_or(HidSharedMemoryError::InvalidMapping)?;
                        let entry = ring + RING_HEADER_SIZE + target * NPAD_STORAGE_SIZE;
                        memory.initialize(
                            base + entry as u64,
                            &self.bytes[entry..entry + NPAD_STORAGE_SIZE],
                        )?;
                        memory.initialize(
                            base + (ring + 8) as u64,
                            &self.bytes[ring + 8..ring + 32],
                        )?;
                    }
                    let npad_base = Self::npad_base_for_index(npad_index);
                    memory.initialize(
                        base + npad_base as u64,
                        &self.bytes[npad_base..npad_base + 8],
                    )?;
                }
            }
        }

        self.shared_region.as_ref()
            .ok_or(HidSharedMemoryError::InvalidMapping)?
            .write_all(&self.bytes)?;
        self.last_sample_number = sample_number;
        if publish_npad {
            self.published_npad_state_index = current_npad_index;
            self.published_npad_active = self.npad_active;
        }
        self.touch_clear_pending = false;
        self.dirty = false;
        Ok(true)
    }

    fn write_touch_sample(&mut self, snapshot: &HidInputSnapshot, sample_number: u64) {
        let ring = HID_TOUCH_RING_OFFSET;
        let (Some(index), Some(count)) = (
            read_u64(&self.bytes, ring + 16),
            read_u64(&self.bytes, ring + 24),
        ) else {
            return;
        };
        if index >= RING_CAPACITY || count >= RING_CAPACITY {
            return;
        }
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

    fn write_npad_sample_for_index(
        &mut self,
        npad_index: usize,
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

        let full_key_ring = Self::npad_full_key_ring_for_index(npad_index);
        let system_ext_ring = Self::npad_system_ext_ring_for_index(npad_index);
        let npad_base = Self::npad_base_for_index(npad_index);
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
        let (Some(index), Some(count)) = (
            read_u64(&self.bytes, ring + 16),
            read_u64(&self.bytes, ring + 24),
        ) else {
            return;
        };
        if index >= RING_CAPACITY || count >= RING_CAPACITY {
            return;
        }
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
        self.published_npad_state_index = 0;
        self.published_npad_active = false;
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
            && RING_CAPACITY == 16
            && RING_STORAGE_SLOT_COUNT == 17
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

fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    let end = offset.checked_add(8)?;
    let value = bytes.get(offset..end)?;
    let value: [u8; 8] = value.try_into().ok()?;
    Some(u64::from_le_bytes(value))
}

fn read_ring_target(bytes: &[u8], ring_offset: usize) -> Option<usize> {
    let index_offset = ring_offset.checked_add(16)?;
    let index = usize::try_from(read_u64(bytes, index_offset)?).ok()?;
    (index < RING_CAPACITY as usize).then_some(index)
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


#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_memory::PAGE_SIZE;

    #[test]
    fn touch_ring_matches_sixteen_active_slots_and_seventeen_backing_slots() {
        let mut shared = HidSharedMemory::new(1).unwrap();
        let ring = HID_TOUCH_RING_OFFSET;
        let snapshot = HidInputSnapshot::default();

        assert_eq!(read_u64(&shared.bytes, ring + 8).unwrap(), 16);
        for sample in 1..=20u64 {
            shared.write_touch_sample(&snapshot, sample);
            assert_eq!(read_u64(&shared.bytes, ring + 16).unwrap(), sample % 16);
            assert_eq!(read_u64(&shared.bytes, ring + 24).unwrap(), sample.min(15));
        }

        let storage = ring + RING_HEADER_SIZE;
        assert_eq!(read_u64(&shared.bytes, storage).unwrap(), 16);
        assert_eq!(read_u64(&shared.bytes, storage + 4 * TOUCH_STORAGE_SIZE).unwrap(), 20);
        assert_eq!(read_u64(&shared.bytes, storage + 16 * TOUCH_STORAGE_SIZE).unwrap(), 0);
    }

    #[test]
    fn npad_ring_matches_sixteen_active_slots_and_seventeen_backing_slots() {
        let mut shared = HidSharedMemory::new(2).unwrap();
        let ring = HID_NPAD_FULL_KEY_RING_OFFSET;
        let snapshot = HidInputSnapshot::default();

        assert_eq!(read_u64(&shared.bytes, ring + 8).unwrap(), 16);
        for sample in 1..=20u64 {
            shared.write_npad_ring(ring, &snapshot, 0, sample, true);
            assert_eq!(read_u64(&shared.bytes, ring + 16).unwrap(), sample % 16);
            assert_eq!(read_u64(&shared.bytes, ring + 24).unwrap(), sample.min(15));
        }

        let storage = ring + RING_HEADER_SIZE;
        assert_eq!(read_u64(&shared.bytes, storage).unwrap(), 16);
        assert_eq!(read_u64(&shared.bytes, storage + 4 * NPAD_STORAGE_SIZE).unwrap(), 20);
        assert_eq!(read_u64(&shared.bytes, storage + 16 * NPAD_STORAGE_SIZE).unwrap(), 0);
    }

    #[test]
    fn ring_backing_sizes_match_header_plus_seventeen_storage_slots() {
        assert_eq!(
            HID_TOUCH_RING_SIZE,
            RING_HEADER_SIZE + RING_STORAGE_SLOT_COUNT * TOUCH_STORAGE_SIZE,
        );
        assert_eq!(
            HID_NPAD_RING_SIZE,
            RING_HEADER_SIZE + RING_STORAGE_SLOT_COUNT * NPAD_STORAGE_SIZE,
        );
    }

    #[test]
    fn hid_mirror_and_shared_pages_are_charged_to_system_core_until_last_owner_releases() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        };

        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let shared = HidSharedMemory::new_with_memory_pools(0x77, pools.clone()).unwrap();
        let expected_total = (HID_SHARED_MEMORY_SIZE as u64) * 2;
        assert_eq!(pools.snapshot().system_core_used_bytes, expected_total);

        let backing = shared.export_shared_region().unwrap();
        let mut guest = GuestMemory::new_with_pools(
            HID_SHARED_MEMORY_SIZE as u64,
            pools.clone(),
        ).unwrap();
        guest.map_shared_region_alias(
            0x10000,
            &backing,
            Permissions::READ_WRITE,
        ).unwrap();

        drop(backing);
        drop(shared);
        // The mirror is gone, but the guest alias still owns the shared pages.
        assert_eq!(
            pools.snapshot().system_core_used_bytes,
            HID_SHARED_MEMORY_SIZE as u64,
        );

        guest.unmap(0x10000).unwrap();
        // GuestMemory deliberately retains a bounded recycle cache, so its
        // System-core page reservations remain charged until that cache trims.
        assert_eq!(
            pools.snapshot().system_core_used_bytes,
            HID_SHARED_MEMORY_SIZE as u64,
        );
        assert_eq!(guest.trim_cached_backing_pages(), HID_SHARED_MEMORY_SIZE as u64);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn imported_sparse_hid_pages_are_materialized_and_charged_to_receiver_system_pool() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
        };

        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let sparse = GuestMemorySharedRegion::try_zeroed(HID_SHARED_MEMORY_SIZE).unwrap();
        let imported = HidSharedMemory::from_shared_region_with_memory_pools(
            0x88,
            sparse,
            pools.clone(),
        ).unwrap();

        assert_eq!(
            pools.snapshot().system_core_used_bytes,
            (HID_SHARED_MEMORY_SIZE as u64) * 2,
        );
        let backing = imported.export_shared_region().unwrap();
        drop(imported);
        // The producer mirror is released, but the exported backing retains
        // all page leases until the last shared owner disappears.
        assert_eq!(
            pools.snapshot().system_core_used_bytes,
            HID_SHARED_MEMORY_SIZE as u64,
        );
        drop(backing);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

    #[test]
    fn failed_import_releases_staged_system_core_leases_without_populating_source() {
        use crate::guest_memory_pools::{
            GuestMemoryPoolPlan, GuestMemoryPools, APPLET_GAMEPLAY_DEFAULT_BYTES,
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES, SYSTEM_CORE_DISCIPLINE_BYTES,
        };

        let plan = GuestMemoryPoolPlan::calculate(
            MAXIMUM_GUEST_PHYSICAL_MEMORY_BYTES,
            APPLET_GAMEPLAY_DEFAULT_BYTES,
        ).unwrap();
        let pools = GuestMemoryPools::try_new(plan).unwrap();
        let filler_bytes = SYSTEM_CORE_DISCIPLINE_BYTES
            - HID_SHARED_MEMORY_SIZE as u64
            - PAGE_SIZE as u64;
        let filler = pools.reserve_system_core(filler_bytes).unwrap();
        let sparse = GuestMemorySharedRegion::try_zeroed(HID_SHARED_MEMORY_SIZE).unwrap();

        let result = HidSharedMemory::from_shared_region_with_memory_pools(
            0x99,
            sparse.clone(),
            pools.clone(),
        );
        assert!(matches!(
            result,
            Err(HidSharedMemoryError::Memory(MemoryError::BackingBudgetExceeded)),
        ));
        assert_eq!(
            pools.snapshot().system_core_used_bytes,
            filler_bytes,
        );

        let mut observed = vec![0xFF; HID_SHARED_MEMORY_SIZE];
        sparse.read_into(0, &mut observed).unwrap();
        assert!(observed.iter().all(|byte| *byte == 0));

        drop(filler);
        assert_eq!(pools.snapshot().system_core_used_bytes, 0);
    }

}
