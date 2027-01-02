use std::{
    env, fs,
    io::{self, ErrorKind},
    process,
};

use libhac::ticket::Ticket as LibHacTicket;
use peanuts_graphics_core::{
    ticket::{parse_ticket, TicketSignatureType},
    ticket_pki::{
        authenticate_ticket, parse_certificate_chain, resolve_pki_root_modulus,
    },
};

const MAX_TICKET_BYTES: usize = 1024 * 1024;
const MAX_CERTIFICATE_CHAIN_BYTES: usize = 1024 * 1024;

// libhac 0.1.3 reads its RSA-2048 signer key from these absolute offsets
// in the conventional retail CA + XS certificate chain.
const LIBHAC_MODULUS_RANGE: core::ops::Range<usize> = 1480..1736;
const LIBHAC_EXPONENT_RANGE: core::ops::Range<usize> = 1736..1740;

fn main() {
    if let Err(error) = run() {
        eprintln!("ticket-reference-check: {error}");
        process::exit(2);
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let arguments: Vec<_> = env::args_os().collect();
    if arguments.len() != 3 {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "usage: peanuts-ticket-reference-check <ticket.tik> <matching-full-chain.cert>",
        )
        .into());
    }

    let ticket_path = &arguments[1];
    let certificate_path = &arguments[2];

    let ticket_size = fs::metadata(ticket_path)?.len();
    if ticket_size == 0 || ticket_size > MAX_TICKET_BYTES as u64 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("ticket size {ticket_size} is outside the 1 MiB diagnostic bound"),
        )
        .into());
    }
    let ticket_bytes = fs::read(ticket_path)?;

    let certificate_size = fs::metadata(certificate_path)?.len();
    if certificate_size == 0 || certificate_size > MAX_CERTIFICATE_CHAIN_BYTES as u64 {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            format!(
                "certificate-chain size {certificate_size} is outside the 1 MiB diagnostic bound"
            ),
        )
        .into());
    }
    let certificate_bytes = fs::read(certificate_path)?;

    let certificate_chain = parse_certificate_chain(&certificate_bytes).map_err(|error| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("Peanuts certificate-chain parse failed: {error:?}"),
        )
    })?;
    let retail_root = resolve_pki_root_modulus(b"").map_err(|error| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("Peanuts retail trust-anchor resolution failed: {error:?}"),
        )
    })?;

    let parsed_ticket = parse_ticket(&ticket_bytes).map_err(|error| {
        io::Error::new(
            ErrorKind::InvalidData,
            format!("Peanuts ticket parse failed: {error:?}"),
        )
    })?;

    let raw_signature_type = u32::from_le_bytes([
        ticket_bytes[0],
        ticket_bytes[1],
        ticket_bytes[2],
        ticket_bytes[3],
    ]);
    let signed_body_offset = parsed_ticket.signature_body_offset();
    let signed_body_len = parsed_ticket.signed_ticket_body().len();
    let section_header_offset = parsed_ticket.section_header_offset();

    let issuer_bytes = parsed_ticket.issuer();
    let issuer_len = issuer_bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(issuer_bytes.len());
    let issuer = String::from_utf8_lossy(&issuer_bytes[..issuer_len]).into_owned();

    // Peanuts is authoritative here: it authenticates the ticket signer
    // certificate and every issuer certificate up to the pinned retail root.
    let peanuts_result =
        authenticate_ticket(parsed_ticket, &certificate_chain, &retail_root);
    let peanuts_status = match &peanuts_result {
        Ok(_) => "AUTHENTICATED".to_owned(),
        Err(error) => format!("REJECTED({error:?})"),
    };

    // libhac 0.1.3 only verifies RSA-2048/SHA-256 tickets, assumes the
    // signed body begins at 0x140, and reads the signer key at fixed offsets.
    // Run it only when those assumptions are proven to match this ticket and
    // the signer certificate resolved by Peanuts.
    let libhac_status = if raw_signature_type
        != TicketSignatureType::Rsa2048Sha256.raw_value()
    {
        "SKIPPED(unsupported-by-libhac-signature-type)".to_owned()
    } else if signed_body_offset != 0x140 || signed_body_len != 0x180 {
        "SKIPPED(unexpected-signed-body-layout)".to_owned()
    } else if section_header_offset != 0x2c0 {
        "SKIPPED(unexpected-ticket-section-header-offset)".to_owned()
    } else {
        let signer = certificate_chain.certificates().iter().find(|certificate| {
            certificate.subject() == issuer.as_str()
                || format!("{}-{}", certificate.issuer(), certificate.subject()) == issuer
        });

        match signer {
            None => "SKIPPED(ticket-signer-not-found-in-certificate-chain)".to_owned(),
            Some(signer)
                if signer.modulus().len() != 0x100
                    || certificate_bytes.get(LIBHAC_MODULUS_RANGE.clone())
                        != Some(signer.modulus())
                    || certificate_bytes.get(LIBHAC_EXPONENT_RANGE.clone())
                        != Some(signer.exponent().as_slice()) =>
            {
                "SKIPPED(libhac-fixed-key-window-does-not-match-ticket-signer)".to_owned()
            }
            Some(_) => match LibHacTicket::parse(&ticket_bytes) {
                Ok(reference_ticket) if reference_ticket.verify_signature(&certificate_bytes) => {
                    "VALID".to_owned()
                }
                Ok(_) => "INVALID".to_owned(),
                Err(error) => format!("SKIPPED(libhac-ticket-parse-error:{error:?})"),
            },
        }
    };

    println!("Ticket: {}", ticket_path.to_string_lossy());
    println!("Certificate chain: {}", certificate_path.to_string_lossy());
    println!("Ticket issuer: {issuer}");
    println!("Signature type: 0x{raw_signature_type:08x}");
    println!("Signed body: offset=0x{signed_body_offset:x}, size=0x{signed_body_len:x}");
    println!("Peanuts full-chain result: {peanuts_status}");
    println!("libhac reference result: {libhac_status}");
    println!();
    println!("Interpretation:");
    println!("- Peanuts AUTHENTICATED means the signer chain and ticket signature both passed.");
    println!("- libhac VALID is only a ticket-signature cross-check against the resolved signer key.");
    println!("- libhac does not authenticate the certificate chain and never overrides Peanuts.");

    Ok(())
}
