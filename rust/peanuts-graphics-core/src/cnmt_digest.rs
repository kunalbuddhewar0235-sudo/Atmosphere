//! Rust-owned CNMT trailing-digest policy and constant-time comparison.
//! SHA-256 is computed by the pure Rust streaming implementation.

use core::{mem, ptr, slice};
use crate::cnmt::{CNMT_DIGEST_SIZE, CNMT_HEADER_SIZE, CNMT_MAXIMUM_FILE_SIZE};
use crate::sha256::digest;

pub const CNMT_DIGEST_OK:i32=0;
pub const CNMT_DIGEST_INVALID_INPUT:i32=1;
pub const CNMT_DIGEST_FILE_TOO_SMALL:i32=2;
pub const CNMT_DIGEST_FILE_TOO_LARGE:i32=3;
pub const CNMT_DIGEST_MISMATCH:i32=4;

fn validate_span(bytes:*const u8,size:usize)->Result<usize,i32>{
    if bytes.is_null(){return Err(CNMT_DIGEST_INVALID_INPUT);}
    if size>CNMT_MAXIMUM_FILE_SIZE{return Err(CNMT_DIGEST_FILE_TOO_LARGE);}
    let minimum=CNMT_HEADER_SIZE.checked_add(CNMT_DIGEST_SIZE).ok_or(CNMT_DIGEST_FILE_TOO_SMALL)?;
    if size<minimum{return Err(CNMT_DIGEST_FILE_TOO_SMALL);}
    size.checked_sub(CNMT_DIGEST_SIZE).ok_or(CNMT_DIGEST_FILE_TOO_SMALL)
}

fn constant_time_equal(lhs:&[u8;CNMT_DIGEST_SIZE],rhs:&[u8])->bool{
    if rhs.len()!=CNMT_DIGEST_SIZE{return false;}
    let mut difference=0u8;
    for index in 0..CNMT_DIGEST_SIZE{difference|=lhs[index]^rhs[index];}
    difference==0
}

/// Verifies the trailing CNMT SHA-256 digest from a safe Rust slice.
/// Returns the number of authenticated payload bytes before the digest.
pub fn verify_cnmt_digest(bytes: &[u8]) -> Result<usize, i32> {
    if bytes.len() > CNMT_MAXIMUM_FILE_SIZE {
        return Err(CNMT_DIGEST_FILE_TOO_LARGE);
    }
    let minimum = CNMT_HEADER_SIZE
        .checked_add(CNMT_DIGEST_SIZE)
        .ok_or(CNMT_DIGEST_FILE_TOO_SMALL)?;
    if bytes.len() < minimum {
        return Err(CNMT_DIGEST_FILE_TOO_SMALL);
    }
    let prefix = bytes
        .len()
        .checked_sub(CNMT_DIGEST_SIZE)
        .ok_or(CNMT_DIGEST_FILE_TOO_SMALL)?;

    let calculated = digest(&bytes[..prefix]);
    let matches = constant_time_equal(&calculated, &bytes[prefix..]);
    if matches {
        Ok(prefix)
    } else {
        Err(CNMT_DIGEST_MISMATCH)
    }
}

/// # Safety
/// `bytes` must point to `size` readable bytes.
/// `hashed_bytes` must be aligned, writable, and must not overlap the input
/// or either digest output. Each non-null digest output must point to 32
/// writable bytes. Digest outputs must not overlap the input or each other.
#[no_mangle]
pub unsafe extern "C" fn peanuts_cnmt_digest_verify_ex(
    bytes: *const u8,
    size: usize,
    hashed_bytes: *mut usize,
    calculated_digest: *mut u8,
    stored_digest: *mut u8,
) -> i32 {
    if !hashed_bytes.is_null() {
        unsafe { ptr::write(hashed_bytes, 0); }
    }
    if !calculated_digest.is_null() {
        unsafe { ptr::write_bytes(calculated_digest, 0, CNMT_DIGEST_SIZE); }
    }
    if !stored_digest.is_null() {
        unsafe { ptr::write_bytes(stored_digest, 0, CNMT_DIGEST_SIZE); }
    }
    if hashed_bytes.is_null() {
        return CNMT_DIGEST_INVALID_INPUT;
    }

    let prefix = match validate_span(bytes, size) {
        Ok(value) => value,
        Err(error) => return error,
    };

    // Only bytes before the final 0x20-byte digest are hashed.
    let payload = unsafe { slice::from_raw_parts(bytes, prefix) };
    let mut calculated = digest(payload);
    let stored = unsafe { slice::from_raw_parts(bytes.add(prefix), CNMT_DIGEST_SIZE) };
    let matches = constant_time_equal(&calculated, stored);

    if !calculated_digest.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(
                calculated.as_ptr(),
                calculated_digest,
                CNMT_DIGEST_SIZE,
            );
        }
    }
    if !stored_digest.is_null() {
        unsafe {
            ptr::copy_nonoverlapping(stored.as_ptr(), stored_digest, CNMT_DIGEST_SIZE);
        }
    }

    for byte in calculated.iter_mut() {
        unsafe { ptr::write_volatile(byte, 0); }
    }
    unsafe { ptr::write(hashed_bytes, prefix); }

    if matches { CNMT_DIGEST_OK } else { CNMT_DIGEST_MISMATCH }
}

/// Compatibility entry point for callers that only need pass/fail and the
/// number of hashed prefix bytes.
#[no_mangle]
pub unsafe extern "C" fn peanuts_cnmt_digest_verify(
    bytes: *const u8,
    size: usize,
    hashed_bytes: *mut usize,
) -> i32 {
    unsafe {
        peanuts_cnmt_digest_verify_ex(
            bytes,
            size,
            hashed_bytes,
            ptr::null_mut(),
            ptr::null_mut(),
        )
    }
}

pub fn abi_self_check()->bool{mem::size_of::<usize>()==8&&CNMT_DIGEST_SIZE==32}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]fn validates_null_short_and_oversized_spans_without_dereferencing(){
        assert_eq!(validate_span(core::ptr::null(),0),Err(CNMT_DIGEST_INVALID_INPUT));
        assert_eq!(validate_span(1usize as *const u8,CNMT_HEADER_SIZE+CNMT_DIGEST_SIZE-1),Err(CNMT_DIGEST_FILE_TOO_SMALL));
        assert_eq!(validate_span(1usize as *const u8,CNMT_MAXIMUM_FILE_SIZE+1),Err(CNMT_DIGEST_FILE_TOO_LARGE));
        assert_eq!(validate_span(1usize as *const u8,CNMT_HEADER_SIZE+CNMT_DIGEST_SIZE),Ok(CNMT_HEADER_SIZE));
    }
    #[test]fn comparison_rejects_each_changed_digest_byte(){
        let expected=[0xA5u8;CNMT_DIGEST_SIZE];assert!(constant_time_equal(&expected,&expected));
        for index in 0..CNMT_DIGEST_SIZE{let mut actual=expected;actual[index]^=1;assert!(!constant_time_equal(&expected,&actual));}
    }
    #[test]fn c_abi_clears_output_on_invalid_input(){
        let mut hashed=99usize;
        let status=unsafe{peanuts_cnmt_digest_verify(core::ptr::null(),0,&mut hashed)};
        assert_eq!(status,CNMT_DIGEST_INVALID_INPUT);
        assert_eq!(hashed,0);
    }
    #[test]fn c_abi_verifies_and_rejects_real_trailing_sha256(){
        let mut bytes=vec![0x42u8;CNMT_HEADER_SIZE];
        let expected=digest(&bytes);
        bytes.extend_from_slice(&expected);
        let mut hashed=0usize;
        let status=unsafe{peanuts_cnmt_digest_verify(bytes.as_ptr(),bytes.len(),&mut hashed)};
        assert_eq!(status,CNMT_DIGEST_OK);
        assert_eq!(hashed,CNMT_HEADER_SIZE);

        let last=bytes.len()-1;
        bytes[last]^=1;
        let status=unsafe{peanuts_cnmt_digest_verify(bytes.as_ptr(),bytes.len(),&mut hashed)};
        assert_eq!(status,CNMT_DIGEST_MISMATCH);
        assert_eq!(hashed,CNMT_HEADER_SIZE);
    }
    #[test]fn abi_layout_and_digest_width_are_stable(){assert!(abi_self_check());assert_eq!(CNMT_DIGEST_SIZE,0x20);}
}
