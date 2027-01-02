# Ticket reference checker

This is an offline diagnostic utility. It compares Peanuts' authenticated ticket
path with the independent `libhac 0.1.3` ticket-signature verifier.

## Run

From the repository root:

```sh
cargo run --manifest-path tools/ticket-reference-check/Cargo.toml -- \
  /path/to/failing-ticket.tik \
  /path/to/matching-full-chain.cert
```

Use the `.tik` and the complete concatenated `.cert` chain extracted from the
same NSP. The checker reads no `prod.keys`, title keys, or private key material.
Peanuts uses its pinned retail root trust anchor.

## Comparison rules

- Peanuts parses the ticket and certificate chain, resolves the ticket's signer,
  authenticates each certificate to the pinned retail root, and verifies the
  exact 0x180-byte TicketBody_v2 signature.
- libhac 0.1.3 is used only for RSA-2048/SHA-256 tickets with the standard
  0x140-byte signature envelope and 0x2C0 section-header offset.
- Before calling libhac, the tool verifies that libhac's fixed certificate-key
  byte range (modulus 1480..1736 and exponent 1736..1740) exactly matches the
  signer certificate independently resolved by Peanuts. If it does not match,
  libhac is skipped rather than testing the wrong key.
- libhac does not authenticate the certificate chain. Its result is only a
  secondary ticket-signature comparison; it cannot authorize a title or replace
  Peanuts' fail-closed PKI path.

The utility does not modify runtime loading or weaken ticket authentication.
