# Phase 2.14 — transactional Maxwell pushbuffer decode

## Finding

The decoder appended method writes directly to its public result as it walked packets. A valid leading packet followed by a malformed trailing packet could leave a partial command stream in the result even though `ok` was false.

## Correction

The decoder now accumulates into private candidate storage and publishes writes only after the full pushbuffer validates. Failure retains the error and number of packet headers inspected but leaves the public write vector empty. The input word cap, packet opcode handling and method address validation are unchanged.

## Regression coverage

The suite checks valid-prefix followed by an unsupported opcode, valid-prefix followed by a truncated incrementing payload, and existing single-packet malformed/write-limit cases. All failures must expose no partial method writes.

## Scope

This is a failure-atomicity hardening of the existing parser. It does not invent Maxwell method semantics, register offsets, NVN behavior or claim a guest GPU frame.
