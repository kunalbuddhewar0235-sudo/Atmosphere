"""Shared no-JNI rules for the atomic Rust Android application cutover."""

from __future__ import annotations

import re

# Keep these patterns compiled in one module so the acceptance gate and its
# regression tests exercise exactly the same expressions.
DIRECT_JNI_DEPENDENCY = re.compile(r"^\\s*jni\\s*=", re.MULTILINE)
RUST_JNI_USAGE = re.compile(
    r"^\\s*(?:use\\s+jni::|extern\\s+crate\\s+jni\\b)|\\bjni::[A-Za-z_]|\\bJavaVM\\b",
    re.MULTILINE,
)


def has_direct_jni_dependency(manifest_text: str) -> bool:
    """Return whether a Cargo manifest declares the direct `jni` dependency."""
    return DIRECT_JNI_DEPENDENCY.search(manifest_text) is not None


def has_jni_rust_usage(source_text: str) -> bool:
    """Return whether Rust source imports or references the JNI crate/JavaVM."""
    return RUST_JNI_USAGE.search(source_text) is not None
