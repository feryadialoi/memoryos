//! Laya as a reranker. Laya (`convaiinnovations/laya-multilingual`, mmBERT-base, Apache-2.0) is a
//! decision model: given a state and a typed question, it scores each of the question's options at
//! its own `<mask>` token. It was not trained to rerank, so each statement becomes the state of one
//! two-option choice question, "does this text answer the query?", and its score is how much more
//! the model prefers the yes option than the no option. The order of the scores is what recall
//! uses, so no calibration is applied: the multilingual checkpoint ships with temperature 1.
//!
//! The sequence follows `laya.common.build_sequence` (laya 0.5.12):
//! `<bos> choice question: <instruction> <eos> <mask> opt0 <mask> opt1 <eos> <state> <eos>`,
//! with the export's five inputs `input_ids`, `attention_mask`, `marker_pos`, `marker_mask` and
//! `qtype`, and its output `logits`, one per option.

use std::path::Path;

use memoryos_core::{Error, Result};
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::Tokenizer;

use crate::rerank::Model;

const PROVIDER: &str = "local reranker (laya)";
/// Laya's own limit for this checkpoint is 1024. Facts are short, and a shorter batch is faster.
const MAX_LEN: usize = 512;
/// `head_max_len` from the checkpoint's `rl_agent_config.json`: the question and its options.
const HEAD_MAX_LEN: usize = 256;
/// Laya cuts each option's text at this many tokens.
const OPTION_MAX_TOKENS: usize = 48;
/// `QTYPES["choice"]` in laya.
const QTYPE_CHOICE: i64 = 0;
/// Laya's `noul` type can follow its option labels instead of the text (laya issue #156), and its
/// model card suggests a two-option choice with neutral keys instead.
const OPTIONS: [&str; 2] = [
    "A: yes, the text answers the question",
    "B: no, the text does not answer the question",
];
/// Which option of [`OPTIONS`] means relevant.
const YES: usize = 0;

/// The special tokens of the mmBERT tokenizer, as `tokenizer_config.json` names them.
const CLS: &str = "<bos>";
const SEP: &str = "<eos>";
const MASK: &str = "<mask>";
const PAD: &str = "<pad>";

pub(crate) struct Laya {
    session: Session,
    tokenizer: Tokenizer,
    special: Special,
}

#[derive(Debug, Clone, Copy)]
struct Special {
    cls: u32,
    sep: u32,
    mask: u32,
    pad: u32,
}

impl Laya {
    pub(crate) fn load(model: &Path, tokenizer: &Path, intra_threads: usize) -> Result<Self> {
        let tokenizer = Tokenizer::from_file(tokenizer)
            .map_err(|e| Error::Provider(format!("{PROVIDER} tokenizer: {e}")))?;
        let id = |token: &str| {
            tokenizer.token_to_id(token).ok_or_else(|| {
                Error::Provider(format!("{PROVIDER} tokenizer has no {token} token"))
            })
        };
        let special = Special {
            cls: id(CLS)?,
            sep: id(SEP)?,
            mask: id(MASK)?,
            pad: id(PAD)?,
        };
        let builder_error = |e: ort::Error<ort::session::builder::SessionBuilder>| {
            Error::Provider(format!("{PROVIDER} model load failed: {e}"))
        };
        // The CPU only, as for the other models: no execution provider is registered.
        let session = Session::builder(&crate::local::environment()?)
            .map_err(|e| Error::Provider(format!("{PROVIDER} model load failed: {e}")))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(builder_error)?
            .with_intra_threads(intra_threads)
            .map_err(builder_error)?
            .commit_from_file(model)
            .map_err(|e| Error::Provider(format!("{PROVIDER} model load failed: {e}")))?;
        Ok(Self {
            session,
            tokenizer,
            special,
        })
    }

    fn encode(&self, text: &str) -> Result<Vec<u32>> {
        // Laya keeps a literal mask token out of the text, so it cannot become a marker.
        let text = text.replace(MASK, " ");
        self.tokenizer
            .encode(text, false)
            .map(|encoding| encoding.get_ids().to_vec())
            .map_err(|e| Error::Provider(format!("{PROVIDER} tokenizer: {e}")))
    }

    /// The question half, shared by every statement of one call, and its option markers.
    fn head(&self, query: &str) -> Result<(Vec<u32>, Vec<usize>)> {
        let instruction = format!("Does the text answer this question? {query}");
        let question = self.encode(&format!("choice question: {instruction}"))?;
        let mut options = Vec::with_capacity(OPTIONS.len());
        for option in OPTIONS {
            let mut ids = vec![self.special.mask];
            let mut text = self.encode(&format!(" {option}"))?;
            text.truncate(OPTION_MAX_TOKENS);
            ids.extend(text);
            options.push(ids);
        }
        Ok(assemble_head(question, &options, self.special))
    }
}

/// `build_head`: the question is cut to what the options leave of [`HEAD_MAX_LEN`], never below 8
/// tokens. The two options here are short, so laya's per-option cap never applies.
fn assemble_head(
    mut question: Vec<u32>,
    options: &[Vec<u32>],
    special: Special,
) -> (Vec<u32>, Vec<usize>) {
    let option_tokens: usize = options.iter().map(Vec::len).sum();
    question.truncate(HEAD_MAX_LEN.saturating_sub(option_tokens).max(8));
    let mut ids = Vec::with_capacity(question.len() + option_tokens + 3);
    ids.push(special.cls);
    ids.extend(question);
    ids.push(special.sep);
    let mut markers = Vec::with_capacity(options.len());
    for option in options {
        markers.push(ids.len());
        ids.extend(option);
    }
    ids.push(special.sep);
    (ids, markers)
}

/// `build_sequence`: the head, then the state cut to the room left in [`MAX_LEN`], then `<eos>`.
fn assemble_row(head: &[u32], state: &[u32], sep: u32) -> Vec<u32> {
    let room = MAX_LEN.saturating_sub(head.len() + 1);
    let mut ids = Vec::with_capacity(head.len() + state.len().min(room) + 1);
    ids.extend_from_slice(head);
    ids.extend_from_slice(&state[..state.len().min(room)]);
    ids.push(sep);
    ids
}

/// The five input tensors for `rows`, padded to the longest, every row with the same markers.
struct Batch {
    rows: usize,
    len: usize,
    input_ids: Vec<i64>,
    attention_mask: Vec<i64>,
    marker_pos: Vec<i64>,
    marker_mask: Vec<bool>,
}

fn collate(rows: &[Vec<u32>], markers: &[usize], pad: u32) -> Batch {
    let len = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut input_ids = vec![i64::from(pad); rows.len() * len];
    let mut attention_mask = vec![0; rows.len() * len];
    for (row, ids) in rows.iter().enumerate() {
        for (column, id) in ids.iter().enumerate() {
            input_ids[row * len + column] = i64::from(*id);
            attention_mask[row * len + column] = 1;
        }
    }
    let marker_pos = rows
        .iter()
        .flat_map(|_| markers.iter().map(|&m| m as i64))
        .collect();
    Batch {
        rows: rows.len(),
        len,
        input_ids,
        attention_mask,
        marker_pos,
        marker_mask: vec![true; rows.len() * markers.len()],
    }
}

/// Yes minus no, per row of `[rows, options]` logits.
fn margins(logits: &[f32], options: usize) -> Vec<f32> {
    logits
        .chunks(options)
        .map(|row| row[YES] - row[1 - YES])
        .collect()
}

impl Model for Laya {
    fn score(&mut self, query: &str, statements: &[String]) -> Result<Vec<f32>> {
        let (head, markers) = self.head(query)?;
        let mut rows = Vec::with_capacity(statements.len());
        for statement in statements {
            rows.push(assemble_row(
                &head,
                &self.encode(statement)?,
                self.special.sep,
            ));
        }
        let batch = collate(&rows, &markers, self.special.pad);
        let tensor_error = |e: ort::Error| Error::Provider(format!("{PROVIDER} input: {e}"));
        let k = markers.len();
        let inputs = ort::inputs![
            "input_ids" => Tensor::from_array(([batch.rows, batch.len], batch.input_ids)).map_err(tensor_error)?,
            "attention_mask" => Tensor::from_array(([batch.rows, batch.len], batch.attention_mask)).map_err(tensor_error)?,
            "marker_pos" => Tensor::from_array(([batch.rows, k], batch.marker_pos)).map_err(tensor_error)?,
            "marker_mask" => Tensor::from_array(([batch.rows, k], batch.marker_mask)).map_err(tensor_error)?,
            "qtype" => Tensor::from_array(([batch.rows], vec![QTYPE_CHOICE; batch.rows])).map_err(tensor_error)?,
        ];
        let outputs = self
            .session
            .run(inputs)
            .map_err(|e| Error::Provider(format!("{PROVIDER} inference failed: {e}")))?;
        let logits = outputs
            .get("logits")
            .ok_or_else(|| Error::Provider(format!("{PROVIDER} returned no logits")))?;
        let (shape, values) = logits
            .try_extract_tensor::<f32>()
            .map_err(|e| Error::Provider(format!("{PROVIDER} logits: {e}")))?;
        if shape.len() != 2 || shape[0] as usize != batch.rows || shape[1] as usize != k {
            return Err(Error::Provider(format!(
                "{PROVIDER} returned logits of shape {shape:?} for {} statements",
                batch.rows
            )));
        }
        Ok(margins(values, k))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SPECIAL: Special = Special {
        cls: 2,
        sep: 1,
        mask: 4,
        pad: 0,
    };

    #[test]
    fn the_head_follows_laya_build_head() {
        let (ids, markers) = assemble_head(vec![10, 11], &[vec![4, 20], vec![4, 21, 22]], SPECIAL);
        assert_eq!(ids, [2, 10, 11, 1, 4, 20, 4, 21, 22, 1]);
        assert_eq!(markers, [4, 6]);
        assert!(markers.iter().all(|&m| ids[m] == SPECIAL.mask));
    }

    #[test]
    fn a_long_question_is_cut_to_what_the_options_leave() {
        let question: Vec<u32> = (100..1000).collect();
        let options = [vec![4; 10], vec![4; 10]];
        let (ids, _) = assemble_head(question, &options, SPECIAL);
        assert_eq!(ids.len(), 1 + (HEAD_MAX_LEN - 20) + 1 + 20 + 1);
    }

    #[test]
    fn a_long_state_is_cut_to_the_room_left_and_ends_with_eos() {
        let head = vec![2; 100];
        let state: Vec<u32> = (0..1000).collect();
        let row = assemble_row(&head, &state, SPECIAL.sep);
        assert_eq!(row.len(), MAX_LEN);
        assert_eq!(row.last(), Some(&SPECIAL.sep));
        assert_eq!(row[100], 0, "the state keeps its start");
    }

    #[test]
    fn rows_are_padded_and_each_gets_the_markers() {
        let batch = collate(&[vec![2, 5, 1], vec![2, 1]], &[1, 2], SPECIAL.pad);
        assert_eq!((batch.rows, batch.len), (2, 3));
        assert_eq!(batch.input_ids, [2, 5, 1, 2, 1, 0]);
        assert_eq!(batch.attention_mask, [1, 1, 1, 1, 1, 0]);
        assert_eq!(batch.marker_pos, [1, 2, 1, 2]);
        assert_eq!(batch.marker_mask, [true; 4]);
    }

    #[test]
    fn the_score_is_yes_minus_no() {
        assert_eq!(margins(&[3.0, 1.0, -1.0, 2.0], 2), [2.0, -3.0]);
    }
}
