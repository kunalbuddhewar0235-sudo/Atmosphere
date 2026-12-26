//! Horizon OS Step 13 boot services: `lm`, `aoc:u`, `pctl*`, and `nifm:u`.
//!
//! All command IDs, packet headers, LEB128 chunk layouts, and offline/unrestricted
//! payloads are verified against Switchbrew wiki documentation fetched on
//! 2026-12-25 (`Log_services`, `NS_services`, `Parental_Control_services`,
//! `Network_Interface_services`). `time:a`/`time:s`/`time:r` remain intentionally
//! omitted until their privileged `IStaticService` command IDs are re-verified.

use crate::horizon_fsp::horizon_result;

pub const MAX_LM_PACKET_BYTES: usize = 4096;
pub const MAX_LM_RECORDS: usize = 16;
pub const MAX_FATAL_RECORDS: usize = 8;
pub const MAX_LM_TEXT_BYTES: usize = 256;
pub const LOG_PACKET_HEADER_BYTES: usize = 0x18;

// `lm` (`nn::lm::ILogService` / `nn::lm::ILogger`) — Switchbrew Log_services.
pub const LM_CMD_OPEN_LOGGER: u32 = 0;
pub const LM_LOGGER_CMD_LOG: u32 = 0;
pub const LM_LOGGER_CMD_SET_DESTINATION: u32 = 1;

// `LogDataChunkKey` — Switchbrew Log_services.
pub const LM_CHUNK_SESSION_BEGIN: u32 = 0;
pub const LM_CHUNK_SESSION_END: u32 = 1;
pub const LM_CHUNK_TEXT_LOG: u32 = 2;
pub const LM_CHUNK_LINE_NUMBER: u32 = 3;
pub const LM_CHUNK_FILE_NAME: u32 = 4;
pub const LM_CHUNK_FUNCTION_NAME: u32 = 5;
pub const LM_CHUNK_MODULE_NAME: u32 = 6;
pub const LM_CHUNK_THREAD_NAME: u32 = 7;
pub const LM_CHUNK_PACKET_DROP_COUNT: u32 = 8;
pub const LM_CHUNK_USER_SYSTEM_CLOCK: u32 = 9;
pub const LM_CHUNK_PROCESS_NAME: u32 = 10;

// `aoc:u` (`nn::aocsrv::detail::IAddOnContentManager`) — Switchbrew NS_services.
pub const AOC_CMD_COUNT_BY_APP_ID: u32 = 0;
pub const AOC_CMD_LIST_BY_APP_ID: u32 = 1;
pub const AOC_CMD_COUNT: u32 = 2;
pub const AOC_CMD_LIST: u32 = 3;
pub const AOC_CMD_GET_LIST_CHANGED_EVENT: u32 = 8;

// `pctl`, `pctl:a`, `pctl:s`, `pctl:r` — Switchbrew Parental_Control_services.
pub const PCTL_FACTORY_CMD_CREATE_SERVICE: u32 = 0;
pub const PCTL_FACTORY_CMD_CREATE_SERVICE_WITHOUT_INIT: u32 = 1;

pub const PCTL_CMD_INITIALIZE: u32 = 1;
pub const PCTL_CMD_CHECK_FREE_COMM_PERMISSION: u32 = 1001;
pub const PCTL_CMD_CONFIRM_LAUNCH_APP_PERMISSION: u32 = 1002;
pub const PCTL_CMD_CONFIRM_RESUME_APP_PERMISSION: u32 = 1003;
pub const PCTL_CMD_CONFIRM_SNS_POST_PERMISSION: u32 = 1004;
pub const PCTL_CMD_CONFIRM_SYSTEM_SETTINGS_PERMISSION: u32 = 1005;
pub const PCTL_CMD_IS_RESTRICTION_TEMP_UNLOCKED: u32 = 1006;
pub const PCTL_CMD_IS_RESTRICTED_SYS_SETTINGS_ENTERED: u32 = 1010;
pub const PCTL_CMD_GET_RESTRICTED_FEATURES: u32 = 1012;
pub const PCTL_CMD_CONFIRM_STEREO_VISION_PERMISSION: u32 = 1013;
pub const PCTL_CMD_IS_RESTRICTION_ENABLED: u32 = 1031;
pub const PCTL_CMD_GET_SAFETY_LEVEL: u32 = 1032;
pub const PCTL_CMD_IS_STEREO_VISION_PERMITTED: u32 = 1065;
pub const PCTL_CMD_IS_PAIRING_ACTIVE: u32 = 1403;
pub const PCTL_CMD_IS_PLAY_TIMER_ENABLED: u32 = 1453;
pub const PCTL_CMD_IS_RESTRICTED_BY_PLAY_TIMER: u32 = 1455;
pub const PCTL_CMD_IS_ALL_FEATURES_DISABLED: u32 = 1603;

// `nifm:u` (`IStaticService` / `IGeneralService` / `IRequest`) — Switchbrew Network_Interface_services.
pub const NIFM_MODULE: u32 = 110;
/// Honest offline result reported by `nifm::IRequest::GetResult` when offline.
pub const RESULT_NIFM_OFFLINE: u64 = horizon_result(NIFM_MODULE, 1);

pub const NIFM_CMD_CREATE_GENERAL_SERVICE_OLD: u32 = 4;
pub const NIFM_CMD_CREATE_GENERAL_SERVICE: u32 = 5;

pub const NIFM_GEN_CMD_GET_CLIENT_ID: u32 = 1;
pub const NIFM_GEN_CMD_CREATE_REQUEST: u32 = 4;
pub const NIFM_GEN_CMD_GET_CURRENT_IP_ADDRESS: u32 = 12;
pub const NIFM_GEN_CMD_GET_CURRENT_IP_CONFIG_INFO: u32 = 15;
pub const NIFM_GEN_CMD_IS_WIRELESS_COMM_ENABLED: u32 = 17;
pub const NIFM_GEN_CMD_GET_INTERNET_CONNECTION_STATUS: u32 = 18;
pub const NIFM_GEN_CMD_IS_ANY_INTERNET_REQUEST_ACCEPTED: u32 = 21;

pub const NIFM_REQ_CMD_GET_REQUEST_STATE: u32 = 0;
pub const NIFM_REQ_CMD_GET_RESULT: u32 = 1;
pub const NIFM_REQ_CMD_GET_SYSTEM_EVENT_READABLE_HANDLES: u32 = 2;
pub const NIFM_REQ_CMD_CANCEL: u32 = 3;
pub const NIFM_REQ_CMD_SUBMIT: u32 = 4;
pub const NIFM_REQ_CMD_SET_REQUIREMENT: u32 = 5;
pub const NIFM_REQ_CMD_SET_NETWORK_PROFILE_ID: u32 = 9;
pub const NIFM_REQ_CMD_SET_CONNECTION_CONFIRMATION_OPTION: u32 = 11;
pub const NIFM_REQ_CMD_SET_PERSISTENT: u32 = 12;
pub const NIFM_REQ_CMD_GET_REQUIREMENT: u32 = 19;

pub const NIFM_CLIENT_ID: u32 = 1;
pub const NIFM_REQUEST_STATE_FREE: u32 = 1;
pub const NIFM_IP_CONFIG_INFO_BYTES: usize = 0x0D + 0x09; // IpAddressSetting + DnsSetting
pub const NIFM_REQUIREMENT_BYTES: usize = 0x24; // 0x20 base + 0x4 [3.0.0+]

/// Decoded bounded summary of one `lm::ILogger::Log` packet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LmLogRecord {
    pub process_id: u64,
    pub thread_id: u64,
    pub flags: u8,
    pub severity: u8,
    pub verbosity: u8,
    pub line_number: Option<u32>,
    pub module_name: String,
    pub thread_name: String,
    pub text: String,
}

fn read_uleb128(bytes: &[u8], cursor: &mut usize) -> Option<u32> {
    let mut value = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let byte = *bytes.get(*cursor)?;
        *cursor += 1;
        value |= u32::from(byte & 0x7F) << shift;
        if (byte & 0x80) == 0 {
            return Some(value);
        }
        shift += 7;
    }
    None
}

fn sanitize_ascii_utf8(raw: &[u8], max_len: usize) -> String {
    let slice = &raw[..raw.len().min(max_len)];
    let text = String::from_utf8_lossy(slice);
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' || ch == '\t' || !ch.is_control() {
            out.push(ch);
        } else {
            out.push('?');
        }
    }
    out
}

pub fn severity_label(severity: u8) -> &'static str {
    match severity {
        0 => "TRACE",
        1 => "INFO",
        2 => "WARN",
        3 => "ERROR",
        4 => "FATAL",
        _ => "UNKNOWN",
    }
}

/// Parse one Switchbrew `LogPacketHeader` (`0x18` bytes) + LEB128 data chunks.
pub fn parse_lm_log_packet(packet: &[u8]) -> Option<LmLogRecord> {
    if packet.len() < LOG_PACKET_HEADER_BYTES {
        return None;
    }
    let process_id = u64::from_le_bytes(packet[0x00..0x08].try_into().ok()?);
    let thread_id = u64::from_le_bytes(packet[0x08..0x10].try_into().ok()?);
    let flags = packet[0x10];
    let severity = packet[0x12];
    let verbosity = packet[0x13];
    let payload_size = u32::from_le_bytes(packet[0x14..0x18].try_into().ok()?) as usize;
    let payload_end = LOG_PACKET_HEADER_BYTES
        .checked_add(payload_size)?
        .min(packet.len());
    let payload = &packet[LOG_PACKET_HEADER_BYTES..payload_end];

    let mut cursor = 0usize;
    let mut line_number = None;
    let mut module_name = String::new();
    let mut thread_name = String::new();
    let mut text = String::new();

    while cursor < payload.len() {
        let key = read_uleb128(payload, &mut cursor)?;
        let len = read_uleb128(payload, &mut cursor)? as usize;
        let end = cursor.checked_add(len)?;
        let data = payload.get(cursor..end)?;
        cursor = end;
        match key {
            LM_CHUNK_TEXT_LOG => text = sanitize_ascii_utf8(data, MAX_LM_TEXT_BYTES),
            LM_CHUNK_MODULE_NAME => module_name = sanitize_ascii_utf8(data, 64),
            LM_CHUNK_THREAD_NAME => thread_name = sanitize_ascii_utf8(data, 64),
            LM_CHUNK_LINE_NUMBER if data.len() >= 4 => {
                line_number = Some(u32::from_le_bytes(data[0..4].try_into().ok()?));
            }
            LM_CHUNK_SESSION_BEGIN
            | LM_CHUNK_SESSION_END
            | LM_CHUNK_FILE_NAME
            | LM_CHUNK_FUNCTION_NAME
            | LM_CHUNK_PACKET_DROP_COUNT
            | LM_CHUNK_USER_SYSTEM_CLOCK
            | LM_CHUNK_PROCESS_NAME => {}
            _ => {}
        }
    }

    Some(LmLogRecord {
        process_id,
        thread_id,
        flags,
        severity,
        verbosity,
        line_number,
        module_name,
        thread_name,
        text,
    })
}

pub struct BootServicesState {
    pub lm_destination_mask: u32,
    pub lm_logger_pid: u64,
    pub lm_records: Vec<LmLogRecord>,
    /// Bounded crash/fatal subset retained independently from ordinary logs.
    pub fatal_records: Vec<LmLogRecord>,
    pub aoc_changed_event: Option<(u32, u32)>,
    pub installed_dlc_indices: Vec<u32>,
    pub pctl_initialized: bool,
    pub nifm_request_events: [Option<(u32, u32)>; 2],
    pub nifm_requirement: [u8; NIFM_REQUIREMENT_BYTES],
    pub nifm_persistent: bool,
    pub nifm_request_submitted: bool,
}

impl Default for BootServicesState {
    fn default() -> Self {
        Self {
            lm_destination_mask: 0,
            lm_logger_pid: 0,
            lm_records: Vec::new(),
            fatal_records: Vec::new(),
            aoc_changed_event: None,
            installed_dlc_indices: Vec::new(),
            pctl_initialized: false,
            nifm_request_events: [None, None],
            nifm_requirement: [0u8; NIFM_REQUIREMENT_BYTES],
            nifm_persistent: false,
            nifm_request_submitted: false,
        }
    }
}

impl BootServicesState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_installed_dlc_indices(&mut self, mut indices: Vec<u32>) {
        indices.sort_unstable();
        indices.dedup();
        indices.truncate(crate::title_catalog::MAX_REPORTED_DLC_INDICES);
        self.installed_dlc_indices = indices;
    }

    pub fn record_lm_packet(&mut self, packet: &[u8]) -> Option<LmLogRecord> {
        let record = parse_lm_log_packet(packet)?;
        if !record.text.is_empty() {
            if record.module_name.is_empty() {
                eprintln!("[guest-lm:{}] {}", severity_label(record.severity), record.text);
            } else {
                eprintln!(
                    "[guest-lm:{}] [{}] {}",
                    severity_label(record.severity),
                    record.module_name,
                    record.text
                );
            }
        }
        if self.lm_records.len() >= MAX_LM_RECORDS {
            self.lm_records.remove(0);
        }
        self.lm_records.push(record.clone());
        if record.severity == 4 {
            if self.fatal_records.len() >= MAX_FATAL_RECORDS {
                self.fatal_records.remove(0);
            }
            self.fatal_records.push(record.clone());
        }
        Some(record)
    }

    pub fn clear_lm_and_events(&mut self) {
        self.lm_records.clear();
        self.fatal_records.clear();
        self.aoc_changed_event = None;
        self.nifm_request_events = [None, None];
    }
}

pub const fn abi_self_check() -> bool {
    LOG_PACKET_HEADER_BYTES == 0x18
        && LM_CMD_OPEN_LOGGER == 0
        && LM_LOGGER_CMD_LOG == 0
        && LM_LOGGER_CMD_SET_DESTINATION == 1
        && AOC_CMD_COUNT == 2
        && AOC_CMD_LIST == 3
        && PCTL_CMD_IS_RESTRICTION_ENABLED == 1031
        && PCTL_CMD_IS_STEREO_VISION_PERMITTED == 1065
        && NIFM_CMD_CREATE_GENERAL_SERVICE == 5
        && NIFM_REQ_CMD_GET_SYSTEM_EVENT_READABLE_HANDLES == 2
        && NIFM_IP_CONFIG_INFO_BYTES == 0x16
        && NIFM_REQUIREMENT_BYTES == 0x24
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lm_header_and_leb128_text_module_and_line_chunks() {
        let text = b"hello\x07switch";
        let module = b"boot";
        let mut chunks = Vec::new();
        chunks.extend_from_slice(&[LM_CHUNK_MODULE_NAME as u8, module.len() as u8]);
        chunks.extend_from_slice(module);
        chunks.extend_from_slice(&[LM_CHUNK_LINE_NUMBER as u8, 4]);
        chunks.extend_from_slice(&42u32.to_le_bytes());
        chunks.extend_from_slice(&[LM_CHUNK_TEXT_LOG as u8, text.len() as u8]);
        chunks.extend_from_slice(text);

        let mut packet = vec![0u8; LOG_PACKET_HEADER_BYTES];
        packet[0x00..0x08].copy_from_slice(&123u64.to_le_bytes());
        packet[0x08..0x10].copy_from_slice(&456u64.to_le_bytes());
        packet[0x10] = 7; // Head | Tail | LittleEndian
        packet[0x12] = 1; // Info
        packet[0x13] = 2; // Verbosity
        packet[0x14..0x18].copy_from_slice(&(chunks.len() as u32).to_le_bytes());
        packet.extend_from_slice(&chunks);

        let rec = parse_lm_log_packet(&packet).expect("valid lm packet");
        assert_eq!(rec.process_id, 123);
        assert_eq!(rec.thread_id, 456);
        assert_eq!(rec.severity, 1);
        assert_eq!(rec.line_number, Some(42));
        assert_eq!(rec.module_name, "boot");
        assert_eq!(rec.text, "hello?switch");
    }

    #[test]
    fn fatal_log_records_are_retained_in_a_separate_bounded_crash_ring() {
        let mut state = BootServicesState::new();
        for index in 0..(MAX_LM_RECORDS + MAX_FATAL_RECORDS + 2) {
            let message = format!("fatal-{index}");
            let mut chunks = vec![LM_CHUNK_TEXT_LOG as u8, message.len() as u8];
            chunks.extend_from_slice(message.as_bytes());
            let mut packet = vec![0u8; LOG_PACKET_HEADER_BYTES];
            packet[0x00..0x08].copy_from_slice(&123u64.to_le_bytes());
            packet[0x08..0x10].copy_from_slice(&(456 + index as u64).to_le_bytes());
            packet[0x12] = 4;
            packet[0x14..0x18].copy_from_slice(&(chunks.len() as u32).to_le_bytes());
            packet.extend_from_slice(&chunks);
            state.record_lm_packet(&packet).unwrap();
        }
        assert_eq!(state.lm_records.len(), MAX_LM_RECORDS);
        assert_eq!(state.fatal_records.len(), MAX_FATAL_RECORDS);
        assert_eq!(state.fatal_records.first().unwrap().text, "fatal-18");
        assert_eq!(state.fatal_records.last().unwrap().text, "fatal-25");
        state.clear_lm_and_events();
        assert!(state.fatal_records.is_empty());
    }

    #[test]
    fn lm_parser_rejects_short_header_and_truncated_chunk() {
        assert!(parse_lm_log_packet(&[0u8; 0x17]).is_none());
        let mut pkt = vec![0u8; LOG_PACKET_HEADER_BYTES];
        pkt[0x14..0x18].copy_from_slice(&4u32.to_le_bytes());
        pkt.extend_from_slice(&[LM_CHUNK_TEXT_LOG as u8, 10, b'a', b'b']);
        assert!(parse_lm_log_packet(&pkt).is_none());
    }
}
