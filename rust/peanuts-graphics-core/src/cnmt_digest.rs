//! Rust-owned CNMT trailing-digest policy and constant-time comparison.
//! The existing libvapours SHA-256 primitive remains the temporary backend.

use core::{mem, ptr, slice};
use crate::cnmt::{CNMT_DIGEST_SIZE, CNMT_HEADER_SIZE, CNMT_MAXIMUM_FILE_SIZE};

pub const CNMT_DIGEST_OK:i32=0;
pub const CNMT_DIGEST_INVALID_INPUT:i32=1;
pub const CNMT_DIGEST_FILE_TOO_SMALL:i32=2;
pub const CNMT_DIGEST_FILE_TOO_LARGE:i32=3;
pub const CNMT_DIGEST_MISMATCH:i32=4;

#[cfg(not(test))]
unsafe extern "C" {
    fn peanuts_cnmt_sha256_compute(bytes:*const u8,size:usize,output:*mut u8);
}

#[cfg(test)]
unsafe fn peanuts_cnmt_sha256_compute(_bytes:*const u8,_size:usize,output:*mut u8) {
    // Unit tests exercise policy helpers; the C++ integration test covers the
    // real libvapours backend and known-answer SHA-256 vectors.
    unsafe { ptr::write_bytes(output, 0, CNMT_DIGEST_SIZE); }
}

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

/// # Safety
/// bytes must point to size readable bytes; hashed_bytes must be aligned and writable.
#[no_mangle]
pub unsafe extern "C" fn peanuts_cnmt_digest_verify(
    bytes:*const u8,size:usize,hashed_bytes:*mut usize
)->i32{
    if hashed_bytes.is_null(){return CNMT_DIGEST_INVALID_INPUT;}
    unsafe{ptr::write(hashed_bytes,0);}
    let prefix=match validate_span(bytes,size){Ok(v)=>v,Err(e)=>return e};
    let mut calculated=[0u8;CNMT_DIGEST_SIZE];
    unsafe{peanuts_cnmt_sha256_compute(bytes,prefix,calculated.as_mut_ptr());}
    let stored=unsafe{slice::from_raw_parts(bytes.add(prefix),CNMT_DIGEST_SIZE)};
    let matches=constant_time_equal(&calculated,stored);
    for byte in calculated.iter_mut(){unsafe{ptr::write_volatile(byte,0);}}
    unsafe{ptr::write(hashed_bytes,prefix);}
    if matches{CNMT_DIGEST_OK}else{CNMT_DIGEST_MISMATCH}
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
    #[test]fn abi_layout_and_digest_width_are_stable(){assert!(abi_self_check());assert_eq!(CNMT_DIGEST_SIZE,0x20);}
}
