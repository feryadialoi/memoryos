#!/bin/sh
# Builds the page's engine: sh build.sh OUT_DIR WORK_DIR PYTHON_WITH_ZIGLANG
set -e
out=$1 w=$2 py=$3 here=$(cd "$(dirname "$0")" && pwd)
reg=$(ls -d ~/.cargo/registry/src/*/ | head -1)
sql=$reg/libsqlite3-sys-0.39.1/sqlite3 stock=$reg/sqlite-vec-0.1.9
mkdir -p "$w/new" "$w/stock" "$out"
cp "$here"/../csrc/*.[ch] "$w/new/"
cp "$stock/sqlite-vec.c" "$stock/sqlite-vec.h" "$w/stock/"
if ! grep -q FX_WASM "$w/new/fx_kernel.c"; then
  $py "$here/kernel-simd128.py" "$w/new/fx_kernel.c" "$w/k.c" && mv "$w/k.c" "$w/new/fx_kernel.c"
fi
cc="$py -m ziglang cc -target wasm32-wasi -msimd128 -O3 -DNDEBUG -w -DSQLITE_CORE -DSQLITE_VEC_OMIT_FS -I$sql"
# The in-memory database doubles when it is full. Starting at its final size saves the copies.
[ -f "$w/sqlite3.c" ] || sed 's/^  newSz \*= 2;$/  newSz = newSz < 142000000 ? 142000000 : newSz * 2;/' "$sql/sqlite3.c" > "$w/sqlite3.c"
grep -q 142000000 "$w/sqlite3.c"
[ -f "$w/sqlite3.o" ] || $cc -c "$w/sqlite3.c" -o "$w/sqlite3.o" -DSQLITE_OS_OTHER=1 -DSQLITE_THREADSAFE=0 \
  -DSQLITE_TEMP_STORE=3 -DSQLITE_OMIT_WAL -DSQLITE_OMIT_LOAD_EXTENSION -DSQLITE_OMIT_DEPRECATED \
  -DSQLITE_DEFAULT_MEMSTATUS=0 -DSQLITE_ENABLE_MATH_FUNCTIONS
$cc -c "$w/stock/sqlite-vec.c" -o "$w/stock.o" -Dsqlite3_vec_init=stock_vec_init
$cc -c "$w/new/sqlite-vec.c" -o "$w/new.o"
# Both libraries define the same global names: give the stock ones a prefix.
$py -m ziglang cc -target wasm32-wasi -mexec-model=reactor   "$w/stock.o" "$w/new.o" -o "$w/try.wasm" 2>&1 | sed -n 's/.*duplicate symbol: \([A-Za-z0-9_]*\).*/#define \1 stock_\1/p' | sort -u > "$w/rename.h" || true
[ -s "$w/rename.h" ] && $cc -c "$w/stock/sqlite-vec.c" -o "$w/stock.o" -Dsqlite3_vec_init=stock_vec_init -include "$w/rename.h"
$cc -c "$w/new/fx_kernel.c" -o "$w/kernel.o"
$cc -c "$here/shim.c" -o "$w/shim.o"
ex=""
for f in malloc free demo_open demo_insert demo_unpack fx_isa sqlite3_prepare_v2 sqlite3_step sqlite3_reset \
  sqlite3_finalize sqlite3_errmsg sqlite3_exec sqlite3_bind_int64 sqlite3_bind_blob sqlite3_bind_text \
  sqlite3_bind_parameter_count sqlite3_column_count sqlite3_column_name sqlite3_column_type \
  sqlite3_column_text sqlite3_column_double sqlite3_column_bytes sqlite3_column_int64 sqlite3_column_blob \
  sqlite3_stmt_readonly sqlite3_progress_handler sqlite3_libversion; do ex="$ex -Wl,--export=$f"; done
$py -m ziglang cc -target wasm32-wasi -mexec-model=reactor -O3 -s -Wl,-z,stack-size=1048576 $ex \
  "$w/sqlite3.o" "$w/stock.o" "$w/new.o" "$w/kernel.o" "$w/shim.o" -o "$out/engine.wasm"
ls -l "$out/engine.wasm"
cp "$here/index.html" "$here/worker.js" "$out/"
[ -f "$out/results.json" ] || cp "$here/results.json" "$out/"
