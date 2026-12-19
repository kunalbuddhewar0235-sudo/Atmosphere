//! Rust-owned bounded PFS0 metadata validation.
//! The caller owns package I/O; this module validates metadata and retains no pointers.
use core::{mem, ptr};
use std::collections::HashSet;
pub const HEADER_SIZE:usize=0x10; pub const ENTRY_SIZE:usize=0x18;
pub const MAX_ENTRY_COUNT:usize=0x1_0000; pub const MAX_STRING_TABLE_SIZE:usize=8*1024*1024;
pub const OK:i32=0; pub const INVALID_INPUT:i32=1; pub const INVALID_HEADER:i32=2;
pub const INVALID_MAGIC:i32=3; pub const ENTRY_COUNT_OUT_OF_RANGE:i32=4;
pub const STRING_TABLE_TOO_LARGE:i32=5; pub const METADATA_SIZE_MISMATCH:i32=6;
pub const INVALID_NAME_OFFSET:i32=7; pub const UNTERMINATED_NAME:i32=8;
pub const EMPTY_NAME:i32=9; pub const INVALID_NAME:i32=10; pub const DUPLICATE_NAME:i32=11;
pub const FILE_RANGE_OUT_OF_BOUNDS:i32=12; pub const OVERLAPPING_FILE_RANGES:i32=13;
pub const ALLOCATION_FAILURE:i32=14;
#[repr(C)] #[derive(Clone,Copy,Default,Debug,PartialEq,Eq)]
pub struct Pfs0EntryFfi { pub file_offset:u64,pub file_size:u64,pub name_offset:u32,pub name_length:u32 }
#[repr(C)] #[derive(Clone,Copy,Default,Debug,PartialEq,Eq)]
pub struct Pfs0ResultFfi { pub error:i32,pub entry_index:u32,pub entry_count:u32,pub reserved:u32 }
#[derive(Clone,Copy)] struct Range { start:u64,end:u64 }
fn u32le(b:&[u8],o:usize)->u32 { u32::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3]]) }
fn u64le(b:&[u8],o:usize)->u64 { u64::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3],b[o+4],b[o+5],b[o+6],b[o+7]]) }
fn safe_name(n:&[u8])->bool { !n.is_empty() && n!=b"." && n!=b".." && !n.iter().any(|c|*c<0x20||*c==0x7f||*c==b'/'||*c==b'\\') }
fn validate(h:&[u8],raw:&[u8],strings:&[u8],data_size:u64)->Result<Vec<Pfs0EntryFfi>,(i32,u32)> {
 if h.len()!=HEADER_SIZE{return Err((INVALID_HEADER,0))} if &h[..4]!=b"PFS0"{return Err((INVALID_MAGIC,0))}
 let count=u32le(h,4) as usize; let string_size=u32le(h,8) as usize;
 if count>MAX_ENTRY_COUNT{return Err((ENTRY_COUNT_OUT_OF_RANGE,0))}
 if string_size>MAX_STRING_TABLE_SIZE{return Err((STRING_TABLE_TOO_LARGE,0))}
 let expected=count.checked_mul(ENTRY_SIZE).ok_or((METADATA_SIZE_MISMATCH,0))?;
 if raw.len()!=expected||strings.len()!=string_size{return Err((METADATA_SIZE_MISMATCH,0))}
 let mut entries=Vec::new(); entries.try_reserve_exact(count).map_err(|_|(ALLOCATION_FAILURE,0))?;
 let mut ranges=Vec::new(); ranges.try_reserve_exact(count).map_err(|_|(ALLOCATION_FAILURE,0))?;
 let mut names:HashSet<&[u8]>=HashSet::new(); names.try_reserve(count).map_err(|_|(ALLOCATION_FAILURE,0))?;
 for i in 0..count {
  let o=i*ENTRY_SIZE; let offset=u64le(raw,o); let size=u64le(raw,o+8); let no=u32le(raw,o+16) as usize;
  if no>=strings.len(){return Err((INVALID_NAME_OFFSET,i as u32))}
  let tail=&strings[no..]; let len=tail.iter().position(|b|*b==0).ok_or((UNTERMINATED_NAME,i as u32))?;
  if len==0{return Err((EMPTY_NAME,i as u32))} let name=&tail[..len];
  if !safe_name(name){return Err((INVALID_NAME,i as u32))}
  if !names.insert(name){return Err((DUPLICATE_NAME,i as u32))}
  if offset>data_size||size>data_size-offset{return Err((FILE_RANGE_OUT_OF_BOUNDS,i as u32))}
  if size!=0{ranges.push(Range{start:offset,end:offset+size})}
  entries.push(Pfs0EntryFfi{file_offset:offset,file_size:size,name_offset:no as u32,name_length:len as u32});
 }
 ranges.sort_unstable_by_key(|r|(r.start,r.end));
 for i in 1..ranges.len(){if ranges[i].start<ranges[i-1].end{return Err((OVERLAPPING_FILE_RANGES,i as u32))}}
 Ok(entries)
}
/// Validate all PFS0 metadata transactionally; no entry is published on failure.
/// # Safety
/// Pointers must reference their declared readable/writable regions and input/output regions must not overlap.
#[no_mangle] pub unsafe extern "C" fn peanuts_pfs0_validate_metadata(
 header:*const u8,header_size:usize,raw_entries:*const u8,raw_size:usize,
 string_table:*const u8,string_size:usize,data_size:u64,
 output:*mut Pfs0EntryFfi,capacity:usize,result:*mut Pfs0ResultFfi)->i32 {
 if result.is_null(){return INVALID_INPUT}
 unsafe{ptr::write(result,Pfs0ResultFfi{error:INVALID_INPUT,..Default::default()})}
 if header.is_null()||(raw_size!=0&&raw_entries.is_null())||(string_size!=0&&string_table.is_null())||(capacity!=0&&output.is_null()){return INVALID_INPUT}
 if header_size!=HEADER_SIZE{unsafe{ptr::write(result,Pfs0ResultFfi{error:INVALID_HEADER,..Default::default()})};return INVALID_HEADER}
 let h=unsafe{core::slice::from_raw_parts(header,header_size)};
 let raw=if raw_size==0{&[]}else{unsafe{core::slice::from_raw_parts(raw_entries,raw_size)}};
 let strings=if string_size==0{&[]}else{unsafe{core::slice::from_raw_parts(string_table,string_size)}};
 let count=u32le(h,4) as usize;
 if count>capacity{return INVALID_INPUT}
 match validate(h,raw,strings,data_size){
  Ok(entries)=>{for(i,e)in entries.iter().enumerate(){unsafe{ptr::write(output.add(i),*e)}}
   unsafe{ptr::write(result,Pfs0ResultFfi{error:OK,entry_index:0,entry_count:entries.len() as u32,reserved:0})};OK}
  Err((error,index))=>{unsafe{ptr::write(result,Pfs0ResultFfi{error,entry_index:index,entry_count:0,reserved:0})};error}
 }
}
pub fn abi_self_check()->bool{mem::size_of::<usize>()==8&&mem::size_of::<Pfs0EntryFfi>()==24&&mem::size_of::<Pfs0ResultFfi>()==16}
#[cfg(test)] mod tests{
 use super::*;
 fn fixture(es:&[(u64,u64,u32)],names:&[u8])->(Vec<u8>,Vec<u8>){let mut h=vec![0;HEADER_SIZE];h[..4].copy_from_slice(b"PFS0");h[4..8].copy_from_slice(&(es.len() as u32).to_le_bytes());h[8..12].copy_from_slice(&(names.len() as u32).to_le_bytes());let mut r=vec![0;es.len()*ENTRY_SIZE];for(i,(o,s,n))in es.iter().enumerate(){let p=i*ENTRY_SIZE;r[p..p+8].copy_from_slice(&o.to_le_bytes());r[p+8..p+16].copy_from_slice(&s.to_le_bytes());r[p+16..p+20].copy_from_slice(&n.to_le_bytes())}(h,r)}
 #[test]fn accepts_valid_and_zero_sized_entries(){let(h,r)=fixture(&[(0,3,0),(3,2,6)],b"a.nca\0b.nca\0");let e=validate(&h,&r,b"a.nca\0b.nca\0",5).unwrap();assert_eq!(e.len(),2);assert_eq!(e[1].file_offset,3);let(h,r)=fixture(&[(0,0,0),(0,0,2)],b"a\0b\0");assert_eq!(validate(&h,&r,b"a\0b\0",0).unwrap().len(),2)}
 #[test]fn rejects_magic_and_ranges(){let(mut h,r)=fixture(&[(0,1,0)],b"x\0");h[0]=b'X';assert_eq!(validate(&h,&r,b"x\0",1),Err((INVALID_MAGIC,0)));let(h,r)=fixture(&[(2,2,0)],b"x\0");assert_eq!(validate(&h,&r,b"x\0",3),Err((FILE_RANGE_OUT_OF_BOUNDS,0)))}
 #[test]fn rejects_duplicates_overlaps_and_traversal(){let(h,r)=fixture(&[(0,1,0),(1,1,0)],b"x\0");assert_eq!(validate(&h,&r,b"x\0",2),Err((DUPLICATE_NAME,1)));let(h,r)=fixture(&[(0,2,0),(1,2,2)],b"a\0b\0");assert_eq!(validate(&h,&r,b"a\0b\0",3),Err((OVERLAPPING_FILE_RANGES,1)));let(h,r)=fixture(&[(0,1,0)],b"../x\0");assert_eq!(validate(&h,&r,b"../x\0",1),Err((INVALID_NAME,0)))}
 #[test]fn rejects_unterminated_and_invalid_offsets(){let(h,r)=fixture(&[(0,1,0)],b"x");assert_eq!(validate(&h,&r,b"x",1),Err((UNTERMINATED_NAME,0)));let(h,r)=fixture(&[(0,1,9)],b"x\0");assert_eq!(validate(&h,&r,b"x\0",1),Err((INVALID_NAME_OFFSET,0)))}
 #[test]fn ffi_reports_invalid_header_consistently(){let h=[0u8;8];let mut result=Pfs0ResultFfi::default();let status=unsafe{peanuts_pfs0_validate_metadata(h.as_ptr(),h.len(),core::ptr::null(),0,core::ptr::null(),0,0,core::ptr::null_mut(),0,&mut result)};assert_eq!(status,INVALID_HEADER);assert_eq!(result.error,INVALID_HEADER)}
}
