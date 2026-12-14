# Phase 2.14 — transactional Maxwell pushbuffer decode

## Finding

The decoder rejected malformed packets and set `ok=false`, but writes decoded from an earlier valid prefix remained in `DecodeResult::writes`. Current callers check `ok` before state application; retaining partial output still made an unsafe result easy to misuse in a future call path or diagnostic adapter.

## Correction

- All decoder failures now clear the accumulated method writes before returning.
- The error string and number of packet headers examined remain available for diagnostics.
- Successful streams preserve existing packet and write behavior.
- Added a defensive remaining-capacity check before subtracting the accumulated write count from the caller limit.

## Regression coverage

Three new cases exercise a valid prefix followed by an unsupported opcode, a truncated payload, and a write-limit overflow. Each must fail with no published writes while preserving the packet count.

## Scope

This is parser-output atomicity only. It does not add register meanings, Maxwell method semantics, guessed GPU register offsets, or NVN compatibility.
