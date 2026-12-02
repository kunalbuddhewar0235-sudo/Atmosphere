#!/usr/bin/env python3
import pathlib, struct, sys
out=pathlib.Path(sys.argv[1])
for symbol, filename in (("peanuts_triangle_vert_spv",sys.argv[2]),("peanuts_triangle_frag_spv",sys.argv[3])):
 data=pathlib.Path(filename).read_bytes()
 if len(data)%4: raise SystemExit("SPIR-V is not word aligned")
 words=struct.unpack("<"+"I"*(len(data)//4),data)
 with out.open("a" if out.exists() else "w") as f:
  if f.tell()==0: f.write("#pragma once\n#include <cstdint>\n")
  f.write(f"static const uint32_t {symbol}[] = {{\n")
  for i in range(0,len(words),8): f.write("  "+", ".join(f"0x{x:08x}u" for x in words[i:i+8])+",\n")
  f.write("};\n")
