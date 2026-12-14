//! What the embedder and the cross-encoders share now that they run on sessions built here rather
//! than in fastembed: the session options, the tokenized batch, and the model download. Each one
//! follows fastembed 7.6.1, so a model computes exactly what it computed through fastembed.

use std::path::{Path, PathBuf};

use fastembed::{AutoDevicePolicy, TokenizerFiles};
use hf_hub::api::sync::{ApiBuilder, ApiRepo};
use hf_hub::{Repo, RepoType};
use memoryos_core::{Error, Result};
use ndarray::Array2;
use ort::ep::ExecutionProviderDispatch;
use ort::session::builder::{GraphOptimizationLevel, SessionBuilder};
use ort::session::{Session, SessionInputValue};
use ort::value::Value;
use tokenizers::EncodeInput;

use crate::local::{environment, provider_error_for};
use crate::tokenizer::{self, Sharing, Tokenizer};

/// A model's session, its tokenizer, and whether its graph takes `token_type_ids`.
pub(crate) struct Loaded {
    pub(crate) session: Session,
    pub(crate) tokenizer: Tokenizer,
    pub(crate) needs_token_type_ids: bool,
}

/// How to load a model: its files, how long its inputs may be, and its session options.
pub(crate) struct Load<'a> {
    pub(crate) provider: &'a str,
    pub(crate) model_file: &'a Path,
    pub(crate) tokenizer_files: TokenizerFiles,
    pub(crate) max_length: usize,
    pub(crate) sharing: Sharing,
    pub(crate) intra_threads: usize,
    pub(crate) execution_providers: &'a [ExecutionProviderDispatch],
}

impl Load<'_> {
    /// The session `fastembed::common::init_session_builder` builds with these options: graph
    /// optimization level 3, `intra_threads` threads and the CPU preferred (without it, ort
    /// registers CoreML on macOS, so results would depend on the machine). Then the tokenizer
    /// `load_tokenizer` builds, with its model shared under `sharing`.
    pub(crate) fn run(self) -> Result<Loaded> {
        let provider = self.provider;
        let failed = |e: &dyn std::fmt::Display| {
            Error::Provider(format!("{provider} model load failed: {e}"))
        };
        let mut builder: SessionBuilder = Session::builder(&environment()?)
            .map_err(|e| failed(&e))?
            .with_execution_providers(self.execution_providers)
            .map_err(|e| failed(&e))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| failed(&e))?
            .with_intra_threads(self.intra_threads)
            .map_err(|e| failed(&e))?
            .with_auto_device(AutoDevicePolicy::PreferCPU)
            .map_err(|e| failed(&e))?;
        let session = builder
            .commit_from_file(self.model_file)
            .map_err(|e| failed(&e))?;
        let needs_token_type_ids = session
            .inputs()
            .iter()
            .any(|input| input.name() == "token_type_ids");
        let tokenizer = tokenizer::load(&self.tokenizer_files, self.max_length, self.sharing)?;
        Ok(Loaded {
            session,
            tokenizer,
            needs_token_type_ids,
        })
    }
}

/// One tokenized batch as `[batch, sequence]` tensors, as `fastembed::common::encode_batch` makes
/// it: padded to the longest input, truncated as the tokenizer says.
pub(crate) struct Batch {
    pub(crate) input_ids: Array2<i64>,
    pub(crate) attention_mask: Array2<i64>,
    pub(crate) token_type_ids: Array2<i64>,
}

impl Batch {
    pub(crate) fn encode<'s, E>(
        tokenizer: &Tokenizer,
        inputs: Vec<E>,
        provider: &str,
    ) -> Result<Self>
    where
        E: Into<EncodeInput<'s>> + Send,
    {
        let encodings = tokenizer
            .encode_batch(inputs, true)
            .map_err(|e| Error::Provider(format!("{provider} cannot tokenize: {e}")))?;
        let width = encodings.first().map_or(0, |encoding| encoding.len());
        let shape = (encodings.len(), width);
        let mut ids = Vec::with_capacity(shape.0 * width);
        let mut mask = Vec::with_capacity(shape.0 * width);
        let mut type_ids = Vec::with_capacity(shape.0 * width);
        for encoding in &encodings {
            ids.extend(encoding.get_ids().iter().map(|&x| i64::from(x)));
            mask.extend(encoding.get_attention_mask().iter().map(|&x| i64::from(x)));
            type_ids.extend(encoding.get_type_ids().iter().map(|&x| i64::from(x)));
        }
        let array = |data: Vec<i64>| {
            Array2::from_shape_vec(shape, data)
                .map_err(|e| Error::Provider(format!("{provider} batch has a bad shape: {e}")))
        };
        Ok(Self {
            input_ids: array(ids)?,
            attention_mask: array(mask)?,
            token_type_ids: array(type_ids)?,
        })
    }

    /// The session inputs, `token_type_ids` only when the graph takes it.
    pub(crate) fn inputs(
        &self,
        needs_token_type_ids: bool,
        provider: &str,
    ) -> Result<Vec<(&'static str, SessionInputValue<'static>)>> {
        let value = |array: &Array2<i64>| {
            Value::from_array(array.clone())
                .map(SessionInputValue::from)
                .map_err(|e| Error::Provider(format!("{provider} cannot make an input: {e}")))
        };
        let mut inputs = vec![
            ("input_ids", value(&self.input_ids)?),
            ("attention_mask", value(&self.attention_mask)?),
        ];
        if needs_token_type_ids {
            inputs.push(("token_type_ids", value(&self.token_type_ids)?));
        }
        Ok(inputs)
    }
}

/// The four tokenizer files of a repo, as fastembed reads them.
pub(crate) fn tokenizer_files(repo: &ApiRepo, provider: &str) -> Result<TokenizerFiles> {
    let read = |file: &str| read(repo, file, provider);
    Ok(TokenizerFiles {
        tokenizer_file: read("tokenizer.json")?,
        config_file: read("config.json")?,
        special_tokens_map_file: read("special_tokens_map.json")?,
        tokenizer_config_file: read("tokenizer_config.json")?,
    })
}

/// A file of the repo, downloaded first when it is not in the cache.
pub(crate) fn fetch(repo: &ApiRepo, file: &str, provider: &str) -> Result<PathBuf> {
    repo.get(file)
        .map_err(|e| provider_error_for(provider, &format!("download of {file} failed"), &e))
}

fn read(repo: &ApiRepo, file: &str, provider: &str) -> Result<Vec<u8>> {
    let path = fetch(repo, file, provider)?;
    std::fs::read(&path)
        .map_err(|e| Error::Provider(format!("{provider} cannot read {}: {e}", path.display())))
}

/// The Hugging Face settings fastembed uses (`pull_from_hf`), so every model shares one cache and
/// one set of overrides: `HF_HOME` before `cache_dir`, `HF_ENDPOINT`, and `HF_TOKEN` before the
/// token `huggingface-cli login` writes.
pub(crate) fn repo(
    cache_dir: PathBuf,
    name: &str,
    revision: &str,
    provider: &str,
) -> Result<ApiRepo> {
    let cache_dir = std::env::var("HF_HOME")
        .map(PathBuf::from)
        .unwrap_or(cache_dir);
    let endpoint =
        std::env::var("HF_ENDPOINT").unwrap_or_else(|_| "https://huggingface.co".to_owned());
    let token = std::env::var("HF_TOKEN")
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
        .or_else(default_token);
    let api = ApiBuilder::new()
        .with_cache_dir(cache_dir)
        .with_endpoint(endpoint)
        .with_token(token)
        .with_progress(false)
        .build()
        .map_err(|e| provider_error_for(provider, "cannot set up the download", &e))?;
    Ok(api.repo(Repo::with_revision(
        name.to_owned(),
        RepoType::Model,
        revision.to_owned(),
    )))
}

/// The token `huggingface-cli login` writes. `Cache::default` panics without a home directory.
fn default_token() -> Option<String> {
    let has_home = std::env::var_os("HOME").is_some() || std::env::var_os("USERPROFILE").is_some();
    has_home.then(|| hf_hub::Cache::default().token()).flatten()
}
