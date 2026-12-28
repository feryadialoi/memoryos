//! Shared types, errors and traits for MemoryOS. This crate performs no I/O.

pub mod embedder;
pub mod error;
pub mod kinds;
pub mod mentions;
pub mod reranker;
pub mod store;
pub mod types;

pub use embedder::Embedder;
pub use error::{Error, Result};
pub use kinds::kind_family;
pub use mentions::{find_mentions, search_fragment, EntityNames};
pub use reranker::Reranker;
pub use store::MemoryStore;
pub use types::*;

/// Embedding width fixed by both backend schemas. See ADR 0003.
pub const EMBEDDING_DIMS: usize = 384;
/// The model whose vectors are stored. Vectors of another model cannot be compared with them.
pub const EMBEDDING_MODEL: &str = "intfloat/multilingual-e5-small";
