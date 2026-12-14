# Phase 2.14 — transactional Maxwell pushbuffer decoding

## Finding

The packet decoder appended method writes directly to its returned result. If a later packet was malformed, the result correctly reported failure but still exposed writes decoded from earlier packets. Current callers check the success flag, but the result type made it easy for a future caller to accidentally apply a partial command stream.

## Correction

- Keep packet counting for failure diagnostics.
- Clear the accumulated method-write list on every decode failure.
- Publish writes only for a fully decoded stream.
- Guard the write-limit subtraction before evaluating the remaining capacity.

## Regression coverage

New cases place a malformed opcode or truncated payload after a valid packet and require a failed result with an empty write list. Existing packet-type, method-overflow, write-cap, register-state and dispatcher tests remain.

## Scope

This does not add Maxwell methods, packet opcodes, pushbuffer chaining, semaphore scheduling, shader translation, or GPU submission. Unknown and unsupported packet behavior remains explicit failure.
