//! Tokenizers whose Unigram model is shared between models that use the same vocabulary.
//!
//! `multilingual-e5-small` and the XLM-RoBERTa based cross-encoders (`bge-reranker-base`) ship the
//! same 250,002 piece SentencePiece vocabulary. Loaded twice, its Unigram model costs about 242 MB
//! of heap each time, most of it the trie of small hash maps. Here each model still builds its own
//! tokenizer from its own files, with its own added tokens, padding and truncation, and only the
//! Unigram model is shared, through an `Arc`.
//!
//! [`load`] reproduces `fastembed::common::load_tokenizer` (fastembed 7.6.1) step by step, so a
//! model tokenizes exactly as it did through fastembed. `src/fastembed_equivalence.rs` checks that
//! against fastembed itself.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use fastembed::TokenizerFiles;
use memoryos_core::{Error, Result};
use serde::Deserialize;
use serde_json::{Map, Value};
use tokenizers::models::{ModelWrapper, TrainerWrapper};
use tokenizers::{
    AddedToken, DecoderWrapper, Model, NormalizerWrapper, PaddingParams, PaddingStrategy,
    PostProcessorWrapper, PreTokenizerWrapper, Token, TokenizerBuilder, TokenizerImpl,
    TruncationParams,
};

/// A tokenizer whose model may be shared with another tokenizer.
pub(crate) type Tokenizer = TokenizerImpl<
    SharedModel,
    NormalizerWrapper,
    PreTokenizerWrapper,
    PostProcessorWrapper,
    DecoderWrapper,
>;

/// When a model may use a Unigram model another model has already loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sharing {
    /// Same pieces, same scores to the last bit. The embedder asks for this, because its vectors
    /// are stored: a different score could in principle change how a text is cut into pieces.
    Exact,
    /// Same pieces, scores equal once rounded to `f32`. SentencePiece keeps scores as `f32`, and
    /// the e5 and bge-reranker-base files print the same `f32` scores with different digits
    /// (65,856 of 250,002 differ in the last place of the `f64`). A cross-encoder asks for this:
    /// its scores are not stored, and the tests show identical token ids on real text.
    SameFloat32,
}

/// A tokenizer model behind an `Arc`, so tokenizers can hold the same one.
pub(crate) struct SharedModel(Arc<ModelWrapper>);

impl SharedModel {
    #[cfg(test)]
    pub(crate) fn same_as(&self, other: &SharedModel) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Model for SharedModel {
    type Trainer = TrainerWrapper;

    fn tokenize(&self, sequence: &str) -> tokenizers::Result<Vec<Token>> {
        self.0.tokenize(sequence)
    }

    fn token_to_id(&self, token: &str) -> Option<u32> {
        self.0.token_to_id(token)
    }

    fn id_to_token(&self, id: u32) -> Option<String> {
        self.0.id_to_token(id)
    }

    fn get_vocab(&self) -> HashMap<String, u32> {
        self.0.get_vocab()
    }

    fn get_vocab_size(&self) -> usize {
        self.0.get_vocab_size()
    }

    fn save(&self, folder: &Path, prefix: Option<&str>) -> tokenizers::Result<Vec<PathBuf>> {
        self.0.save(folder, prefix)
    }

    fn get_trainer(&self) -> TrainerWrapper {
        self.0.get_trainer()
    }
}

/// A Unigram model in use, found again by its settings and its vocabulary.
struct Loaded {
    /// The model section of `tokenizer.json` without `vocab`.
    settings: Value,
    model: Weak<ModelWrapper>,
}

/// Unigram models that tokenizers hold now. An entry lives as long as one tokenizer holds it.
static LOADED: Mutex<Vec<Loaded>> = Mutex::new(Vec::new());

/// `added_tokens` in `tokenizer.json`, as `tokenizers` reads it.
#[derive(Deserialize)]
struct AddedTokenWithId {
    #[allow(dead_code)]
    id: u32,
    #[serde(flatten)]
    token: AddedToken,
}

/// Builds the tokenizer `fastembed::common::load_tokenizer(files, max_length)` builds, with its
/// Unigram model shared when another tokenizer holds the same one under `sharing`.
pub(crate) fn load(
    files: &TokenizerFiles,
    max_length: usize,
    sharing: Sharing,
) -> Result<Tokenizer> {
    let mut root: Value = parse(&files.tokenizer_file, "tokenizer.json")?;
    let config: Value = parse(&files.config_file, "config.json")?;
    let special_tokens_map: Value =
        parse(&files.special_tokens_map_file, "special_tokens_map.json")?;
    let tokenizer_config: Value = parse(&files.tokenizer_config_file, "tokenizer_config.json")?;

    // What `Tokenizer::from_bytes` does.
    if root["version"] != "1.0" {
        return Err(invalid(format!(
            "tokenizer.json has unknown version {}",
            root["version"]
        )));
    }
    let model = shared_model(root["model"].take(), sharing)?;
    let mut tokenizer = TokenizerBuilder::new()
        .with_model(model)
        .with_truncation(section(&mut root, "truncation")?)
        .with_padding(section(&mut root, "padding")?)
        .with_normalizer(section(&mut root, "normalizer")?)
        .with_pre_tokenizer(section(&mut root, "pre_tokenizer")?)
        .with_post_processor(section(&mut root, "post_processor")?)
        .with_decoder(section(&mut root, "decoder")?)
        .build()
        .map_err(|e| invalid(format!("cannot build the tokenizer: {e}")))?;
    let added: Option<Vec<AddedTokenWithId>> = section(&mut root, "added_tokens")?;
    tokenizer
        .add_tokens(added.into_iter().flatten().map(|added| added.token))
        .map_err(|e| invalid(format!("cannot add the tokens of tokenizer.json: {e}")))?;

    // What `fastembed::common::load_tokenizer` does after that.
    let model_max_length = tokenizer_config["model_max_length"]
        .as_f64()
        .ok_or_else(|| invalid("tokenizer_config.json has no numeric model_max_length".into()))?
        as f32;
    let max_length = max_length.min(model_max_length as usize);
    let pad_token_value = &tokenizer_config["pad_token"];
    let pad_token: String = pad_token_value
        .as_str()
        .or_else(|| pad_token_value["content"].as_str())
        .ok_or_else(|| invalid("tokenizer_config.json has no string pad_token".into()))?
        .into();
    let pad_id = config["pad_token_id"]
        .as_u64()
        .map(|id| id as u32)
        .or_else(|| tokenizer.token_to_id(&pad_token))
        .unwrap_or(0);
    tokenizer
        .with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            pad_token,
            pad_id,
            ..Default::default()
        }))
        .with_truncation(Some(TruncationParams {
            max_length,
            ..Default::default()
        }))
        .map_err(|e| invalid(e.to_string()))?;
    if let Value::Object(entries) = special_tokens_map {
        for value in entries.values() {
            if let Some(token) = special_token(value) {
                tokenizer
                    .add_special_tokens([token])
                    .map_err(|e| invalid(e.to_string()))?;
            }
        }
    }
    Ok(tokenizer)
}

/// A special token of `special_tokens_map.json` as fastembed reads it: a string, or an object
/// with every flag set. Anything else is skipped, as fastembed skips it.
fn special_token(value: &Value) -> Option<AddedToken> {
    if let Some(content) = value.as_str() {
        return Some(AddedToken {
            content: content.into(),
            special: true,
            ..Default::default()
        });
    }
    if !value.is_object() {
        return None;
    }
    Some(AddedToken {
        content: value["content"].as_str()?.into(),
        special: true,
        single_word: value["single_word"].as_bool()?,
        lstrip: value["lstrip"].as_bool()?,
        rstrip: value["rstrip"].as_bool()?,
        normalized: value["normalized"].as_bool()?,
    })
}

/// The Unigram model a tokenizer already holds when it matches under `sharing`, else this one,
/// loaded and offered to the next tokenizer. Models other than Unigram are not shared.
fn shared_model(mut section: Value, sharing: Sharing) -> Result<SharedModel> {
    let load = |section: Value| {
        serde_json::from_value::<ModelWrapper>(section)
            .map_err(|e| invalid(format!("tokenizer.json has an unreadable model: {e}")))
    };
    let Some(fields) = section.as_object_mut().filter(|f| f["type"] == "Unigram") else {
        return Ok(SharedModel(Arc::new(load(section)?)));
    };
    let vocab = fields.remove("vocab").unwrap_or(Value::Null);
    let settings = Value::Object(std::mem::take(fields));

    // Held while loading, so two tokenizers of one vocabulary never load it twice.
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    loaded.retain(|entry| entry.model.strong_count() > 0);
    for entry in loaded.iter().filter(|entry| entry.settings == settings) {
        if let Some(model) = entry.model.upgrade() {
            if same_vocabulary(&model, &vocab, sharing) {
                return Ok(SharedModel(model));
            }
        }
    }
    let mut section = settings.clone();
    if let Some(fields) = section.as_object_mut() {
        fields.insert("vocab".into(), vocab);
    }
    let model = Arc::new(load(section)?);
    loaded.push(Loaded {
        settings,
        model: Arc::downgrade(&model),
    });
    Ok(SharedModel(model))
}

/// Whether `model` has the pieces of `vocab`, in the same order, with the same scores under
/// `sharing`. Every one of them is compared: a name or a size proves nothing.
fn same_vocabulary(model: &ModelWrapper, vocab: &Value, sharing: Sharing) -> bool {
    let (ModelWrapper::Unigram(model), Some(vocab)) = (model, vocab.as_array()) else {
        return false;
    };
    if model.iter().count() != vocab.len() {
        return false;
    }
    model.iter().zip(vocab).all(|((piece, score), entry)| {
        let (Some(other_piece), Some(other_score)) = (entry[0].as_str(), entry[1].as_f64()) else {
            return false;
        };
        let same_score = match sharing {
            Sharing::Exact => score.to_bits() == other_score.to_bits(),
            Sharing::SameFloat32 => (*score as f32).to_bits() == (other_score as f32).to_bits(),
        };
        piece == other_piece && same_score
    })
}

/// A section of `tokenizer.json`, taken out of `root`. A missing section reads as `null`.
fn section<T: for<'de> Deserialize<'de>>(root: &mut Value, key: &str) -> Result<T> {
    let value = root
        .as_object_mut()
        .and_then(|fields: &mut Map<String, Value>| fields.remove(key))
        .unwrap_or(Value::Null);
    serde_json::from_value(value)
        .map_err(|e| invalid(format!("tokenizer.json has an unreadable {key}: {e}")))
}

fn parse(bytes: &[u8], file: &str) -> Result<Value> {
    serde_json::from_slice(bytes).map_err(|e| invalid(format!("cannot read {file}: {e}")))
}

fn invalid(message: String) -> Error {
    Error::Provider(format!("tokenizer: {message}"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// A small Unigram tokenizer with the pieces `▁{name}`, `▁b` and `▁{name}b`, and `scores` as
    /// their scores.
    fn unigram(name: &str, scores: [&str; 3]) -> TokenizerFiles {
        let tokenizer = format!(
            r#"{{"version": "1.0", "truncation": null, "padding": null,
                "added_tokens": [{{"id": 0, "content": "<unk>", "single_word": false,
                    "lstrip": false, "rstrip": false, "normalized": false, "special": true}}],
                "normalizer": null,
                "pre_tokenizer": {{"type": "Metaspace", "replacement": "▁",
                    "prepend_scheme": "always", "split": true}},
                "post_processor": null, "decoder": null,
                "model": {{"type": "Unigram", "unk_id": 0, "vocab": [["<unk>", 0.0],
                    ["▁{name}", {}], ["▁b", {}], ["▁{name}b", {}]]}}}}"#,
            scores[0], scores[1], scores[2]
        );
        TokenizerFiles {
            tokenizer_file: tokenizer.into_bytes(),
            config_file: br#"{"pad_token_id": 0}"#.to_vec(),
            special_tokens_map_file: br#"{"unk_token": "<unk>"}"#.to_vec(),
            tokenizer_config_file: br#"{"model_max_length": 512, "pad_token": "<unk>"}"#.to_vec(),
        }
    }

    #[test]
    fn same_scores_share_one_model() {
        let first = load(&unigram("q", ["-1.0", "-2.0", "-3.5"]), 512, Sharing::Exact).unwrap();
        let second = load(&unigram("q", ["-1.0", "-2.0", "-3.5"]), 256, Sharing::Exact).unwrap();
        assert!(first.get_model().same_as(second.get_model()));
        assert_eq!(second.get_truncation().unwrap().max_length, 256);
        assert_eq!(first.get_truncation().unwrap().max_length, 512);
    }

    #[test]
    fn scores_equal_as_f32_share_only_when_asked() {
        // 0.1 and 0.1 + 1 ulp of f64 are the same f32.
        let close = f64::from_bits((-0.1f64).to_bits() + 1).to_string();
        let first = load(&unigram("r", ["-0.1", "-2.0", "-3.5"]), 512, Sharing::Exact).unwrap();
        let exact = load(&unigram("r", [&close, "-2.0", "-3.5"]), 512, Sharing::Exact).unwrap();
        let float32 = load(
            &unigram("r", [&close, "-2.0", "-3.5"]),
            512,
            Sharing::SameFloat32,
        )
        .unwrap();
        assert!(!first.get_model().same_as(exact.get_model()));
        assert!(first.get_model().same_as(float32.get_model()));
    }

    #[test]
    fn different_pieces_or_scores_load_their_own_model() {
        let first = load(
            &unigram("s", ["-1.0", "-2.0", "-3.5"]),
            512,
            Sharing::SameFloat32,
        );
        let other_piece = load(
            &unigram("t", ["-1.0", "-2.0", "-3.5"]),
            512,
            Sharing::SameFloat32,
        );
        let other_score = load(
            &unigram("s", ["-1.0", "-2.5", "-3.5"]),
            512,
            Sharing::SameFloat32,
        );
        let first = first.unwrap();
        assert!(!first.get_model().same_as(other_piece.unwrap().get_model()));
        assert!(!first.get_model().same_as(other_score.unwrap().get_model()));
    }

    #[test]
    fn padding_truncation_and_special_tokens_follow_fastembed() {
        let tokenizer = load(
            &unigram("v", ["-1.0", "-2.0", "-3.5"]),
            1024,
            Sharing::Exact,
        )
        .unwrap();
        // model_max_length 512 caps the 1024 asked for.
        assert_eq!(tokenizer.get_truncation().unwrap().max_length, 512);
        let padding = tokenizer.get_padding().unwrap();
        assert_eq!(padding.pad_token, "<unk>");
        assert_eq!(padding.pad_id, 0);
        assert!(matches!(padding.strategy, PaddingStrategy::BatchLongest));
        let encodings = tokenizer
            .encode_batch(vec!["v b", "vb vb vb"], true)
            .unwrap();
        assert_eq!(encodings[0].get_ids(), [1, 2, 0]);
        assert_eq!(encodings[1].get_ids(), [3, 3, 3]);
        assert_eq!(encodings[0].get_attention_mask(), [1, 1, 0]);
    }
}
