#!/bin/bash
# For cross-compiling with llvm-mingw (which has no libgcc):
# swap -lgcc_eh for the static libunwind, drop -lgcc.
args=()
for a in "$@"; do
  case "$a" in
    -lgcc) ;;
    -lgcc_eh) args+=(-l:libunwind.a) ;;
    *) args+=("$a") ;;
  esac
done
exec x86_64-w64-mingw32-gcc "${args[@]}"
