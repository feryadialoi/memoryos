//! The embedder and the cross-encoder, on sessions built here with a shared tokenizer model, give
//! the same token ids, the same vectors and the same scores, to the bit, as fastembed 7.6.1 gave
//! them before. Runs the real models from the cache, downloading them on first use.
//!
//! `MEMORYOS_TOKENIZER_CORPUS` may name a file with one text per line, such as every statement of
//! a real memory, to check more than the texts below.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use fastembed::{
    AutoDevicePolicy, RerankInitOptionsUserDefined, TextEmbedding, TextInitOptions, TextRerank,
    UserDefinedRerankingModel,
};
use tokenizers::{EncodeInput, Encoding};

use super::*;
use crate::bench::{CASES, FACTS};
use crate::models::RerankModel;
use crate::rerank::{intra_threads, load_cross_encoder, Model as _, MAX_TOKENS as RERANK_TOKENS};

/// Texts that reach the edges of tokenizing: scripts, emoji, special tokens written out, stray
/// whitespace, and inputs past both truncation lengths.
fn texts() -> Vec<String> {
    let mut texts: Vec<String> = FACTS.iter().map(|s| (*s).to_owned()).collect();
    texts.extend(CASES.iter().map(|case| case.query.to_owned()));
    texts.extend(
        [
            "",
            " ",
            "a",
            "<mask> is <s> not </s> a <pad> token <unk>",
            "Kafka rebalance on go-customer 🚀🔥 — consumers flapped at 02:13 UTC",
            "Keycloak OTP verification returns 5xx: 503 Service Unavailable",
            "Ini bahasa Indonesia: dia tinggal di Bandung dan bekerja di Praja.",
            "日本語のテキスト、カタカナ、ひらがな。한국어 문장도 있습니다. Ελληνικά, русский, العربية, हिन्दी",
            "tabs\tand\nnew\r\nlines   and    spaces",
            "ǅ ﬁ ① ㎏ Ａ Ｂ Ｃ full-width and ligatures",
            "https://example.com/a/b?c=d&e=f#g user@example.com 192.168.0.1",
            "fn main() { println!(\"{:?}\", vec![1, 2, 3]); }",
        ]
        .map(str::to_owned),
    );
    texts.push("long statement ".repeat(400));
    texts.push("长".repeat(1500));
    if let Ok(path) = std::env::var("MEMORYOS_TOKENIZER_CORPUS") {
        let corpus = std::fs::read_to_string(&path).expect("corpus file is readable");
        texts.extend(corpus.lines().map(str::to_owned));
    }
    texts
}

fn cache() -> PathBuf {
    model_cache_dir(None).unwrap()
}

/// Ids, attention mask and type ids of each encoding.
fn tokens(encodings: Vec<Encoding>) -> Vec<(Vec<u32>, Vec<u32>, Vec<u32>)> {
    encodings
        .into_iter()
        .map(|e| {
            (
                e.get_ids().to_vec(),
                e.get_attention_mask().to_vec(),
                e.get_type_ids().to_vec(),
            )
        })
        .collect()
}

fn assert_same_tokens<'s, E: Into<EncodeInput<'s>> + Send + Clone>(
    reference: &tokenizers::Tokenizer,
    shared: &crate::tokenizer::Tokenizer,
    inputs: &[E],
    what: &str,
) {
    // One input at a time, so padding cannot hide a difference, then as one padded batch.
    for (index, input) in inputs.iter().enumerate() {
        let expected = tokens(reference.encode_batch(vec![input.clone()], true).unwrap());
        let actual = tokens(shared.encode_batch(vec![input.clone()], true).unwrap());
        assert_eq!(
            actual, expected,
            "{what}: input {index} tokenizes differently"
        );
    }
    let expected = tokens(reference.encode_batch(inputs.to_vec(), true).unwrap());
    let actual = tokens(shared.encode_batch(inputs.to_vec(), true).unwrap());
    assert_eq!(actual, expected, "{what}: the padded batch differs");
}

/// How the embedder loaded the model before, through fastembed.
fn fastembed_embedder() -> TextEmbedding {
    let options = TextInitOptions::new(MODEL)
        .with_environment(environment().unwrap())
        .with_cache_dir(cache())
        .with_show_download_progress(false)
        .with_auto_device(AutoDevicePolicy::PreferCPU);
    TextEmbedding::try_new(options).unwrap()
}

/// How the reranker loaded a cross-encoder before, through fastembed.
fn fastembed_reranker(model: RerankModel) -> TextRerank {
    let repo = session::repo(cache(), model.repo(), model.revision(), "test").unwrap();
    let onnx = UserDefinedRerankingModel::new(
        session::fetch(&repo, model.file(), "test").unwrap(),
        session::tokenizer_files(&repo, "test").unwrap(),
    );
    let options = RerankInitOptionsUserDefined::new()
        .with_environment(environment().unwrap())
        .with_max_length(RERANK_TOKENS)
        .with_auto_device(AutoDevicePolicy::PreferCPU)
        .with_intra_threads(intra_threads());
    TextRerank::try_new_from_user_defined(onnx, options).unwrap()
}

/// The embedder and bge-reranker-base: shared model, same tokens, same vectors, same scores.
#[test]
fn shared_tokenizer_gives_what_fastembed_gave() {
    let texts = texts();
    let prefixed: Vec<String> = texts.iter().map(|t| with_query_prefix(t)).collect();

    let mut reference = fastembed_embedder();
    let mut embedder = load_model(cache()).unwrap();
    assert_same_tokens(
        &reference.tokenizer,
        &embedder.tokenizer,
        &prefixed,
        "embedder",
    );
    let expected = reference.embed(&prefixed, Some(BATCH_SIZE)).unwrap();
    let actual = Model::embed(&mut embedder, &prefixed).unwrap();
    assert_eq!(actual.len(), expected.len());
    for (index, (a, e)) in actual.iter().zip(&expected).enumerate() {
        let same = a
            .iter()
            .map(|x| x.to_bits())
            .eq(e.iter().map(|x| x.to_bits()));
        assert!(same, "embedder: vector {index} differs");
    }
    drop(reference);

    // Loaded after the embedder, as the server does, so it takes the embedder's model.
    let model = RerankModel::BgeRerankerBase;
    let mut reference = fastembed_reranker(model);
    let repo = session::repo(cache(), model.repo(), model.revision(), "test").unwrap();
    let mut reranker = load_cross_encoder(&repo, model).unwrap();
    assert!(
        reranker
            .tokenizer
            .get_model()
            .same_as(embedder.tokenizer.get_model()),
        "the reranker did not take the embedder's tokenizer model"
    );
    for (number, case) in CASES.iter().enumerate() {
        let pairs: Vec<(&str, &str)> = texts.iter().map(|t| (case.query, t.as_str())).collect();
        assert_same_tokens(
            &reference.tokenizer,
            &reranker.tokenizer,
            &pairs,
            "reranker",
        );
        // Scores for one English and one Chinese question, in chunks of ten, the size of a
        // recall's rerank. Equal tokens on the same graph give equal scores, so this checks the
        // session options.
        if number != 0 && number != 9 {
            continue;
        }
        for chunk in texts.chunks(10) {
            let documents: Vec<&str> = chunk.iter().map(String::as_str).collect();
            let ranked = reference
                .rerank(case.query, documents, false, Some(chunk.len()))
                .unwrap();
            let mut expected = vec![f32::NAN; chunk.len()];
            for result in ranked {
                expected[result.index] = result.score;
            }
            let actual = reranker.score(case.query, chunk).unwrap();
            let same = actual
                .iter()
                .map(|x| x.to_bits())
                .eq(expected.iter().map(|x| x.to_bits()));
            assert!(same, "reranker: scores for {:?} differ", case.query);
        }
    }
    eprintln!("checked {} texts", texts.len());
}
