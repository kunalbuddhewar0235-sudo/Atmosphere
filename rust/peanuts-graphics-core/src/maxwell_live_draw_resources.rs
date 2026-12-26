//! Bounded guest-memory resource staging for live GM20B graphics draws.
//!
//! Reads GM20B vertex/fragment shader programs, reflected constant-buffer
//! ranges, bindless TIC/TSC descriptors, and 2D texture/mipchain payloads from
//! process-owned `GuestMemory` using generation/revision checks, compiling the
//! linked SPIR-V 1.3 shader pair and decoding B197 depth state.
//!
//! Fails closed on any unsupported stage, shader decode/linkage/SPIR-V error,
//! missing/conflicting UBO or texture handle, mid-read guest memory change, or
//! budget overflow. Never silently falls back to bootstrap shaders.

use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
use std::sync::Arc;
use crate::memory_pools::{
    reserve_active_memory_pool, resize_active_memory_pool_lease,
    MemoryPoolError, MemoryPoolKind, MemoryPoolLease,
};
use crate::maxwell_command_processor::MaxwellDrawEvent;
use crate::maxwell_render_target::{
    read_guest_render_target_memory, translate_render_targets,
    GuestColorTargetDescription, GuestDepthTargetDescription,
    GuestRenderTargetDescription, GuestRenderTargetMemoryError,
    GuestRenderTargetMemorySnapshot, RenderTargetTranslationError,
};
use crate::maxwell_pipeline_state::{
    MaxwellPipelineStateError, B197_STAGE_GROUP_FRAGMENT, B197_STAGE_GROUP_VERTEX,
};
use crate::maxwell_sph::MAXWELL_SPH_BYTE_LEN;
use crate::maxwell_texture_desc::{
    MaxwellTicDescriptor, MaxwellTscDescriptor, TextureDescError,
};
use crate::maxwell_texture_upload::{
    required_tic_2d_mipchain_source_bytes, TextureDeviceCapabilities, TextureUploadError,
};
use crate::maxwell_vulkan_draw_description::GuestGpuMemoryReader;
use crate::maxwell_vulkan_graphics_pipeline::{
    CompiledGuestGraphicsShaderPair, Gm20bShaderCompileError, GraphicsPipelineDepthState,
    GraphicsPipelineRasterState, GraphicsPipelineStencilState,
};

/// Upper bound on GM20B bytecode read per graphics shader stage (64 KiB).
pub const MAX_GUEST_SHADER_CODE_BYTES: usize = 64 * 1024;
/// Size of one GM20B instruction scheduling group (1 scheduler word + 3 insns).
pub const GM20B_BUNDLE_BYTES: usize = 32;
/// Maximum live textures staged per single draw event.
pub const MAX_LIVE_TEXTURES_PER_DRAW: usize = 16;
/// Maximum unique guest target snapshots staged for one GPFIFO submission batch.
pub const MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES: usize =
    crate::memory_pools::RENDERER_STAGING_RESERVE_BYTES as usize;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LiveDrawResourceError<E> {
    MissingVertexShaderStage,
    MissingFragmentShaderStage,
    UnsupportedShaderStage(u8),
    InvalidShaderProgramAddress(u8),
    ShaderCodeLimitExceeded(u8),
    ShaderCompile(Gm20bShaderCompileError),
    MissingConstantBufferBinding(u8),
    ConflictingConstantBufferBank(u8),
    ConstantBufferTooSmall { bank: u8, required: u64, bound: u32 },
    TooManyTextures(usize),
    MissingTextureHeaderPool,
    MissingTextureSamplerPool,
    MissingBindlessTextureSlot,
    TextureHandleOutOfBounds { slot: u16, bound: u32 },
    TexturePoolIndexOutOfBounds { is_sampler: bool, index: u32, max_index: u32 },
    TextureDescriptor(TextureDescError),
    TextureUpload(TextureUploadError),
    DepthState(MaxwellPipelineStateError),
    RasterState(MaxwellPipelineStateError),
    RenderTargetTranslation(RenderTargetTranslationError),
    RenderTargetMemory(GuestRenderTargetMemoryError<E>),
    RenderTargetSnapshotBudgetExceeded,
    DrawStagingBudgetExceeded,
    MemoryPool(MemoryPoolError),
    GuestMemoryChanged,
    ArithmeticOverflow,
    GuestMemory(E),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedGuestConstantBuffer {
    pub binding: u8,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedGuestTextureResource {
    pub slot: u16,
    pub session_identity: (u64, u64),
    pub source_identity: GuestGpuBufferIdentity,
    pub tic_words: [u32; 8],
    pub tsc_words: [u32; 8],
    pub content_revision: u64,
    pub guest_bytes: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct GuestColorTargetSnapshotKey {
    target: GuestColorTargetDescription,
    identity: GuestGpuBufferIdentity,
    content_revision: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct GuestDepthTargetSnapshotKey {
    target: GuestDepthTargetDescription,
    width: u32,
    height: u32,
    identity: GuestGpuBufferIdentity,
    content_revision: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct GuestRenderTargetSnapshotKey {
    session_identity: (u64, u64),
    colors: Vec<GuestColorTargetSnapshotKey>,
    depth: Option<GuestDepthTargetSnapshotKey>,
}

#[derive(Clone)]
struct GuestRenderTargetSnapshotCacheEntry {
    key: GuestRenderTargetSnapshotKey,
    snapshot: Arc<GuestRenderTargetMemorySnapshot>,
}

/// Batch-local render-target snapshot interner.
///
/// Consecutive draws targeting the same guest surface at the same mapping
/// generation and content revision share the exact same Arc-backed linear
/// snapshot. This prevents a command stream with thousands of draws from
/// duplicating framebuffer-sized host allocations. It is intentionally scoped
/// to one atomic GPFIFO drain so guest writes/revisions cannot go stale across
/// unrelated submissions.
#[derive(Default)]
pub struct GuestRenderTargetSnapshotCache {
    entries: Vec<GuestRenderTargetSnapshotCacheEntry>,
    total_bytes: usize,
    pool_lease: Option<MemoryPoolLease>,
}

struct SnapshotPoolLeaseGuard<'a> {
    lease: &'a mut Option<MemoryPoolLease>,
    pool: MemoryPoolKind,
    previous_bytes: u64,
    committed: bool,
}

impl<'a> SnapshotPoolLeaseGuard<'a> {
    fn reserve(
        lease: &'a mut Option<MemoryPoolLease>,
        pool: MemoryPoolKind,
        bytes: u64,
    ) -> Result<Self, MemoryPoolError> {
        let previous_bytes = lease.as_ref().map_or(0, MemoryPoolLease::bytes);
        resize_active_memory_pool_lease(lease, pool, bytes)?;
        Ok(Self { lease, pool, previous_bytes, committed: false })
    }

    fn commit(mut self, bytes: u64) -> Result<(), MemoryPoolError> {
        resize_active_memory_pool_lease(self.lease, self.pool, bytes)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for SnapshotPoolLeaseGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = resize_active_memory_pool_lease(
                self.lease,
                self.pool,
                self.previous_bytes,
            );
        }
    }
}

impl GuestRenderTargetSnapshotCache {
    fn key_for_description<R: GuestGpuMemoryReader>(
        description: &GuestRenderTargetDescription,
        reader: &R,
    ) -> Result<GuestRenderTargetSnapshotKey, LiveDrawResourceError<R::Error>> {
        let session_identity = reader.session_identity();
        if session_identity.0 == 0 || session_identity.1 == 0 {
            return Err(LiveDrawResourceError::GuestMemoryChanged);
        }
        let mut colors = Vec::new();
        colors.try_reserve_exact(description.colors.len())
            .map_err(|_| LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        for &target in &description.colors {
            let byte_len = target.required_backing_bytes()
                .map_err(LiveDrawResourceError::RenderTargetTranslation)?;
            let (identity, content_revision) = reader
                .identity_and_revision(target.gpu_address, byte_len)
                .map_err(LiveDrawResourceError::GuestMemory)?;
            colors.push(GuestColorTargetSnapshotKey {
                target,
                identity,
                content_revision,
            });
        }
        let depth = if let Some(target) = description.depth {
            let color = description.colors.first()
                .ok_or(LiveDrawResourceError::RenderTargetTranslation(
                    RenderTargetTranslationError::NoColorTarget,
                ))?;
            let width = color.width;
            let height = color.height;
            let byte_len = target.required_backing_bytes(width, height)
                .map_err(LiveDrawResourceError::RenderTargetTranslation)?;
            let (identity, content_revision) = reader
                .identity_and_revision(target.gpu_address, byte_len)
                .map_err(LiveDrawResourceError::GuestMemory)?;
            Some(GuestDepthTargetSnapshotKey {
                target,
                width,
                height,
                identity,
                content_revision,
            })
        } else {
            None
        };
        Ok(GuestRenderTargetSnapshotKey {
            session_identity,
            colors,
            depth,
        })
    }

    fn key_for_snapshot(
        session_identity: (u64, u64),
        snapshot: &GuestRenderTargetMemorySnapshot,
    ) -> GuestRenderTargetSnapshotKey {
        GuestRenderTargetSnapshotKey {
            session_identity,
            colors: snapshot.colors.iter().map(|color| GuestColorTargetSnapshotKey {
                target: color.target,
                identity: color.identity,
                content_revision: color.content_revision,
            }).collect(),
            depth: snapshot.depth.as_ref().map(|depth| {
                let (width, height) = snapshot.colors.first()
                    .map(|color| (color.target.width, color.target.height))
                    .unwrap_or((0, 0));
                GuestDepthTargetSnapshotKey {
                    target: depth.target,
                    width,
                    height,
                    identity: depth.identity,
                    content_revision: depth.content_revision,
                }
            }),
        }
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    fn read_or_get<R: GuestGpuMemoryReader>(
        &mut self,
        description: &GuestRenderTargetDescription,
        reader: &R,
    ) -> Result<Arc<GuestRenderTargetMemorySnapshot>, LiveDrawResourceError<R::Error>> {
        // Rebind accounting after Android can disable/re-enable the process
        // pool manager while this per-submission cache remains alive.
        resize_active_memory_pool_lease(
            &mut self.pool_lease,
            MemoryPoolKind::Application,
            self.total_bytes as u64,
        ).map_err(LiveDrawResourceError::MemoryPool)?;
        let key = Self::key_for_description(description, reader)?;
        if let Some(entry) = self.entries.iter().find(|entry| entry.key == key) {
            return Ok(Arc::clone(&entry.snapshot));
        }

        // Calculate a safe upper bound from guest surface descriptions before
        // materializing any host-side snapshot bytes.
        let mut expected_bytes = 0usize;
        for target in &description.colors {
            let bytes = usize::try_from(target.required_backing_bytes()
                .map_err(LiveDrawResourceError::RenderTargetTranslation)?)
                .map_err(|_| LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
            expected_bytes = expected_bytes.checked_add(bytes)
                .ok_or(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        }
        if let Some(depth) = description.depth {
            let color = description.colors.first().ok_or(
                LiveDrawResourceError::RenderTargetTranslation(RenderTargetTranslationError::NoColorTarget)
            )?;
            let bytes = usize::try_from(depth.required_backing_bytes(color.width, color.height)
                .map_err(LiveDrawResourceError::RenderTargetTranslation)?)
                .map_err(|_| LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
            expected_bytes = expected_bytes.checked_add(bytes)
                .ok_or(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        }
        let reserved_total = self.total_bytes.checked_add(expected_bytes)
            .filter(|total| *total <= MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES)
            .ok_or(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        let reservation = SnapshotPoolLeaseGuard::reserve(
            &mut self.pool_lease,
            MemoryPoolKind::Application,
            reserved_total as u64,
        ).map_err(LiveDrawResourceError::MemoryPool)?;
        let snapshot = read_guest_render_target_memory(description, reader)
            .map_err(LiveDrawResourceError::RenderTargetMemory)?;
        let actual_key = Self::key_for_snapshot(reader.session_identity(), &snapshot);
        if actual_key != key {
            return Err(LiveDrawResourceError::GuestMemoryChanged);
        }

        let mut byte_len = 0usize;
        for color in &snapshot.colors {
            byte_len = byte_len.checked_add(color.linear_bytes.len())
                .ok_or(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        }
        if let Some(depth) = snapshot.depth.as_ref() {
            byte_len = byte_len.checked_add(depth.linear_bytes.len())
                .ok_or(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        }
        let next_total = self.total_bytes.checked_add(byte_len)
            .filter(|total| *total <= MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES)
            .ok_or(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        if byte_len > expected_bytes {
            return Err(LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded);
        }
        self.entries.try_reserve(1)
            .map_err(|_| LiveDrawResourceError::RenderTargetSnapshotBudgetExceeded)?;
        let snapshot = Arc::new(snapshot);
        reservation.commit(next_total as u64)
            .map_err(LiveDrawResourceError::MemoryPool)?;
        self.entries.push(GuestRenderTargetSnapshotCacheEntry {
            key,
            snapshot: Arc::clone(&snapshot),
        });
        self.total_bytes = next_total;
        Ok(snapshot)
    }
}

/// Complete CPU-staged guest GPU resources for one live draw event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StagedGuestDrawResources {
    pub session_identity: (u64, u64),
    pub shaders: CompiledGuestGraphicsShaderPair,
    pub constant_buffers: Vec<StagedGuestConstantBuffer>,
    pub textures: Vec<StagedGuestTextureResource>,
    pub render_targets: Option<Arc<GuestRenderTargetMemorySnapshot>>,
    pub depth_state: Option<GraphicsPipelineDepthState>,
    pub stencil_state: Option<GraphicsPipelineStencilState>,
    pub raster_state: Option<GraphicsPipelineRasterState>,
    /// Retains Application-pool accounting with this staged draw and its clones.
    _pool_lease: Option<Arc<MemoryPoolLease>>,
}

/// A contiguous range of guest draws that bind the same captured render target.
///
/// The plan deliberately preserves order rather than coalescing equal targets:
/// A -> B -> A produces three pass ranges. The caller resolves each range's
/// target from `source_draw_index` and retains the image/framebuffer pins until
/// the submission fence has completed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestRenderTargetPassRange {
    pub draw_range: core::ops::Range<usize>,
    pub source_draw_index: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestRenderTargetPassPlanError {
    MissingDrawResources(usize),
    MissingRenderTarget(usize),
    MissingColorTarget(usize),
    TooManyColorTargets { draw_index: usize, count: usize },
    NonContiguousColorTargetSlot { draw_index: usize, expected: u8, actual: u8 },
    InconsistentTargetWithinPass { draw_index: usize },
}

/// Build the ordered render-pass segmentation used by the live Vulkan path.
///
/// The current graphics pipeline emits one color output, so multiple color
/// attachments are explicitly rejected instead of silently discarding MRT
/// outputs. This also gives tests a deterministic A -> B -> A regression
/// target independent of Vulkan hardware.
fn validate_color_target_slots(
    snapshot: &GuestRenderTargetMemorySnapshot,
    draw_index: usize,
) -> Result<(), GuestRenderTargetPassPlanError> {
    if snapshot.colors.is_empty() {
        return Err(GuestRenderTargetPassPlanError::MissingColorTarget(draw_index));
    }
    if snapshot.colors.len() > crate::maxwell_render_target::MAX_GUEST_COLOR_TARGETS {
        return Err(GuestRenderTargetPassPlanError::TooManyColorTargets {
            draw_index,
            count: snapshot.colors.len(),
        });
    }
    for (expected, color) in snapshot.colors.iter().enumerate() {
        let expected = expected as u8;
        if color.target.index != expected {
            return Err(GuestRenderTargetPassPlanError::NonContiguousColorTargetSlot {
                draw_index,
                expected,
                actual: color.target.index,
            });
        }
    }
    Ok(())
}

pub fn plan_guest_render_target_passes(
    snapshots: &[Option<&GuestRenderTargetMemorySnapshot>],
) -> Result<Vec<GuestRenderTargetPassRange>, GuestRenderTargetPassPlanError> {
    if snapshots.is_empty() {
        return Ok(Vec::new());
    }
    let mut ranges = Vec::new();
    ranges.try_reserve_exact(snapshots.len())
        .map_err(|_| GuestRenderTargetPassPlanError::MissingRenderTarget(0))?;
    let first_target = snapshots[0]
        .ok_or(GuestRenderTargetPassPlanError::MissingRenderTarget(0))?;
    validate_color_target_slots(first_target, 0)?;
    let mut range_start = 0usize;
    let mut range_target = first_target;
    for (index, entry) in snapshots.iter().enumerate().skip(1) {
        let target = entry.as_ref().copied()
            .ok_or(GuestRenderTargetPassPlanError::MissingRenderTarget(index))?;
        validate_color_target_slots(target, index)?;
        if target != range_target {
            ranges.push(GuestRenderTargetPassRange {
                draw_range: range_start..index,
                source_draw_index: range_start,
            });
            range_start = index;
            range_target = target;
        }
    }
    ranges.push(GuestRenderTargetPassRange {
        draw_range: range_start..snapshots.len(),
        source_draw_index: range_start,
    });
    Ok(ranges)
}

/// Returns `true` if any Maxwell B197 graphics shader stage slot is enabled.
pub fn has_enabled_guest_shaders(event: &MaxwellDrawEvent) -> bool {
    event.shader_state.stages.iter().any(|s| s.enabled())
}


fn read_checked_exact_with_identity<R: GuestGpuMemoryReader>(
    reader: &R,
    gpu_va: u64,
    len: usize,
) -> Result<(GuestGpuBufferIdentity, u64, Vec<u8>), LiveDrawResourceError<R::Error>> {
    let (identity, expected_revision) = reader
        .identity_and_revision(gpu_va, len)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    let mut bytes = vec![0u8; len];
    let observed_revision = reader
        .read_with_identity_and_revision(gpu_va, identity, &mut bytes)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    let (identity_after, revision_after) = reader
        .identity_and_revision(gpu_va, len)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    if identity_after != identity
        || observed_revision != expected_revision
        || revision_after != expected_revision
    {
        return Err(LiveDrawResourceError::GuestMemoryChanged);
    }
    Ok((identity, observed_revision, bytes))
}

fn read_checked_exact<R: GuestGpuMemoryReader>(
    reader: &R,
    gpu_va: u64,
    len: usize,
) -> Result<(u64, Vec<u8>), LiveDrawResourceError<R::Error>> {
    let (id, rev_before) = reader
        .identity_and_revision(gpu_va, len)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    let mut out = vec![0u8; len];
    let rev_after = reader
        .read_with_identity_and_revision(gpu_va, id, &mut out)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    if rev_after != rev_before {
        return Err(LiveDrawResourceError::GuestMemoryChanged);
    }
    Ok((rev_after, out))
}

fn same_shader_allocation_at_offset(
    base: GuestGpuBufferIdentity,
    current: GuestGpuBufferIdentity,
    relative_offset: usize,
) -> bool {
    base.memory_handle == current.memory_handle
        && base.allocation_generation == current.allocation_generation
        && base.allocation_offset.checked_add(relative_offset as u64)
            == Some(current.allocation_offset)
}

fn read_gm20b_shader_program<R: GuestGpuMemoryReader>(
    reader: &R,
    stage_id: u8,
    gpu_va: u64,
) -> Result<Vec<u8>, LiveDrawResourceError<R::Error>> {
    let (sph_id, sph_rev) = reader
        .identity_and_revision(gpu_va, MAXWELL_SPH_BYTE_LEN)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    let mut out = vec![0u8; MAXWELL_SPH_BYTE_LEN];
    let rev_after = reader
        .read_with_identity_and_revision(gpu_va, sph_id, &mut out)
        .map_err(LiveDrawResourceError::GuestMemory)?;
    if rev_after != sph_rev {
        return Err(LiveDrawResourceError::GuestMemoryChanged);
    }

    let mut offset = MAXWELL_SPH_BYTE_LEN;
    let mut word = [0u8; 8];
    loop {
        // Read the 8-byte scheduler control word.
        let next_end = offset
            .checked_add(8)
            .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
        if next_end > MAX_GUEST_SHADER_CODE_BYTES {
            return Err(LiveDrawResourceError::ShaderCodeLimitExceeded(stage_id));
        }
        let sched_va = gpu_va
            .checked_add(offset as u64)
            .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
        let (sid, srev) = reader
            .identity_and_revision(sched_va, 8)
            .map_err(LiveDrawResourceError::GuestMemory)?;
        if !same_shader_allocation_at_offset(sph_id, sid, offset) {
            return Err(LiveDrawResourceError::GuestMemoryChanged);
        }
        let s_after = reader
            .read_with_identity_and_revision(sched_va, sid, &mut word)
            .map_err(LiveDrawResourceError::GuestMemory)?;
        if s_after != srev || s_after != sph_rev {
            return Err(LiveDrawResourceError::GuestMemoryChanged);
        }
        out.extend_from_slice(&word);
        offset = next_end;

        // Read up to 3 instruction words in this scheduling group; stop
        // immediately after an unconditional EXIT so unpadded trailing bundles
        // never read past the end of mapped guest memory.
        for _slot in 0..3 {
            let inst_end = offset
                .checked_add(8)
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            if inst_end > MAX_GUEST_SHADER_CODE_BYTES {
                return Err(LiveDrawResourceError::ShaderCodeLimitExceeded(stage_id));
            }
            let inst_va = gpu_va
                .checked_add(offset as u64)
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            let (wid, wrev) = reader
                .identity_and_revision(inst_va, 8)
                .map_err(LiveDrawResourceError::GuestMemory)?;
            if !same_shader_allocation_at_offset(sph_id, wid, offset) {
                return Err(LiveDrawResourceError::GuestMemoryChanged);
            }
            let w_after = reader
                .read_with_identity_and_revision(inst_va, wid, &mut word)
                .map_err(LiveDrawResourceError::GuestMemory)?;
            if w_after != wrev || w_after != sph_rev {
                return Err(LiveDrawResourceError::GuestMemoryChanged);
            }
            out.extend_from_slice(&word);
            offset = inst_end;
            let raw = u64::from_le_bytes(word);
            if raw == crate::maxwell_gm20b_graphics::encode::exit_al() {
                return Ok(out);
            }
        }
    }
}

fn read_u32_words_8(bytes: &[u8]) -> [u32; 8] {
    let mut words = [0u32; 8];
    for (i, w) in words.iter_mut().enumerate() {
        let start = i * 4;
        *w = u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap());
    }
    words
}

/// Captures and compiles guest shaders, UBOs, bindless 2D textures/samplers,
/// and depth state for `event`.
///
/// Returns `Ok(None)` **only** when no guest shader stage is enabled on `event`
/// (preserving legacy bootstrap draw compatibility for Stages 2/3 tests). When
/// any guest shader stage is enabled, every referenced resource is validated
/// strictly and any error fails closed.
pub fn stage_guest_draw_resources<R: GuestGpuMemoryReader>(
    event: &MaxwellDrawEvent,
    reader: &R,
    texture_caps: &TextureDeviceCapabilities,
) -> Result<Option<StagedGuestDrawResources>, LiveDrawResourceError<R::Error>> {
    let mut cache = GuestRenderTargetSnapshotCache::default();
    stage_guest_draw_resources_with_cache(event, reader, texture_caps, &mut cache)
}

/// Resource staging variant that shares one revision-qualified render-target
/// snapshot cache across every draw in the same GPFIFO submission batch.
pub fn stage_guest_draw_resources_with_cache<R: GuestGpuMemoryReader>(
    event: &MaxwellDrawEvent,
    reader: &R,
    texture_caps: &TextureDeviceCapabilities,
    snapshot_cache: &mut GuestRenderTargetSnapshotCache,
) -> Result<Option<StagedGuestDrawResources>, LiveDrawResourceError<R::Error>> {
    if !has_enabled_guest_shaders(event) {
        return Ok(None);
    }

    let mut vs_va: Option<(u8, u64)> = None;
    let mut fs_va: Option<(u8, u64)> = None;
    for stage in &event.shader_state.stages {
        if !stage.enabled() {
            continue;
        }
        let sid = stage.stage_id();
        let va = stage
            .program_gpu_va(event.shader_state.program_region)
            .ok_or(LiveDrawResourceError::InvalidShaderProgramAddress(sid))?;
        match sid {
            0 => {
                if vs_va.is_none() {
                    vs_va = Some((0, va));
                }
            }
            1 => vs_va = Some((1, va)),
            5 => fs_va = Some((5, va)),
            other => return Err(LiveDrawResourceError::UnsupportedShaderStage(other)),
        }
    }

    let (vs_id, vs_addr) = vs_va.ok_or(LiveDrawResourceError::MissingVertexShaderStage)?;
    let (fs_id, fs_addr) = fs_va.ok_or(LiveDrawResourceError::MissingFragmentShaderStage)?;

    let _shader_compile_scratch_lease = reserve_active_memory_pool(
        MemoryPoolKind::System,
        (2 * MAX_GUEST_SHADER_CODE_BYTES + 1024 * 1024) as u64,
    ).map_err(LiveDrawResourceError::MemoryPool)?;
    let vs_bytes = read_gm20b_shader_program(reader, vs_id, vs_addr)?;
    let fs_bytes = read_gm20b_shader_program(reader, fs_id, fs_addr)?;
    let shaders = CompiledGuestGraphicsShaderPair::from_gm20b_programs(&vs_bytes, &fs_bytes)
        .map_err(LiveDrawResourceError::ShaderCompile)?;
    drop(vs_bytes);
    drop(fs_bytes);

    let vertex_spirv_bytes = shaders.vertex_spirv.words().len()
        .checked_mul(core::mem::size_of::<u32>())
        .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    let fragment_spirv_bytes = shaders.fragment_spirv.words().len()
        .checked_mul(core::mem::size_of::<u32>())
        .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    let mut staged_reserved_bytes = vertex_spirv_bytes.checked_add(fragment_spirv_bytes)
        .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    if staged_reserved_bytes > MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES {
        return Err(LiveDrawResourceError::DrawStagingBudgetExceeded);
    }
    let mut staged_pool_lease = if staged_reserved_bytes == 0 {
        None
    } else {
        reserve_active_memory_pool(MemoryPoolKind::Application, staged_reserved_bytes as u64)
            .map_err(LiveDrawResourceError::MemoryPool)?
    };

    let mut constant_buffers = Vec::with_capacity(shaders.constant_buffers.len());
    for (&bank, &min_bytes) in &shaders.constant_buffers {
        let idx = usize::from(bank);
        let vs_slot = event.pipeline_state.bound_cbufs[B197_STAGE_GROUP_VERTEX].get(idx);
        let fs_slot = event.pipeline_state.bound_cbufs[B197_STAGE_GROUP_FRAGMENT].get(idx);
        let bound = match (
            vs_slot.filter(|s| s.valid),
            fs_slot.filter(|s| s.valid),
        ) {
            (Some(v), Some(f)) => {
                if v.address != f.address || v.size != f.size {
                    return Err(LiveDrawResourceError::ConflictingConstantBufferBank(bank));
                }
                *v
            }
            (Some(v), None) => *v,
            (None, Some(f)) => *f,
            (None, None) => {
                return Err(LiveDrawResourceError::MissingConstantBufferBinding(bank));
            }
        };
        if u64::from(bound.size) < min_bytes {
            return Err(LiveDrawResourceError::ConstantBufferTooSmall {
                bank,
                required: min_bytes,
                bound: bound.size,
            });
        }
        let len = usize::try_from(min_bytes).map_err(|_| LiveDrawResourceError::ArithmeticOverflow)?;
        staged_reserved_bytes = staged_reserved_bytes.checked_add(len)
            .filter(|bytes| *bytes <= MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES)
            .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
        resize_active_memory_pool_lease(
            &mut staged_pool_lease,
            MemoryPoolKind::Application,
            staged_reserved_bytes as u64,
        ).map_err(LiveDrawResourceError::MemoryPool)?;
        let (_rev, bytes) = read_checked_exact(reader, bound.address, len)?;
        constant_buffers.push(StagedGuestConstantBuffer {
            binding: bank,
            bytes,
        });
    }

    if shaders.textures.len() > MAX_LIVE_TEXTURES_PER_DRAW {
        return Err(LiveDrawResourceError::TooManyTextures(shaders.textures.len()));
    }
    let mut textures = Vec::with_capacity(shaders.textures.len());
    if !shaders.textures.is_empty() {
        if !event.pipeline_state.tic_pool.valid() {
            return Err(LiveDrawResourceError::MissingTextureHeaderPool);
        }
        if !event.pipeline_state.tsc_pool.valid() {
            return Err(LiveDrawResourceError::MissingTextureSamplerPool);
        }
        if !event.pipeline_state.bindless_texture_cbuf_valid {
            return Err(LiveDrawResourceError::MissingBindlessTextureSlot);
        }
        let handle_bank = usize::from(event.pipeline_state.bindless_texture_cbuf_slot);
        let vs_h = event.pipeline_state.bound_cbufs[B197_STAGE_GROUP_VERTEX].get(handle_bank);
        let fs_h = event.pipeline_state.bound_cbufs[B197_STAGE_GROUP_FRAGMENT].get(handle_bank);
        let handle_cbuf = match (fs_h.filter(|s| s.valid), vs_h.filter(|s| s.valid)) {
            (Some(f), Some(v)) => {
                if f.address != v.address || f.size != v.size {
                    return Err(LiveDrawResourceError::ConflictingConstantBufferBank(
                        event.pipeline_state.bindless_texture_cbuf_slot,
                    ));
                }
                *f
            }
            (Some(f), None) => *f,
            (None, Some(v)) => *v,
            (None, None) => {
                return Err(LiveDrawResourceError::MissingConstantBufferBinding(
                    event.pipeline_state.bindless_texture_cbuf_slot,
                ));
            }
        };
        let tic_pool = event.pipeline_state.tic_pool;
        let tsc_pool = event.pipeline_state.tsc_pool;

        for &slot in shaders.textures.keys() {
            let handle_off = u64::from(slot)
                .checked_mul(4)
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            let handle_end = handle_off
                .checked_add(4)
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            if handle_end > u64::from(handle_cbuf.size) {
                return Err(LiveDrawResourceError::TextureHandleOutOfBounds {
                    slot,
                    bound: handle_cbuf.size,
                });
            }
            let handle_va = handle_cbuf
                .address
                .checked_add(handle_off)
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            let (_hrev, hbytes) = read_checked_exact(reader, handle_va, 4)?;
            let handle = u32::from_le_bytes(hbytes.as_slice().try_into().unwrap());
            let tic_index = handle & 0x000f_ffff;
            let tsc_index = (handle >> 20) & 0x0fff;
            if tic_index > tic_pool.max_index {
                return Err(LiveDrawResourceError::TexturePoolIndexOutOfBounds {
                    is_sampler: false,
                    index: tic_index,
                    max_index: tic_pool.max_index,
                });
            }
            if tsc_index > tsc_pool.max_index {
                return Err(LiveDrawResourceError::TexturePoolIndexOutOfBounds {
                    is_sampler: true,
                    index: tsc_index,
                    max_index: tsc_pool.max_index,
                });
            }
            let tic_va = u64::from(tic_index)
                .checked_mul(32)
                .and_then(|off| tic_pool.address.checked_add(off))
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            let tsc_va = u64::from(tsc_index)
                .checked_mul(32)
                .and_then(|off| tsc_pool.address.checked_add(off))
                .ok_or(LiveDrawResourceError::ArithmeticOverflow)?;
            let (_tic_rev, tic_bytes) = read_checked_exact(reader, tic_va, 32)?;
            let (_tsc_rev, tsc_bytes) = read_checked_exact(reader, tsc_va, 32)?;
            let tic_words = read_u32_words_8(&tic_bytes);
            let tsc_words = read_u32_words_8(&tsc_bytes);
            let tic = MaxwellTicDescriptor::parse_words(&tic_words)
                .map_err(LiveDrawResourceError::TextureDescriptor)?;
            let _tsc = MaxwellTscDescriptor::parse_words(&tsc_words)
                .map_err(LiveDrawResourceError::TextureDescriptor)?;
            let src_len = required_tic_2d_mipchain_source_bytes(&tic, texture_caps)
                .map_err(LiveDrawResourceError::TextureUpload)?;
            staged_reserved_bytes = staged_reserved_bytes.checked_add(src_len)
                .filter(|bytes| *bytes <= MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES)
                .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
            resize_active_memory_pool_lease(
                &mut staged_pool_lease,
                MemoryPoolKind::Application,
                staged_reserved_bytes as u64,
            ).map_err(LiveDrawResourceError::MemoryPool)?;
            let (source_identity, content_revision, guest_bytes) =
                read_checked_exact_with_identity(reader, tic.gpu_address, src_len)?;
            textures.push(StagedGuestTextureResource {
                slot,
                session_identity: reader.session_identity(),
                source_identity,
                tic_words,
                tsc_words,
                content_revision,
                guest_bytes,
            });
        }
    }

    let mut stencil_state = None;
    let render_targets = match translate_render_targets(
        &event.render_state,
        &event.render_target_state,
    ) {
        Ok(description) => {
            stencil_state = description.stencil.as_ref()
                .map(GraphicsPipelineStencilState::from_guest);
            Some(snapshot_cache.read_or_get(&description, reader)?)
        }
        // Some shader compiler/resource tests intentionally omit framebuffer
        // state. Preserve their shader-staging coverage, but carry None so the
        // Android executor can refuse to present such a draw as guest output.
        Err(RenderTargetTranslationError::NoColorTarget) => None,
        Err(error) => return Err(LiveDrawResourceError::RenderTargetTranslation(error)),
    };

    let depth_state = event
        .pipeline_state
        .to_vk_depth_state()
        .map_err(LiveDrawResourceError::DepthState)?;
    let raster_state = render_targets.as_ref()
        .map(|snapshot| event.pipeline_state.to_vk_raster_state(snapshot.colors.len()))
        .transpose()
        .map_err(LiveDrawResourceError::RasterState)?;

    // Charge persistent CPU staging to the same Application envelope as guest
    // pages, Vulkan buffers and sampled-image allocations. Cloned draw records
    // share the single lease until the final batch reference is retired.
    let vertex_spirv_bytes = shaders.vertex_spirv.words().len()
        .checked_mul(core::mem::size_of::<u32>())
        .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    let fragment_spirv_bytes = shaders.fragment_spirv.words().len()
        .checked_mul(core::mem::size_of::<u32>())
        .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    let mut staged_bytes = vertex_spirv_bytes.checked_add(fragment_spirv_bytes)
        .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    for buffer in &constant_buffers {
        staged_bytes = staged_bytes.checked_add(buffer.bytes.len())
            .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    }
    for texture in &textures {
        staged_bytes = staged_bytes.checked_add(texture.guest_bytes.len())
            .ok_or(LiveDrawResourceError::DrawStagingBudgetExceeded)?;
    }
    if staged_bytes > MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES {
        return Err(LiveDrawResourceError::DrawStagingBudgetExceeded);
    }
    resize_active_memory_pool_lease(
        &mut staged_pool_lease,
        MemoryPoolKind::Application,
        staged_bytes as u64,
    ).map_err(LiveDrawResourceError::MemoryPool)?;
    let staged_pool_lease = staged_pool_lease.map(Arc::new);

    Ok(Some(StagedGuestDrawResources {
        session_identity: reader.session_identity(),
        shaders,
        constant_buffers,
        textures,
        render_targets,
        depth_state,
        stencil_state,
        raster_state,
        _pool_lease: staged_pool_lease,
    }))
}

pub const fn abi_self_check() -> bool {
    MAX_GUEST_SHADER_CODE_BYTES == 65_536 && GM20B_BUNDLE_BYTES == 32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_gpu_memory_map::GuestGpuBufferIdentity;
    use crate::maxwell_command_processor::MaxwellCommandProcessorState;
    use crate::maxwell_gm20b_graphics::{encode as gencode, MAXWELL_RZ};
        use crate::maxwell_pipeline_state::{
        METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE, METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE,
        METHOD_SET_BINDLESS_TEXTURE, METHOD_SET_CONSTANT_BUFFER_SELECTOR_A,
        METHOD_SET_DEPTH_FUNC, METHOD_SET_DEPTH_TEST, METHOD_SET_DEPTH_WRITE,
        METHOD_SET_TEX_HEADER_POOL_A, METHOD_SET_TEX_SAMPLER_POOL_A,
    };
    use crate::maxwell_pushbuffer::{PACKET_IMMEDIATE, PACKET_INCREMENTING};
    use crate::maxwell_sph::{
        MaxwellSphHeader, SphInterpMode, ATTR_OFFSET_GENERIC_BASE, ATTR_OFFSET_POSITION_BASE,
        MAXWELL_COLOR_TARGET_COUNT, MAXWELL_GENERIC_ATTR_COUNT,
    };
    use crate::maxwell_texture_desc::encode::{tic_block_linear_2d, tsc_linear_repeat};
    use crate::maxwell_texture_desc::{TicComponentFormat, TicDataType};
    use ash::vk;

    struct MapRegion {
        base: u64,
        bytes: Vec<u8>,
        object_id: u32,
        revision: u64,
    }

    struct FakeGpuMemory {
        regions: Vec<MapRegion>,
    }

    impl FakeGpuMemory {
        fn find(&self, gpu_va: u64, len: usize) -> Result<(&MapRegion, usize), &'static str> {
            let end = gpu_va.checked_add(len as u64).ok_or("overflow")?;
            for r in &self.regions {
                let r_end = r.base + r.bytes.len() as u64;
                if gpu_va >= r.base && end <= r_end {
                    return Ok((r, (gpu_va - r.base) as usize));
                }
            }
            Err("unmapped")
        }
    }

    impl GuestGpuMemoryReader for FakeGpuMemory {
        type Error = &'static str;
        fn session_identity(&self) -> (u64, u64) { (1, 1) }

        fn identity_and_revision(
            &self,
            gpu_va: u64,
            byte_len: usize,
        ) -> Result<(GuestGpuBufferIdentity, u64), Self::Error> {
            let (r, off) = self.find(gpu_va, byte_len)?;
            Ok((
                GuestGpuBufferIdentity {
                    memory_handle: r.object_id,
                    allocation_generation: 1,
                    allocation_offset: off as u64,
                },
                r.revision,
            ))
        }

        fn read_with_identity_and_revision(
            &self,
            gpu_va: u64,
            expected: GuestGpuBufferIdentity,
            output: &mut [u8],
        ) -> Result<u64, Self::Error> {
            let (r, off) = self.find(gpu_va, output.len())?;
            if expected.memory_handle != r.object_id
                || expected.allocation_generation != 1
                || expected.allocation_offset != off as u64
            {
                return Err("identity mismatch");
            }
            output.copy_from_slice(&r.bytes[off..off + output.len()]);
            Ok(r.revision)
        }
    }

    #[test]
    fn render_target_snapshot_cache_reuses_same_revision_and_invalidates_new_revision() {
        let target = GuestColorTargetDescription {
            index: 0,
            gpu_address: 0x70_000,
            width: 4,
            height: 4,
            format: crate::maxwell_render_target::map_color_format(0xd5).unwrap(),
            layout: crate::maxwell_render_target::GuestSurfaceLayout::Pitch {
                pitch_bytes: 32,
                third_dimension_is_depth: false,
            },
            third_dimension: Some(1),
            array_pitch: 128,
            layer_offset: 0,
        };
        let description = GuestRenderTargetDescription {
            colors: vec![target],
            depth: None,
            stencil: None,
        };
        let mut memory = FakeGpuMemory {
            regions: vec![MapRegion {
                base: target.gpu_address,
                bytes: vec![0x5a; 128],
                object_id: 9,
                revision: 3,
            }],
        };
        let mut cache = GuestRenderTargetSnapshotCache::default();

        let first = cache.read_or_get(&description, &memory).unwrap();
        let second = cache.read_or_get(&description, &memory).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(cache.entry_count(), 1);
        assert_eq!(cache.total_bytes(), 64);

        // A CPU write changes content revision without changing the mapping
        // identity. The next capture must not reuse the earlier GPU image data.
        memory.regions[0].bytes.fill(0xa5);
        memory.regions[0].revision = 4;
        let refreshed = cache.read_or_get(&description, &memory).unwrap();
        assert!(!Arc::ptr_eq(&first, &refreshed));
        assert_eq!(refreshed.colors[0].content_revision, 4);
        assert_eq!(refreshed.colors[0].linear_bytes, vec![0xa5; 64]);
        assert_eq!(cache.entry_count(), 2);
        assert_eq!(cache.total_bytes(), 128);
        assert!(cache.total_bytes() <= MAX_BATCH_GUEST_RENDER_TARGET_SNAPSHOT_BYTES);
    }

    fn pkt_inc(method: u16, values: &[u32]) -> Vec<u32> {
        let mut out = Vec::with_capacity(1 + values.len());
        out.push((PACKET_INCREMENTING << 29) | ((values.len() as u32) << 16) | u32::from(method >> 2));
        out.extend_from_slice(values);
        out
    }

    fn pkt_imm(method: u16, val: u32) -> u32 {
        (PACKET_IMMEDIATE << 29) | ((val & 0x1fff) << 16) | u32::from(method >> 2)
    }

    fn build_textured_ubo_shaders() -> (Vec<u8>, Vec<u8>) {
        let mut vs_in = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_in[0] = [true, true, true, false];
        let mut vs_out = [[false; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        vs_out[0] = [true, true, false, false];
        let vs_sph = MaxwellSphHeader::vertex_with_io(vs_in, [true; 4], vs_out);
        let vs_bytes = gencode::pack_program(
            &vs_sph,
            &[
                gencode::ald(0, ATTR_OFFSET_GENERIC_BASE, 3),
                gencode::mov_cbuf(3, 0, 0), // c[0][0] -> clip w
                gencode::ast(0, ATTR_OFFSET_POSITION_BASE, 4),
                gencode::ast(0, ATTR_OFFSET_GENERIC_BASE, 2), // uv in loc 0.xy
                gencode::exit_al(),
                gencode::self_bra(),
            ],
        );

        let mut fs_in = [[SphInterpMode::Unused; 4]; MAXWELL_GENERIC_ATTR_COUNT];
        fs_in[0] = [SphInterpMode::Perspective, SphInterpMode::Perspective, SphInterpMode::Unused, SphInterpMode::Unused];
        let mut fs_out = [[false; 4]; MAXWELL_COLOR_TARGET_COUNT];
        fs_out[0] = [true; 4];
        let fs_sph = MaxwellSphHeader::pixel_with_io([false; 4], fs_in, fs_out, false);
        let fs_bytes = gencode::pack_program(
            &fs_sph,
            &[
                gencode::ipa(0, ATTR_OFFSET_GENERIC_BASE, 0, MAXWELL_RZ, false),
                gencode::ipa(1, ATTR_OFFSET_GENERIC_BASE + 4, 0, MAXWELL_RZ, false),
                gencode::tex_t2d(0, 0xf, 0, 3, false), // handle at c[bindless][3 * 4]
                gencode::exit_al(),
                gencode::self_bra(),
            ],
        );
        (vs_bytes, fs_bytes)
    }

    fn build_full_pushbuffer(include_tic_pool: bool, include_vs: bool) -> Vec<u32> {
        let mut words = Vec::new();
        words.extend(pkt_inc(0x0000, &[0xb197]));
        // Shader program region at 0x1_0000_0000
        words.extend(pkt_inc(0x1608, &[0x01, 0x0000_0000]));
        if include_vs {
            // VertexB stage slot 1 (offset 0x2040), config enabled + stage_id 1
            words.push(pkt_imm(0x2040, 1 | (1 << 4)));
            words.extend(pkt_inc(0x2044, &[0x1000]));
        }
        // Pixel stage slot 5 (offset 0x2140), config enabled + stage_id 5
        words.push(pkt_imm(0x2140, 1 | (5 << 4)));
        words.extend(pkt_inc(0x2144, &[0x2000]));
        // UBO bank 0 bound for VS (group 0) -> 0x1_0001_0000, size 0x100
        words.extend(pkt_inc(METHOD_SET_CONSTANT_BUFFER_SELECTOR_A, &[0x100, 0x01, 0x0001_0000]));
        words.push(pkt_imm(METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE, 1));
        // Bindless handle table bank 2 bound for FS (group 4) -> 0x1_0002_0000, size 0x100
        words.extend(pkt_inc(METHOD_SET_CONSTANT_BUFFER_SELECTOR_A, &[0x100, 0x01, 0x0002_0000]));
        words.push(pkt_imm(
            METHOD_BIND_GROUP_CONSTANT_BUFFER_BASE + (B197_STAGE_GROUP_FRAGMENT as u16) * METHOD_BIND_GROUP_CONSTANT_BUFFER_STRIDE,
            1 | (2 << 4),
        ));
        words.push(pkt_imm(METHOD_SET_BINDLESS_TEXTURE, 2));
        if include_tic_pool {
            words.extend(pkt_inc(METHOD_SET_TEX_HEADER_POOL_A, &[0x01, 0x0003_0000, 15]));
        }
        words.extend(pkt_inc(METHOD_SET_TEX_SAMPLER_POOL_A, &[0x01, 0x0004_0000, 7]));
        // Depth test/write/LESS_OR_EQUAL (0x203)
        words.push(pkt_imm(METHOD_SET_DEPTH_TEST, 1));
        words.push(pkt_imm(METHOD_SET_DEPTH_WRITE, 1));
        words.extend(pkt_inc(METHOD_SET_DEPTH_FUNC, &[0x203]));
        // Trigger draw arrays (triangle list, first=0, count=3)
        words.push(pkt_imm(0x1618, 4));
        words.push(pkt_imm(0x0d74, 0));
        words.push(pkt_imm(0x0d78, 3));
        words
    }

    #[test]
    fn stages_guest_gm20b_shaders_ubo_texture_and_depth_from_b197_pushbuffer() {
        let (vs_bytes, fs_bytes) = build_textured_ubo_shaders();
        let mut ubo_bytes = vec![0u8; 0x100];
        ubo_bytes[0..4].copy_from_slice(&2.5_f32.to_le_bytes());

        // Bindless handle at slot 3 (byte offset 12): tic_index = 2, tsc_index = 1.
        let mut handles = vec![0u8; 0x100];
        let handle = 2u32 | (1u32 << 20);
        handles[12..16].copy_from_slice(&handle.to_le_bytes());

        // 8x8 RGBA8 block-linear texture (1 GOB = 512 bytes) at 0x1_0005_0000.
        let tex_bytes = vec![0xA5u8; 512];
        let tic_w = tic_block_linear_2d(
            TicComponentFormat::A8B8G8R8,
            TicDataType::Unorm,
            0x1_0005_0000,
            8,
            8,
            0,
            0,
            false,
        );
        let tsc_w = tsc_linear_repeat([0.0, 0.0, 0.0, 1.0]);

        let mut tic_pool = vec![0u8; 16 * 32];
        for (i, w) in tic_w.iter().enumerate() {
            tic_pool[2 * 32 + i * 4..2 * 32 + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let mut tsc_pool = vec![0u8; 8 * 32];
        for (i, w) in tsc_w.iter().enumerate() {
            tsc_pool[32 + i * 4..32 + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }

        let memory = FakeGpuMemory {
            regions: vec![
                MapRegion { base: 0x1_0000_1000, bytes: vs_bytes, object_id: 1, revision: 1 },
                MapRegion { base: 0x1_0000_2000, bytes: fs_bytes, object_id: 2, revision: 1 },
                MapRegion { base: 0x1_0001_0000, bytes: ubo_bytes, object_id: 3, revision: 4 },
                MapRegion { base: 0x1_0002_0000, bytes: handles, object_id: 4, revision: 5 },
                MapRegion { base: 0x1_0003_0000, bytes: tic_pool, object_id: 5, revision: 6 },
                MapRegion { base: 0x1_0004_0000, bytes: tsc_pool, object_id: 6, revision: 7 },
                MapRegion { base: 0x1_0005_0000, bytes: tex_bytes.clone(), object_id: 7, revision: 42 },
            ],
        };

        let mut processor = MaxwellCommandProcessorState::new();
        let pb = build_full_pushbuffer(true, true);
        let batch = processor.process_pushbuffer(&pb).unwrap();
        assert_eq!(batch.draws().len(), 1);
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        let staged = stage_guest_draw_resources(&batch.draws()[0], &memory, &caps)
            .unwrap()
            .expect("guest shader draw must stage resources");

        assert_eq!(staged.shaders.vertex_spirv.validate(), Ok(()));
        assert_eq!(staged.shaders.fragment_spirv.validate(), Ok(()));
        assert_eq!(staged.constant_buffers.len(), 1);
        assert_eq!(staged.constant_buffers[0].binding, 0);
        assert_eq!(&staged.constant_buffers[0].bytes[0..4], &2.5_f32.to_le_bytes());
        assert_eq!(staged.textures.len(), 1);
        assert_eq!(staged.textures[0].slot, 3);
        assert_eq!(staged.textures[0].tic_words, tic_w);
        assert_eq!(staged.textures[0].tsc_words, tsc_w);
        assert_eq!(staged.textures[0].content_revision, 42);
        assert_eq!(staged.textures[0].guest_bytes, tex_bytes);
        assert_eq!(
            staged.depth_state,
            Some(GraphicsPipelineDepthState {
                depth_test_enable: true,
                depth_write_enable: true,
                compare_op: vk::CompareOp::LESS_OR_EQUAL,
            })
        );
    }

    #[test]
    fn shader_reader_rejects_noncontiguous_mapping_with_same_memory_handle() {
        let (vs_bytes, _fs_bytes) = build_textured_ubo_shaders();
        assert!(vs_bytes.len() > MAXWELL_SPH_BYTE_LEN);
        let split = vs_bytes.split_at(MAXWELL_SPH_BYTE_LEN);
        // Deliberately give both adjacent GPU-VA ranges the same memory handle
        // and generation while restarting allocation_offset at zero. This is
        // a remapped/noncontiguous allocation range, not one shader image.
        let memory = FakeGpuMemory {
            regions: vec![
                MapRegion {
                    base: 0x1_0000_1000,
                    bytes: split.0.to_vec(),
                    object_id: 1,
                    revision: 1,
                },
                MapRegion {
                    base: 0x1_0000_1000 + MAXWELL_SPH_BYTE_LEN as u64,
                    bytes: split.1.to_vec(),
                    object_id: 1,
                    revision: 1,
                },
            ],
        };

        assert_eq!(
            read_gm20b_shader_program(&memory, 1, 0x1_0000_1000),
            Err(LiveDrawResourceError::GuestMemoryChanged),
        );
    }

    #[test]
    fn fails_closed_when_guest_shader_draw_misses_texture_pool_or_stage() {
        let (vs_bytes, fs_bytes) = build_textured_ubo_shaders();
        let mut handles = vec![0u8; 0x100];
        handles[12..16].copy_from_slice(&0u32.to_le_bytes());
        let memory = FakeGpuMemory {
            regions: vec![
                MapRegion { base: 0x1_0000_1000, bytes: vs_bytes, object_id: 1, revision: 1 },
                MapRegion { base: 0x1_0000_2000, bytes: fs_bytes, object_id: 2, revision: 1 },
                MapRegion { base: 0x1_0001_0000, bytes: vec![0u8; 0x100], object_id: 3, revision: 1 },
                MapRegion { base: 0x1_0002_0000, bytes: handles, object_id: 4, revision: 1 },
                MapRegion { base: 0x1_0004_0000, bytes: vec![0u8; 8 * 32], object_id: 6, revision: 1 },
            ],
        };
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();

        let mut p1 = MaxwellCommandProcessorState::new();
        let b1 = p1.process_pushbuffer(&build_full_pushbuffer(false, true)).unwrap();
        assert_eq!(
            stage_guest_draw_resources(&b1.draws()[0], &memory, &caps).unwrap_err(),
            LiveDrawResourceError::MissingTextureHeaderPool
        );

        let mut p2 = MaxwellCommandProcessorState::new();
        let b2 = p2.process_pushbuffer(&build_full_pushbuffer(true, false)).unwrap();
        assert_eq!(
            stage_guest_draw_resources(&b2.draws()[0], &memory, &caps).unwrap_err(),
            LiveDrawResourceError::MissingVertexShaderStage
        );
    }

    #[test]
    fn returns_none_for_legacy_draw_without_enabled_shaders() {
        let mut processor = MaxwellCommandProcessorState::new();
        let pb = [
            (PACKET_INCREMENTING << 29) | (1 << 16),
            0xb197,
            pkt_imm(0x1618, 4),
            pkt_imm(0x0d74, 0),
            pkt_imm(0x0d78, 3),
        ];
        let batch = processor.process_pushbuffer(&pb).unwrap();
        let memory = FakeGpuMemory { regions: Vec::new() };
        let caps = TextureDeviceCapabilities::vulkan_1_1_adreno_baseline();
        assert_eq!(
            stage_guest_draw_resources(&batch.draws()[0], &memory, &caps).unwrap(),
            None
        );
    }
}

#[cfg(test)]
mod render_target_pass_plan_tests {
    use super::*;
    use crate::maxwell_render_target::{
        map_color_format, GuestColorTargetDescription, GuestColorTargetMemorySnapshot,
        GuestRenderTargetMemorySnapshot, GuestSurfaceLayout,
    };

    fn snapshot(address: u64, revision: u64, bytes: u8) -> GuestRenderTargetMemorySnapshot {
        let target = GuestColorTargetDescription {
            index: 0,
            gpu_address: address,
            width: 4,
            height: 4,
            format: map_color_format(0xd5).unwrap(),
            layout: GuestSurfaceLayout::Pitch {
                pitch_bytes: 32,
                third_dimension_is_depth: false,
            },
            third_dimension: Some(1),
            array_pitch: 32,
            layer_offset: 0,
        };
        GuestRenderTargetMemorySnapshot {
            colors: vec![GuestColorTargetMemorySnapshot {
                target,
                identity: GuestGpuBufferIdentity {
                    memory_handle: (address as u32).max(1),
                    allocation_generation: 1,
                    allocation_offset: 0,
                },
                content_revision: revision,
                linear_bytes: vec![bytes; 64],
            }],
            depth: None,
        }
    }

    #[test]
    fn target_pass_plan_preserves_a_to_b_to_a_order() {
        let a = snapshot(0x1000, 7, 0x11);
        let b = snapshot(0x2000, 9, 0x22);
        let plan = plan_guest_render_target_passes(&[
            Some(&a), Some(&a), Some(&b), Some(&a),
        ]).unwrap();
        assert_eq!(plan, vec![
            GuestRenderTargetPassRange { draw_range: 0..2, source_draw_index: 0 },
            GuestRenderTargetPassRange { draw_range: 2..3, source_draw_index: 2 },
            GuestRenderTargetPassRange { draw_range: 3..4, source_draw_index: 3 },
        ]);
    }

    #[test]
    fn target_pass_plan_supports_two_contiguous_mrt_attachments() {
        let mut mrt = snapshot(0x1000, 7, 0x11);
        let mut second = snapshot(0x2000, 9, 0x22).colors.remove(0);
        second.target.index = 1;
        mrt.colors.push(second);
        assert_eq!(
            plan_guest_render_target_passes(&[Some(&mrt)]).unwrap(),
            vec![GuestRenderTargetPassRange {
                draw_range: 0..1,
                source_draw_index: 0,
            }],
        );
    }

    #[test]
    fn target_pass_plan_rejects_sparse_mrt_attachment_slots() {
        let mut mrt = snapshot(0x1000, 7, 0x11);
        let mut third = snapshot(0x2000, 9, 0x22).colors.remove(0);
        third.target.index = 2;
        mrt.colors.push(third);
        assert_eq!(
            plan_guest_render_target_passes(&[Some(&mrt)]),
            Err(GuestRenderTargetPassPlanError::NonContiguousColorTargetSlot {
                draw_index: 0,
                expected: 1,
                actual: 2,
            })
        );
    }

    #[test]
    fn target_pass_plan_rejects_missing_framebuffer_state() {
        assert_eq!(
            plan_guest_render_target_passes(&[None]),
            Err(GuestRenderTargetPassPlanError::MissingRenderTarget(0))
        );
    }
}
