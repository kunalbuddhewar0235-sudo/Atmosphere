# Android/runtime — atomic document-operation generations

## Finding

The package-selection UI already rejects stale PFS0/NCA worker results by comparing a generation token before publishing to the UI. The token was a volatile Long updated with a read-modify-write operation. Volatile visibility does not make that increment atomic when callbacks advance the token concurrently.

## Change

Replace the raw counter with an AtomicLong-backed OperationGeneration. Document workers snapshot the generation before reading and must match it before publishing their result. Advancing the generation invalidates every older operation.

## Validation

A JVM unit test checks sequential invalidation and eight concurrent writers performing 1,000 advances each. It verifies no increments are lost and the earlier worker token remains stale.

This protects Android document-operation lifecycles only. It does not imply that an NSP/NCA has been decrypted, verified, loaded, or launched.
