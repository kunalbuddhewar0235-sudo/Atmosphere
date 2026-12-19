//! Rust-owned structural validation for the XCI gamecard header.
use core::{mem, ptr};
pub const CARD_HEADER_SIZE:usize=0x200;
pub const CARD_HEADER_MAGIC_OFFSET:usize=0x100;
pub const PARTITION_ADDRESS_OFFSET:usize=0x130;
pub const PARTITION_HEADER_SIZE_OFFSET:usize=0x138;
pub const GAMECARD_PAGE_BYTES:u64=0x200;
pub const EXPECTED_ROOT_HFS0_OFFSET:u64=0x10000;
pub const MAXIMUM_ROOT_HEADER_BYTES:u64=16*1024*1024;
pub const OK:i32=0;
pub const INVALID_INPUT:i32=1;
pub const INVALID_HEADER_SIZE:i32=2;
pub const INVALID_MAGIC:i32=3;
pub const UNSUPPORTED_PARTITION_OFFSET:i32=4;
pub const INVALID_PARTITION_HEADER_SIZE:i32=5;
pub const PARTITION_HEADER_OUT_OF_BOUNDS:i32=6;
pub const INVALID_ROOT_PARTITION_NAME:i32=7;
pub const INVALID_ROOT_PARTITION_COUNT:i32=8;
#[repr(C)]
#[derive(Clone,Copy,Default,Debug,PartialEq,Eq)]
pub struct XciHeaderResultFfi { pub error:i32,pub reserved:u32,pub root_hfs0_offset:u64,pub root_header_size:u64 }
fn read_u64(b:&[u8],o:usize)->u64 { u64::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3],b[o+4],b[o+5],b[o+6],b[o+7]]) }
/// Validate CardHeader fields and return the byte-based root HFS0 range.
/// # Safety
/// The header and result pointers must reference the declared readable and writable regions.
#[no_mangle]
pub unsafe extern "C" fn peanuts_xci_validate_card_header(header:*const u8,header_size:usize,source_size:u64,result:*mut XciHeaderResultFfi)->i32 {
 if result.is_null(){return INVALID_INPUT}
 unsafe{ptr::write(result,XciHeaderResultFfi{error:INVALID_INPUT,..Default::default()})}
 if header.is_null(){return INVALID_INPUT}
 if header_size!=CARD_HEADER_SIZE{unsafe{ptr::write(result,XciHeaderResultFfi{error:INVALID_HEADER_SIZE,..Default::default()})};return INVALID_HEADER_SIZE}
 let b=unsafe{core::slice::from_raw_parts(header,header_size)};
 if &b[CARD_HEADER_MAGIC_OFFSET..CARD_HEADER_MAGIC_OFFSET+4]!=b"HEAD"{unsafe{ptr::write(result,XciHeaderResultFfi{error:INVALID_MAGIC,..Default::default()})};return INVALID_MAGIC}
 let pages=read_u64(b,PARTITION_ADDRESS_OFFSET);
 if pages!=EXPECTED_ROOT_HFS0_OFFSET/GAMECARD_PAGE_BYTES{unsafe{ptr::write(result,XciHeaderResultFfi{error:UNSUPPORTED_PARTITION_OFFSET,..Default::default()})};return UNSUPPORTED_PARTITION_OFFSET}
 let offset=pages*GAMECARD_PAGE_BYTES;
 let size=read_u64(b,PARTITION_HEADER_SIZE_OFFSET);
 if size==0||size>MAXIMUM_ROOT_HEADER_BYTES{unsafe{ptr::write(result,XciHeaderResultFfi{error:INVALID_PARTITION_HEADER_SIZE,..Default::default()})};return INVALID_PARTITION_HEADER_SIZE}
 if offset>source_size||size>source_size-offset{unsafe{ptr::write(result,XciHeaderResultFfi{error:PARTITION_HEADER_OUT_OF_BOUNDS,..Default::default()})};return PARTITION_HEADER_OUT_OF_BOUNDS}
 unsafe{ptr::write(result,XciHeaderResultFfi{error:OK,reserved:0,root_hfs0_offset:offset,root_header_size:size})}
 OK
}
/// Validate one canonical XCI root-partition name.
/// # Safety
/// A non-null name pointer must reference name_size readable bytes.
#[no_mangle]
pub unsafe extern "C" fn peanuts_xci_validate_root_partition_name(name:*const u8,name_size:usize)->i32 {
 if name.is_null()||name_size==0||name_size>16{return INVALID_INPUT}
 let b=unsafe{core::slice::from_raw_parts(name,name_size)};
 if b==b"normal"||b==b"logo"||b==b"update"||b==b"secure"{OK}else{INVALID_ROOT_PARTITION_NAME}
}
#[no_mangle]
pub extern "C" fn peanuts_xci_validate_root_partition_count(count:u32)->i32 {
 if (1..=4).contains(&count){OK}else{INVALID_ROOT_PARTITION_COUNT}
}
pub fn abi_self_check()->bool{mem::size_of::<usize>()==8&&mem::size_of::<XciHeaderResultFfi>()==24}
#[cfg(test)]
mod tests{
 use super::*;
 fn valid_header()->[u8;CARD_HEADER_SIZE]{let mut h=[0u8;CARD_HEADER_SIZE];h[CARD_HEADER_MAGIC_OFFSET..CARD_HEADER_MAGIC_OFFSET+4].copy_from_slice(b"HEAD");h[PARTITION_ADDRESS_OFFSET..PARTITION_ADDRESS_OFFSET+8].copy_from_slice(&0x80u64.to_le_bytes());h[PARTITION_HEADER_SIZE_OFFSET..PARTITION_HEADER_SIZE_OFFSET+8].copy_from_slice(&0x1000u64.to_le_bytes());h}
 #[test]fn validates_header_and_page_conversion(){let h=valid_header();let mut r=XciHeaderResultFfi::default();let s=unsafe{peanuts_xci_validate_card_header(h.as_ptr(),h.len(),0x20000,&mut r)};assert_eq!(s,OK);assert_eq!(r.root_hfs0_offset,EXPECTED_ROOT_HFS0_OFFSET);assert_eq!(r.root_header_size,0x1000)}
 #[test]fn rejects_bad_magic_size_and_out_of_bounds(){let mut h=valid_header();h[CARD_HEADER_MAGIC_OFFSET]=b'X';let mut r=XciHeaderResultFfi::default();assert_eq!(unsafe{peanuts_xci_validate_card_header(h.as_ptr(),h.len(),0x20000,&mut r)},INVALID_MAGIC);h=valid_header();assert_eq!(unsafe{peanuts_xci_validate_card_header(h.as_ptr(),h.len()-1,0x20000,&mut r)},INVALID_HEADER_SIZE);assert_eq!(unsafe{peanuts_xci_validate_card_header(h.as_ptr(),h.len(),0x10000,&mut r)},PARTITION_HEADER_OUT_OF_BOUNDS)}
 #[test]fn validates_root_partition_policy(){for n in [b"normal".as_slice(),b"logo",b"update",b"secure"]{assert_eq!(unsafe{peanuts_xci_validate_root_partition_name(n.as_ptr(),n.len())},OK)}for n in [b"root".as_slice(),b"Normal",b"secure/evil",b""]{assert_ne!(unsafe{peanuts_xci_validate_root_partition_name(n.as_ptr(),n.len())},OK)}assert_eq!(peanuts_xci_validate_root_partition_count(1),OK);assert_eq!(peanuts_xci_validate_root_partition_count(4),OK);assert_eq!(peanuts_xci_validate_root_partition_count(0),INVALID_ROOT_PARTITION_COUNT);assert_eq!(peanuts_xci_validate_root_partition_count(5),INVALID_ROOT_PARTITION_COUNT)}
}
