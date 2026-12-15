# Phase 2.14 — transactional GPU VA allocation output

## Bug

`TegraGpuAddressSpace::allocateSpace` accepted the output GPU VA by reference but only wrote it on success. A caller reusing a variable could observe a previous successful address after a later failed allocation.

## Fix

The function now clears the output before validation or reservation search. Invalid geometry and exhausted regions leave deterministic zero output while preserving the existing error string.

## Regression coverage

The address-space test seeds the output with non-zero sentinel values and verifies failed exhausted-region and invalid-geometry attempts clear the result.

## Scope

This is a host-side metadata API safety fix. It does not assert undocumented Tegra page-table formats, PTE permission bits or hardware address-space behaviour.
