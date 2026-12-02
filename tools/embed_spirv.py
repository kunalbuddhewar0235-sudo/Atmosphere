#!/usr/bin/env python3
"""Embed one vertex/fragment SPIR-V pair as uint32_t arrays."""
import pathlib, struct, sys
out = pathlib.Path(sys.argv[1])
prefix = sys.argv[4] if len(sys.argv) > 4 else "peanuts_triangle"
entries = ((f"{prefix}_vert_spv", pathlib.Path(sys.argv[2])), (f"{prefix}_frag_spv", pathlib.Path(sys.argv[3])))
parts = ["#pragma once\n#include <cstdint>\n"]
for symbol, filename in entries:
    data = filename.read_bytes()
    if not data or len(data) % 4: raise SystemExit(f"{filename}: invalid SPIR-V byte length {len(data)}")
    words = struct.unpack("<" + "I" * (len(data) // 4), data)
    parts.append(f"static const uint32_t {symbol}[] = {{\n")
    for i in range(0, len(words), 8): parts.append("  " + ", ".join(f"0x{x:08x}u" for x in words[i:i + 8]) + ",\n")
    parts.append("};\n")
out.parent.mkdir(parents=True, exist_ok=True)
out.write_text("".join(parts), encoding="utf-8")
print(f"Wrote {out} ({out.stat().st_size} bytes)")
