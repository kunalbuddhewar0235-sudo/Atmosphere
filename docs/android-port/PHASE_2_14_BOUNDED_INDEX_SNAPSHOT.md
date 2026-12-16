# Phase 2.14 — bounded Maxwell index-buffer snapshots

## Change

Indexed draw validation now caps temporary host-side index-data snapshots at 4 MiB. The cap is a project resource-safety policy, not a claim about a Tegra/Maxwell hardware limit.

Before resolving or reading an index span, the validator checks the guest draw count against the byte budget. Oversized requests are reported as `indexReadLimitExceeded`; they do not allocate a vector derived from an untrusted guest count and do not claim that vertex fetch validation succeeded.

## Regression coverage

A synthetic UInt32 indexed draw exceeding the snapshot budget is accepted by the state decoder but rejected by the draw validator with `indexReadLimitExceeded`. Existing in-range index decoding, min/max vertex discovery, mapping checks, and out-of-range vertex rejection remain covered.

## Device considerations

The fixed 4 MiB ceiling bounds transient validation memory on Android devices with constrained process headroom. It does not cap guest game memory or change guest-visible GPU semantics. Larger draws require a future bounded streaming/index-scan implementation rather than raising this allocation ceiling.

## Scope

No unknown Maxwell register, limit inclusivity, page-table, shader, or draw submission semantics are inferred by this change. This remains diagnostic validation; no live Switch guest draw is claimed.
