//! Load and authenticate main.npdm from an already integrity-verified ExeFS.
//!
//! The caller supplies an NcaVerifiedDataSource produced by the NCA filesystem
//! integrity gate and the exact program ID selected for launch. The loader
//! reads only the bounded main.npdm entry, authenticates its ACID against the
//! embedded retail roots, then requires ACI0.program_id to match the selected
//! program NCA's decrypted main-header program ID.

use crate::{
    guest_memory_pools::{GuestMemoryPoolError, GuestMemoryPools},
    nca_fs_header::NcaVerifiedDataSource,
    npdm::{
        authenticate_retail_npdm, authenticate_retail_npdm_with_memory_pools,
        AuthenticatedNpdmMetadata, NpdmError,
    },
    package::{
        pfs0::{Pfs0Archive, Pfs0Error},
        ReadAt, SourceReadError,
    },
};

pub const DEFAULT_NPDM_ENTRY_NAME: &str = "main.npdm";
pub const MAXIMUM_NPDM_ENTRY_SIZE: u64 = 0x8000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NpdmTitleLoadError {
    Pfs0(Pfs0Error),
    MemoryPool(GuestMemoryPoolError),
    EntryTooLarge,
    AllocationFailure,
    SourceChanged,
    SourceRead(SourceReadError),
    Authentication(NpdmError),
    ProgramIdMismatch { expected: u64, actual: u64 },
}

impl From<Pfs0Error> for NpdmTitleLoadError {
    fn from(value: Pfs0Error) -> Self {
        Self::Pfs0(value)
    }
}

impl From<GuestMemoryPoolError> for NpdmTitleLoadError {
    fn from(value: GuestMemoryPoolError) -> Self {
        Self::MemoryPool(value)
    }
}

fn authenticate_npdm_entry_with<'a>(
    archive: &Pfs0Archive<'a>,
    entry_name: &str,
    expected_program_id: u64,
    memory_pools: Option<&GuestMemoryPools>,
    authenticate: impl FnOnce(&[u8]) -> Result<AuthenticatedNpdmMetadata, NpdmError>,
) -> Result<AuthenticatedNpdmMetadata, NpdmTitleLoadError> {
    let entry = archive.entry_source(entry_name)?;
    if !entry.is_stable() {
        return Err(NpdmTitleLoadError::SourceChanged);
    }

    let entry_size = entry.len();
    if entry_size > MAXIMUM_NPDM_ENTRY_SIZE {
        return Err(NpdmTitleLoadError::EntryTooLarge);
    }
    let allocation_size =
        usize::try_from(entry_size).map_err(|_| NpdmTitleLoadError::EntryTooLarge)?;
    // Reserve the exact transient NPDM entry bytes before allocating the input
    // snapshot. The lease also covers the buffer while authentication runs.
    let _entry_reservation = memory_pools
        .map(|pools| pools.reserve_system_temporary(entry_size))
        .transpose()?;

    let mut image = Vec::new();
    image
        .try_reserve_exact(allocation_size)
        .map_err(|_| NpdmTitleLoadError::AllocationFailure)?;
    image.resize(allocation_size, 0);
    entry
        .read_exact_at(0, &mut image, entry_size)
        .map_err(NpdmTitleLoadError::SourceRead)?;
    if !entry.is_stable() {
        image.fill(0);
        return Err(NpdmTitleLoadError::SourceChanged);
    }

    let authenticated = authenticate(&image).map_err(NpdmTitleLoadError::Authentication)?;
    image.fill(0);

    let actual_program_id = authenticated.program_id();
    if actual_program_id != expected_program_id {
        return Err(NpdmTitleLoadError::ProgramIdMismatch {
            expected: expected_program_id,
            actual: actual_program_id,
        });
    }

    if !entry.is_stable() {
        return Err(NpdmTitleLoadError::SourceChanged);
    }
    Ok(authenticated)
}

/// Reads the selected NPDM entry from an already verified ExeFS data view,
/// authenticates ACID using the built-in retail trust roots, and requires the
/// resulting ACI0 program ID to exactly match the selected program NCA header.
///
/// This function does not authenticate the NCA or its ticket, nor does it
/// apply the resulting process policy to a Horizon process.
pub fn load_authenticated_npdm_from_verified_exefs(
    verified_exefs: &NcaVerifiedDataSource<'_>,
    expected_program_id: u64,
    entry_name: &str,
) -> Result<AuthenticatedNpdmMetadata, NpdmTitleLoadError> {
    if !verified_exefs.is_stable() {
        return Err(NpdmTitleLoadError::SourceChanged);
    }
    let archive = Pfs0Archive::parse(verified_exefs)?;
    let authenticated = authenticate_npdm_entry_with(
        &archive,
        entry_name,
        expected_program_id,
        None,
        authenticate_retail_npdm,
    )?;
    if !verified_exefs.is_stable() {
        return Err(NpdmTitleLoadError::SourceChanged);
    }
    Ok(authenticated)
}

/// Pool-accounted main.npdm loader for the authenticated title path.
/// The ExeFS index, raw NPDM bytes, parser workspace and retained policy are
/// charged to the System pool at their respective lifetimes.
pub fn load_authenticated_npdm_from_verified_exefs_with_memory_pools(
    verified_exefs: &NcaVerifiedDataSource<'_>,
    expected_program_id: u64,
    entry_name: &str,
    memory_pools: &GuestMemoryPools,
) -> Result<AuthenticatedNpdmMetadata, NpdmTitleLoadError> {
    if !verified_exefs.is_stable() {
        return Err(NpdmTitleLoadError::SourceChanged);
    }
    let archive = Pfs0Archive::parse_with_memory_pools(verified_exefs, memory_pools)?;
    let authenticated = authenticate_npdm_entry_with(
        &archive,
        entry_name,
        expected_program_id,
        Some(memory_pools),
        |bytes| authenticate_retail_npdm_with_memory_pools(bytes, memory_pools),
    )?;
    if !verified_exefs.is_stable() {
        return Err(NpdmTitleLoadError::SourceChanged);
    }
    Ok(authenticated)
}

/// Fixed integration contract check for the verified ExeFS NPDM loader.
pub fn abi_self_check() -> bool {
    DEFAULT_NPDM_ENTRY_NAME == "main.npdm"
        && MAXIMUM_NPDM_ENTRY_SIZE == 0x8000
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        npdm::{
            authenticate_npdm_with_trust_modulus_for_tests,
            signed_npdm_fixture_for_tests,
            test_npdm_trust_modulus_for_tests,
        },
        package::SliceSource,
    };

    fn make_pfs0(name: &str, payload: &[u8]) -> Vec<u8> {
        let strings_size = name.len() + 1;
        let data_offset = 0x10 + 0x18 + strings_size;
        let mut archive = vec![0u8; data_offset + payload.len()];
        archive[..4].copy_from_slice(b"PFS0");
        archive[4..8].copy_from_slice(&1u32.to_le_bytes());
        archive[8..12].copy_from_slice(&(strings_size as u32).to_le_bytes());
        archive[0x10..0x18].copy_from_slice(&0u64.to_le_bytes());
        archive[0x18..0x20].copy_from_slice(&(payload.len() as u64).to_le_bytes());
        archive[0x20..0x24].copy_from_slice(&0u32.to_le_bytes());
        archive[0x28..0x28 + name.len()].copy_from_slice(name.as_bytes());
        archive[0x28 + name.len()] = 0;
        archive[data_offset..].copy_from_slice(payload);
        archive
    }

    #[test]
    fn reads_main_npdm_from_exefs_and_returns_authenticated_program_metadata() {
        let image = signed_npdm_fixture_for_tests();
        let modulus = test_npdm_trust_modulus_for_tests();
        let archive_bytes = make_pfs0(DEFAULT_NPDM_ENTRY_NAME, &image);
        let source = SliceSource::new(&archive_bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();

        let authenticated = authenticate_npdm_entry_with(
            &archive,
            DEFAULT_NPDM_ENTRY_NAME,
            0x0100_0000_0000_1234,
            None,
            |bytes| authenticate_npdm_with_trust_modulus_for_tests(bytes, &modulus, 0),
        )
        .unwrap();

        assert_eq!(authenticated.program_id(), 0x0100_0000_0000_1234);
        assert_eq!(authenticated.signature_key_generation(), 0);
        assert_eq!(authenticated.thread_affinity().core_mask(), 0b0110);
    }

    #[test]
    fn rejects_npdm_for_another_program_id() {
        let image = signed_npdm_fixture_for_tests();
        let modulus = test_npdm_trust_modulus_for_tests();
        let archive_bytes = make_pfs0(DEFAULT_NPDM_ENTRY_NAME, &image);
        let source = SliceSource::new(&archive_bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();

        assert_eq!(
            authenticate_npdm_entry_with(
                &archive,
                DEFAULT_NPDM_ENTRY_NAME,
                0x0100_0000_0000_9999,
                None,
                |bytes| authenticate_npdm_with_trust_modulus_for_tests(bytes, &modulus, 0),
            )
            .err(),
            Some(NpdmTitleLoadError::ProgramIdMismatch {
                expected: 0x0100_0000_0000_9999,
                actual: 0x0100_0000_0000_1234,
            })
        );
    }

    #[test]
    fn rejects_missing_oversized_and_invalid_npdm_entries() {
        let image = signed_npdm_fixture_for_tests();
        let modulus = test_npdm_trust_modulus_for_tests();
        let archive_bytes = make_pfs0(DEFAULT_NPDM_ENTRY_NAME, &image);
        let source = SliceSource::new(&archive_bytes);
        let archive = Pfs0Archive::parse(&source).unwrap();
        assert_eq!(
            authenticate_npdm_entry_with(
                &archive,
                "missing.npdm",
                0x0100_0000_0000_1234,
                None,
                |bytes| authenticate_npdm_with_trust_modulus_for_tests(bytes, &modulus, 0),
            )
            .err(),
            Some(NpdmTitleLoadError::Pfs0(Pfs0Error::EntryNotFound))
        );

        let oversized = vec![0u8; MAXIMUM_NPDM_ENTRY_SIZE as usize + 1];
        let oversized_archive = make_pfs0(DEFAULT_NPDM_ENTRY_NAME, &oversized);
        let oversized_source = SliceSource::new(&oversized_archive);
        let oversized_pfs0 = Pfs0Archive::parse(&oversized_source).unwrap();
        assert_eq!(
            authenticate_npdm_entry_with(
                &oversized_pfs0,
                DEFAULT_NPDM_ENTRY_NAME,
                0x0100_0000_0000_1234,
                None,
                |bytes| authenticate_npdm_with_trust_modulus_for_tests(bytes, &modulus, 0),
            )
            .err(),
            Some(NpdmTitleLoadError::EntryTooLarge)
        );

        let mut invalid = image;
        invalid[0x80 + 7] ^= 0x80;
        let invalid_archive = make_pfs0(DEFAULT_NPDM_ENTRY_NAME, &invalid);
        let invalid_source = SliceSource::new(&invalid_archive);
        let invalid_pfs0 = Pfs0Archive::parse(&invalid_source).unwrap();
        assert_eq!(
            authenticate_npdm_entry_with(
                &invalid_pfs0,
                DEFAULT_NPDM_ENTRY_NAME,
                0x0100_0000_0000_1234,
                None,
                |bytes| authenticate_npdm_with_trust_modulus_for_tests(bytes, &modulus, 0),
            )
            .err(),
            Some(NpdmTitleLoadError::Authentication(
                NpdmError::SignatureVerificationFailed
            ))
        );
    }
}
