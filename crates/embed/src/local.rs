//! On-device embeddings with `multilingual-e5-small` through `fastembed` and ONNX Runtime.

use std::error::Error as StdError;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use fastembed::output::{OutputKey, SingleBatchOutput};
#[cfg(test)]
use fastembed::EmbeddingModel;
use fastembed::Pooling;
use memoryos_core::{Embedder, Error, Result, EMBEDDING_DIMS};
use ort::environment::Environment;
use ort::session::Session;
use tokio::sync::Mutex;

use crate::session::{self, Batch, Load};
use crate::tokenizer::{Sharing, Tokenizer};

const PROVIDER: &str = "local embedder";
/// The fastembed model this embedder reproduces. Its tests check the settings below against it.
#[cfg(test)]
const MODEL: EmbeddingModel = EmbeddingModel::MultilingualE5Small;
/// Where fastembed 7.6.1 downloads `multilingual-e5-small` from: its `model_code`, `model_file` and the `main`
/// revision of `pull_from_hf`. The same repo keeps the files already in the cache.
const REPO: &str = "intfloat/multilingual-e5-small";
const REVISION: &str = "main";
const MODEL_FILE: &str = "onnx/model.onnx";
/// fastembed's default for a text embedding model.
const MAX_TOKENS: usize = 512;
/// fastembed's `OUTPUT_TYPE_PRECEDENCE`: the output the pooling reads.
const OUTPUTS: &[OutputKey] = &[
    OutputKey::OnlyOne,
    OutputKey::ByName("text_embeds"),
    OutputKey::ByName("last_hidden_state"),
    OutputKey::ByName("sentence_embedding"),
];
const CACHE_DIR_ENV: &str = "MEMORYOS_MODEL_CACHE";
const QUERY_PREFIX: &str = "query: ";
/// Inputs are padded to the longest in a batch and truncated at 512 tokens, so the output tensor
/// of one batch can reach 16 * 512 * 384 floats, about 12.6 MB.
const BATCH_SIZE: usize = 16;
/// A unit vector summed in `f32` lands well inside this. Zero and NaN norms land outside.
const UNIT_NORM_TOLERANCE: f32 = 1e-3;

/// Embeds on this machine, with no API key. The model downloads on the first non-empty `embed`
/// call, and that call waits for it. Calls run one at a time on the blocking pool.
///
/// fastembed gives `HF_HOME` priority over the cache directory, and reads `HF_ENDPOINT` and
/// `HF_TOKEN` for the download.
pub struct LocalEmbedder {
    engine: Engine<E5>,
}

impl LocalEmbedder {
    /// Uses `cache_dir`, else `MEMORYOS_MODEL_CACHE`, else `memoryos/models` in the user cache
    /// directory. Creates the directory but loads nothing.
    pub fn new(cache_dir: Option<PathBuf>) -> Result<Self> {
        let cache_dir = model_cache_dir(cache_dir)?;
        Ok(Self {
            engine: Engine::new(move || load_model(cache_dir.clone())),
        })
    }
}

/// `explicit`, else `MEMORYOS_MODEL_CACHE`, else `memoryos/models` in the user cache directory,
/// created if missing. The embedder and the reranker share it.
pub(crate) fn model_cache_dir(explicit: Option<PathBuf>) -> Result<PathBuf> {
    let cache_dir = resolve_cache_dir(explicit, std::env::var_os(CACHE_DIR_ENV), dirs::cache_dir())
        .ok_or_else(|| {
            Error::InvalidInput(format!(
                "no model cache directory: set {CACHE_DIR_ENV} or pass one"
            ))
        })?;
    std::fs::create_dir_all(&cache_dir).map_err(|e| {
        Error::Internal(format!(
            "cannot create model cache directory {}: {e}",
            cache_dir.display()
        ))
    })?;
    Ok(cache_dir)
}

#[async_trait]
impl Embedder for LocalEmbedder {
    async fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        self.engine.embed(inputs).await
    }
}

/// The one ONNX Runtime environment of this process. ort allows only one, and fastembed makes its own
/// unless given one, so every model here gets this one: the embedder, the cross-encoders and Laya.
pub(crate) fn environment() -> Result<Environment> {
    static ENVIRONMENT: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();
    ENVIRONMENT
        .get_or_init(|| ort::init().build().map_err(|e| e.to_string()))
        .clone()
        .map_err(|e| Error::Provider(format!("cannot start ONNX Runtime: {e}")))
}

/// The embedding model as `fastembed::TextEmbedding::try_new` loads it, on a session built here so
/// its tokenizer model can be shared with the reranker's.
struct E5 {
    session: Session,
    tokenizer: Tokenizer,
    needs_token_type_ids: bool,
}

fn load_model(cache_dir: PathBuf) -> Result<E5> {
    let repo = session::repo(cache_dir, REPO, REVISION, PROVIDER)?;
    let model_file = session::fetch(&repo, MODEL_FILE, PROVIDER)?;
    let loaded = Load {
        provider: PROVIDER,
        model_file: &model_file,
        tokenizer_files: session::tokenizer_files(&repo, PROVIDER)?,
        max_length: MAX_TOKENS,
        // Vectors are stored, so the embedder never takes a vocabulary that differs in any bit.
        sharing: Sharing::Exact,
        // fastembed's default: every core.
        intra_threads: std::thread::available_parallelism().map_or(1, |cores| cores.get()),
        execution_providers: &[],
    }
    .run()?;
    Ok(E5 {
        session: loaded.session,
        tokenizer: loaded.tokenizer,
        needs_token_type_ids: loaded.needs_token_type_ids,
    })
}

impl E5 {
    /// `TextEmbedding::embed` for one batch: the pooling of fastembed's `SingleBatchOutput`, then
    /// fastembed's `normalize`.
    fn embed_batch(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let batch = Batch::encode(&self.tokenizer, texts.to_vec(), PROVIDER)?;
        let inputs = batch.inputs(self.needs_token_type_ids, PROVIDER)?;
        let outputs = self
            .session
            .run(inputs)
            .map_err(|e| provider_error("inference failed", &e))?
            .into_iter()
            .map(|(name, value)| (name.to_string(), value))
            .collect();
        let output = SingleBatchOutput {
            outputs,
            attention_mask_array: batch.attention_mask,
        };
        let pooled = output
            .select_and_pool_output(&OUTPUTS, Some(Pooling::Mean))
            .map_err(|e| provider_error("inference failed", &e))?;
        pooled
            .rows()
            .into_iter()
            .map(|row| {
                row.as_slice().map(normalize).ok_or_else(|| {
                    Error::Provider(format!("{PROVIDER} returned a row that is not contiguous"))
                })
            })
            .collect()
    }
}

/// `fastembed::common::normalize`, which fastembed does not export.
fn normalize(v: &[f32]) -> Vec<f32> {
    let norm = (v.iter().map(|val| val * val).sum::<f32>()).sqrt();
    let epsilon = 1e-12;
    v.iter().map(|&val| val / (norm + epsilon)).collect()
}

fn provider_error(context: &str, error: &(dyn StdError + 'static)) -> Error {
    provider_error_for(PROVIDER, context, error)
}

/// fastembed's error text leaves out the cause, such as the network error behind a failed download.
pub(crate) fn provider_error_for(
    provider: &str,
    context: &str,
    error: &(dyn StdError + 'static),
) -> Error {
    let mut message = format!("{provider} {context}: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.ends_with(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        source = cause.source();
    }
    Error::Provider(message)
}

fn resolve_cache_dir(
    explicit: Option<PathBuf>,
    from_env: Option<OsString>,
    user_cache: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit
        .or_else(|| {
            from_env
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| user_cache.map(|dir| dir.join("memoryos").join("models")))
}

/// The form the model documents for symmetric similarity. Text that already has the prefix keeps
/// one copy, because a doubled prefix changes the vector.
fn with_query_prefix(text: &str) -> String {
    let body = text.strip_prefix(QUERY_PREFIX).unwrap_or(text);
    format!("{QUERY_PREFIX}{body}")
}

/// A wrong vector would be stored and silently break search, so nothing is taken on trust.
fn validate(expected: usize, vectors: Vec<Vec<f32>>) -> Result<Vec<Vec<f32>>> {
    if vectors.len() != expected {
        return Err(Error::Provider(format!(
            "{PROVIDER} returned {} vectors for {expected} inputs",
            vectors.len()
        )));
    }
    for vector in &vectors {
        if vector.len() != EMBEDDING_DIMS {
            return Err(Error::Provider(format!(
                "{PROVIDER} returned an embedding of width {}, expected {EMBEDDING_DIMS}",
                vector.len()
            )));
        }
        let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        let is_unit = (norm - 1.0).abs() <= UNIT_NORM_TOLERANCE;
        if !is_unit {
            return Err(Error::Provider(format!(
                "{PROVIDER} returned an embedding with norm {norm}, expected a unit vector"
            )));
        }
    }
    Ok(vectors)
}

trait Model: Send + 'static {
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}

impl Model for E5 {
    fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(BATCH_SIZE) {
            vectors.extend(self.embed_batch(batch)?);
        }
        Ok(vectors)
    }
}

type Loader<M> = Arc<dyn Fn() -> Result<M> + Send + Sync>;

/// Loads the model lazily and runs one call at a time. Callers queue on the async lock, so waiting
/// holds neither a runtime thread nor a blocking pool thread.
struct Engine<M> {
    slot: Arc<Mutex<Option<M>>>,
    load: Loader<M>,
}

impl<M: Model> Engine<M> {
    fn new(load: impl Fn() -> Result<M> + Send + Sync + 'static) -> Self {
        Self {
            slot: Arc::new(Mutex::new(None)),
            load: Arc::new(load),
        }
    }

    async fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }
        let texts: Vec<String> = inputs.iter().map(|t| with_query_prefix(t)).collect();
        let mut slot = self.slot.clone().lock_owned().await;
        let load = self.load.clone();
        let vectors = tokio::task::spawn_blocking(move || {
            // Out of the slot while running: a panic drops the model, and the next call reloads
            // instead of reusing one left in an unknown state. A failed load stays retryable.
            let mut model = match slot.take() {
                Some(model) => model,
                None => load()?,
            };
            let vectors = model.embed(&texts);
            *slot = Some(model);
            vectors
        })
        .await
        .map_err(|e| Error::Provider(format!("{PROVIDER} task failed: {e}")))??;
        validate(inputs.len(), vectors)
    }
}

/// Checks against fastembed itself, with the real models, so it needs `integration-local`.
#[cfg(all(test, feature = "integration-local"))]
#[path = "fastembed_equivalence.rs"]
mod fastembed_equivalence;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    fn unit_vector(position: usize) -> Vec<f32> {
        let mut vector = vec![0.0; EMBEDDING_DIMS];
        vector[position] = 1.0;
        vector
    }

    /// Answers with a function of the text, so tests can see what reached the model and in what
    /// order.
    struct FakeModel {
        answer: fn(&[String]) -> Vec<Vec<f32>>,
        running: Arc<AtomicBool>,
        overlapped: Arc<AtomicBool>,
    }

    impl Model for FakeModel {
        fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            if self.running.swap(true, Ordering::SeqCst) {
                self.overlapped.store(true, Ordering::SeqCst);
            }
            std::thread::sleep(Duration::from_millis(5));
            let vectors = (self.answer)(texts);
            self.running.store(false, Ordering::SeqCst);
            Ok(vectors)
        }
    }

    struct Fixture {
        engine: Engine<FakeModel>,
        loads: Arc<AtomicUsize>,
        overlapped: Arc<AtomicBool>,
    }

    fn fixture(answer: fn(&[String]) -> Vec<Vec<f32>>) -> Fixture {
        let loads = Arc::new(AtomicUsize::new(0));
        let overlapped = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let engine = {
            let loads = loads.clone();
            let overlapped = overlapped.clone();
            Engine::new(move || {
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(FakeModel {
                    answer,
                    running: running.clone(),
                    overlapped: overlapped.clone(),
                })
            })
        };
        Fixture {
            engine,
            loads,
            overlapped,
        }
    }

    fn unit_vectors(texts: &[String]) -> Vec<Vec<f32>> {
        texts.iter().map(|_| unit_vector(0)).collect()
    }

    fn strings(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|text| text.to_string()).collect()
    }

    #[test]
    fn prefix_is_added_to_plain_text() {
        assert_eq!(with_query_prefix("I moved"), "query: I moved");
    }

    #[test]
    fn prefix_is_added_to_empty_text() {
        assert_eq!(with_query_prefix(""), "query: ");
    }

    #[test]
    fn prefix_is_not_doubled() {
        assert_eq!(with_query_prefix("query: I moved"), "query: I moved");
    }

    #[test]
    fn prefix_is_only_recognized_at_the_start() {
        assert_eq!(with_query_prefix("my query: why"), "query: my query: why");
        assert_eq!(with_query_prefix("query:no space"), "query: query:no space");
    }

    #[test]
    fn cache_dir_prefers_explicit_then_env_then_user_cache() {
        let explicit = Some(PathBuf::from("/explicit"));
        let env = Some(OsString::from("/env"));
        let user = Some(PathBuf::from("/home/cache"));
        assert_eq!(
            resolve_cache_dir(explicit, env.clone(), user.clone()),
            Some(PathBuf::from("/explicit"))
        );
        assert_eq!(
            resolve_cache_dir(None, env, user.clone()),
            Some(PathBuf::from("/env"))
        );
        assert_eq!(
            resolve_cache_dir(None, Some(OsString::new()), user),
            Some(PathBuf::from("/home/cache/memoryos/models"))
        );
        assert_eq!(resolve_cache_dir(None, None, None), None);
    }

    #[test]
    fn model_width_matches_the_schema() {
        let info = fastembed::TextEmbedding::get_model_info(&MODEL).unwrap();
        assert_eq!(info.dim, EMBEDDING_DIMS);
    }

    #[test]
    fn model_files_and_settings_are_the_ones_fastembed_uses() {
        let info = fastembed::TextEmbedding::get_model_info(&MODEL).unwrap();
        assert_eq!(info.model_code, REPO);
        assert_eq!(info.model_file, MODEL_FILE);
        assert!(info.additional_files.is_empty());
        assert!(info.output_key.is_none());
        assert_eq!(
            fastembed::TextEmbedding::get_default_pooling_method(&MODEL),
            Some(Pooling::Mean)
        );
        assert!(matches!(
            fastembed::TextEmbedding::get_quantization_mode(&MODEL),
            fastembed::QuantizationMode::None
        ));
    }

    #[test]
    fn validate_accepts_unit_vectors() {
        assert!(validate(1, vec![unit_vector(3)]).is_ok());
    }

    #[test]
    fn validate_rejects_wrong_count() {
        let error = validate(2, vec![unit_vector(0)]).unwrap_err();
        assert!(matches!(error, Error::Provider(_)), "{error}");
    }

    #[test]
    fn validate_rejects_wrong_width() {
        let error = validate(1, vec![vec![1.0; 1536]]).unwrap_err();
        assert!(matches!(error, Error::Provider(m) if m.contains("width 1536")));
    }

    #[test]
    fn validate_rejects_zero_nan_and_unnormalized_vectors() {
        let mut not_a_number = unit_vector(0);
        not_a_number[1] = f32::NAN;
        let mut too_long = unit_vector(0);
        too_long[0] = 2.0;
        for vector in [vec![0.0; EMBEDDING_DIMS], not_a_number, too_long] {
            let error = validate(1, vec![vector]).unwrap_err();
            assert!(matches!(error, Error::Provider(m) if m.contains("norm")));
        }
    }

    #[tokio::test]
    async fn empty_input_loads_nothing() {
        let fixture = fixture(unit_vectors);
        assert!(fixture.engine.embed(&[]).await.unwrap().is_empty());
        assert_eq!(fixture.loads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn every_input_reaches_the_model_prefixed_once_and_in_order() {
        fn by_prefixed_text(texts: &[String]) -> Vec<Vec<f32>> {
            texts
                .iter()
                .map(|text| match text.as_str() {
                    "query: a" => unit_vector(0),
                    "query: b" => unit_vector(1),
                    other => panic!("unexpected text {other}"),
                })
                .collect()
        }
        let fixture = fixture(by_prefixed_text);
        let vectors = fixture
            .engine
            .embed(&strings(&["a", "query: b", "a"]))
            .await
            .unwrap();
        assert_eq!(vectors, [unit_vector(0), unit_vector(1), unit_vector(0)]);
    }

    #[tokio::test]
    async fn wrong_width_from_the_model_is_an_error() {
        let fixture = fixture(|texts| texts.iter().map(|_| vec![1.0; 10]).collect());
        let error = fixture.engine.embed(&strings(&["a"])).await.unwrap_err();
        assert!(matches!(error, Error::Provider(m) if m.contains("width 10")));
    }

    #[tokio::test]
    async fn panic_is_a_provider_error_and_the_next_call_reloads() {
        fn panics_on_boom(texts: &[String]) -> Vec<Vec<f32>> {
            assert!(texts[0] != "query: boom", "model blew up");
            unit_vectors(texts)
        }
        let fixture = fixture(panics_on_boom);
        fixture.engine.embed(&strings(&["a"])).await.unwrap();
        let error = fixture.engine.embed(&strings(&["boom"])).await.unwrap_err();
        assert!(matches!(error, Error::Provider(m) if m.contains("task failed")));
        assert_eq!(fixture.loads.load(Ordering::SeqCst), 1);

        fixture.engine.embed(&strings(&["a"])).await.unwrap();
        assert_eq!(fixture.loads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn failed_load_is_returned_and_retried() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let engine = {
            let attempts = attempts.clone();
            Engine::<FakeModel>::new(move || {
                attempts.fetch_add(1, Ordering::SeqCst);
                Err(Error::Provider("download failed".into()))
            })
        };
        for attempt in 1..=2 {
            let error = engine.embed(&strings(&["a"])).await.unwrap_err();
            assert!(matches!(error, Error::Provider(m) if m == "download failed"));
            assert_eq!(attempts.load(Ordering::SeqCst), attempt);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_calls_load_once_and_never_overlap() {
        let fixture = Arc::new(fixture(unit_vectors));
        let calls: Vec<_> = (0..16)
            .map(|_| {
                let fixture = fixture.clone();
                tokio::spawn(async move { fixture.engine.embed(&strings(&["a"])).await })
            })
            .collect();
        for call in calls {
            assert!(call.await.unwrap().is_ok());
        }
        assert_eq!(fixture.loads.load(Ordering::SeqCst), 1);
        assert!(!fixture.overlapped.load(Ordering::SeqCst));
    }

    /// Finishes only when the runtime thread is the one that releases it.
    struct WaitsForRuntime(mpsc::Receiver<()>);

    impl Model for WaitsForRuntime {
        fn embed(&mut self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            self.0
                .recv_timeout(Duration::from_secs(5))
                .map_err(|e| Error::Provider(e.to_string()))?;
            Ok(unit_vectors(texts))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn inference_leaves_the_runtime_thread() {
        let (release, wait) = mpsc::channel();
        let wait = std::sync::Mutex::new(Some(wait));
        let engine = Arc::new(Engine::new(move || {
            let wait = wait.lock().unwrap().take().unwrap();
            Ok(WaitsForRuntime(wait))
        }));
        let call = {
            let engine = engine.clone();
            tokio::spawn(async move { engine.embed(&strings(&["a"])).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        release.send(()).unwrap();
        assert!(call.await.unwrap().is_ok());
    }

    #[test]
    fn new_creates_the_cache_directory_without_loading() {
        let dir = std::env::temp_dir().join(format!("memoryos-local-{}", std::process::id()));
        let cache = dir.join("nested");
        LocalEmbedder::new(Some(cache.clone())).unwrap();
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
