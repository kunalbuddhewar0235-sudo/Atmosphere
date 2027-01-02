//! Rust-owned packaged-CNMT type-specific extended-header dispatcher.
//! Unknown content-meta types intentionally remain opaque.

use core::{mem, ptr, slice};
use crate::cnmt_patch;

pub const OK:i32=0;
pub const INVALID_INPUT:i32=1;
pub const CNMT_LAYOUT_MISMATCH:i32=2;
pub const HEADER_SIZE_MISMATCH:i32=3;
pub const UNEXPECTED_DATA:i32=4;
pub const DECLARED_SIZE_MISMATCH:i32=5;
pub const UNSUPPORTED_UPDATE_VERSION:i32=6;
pub const COUNT_OUT_OF_RANGE:i32=7;
pub const INVALID_VARIATION_FLAG:i32=8;
pub const LAYOUT_OUT_OF_BOUNDS:i32=9;
pub const PATCH_LAYOUT_OUT_OF_BOUNDS:i32=10;
pub const PATCH_COUNT_MISMATCH:i32=11;

const CNMT_HEADER:usize=0x20;
const DIGEST:usize=0x20;
const CONTENT_RECORD:usize=0x38;
const META_RECORD:usize=0x10;
const MAX_FILE:usize=16*1024*1024;
const APPLICATION:u8=0x80;
const PATCH:u8=0x81;
const ADD_ON:u8=0x82;
const DELTA:u8=0x83;
const DATA_PATCH:u8=0x84;
const SYSTEM_UPDATE:u8=0x03;
const UPDATE_DATA_HEADER:usize=8;
const VARIATION_ID:usize=4;
const VARIATION_INFO:usize=0x20;
const MAX_VARIATIONS:u32=4096;
const MAX_VARIATION_META:u64=4096;

#[repr(C)]
#[derive(Clone,Copy,Debug,Default,Eq,PartialEq)]
pub struct CnmtExtendedHeaderInputFfi {
    pub content_meta_type:u8,
    pub reserved:u8,
    pub extended_header_size:u16,
    pub content_count:usize,
    pub content_meta_count:usize,
    pub opaque_extended_data_bytes:usize,
}

#[repr(C)]
#[derive(Clone,Copy,Debug,Default,Eq,PartialEq)]
pub struct CnmtExtendedMetadataSummaryFfi {
    pub content_meta_type:u8,
    pub recognized_type:u8,
    pub extended_header_validated:u8,
    pub extended_data_size_validated:u8,
    pub nested_extended_data_validated:u8,
    pub extended_data_opaque:u8,
    pub reserved:[u8;2],
    pub application_id:u64,
    /// DataId from DataPatchMetaExtendedHeader (type 0x84).
    pub data_id:u64,
    pub patch_id:u64,
    pub data_patch_id:u64,
    pub required_system_version:u32,
    pub required_application_version:u32,
    pub content_accessibilities:u8,
    pub reserved2:[u8;3],
    pub declared_extended_data_size:u32,
    pub system_update_data_version:u32,
    pub firmware_variation_count:u32,
    pub firmware_variation_meta_count:u32,
    pub patch_history_count:u32,
    pub patch_delta_history_count:u32,
    pub patch_delta_count:u32,
    pub patch_fragment_set_count:u32,
    pub patch_history_content_count:u32,
    pub patch_delta_content_count:u32,
    pub patch_fragment_indicator_count:u32,
}

fn u16le(b:&[u8],o:usize)->u16 { u16::from_le_bytes([b[o],b[o+1]]) }
fn u32le(b:&[u8],o:usize)->u32 { u32::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3]]) }
fn u64le(b:&[u8],o:usize)->u64 { u64::from_le_bytes([b[o],b[o+1],b[o+2],b[o+3],b[o+4],b[o+5],b[o+6],b[o+7]]) }

fn records_end(i:&CnmtExtendedHeaderInputFfi)->Option<usize> {
    CNMT_HEADER.checked_add(usize::from(i.extended_header_size))?
        .checked_add(i.content_count.checked_mul(CONTENT_RECORD)?)?
        .checked_add(i.content_meta_count.checked_mul(META_RECORD)?)
}

fn declared_size(declared:u32,actual:usize,out:&mut CnmtExtendedMetadataSummaryFfi)->i32 {
    out.declared_extended_data_size=declared;
    if u64::from(declared)!=actual as u64 { return DECLARED_SIZE_MISMATCH; }
    out.extended_data_size_validated=1;
    OK
}

fn system_update(data:&[u8],out:&mut CnmtExtendedMetadataSummaryFfi)->i32 {
    if data.len()<UPDATE_DATA_HEADER { return LAYOUT_OUT_OF_BOUNDS; }
    let version=u32le(data,0);
    let count=u32le(data,4);
    if count>MAX_VARIATIONS { return COUNT_OUT_OF_RANGE; }
    let n=count as usize;
    out.system_update_data_version=version;
    out.firmware_variation_count=count;

    // Version 1 stores FirmwareVariationInfo records immediately after the
    // 8-byte header. The separate FirmwareVariationId table exists only in
    // version 2; including it here would reject valid retail v1 CNMT data.
    if version==1 {
        let infos_bytes=n.checked_mul(VARIATION_INFO);
        let expected_size=infos_bytes.and_then(|value|UPDATE_DATA_HEADER.checked_add(value));
        if expected_size!=Some(data.len()){return LAYOUT_OUT_OF_BOUNDS;}
        out.nested_extended_data_validated=1;
        return OK;
    }
    if version!=2{return UNSUPPORTED_UPDATE_VERSION;}

    // Version 2 starts with the FirmwareVariationId table, followed by the
    // fixed-size FirmwareVariationInfo table and then optional ContentMetaInfo
    // records for entries that do not refer to the base.
    let ids_bytes=match n.checked_mul(VARIATION_ID) {
        Some(value)=>value, None=>return LAYOUT_OUT_OF_BOUNDS
    };
    let infos_start=match UPDATE_DATA_HEADER.checked_add(ids_bytes) {
        Some(value)=>value, None=>return LAYOUT_OUT_OF_BOUNDS
    };
    let infos_bytes=match n.checked_mul(VARIATION_INFO) {
        Some(value)=>value, None=>return LAYOUT_OUT_OF_BOUNDS
    };
    let base=match infos_start.checked_add(infos_bytes) {
        Some(value) if value<=data.len()=>value, _=>return LAYOUT_OUT_OF_BOUNDS
    };
    let mut total=0u64;
    for index in 0..n {
        let offset=match index.checked_mul(VARIATION_INFO).and_then(|value|infos_start.checked_add(value)) {
            Some(value)=>value, None=>return LAYOUT_OUT_OF_BOUNDS
        };
        let end=match offset.checked_add(VARIATION_INFO) {
            Some(value) if value<=base=>value, _=>return LAYOUT_OUT_OF_BOUNDS
        };
        let info=&data[offset..end];
        if info[0]>1{return INVALID_VARIATION_FLAG;}
        let amount=u32le(info,4);
        if u64::from(amount)>MAX_VARIATION_META{return COUNT_OUT_OF_RANGE;}
        if info[0]==0 {
            total=match total.checked_add(u64::from(amount)) {
                Some(value) if value<=MAX_VARIATION_META=>value,
                _=>return COUNT_OUT_OF_RANGE
            };
        }
    }
    let extra=match usize::try_from(total).ok().and_then(|value|value.checked_mul(META_RECORD)) {
        Some(value)=>value, None=>return LAYOUT_OUT_OF_BOUNDS
    };
    if base.checked_add(extra)!=Some(data.len()){return LAYOUT_OUT_OF_BOUNDS;}
    out.firmware_variation_meta_count=total as u32;
    out.nested_extended_data_validated=1;
    OK
}

fn parse_inner(bytes:&[u8],i:&CnmtExtendedHeaderInputFfi,out:&mut CnmtExtendedMetadataSummaryFfi)->i32 {
    if bytes.len()>MAX_FILE || bytes.len()<CNMT_HEADER+DIGEST{return INVALID_INPUT;}
    if u16le(bytes,0x0e)!=i.extended_header_size
        || usize::from(u16le(bytes,0x10))!=i.content_count
        || usize::from(u16le(bytes,0x12))!=i.content_meta_count
        || bytes[0x0c]!=i.content_meta_type { return CNMT_LAYOUT_MISMATCH; }

    let data_offset=match records_end(i) {
        Some(v) if v<=bytes.len()-DIGEST=>v,
        _=>return LAYOUT_OUT_OF_BOUNDS
    };
    let data_size=bytes.len()-DIGEST-data_offset;
    if data_size!=i.opaque_extended_data_bytes{return CNMT_LAYOUT_MISMATCH;}
    out.content_meta_type=i.content_meta_type;
    let eh_start=CNMT_HEADER;
    let eh_end=match eh_start.checked_add(usize::from(i.extended_header_size)) {
        Some(v) if v<=data_offset=>v,_=>return LAYOUT_OUT_OF_BOUNDS
    };
    let eh=&bytes[eh_start..eh_end];
    let data=&bytes[data_offset..data_offset+data_size];

    match i.content_meta_type {
        APPLICATION=>{
            out.recognized_type=1;
            if eh.len()!=0x10{return HEADER_SIZE_MISMATCH;}
            if data_size!=0{return UNEXPECTED_DATA;}
            out.patch_id=u64le(eh,0);
            out.required_system_version=u32le(eh,8);
            out.required_application_version=u32le(eh,0x0c);
            out.extended_header_validated=1;
            out.extended_data_size_validated=1;
            out.nested_extended_data_validated=1;
            OK
        }
        PATCH=>{
            out.recognized_type=1;
            if eh.len()!=0x18{return HEADER_SIZE_MISMATCH;}
            out.application_id=u64le(eh,0);
            out.required_system_version=u32le(eh,8);
            out.extended_header_validated=1;
            let status=declared_size(u32le(eh,0x0c),data_size,out);
            if status!=OK{return status;}
            if data_size==0 {out.nested_extended_data_validated=1;return OK;}
            match cnmt_patch::parse_patch_extended_data(data) {
                Ok(s)=>{
                    out.patch_history_count=s.history_count;
                    out.patch_delta_history_count=s.delta_history_count;
                    out.patch_delta_count=s.delta_count;
                    out.patch_fragment_set_count=s.fragment_set_count;
                    out.patch_history_content_count=s.history_content_count;
                    out.patch_delta_content_count=s.delta_content_count;
                    out.patch_fragment_indicator_count=s.fragment_indicator_count;
                    out.extended_data_opaque=0;
                    out.nested_extended_data_validated=1;
                    OK
                }
                Err(cnmt_patch::PATCH_DATA_AGGREGATE_COUNT_MISMATCH)=>PATCH_COUNT_MISMATCH,
                Err(_)=>PATCH_LAYOUT_OUT_OF_BOUNDS
            }
        }
        ADD_ON=>{
            out.recognized_type=1;
            // Switch 1 used the 0x10-byte legacy header through 14.1.2.
            // Firmware 15.0.0 added ContentAccessibilities and DataPatchId.
            if eh.len()!=0x10 && eh.len()!=0x18{return HEADER_SIZE_MISMATCH;}
            if data_size!=0{return UNEXPECTED_DATA;}
            out.application_id=u64le(eh,0);
            out.required_application_version=u32le(eh,8);
            if eh.len()==0x18 {
                out.content_accessibilities=eh[0x0c];
                out.data_patch_id=u64le(eh,0x10);
            }
            out.extended_header_validated=1;
            out.extended_data_size_validated=1;
            out.nested_extended_data_validated=1;
            OK
        }
        DATA_PATCH=>{
            out.recognized_type=1;
            if eh.len()!=0x20{return HEADER_SIZE_MISMATCH;}
            out.data_id=u64le(eh,0);
            out.application_id=u64le(eh,8);
            out.required_application_version=u32le(eh,0x10);
            out.extended_header_validated=1;
            let status=declared_size(u32le(eh,0x14),data_size,out);
            if status!=OK{return status;}
            // The DataPatch header is understood, but its optional payload
            // has no decoded schema in this module and stays explicitly opaque.
            out.extended_data_opaque=u8::from(data_size!=0);
            out.nested_extended_data_validated=u8::from(data_size==0);
            OK
        }
        DELTA=>{
            out.recognized_type=1;
            if eh.len()!=0x10{return HEADER_SIZE_MISMATCH;}
            out.application_id=u64le(eh,0);
            out.extended_header_validated=1;
            let status=declared_size(u32le(eh,8),data_size,out);
            if status!=OK{return status;}
            out.extended_data_opaque=u8::from(data_size!=0);
            out.nested_extended_data_validated=u8::from(data_size==0);
            OK
        }
        SYSTEM_UPDATE=>{
            out.recognized_type=1;
            if eh.is_empty() {
                out.extended_header_validated=1;
                if data_size!=0{return UNEXPECTED_DATA;}
                out.extended_data_size_validated=1;
                out.nested_extended_data_validated=1;
                return OK;
            }
            if eh.len()!=4{return HEADER_SIZE_MISMATCH;}
            out.extended_header_validated=1;
            let status=declared_size(u32le(eh,0),data_size,out);
            if status!=OK{return status;}
            if data_size==0 {out.nested_extended_data_validated=1;return OK;}
            system_update(data,out)
        }
        _=>{
            out.recognized_type=0;
            out.extended_data_opaque=u8::from(data_size!=0);
            OK
        }
    }
}

/// Parse one bounded CNMT's type-specific extended header without exposing
/// partially populated output when validation fails.
pub fn parse_cnmt_extended_header(
    bytes: &[u8],
    input: &CnmtExtendedHeaderInputFfi,
) -> Result<CnmtExtendedMetadataSummaryFfi, i32> {
    if bytes.len() > MAX_FILE {
        return Err(INVALID_INPUT);
    }
    let mut summary = CnmtExtendedMetadataSummaryFfi::default();
    let status = parse_inner(bytes, input, &mut summary);
    if status == OK {
        Ok(summary)
    } else {
        Err(status)
    }
}

/// # Safety
/// `bytes` must point to `size` readable bytes; `input` and `output` must be
/// suitably aligned. `output` must not overlap `bytes` or `input`, because it
/// is cleared before parsing.
pub unsafe fn peanuts_cnmt_extended_header_parse(
    bytes:*const u8,size:usize,input:*const CnmtExtendedHeaderInputFfi,
    output:*mut CnmtExtendedMetadataSummaryFfi
)->i32 {
    if output.is_null(){return INVALID_INPUT;}
    unsafe{ptr::write(output,CnmtExtendedMetadataSummaryFfi::default());}
    if bytes.is_null()||input.is_null(){return INVALID_INPUT;}
    let input=unsafe{ptr::read(input)};
    if size>MAX_FILE{return INVALID_INPUT;}
    let bytes=unsafe{slice::from_raw_parts(bytes,size)};
    let mut summary=CnmtExtendedMetadataSummaryFfi::default();
    let status=parse_inner(bytes,&input,&mut summary);
    if status == OK {
        unsafe{ptr::write(output,summary);}
    }
    status
}

pub fn abi_self_check()->bool {
    mem::size_of::<CnmtExtendedHeaderInputFfi>()==32
        && mem::size_of::<CnmtExtendedMetadataSummaryFfi>()==96
}
const _:()={assert!(mem::size_of::<CnmtExtendedHeaderInputFfi>()==32);assert!(mem::size_of::<CnmtExtendedMetadataSummaryFfi>()==96);};

#[cfg(test)]
mod tests {
    use super::*;
    fn put16(b:&mut[u8],o:usize,v:u16){b[o..o+2].copy_from_slice(&v.to_le_bytes());}
    fn put32(b:&mut[u8],o:usize,v:u32){b[o..o+4].copy_from_slice(&v.to_le_bytes());}
    fn put64(b:&mut[u8],o:usize,v:u64){b[o..o+8].copy_from_slice(&v.to_le_bytes());}
    fn fixture(t:u8,eh:u16,data:&[u8])->(Vec<u8>,CnmtExtendedHeaderInputFfi){
        let mut b=vec![0;CNMT_HEADER+eh as usize+data.len()+DIGEST];
        b[0x0c]=t;put16(&mut b,0x0e,eh);
        let start=CNMT_HEADER+eh as usize;b[start..start+data.len()].copy_from_slice(data);
        (b,CnmtExtendedHeaderInputFfi{content_meta_type:t,extended_header_size:eh,opaque_extended_data_bytes:data.len(),..Default::default()})
    }
    fn run(b:&[u8],i:&CnmtExtendedHeaderInputFfi)->(i32,CnmtExtendedMetadataSummaryFfi){
        let mut o=Default::default();let s=parse_inner(b,i,&mut o);(s,o)
    }
    fn update_v1(n:u32)->Vec<u8>{
        // Version 1 has no separate FirmwareVariationId table.
        let mut d=vec![0;8+n as usize*32];put32(&mut d,0,1);put32(&mut d,4,n);d
    }
    fn update_v2(entries:&[(u8,u32)])->Vec<u8>{
        let metas:usize=entries.iter().filter(|e|e.0==0).map(|e|e.1 as usize).sum();
        let base=8+entries.len()*4+entries.len()*32;let mut d=vec![0;base+metas*16];
        put32(&mut d,0,2);put32(&mut d,4,entries.len() as u32);
        for (n,(flag,count)) in entries.iter().enumerate(){let o=8+entries.len()*4+n*32;d[o]=*flag;put32(&mut d,o+4,*count);}d
    }

    #[test] fn parses_fixed_known_headers(){
        let (mut b,i)=fixture(APPLICATION,0x10,&[]);put64(&mut b,0x20,0x1234);put32(&mut b,0x28,7);put32(&mut b,0x2c,9);
        let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.patch_id,0x1234);assert_eq!(o.required_system_version,7);assert_eq!(o.required_application_version,9);

        // Pre-15.0.0 AddOnContent CNMT uses the legacy 0x10-byte header.
        let (mut b,i)=fixture(ADD_ON,0x10,&[]);put64(&mut b,0x20,0x1234);put32(&mut b,0x28,8);
        let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.application_id,0x1234);assert_eq!(o.required_application_version,8);
        assert_eq!(o.content_accessibilities,0);assert_eq!(o.data_patch_id,0);

        // 15.0.0+ AddOnContent CNMT carries accessibility and DataPatchId.
        let (mut b,i)=fixture(ADD_ON,0x18,&[]);put64(&mut b,0x20,0x1234);put32(&mut b,0x28,8);b[0x2c]=5;put64(&mut b,0x30,0x5678);
        let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.application_id,0x1234);assert_eq!(o.content_accessibilities,5);assert_eq!(o.data_patch_id,0x5678);

        let (mut b,i)=fixture(DELTA,0x10,&[1,2,3]);put64(&mut b,0x20,0x999);put32(&mut b,0x28,3);
        let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.extended_data_opaque,1);
    }

    #[test] fn validates_data_patch_header_and_declared_payload_size(){
        let payload=[0xa1,0xb2,0xc3];
        let (mut b,i)=fixture(DATA_PATCH,0x20,&payload);
        put64(&mut b,0x20,0x0102_0304_0506_0708);
        put64(&mut b,0x28,0x1112_1314_1516_1718);
        put32(&mut b,0x30,42);
        put32(&mut b,0x34,payload.len() as u32);
        let(s,o)=run(&b,&i);
        assert_eq!(s,OK);
        assert_eq!(o.data_id,0x0102_0304_0506_0708);
        assert_eq!(o.application_id,0x1112_1314_1516_1718);
        assert_eq!(o.required_application_version,42);
        assert_eq!(o.declared_extended_data_size,payload.len() as u32);
        assert_eq!(o.extended_data_opaque,1);
        assert_eq!(o.nested_extended_data_validated,0);

        put32(&mut b,0x34,(payload.len()+1) as u32);
        assert_eq!(run(&b,&i).0,DECLARED_SIZE_MISMATCH);
        let (b,i)=fixture(DATA_PATCH,0x18,&[]);
        assert_eq!(run(&b,&i).0,HEADER_SIZE_MISMATCH);
    }

    #[test] fn validates_system_update_v1_v2(){
        let d=update_v1(2);assert_eq!(d.len(),8+2*VARIATION_INFO);
        let(mut b,i)=fixture(SYSTEM_UPDATE,4,&d);put32(&mut b,0x20,d.len() as u32);
        let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.firmware_variation_count,2);
        let mut invalid_v1=d.clone();invalid_v1.splice(8..8,[0,0,0,0]);
        let(mut b,i)=fixture(SYSTEM_UPDATE,4,&invalid_v1);put32(&mut b,0x20,invalid_v1.len() as u32);
        assert_eq!(run(&b,&i).0,LAYOUT_OUT_OF_BOUNDS);

        let d=update_v2(&[(0,2),(1,3)]);let(mut b,i)=fixture(SYSTEM_UPDATE,4,&d);put32(&mut b,0x20,d.len() as u32);
        let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.firmware_variation_meta_count,2);
    }
    #[test] fn rejects_invalid_versions_flags_and_truncated_tables(){
        let mut d=update_v1(1);put32(&mut d,0,9);let(mut b,i)=fixture(SYSTEM_UPDATE,4,&d);put32(&mut b,0x20,d.len() as u32);
        assert_eq!(run(&b,&i).0,UNSUPPORTED_UPDATE_VERSION);
        let d=update_v2(&[(2,1)]);let(mut b,i)=fixture(SYSTEM_UPDATE,4,&d);put32(&mut b,0x20,d.len() as u32);
        assert_eq!(run(&b,&i).0,INVALID_VARIATION_FLAG);
        let mut d=update_v1(1);d.pop();let(mut b,i)=fixture(SYSTEM_UPDATE,4,&d);put32(&mut b,0x20,d.len() as u32);
        assert_eq!(run(&b,&i).0,LAYOUT_OUT_OF_BOUNDS);
    }
    #[test] fn c_abi_clears_invalid_input_and_preserves_partial_parse_output(){
        let (bytes,input)=fixture(APPLICATION,0x10,&[]);
        let mut output=CnmtExtendedMetadataSummaryFfi::default();
        let status=unsafe{peanuts_cnmt_extended_header_parse(bytes.as_ptr(),bytes.len(),&input,&mut output)};
        assert_eq!(status,OK);
        assert_eq!(output.recognized_type,1);
        output.patch_id=0xfeed;
        let status=unsafe{peanuts_cnmt_extended_header_parse(core::ptr::null(),bytes.len(),&input,&mut output)};
        assert_eq!(status,INVALID_INPUT);
        assert_eq!(output,CnmtExtendedMetadataSummaryFfi::default());

        let (mut bytes,input)=fixture(PATCH,0x18,&[0]);
        put64(&mut bytes,0x20,0x1234);
        put32(&mut bytes,0x2c,0);
        let status=unsafe{peanuts_cnmt_extended_header_parse(bytes.as_ptr(),bytes.len(),&input,&mut output)};
        assert_eq!(status,DECLARED_SIZE_MISMATCH);
        assert_eq!(output,CnmtExtendedMetadataSummaryFfi::default());
    }

    #[test] fn keeps_unknown_types_opaque_and_partial_output_on_error(){
        let(b,i)=fixture(0x84,0,&[0x66;9]);let(s,o)=run(&b,&i);assert_eq!(s,OK);assert_eq!(o.recognized_type,0);assert_eq!(o.extended_data_opaque,1);
        let(mut b,i)=fixture(PATCH,0x18,&[0]);put64(&mut b,0x20,0x1234);put32(&mut b,0x2c,0);
        let(s,o)=run(&b,&i);assert_eq!(s,DECLARED_SIZE_MISMATCH);assert_eq!(o.application_id,0x1234);assert_eq!(o.extended_header_validated,1);
    }
}
