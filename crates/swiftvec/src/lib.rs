//! sqlite-vec 0.1.9 with an exact search index behind `vec0` tables: the same SQL and file format,
//! much faster searches on large tables. The C sources are in `csrc`; `fx_index.c` explains the
//! index and `fx_kernel.h` why its results are exact.
#![allow(unsafe_code)]

extern "C" {
    /// The SQLite extension entry point. Register it with `sqlite3_auto_extension` or call it on
    /// a connection. Its real signature is SQLite's `xEntryPoint`; it is declared without
    /// arguments, like in the `sqlite-vec` crate, so that no SQLite binding has to be a dependency.
    pub fn sqlite3_vec_init();
    /// `sqlite3_vec_init` plus the SQL function `swiftvec_index(table [, blocks])`, which indexes
    /// a table written by stock sqlite-vec at once instead of gradually with later writes.
    pub fn sqlite3_swiftvec_init();
}
