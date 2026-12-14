# Phase 2.14 — transactional GPU VA allocation output

## Bug

TegraGpuAddressSpace::allocateSpace accepts the output GPU VA by reference but previously only wrote it on success. On a failed attempt, a caller that reused a variable could observe the previous successful address and accidentally treat it as the failed allocation's result.

## Fix

The function now zeroes the output before validation or reservation search. Successful allocation still publishes the selected address; invalid geometry and exhausted regions leave a deterministic zero output and preserve the existing error string.

## Regression coverage

The native address-space test seeds the output with two non-zero sentinels, then verifies both exhausted-region and invalid-geometry failures return false, set the expected diagnostic, and clear the output.

## Scope

This is a host-side metadata API safety fix. It does not assert any undocumented Tegra GMMU page-table format, mapping permission, or hardware address-space behavior.
