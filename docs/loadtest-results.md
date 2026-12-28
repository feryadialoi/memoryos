# Load test results

Date: 2026-11-06. Stopped early by the user's decision, because 1M facts is a stress case for one
agent's memory. **The 200 ms gate was not met in what was measured, and it was not fully measured.**

Setup: 1M facts in one scope (`user:big`), pgvector:pg17 in Docker on an M1 Pro, in a 3.8 GiB Docker
VM with `shared_buffers=1GB`. The vector index is 1953 MB and the table is 1802 MB. Other builds ran on
the machine at the same time, so these numbers may read high. Embedding time is excluded.

| Query | Clients | p95 before | p95 after text cap |
|---|---|---:|---:|
| Text only, common word | 1 | 1770 ms | 6.6 ms |
| Recall, common word | 1 | 1868 ms | 385 ms |
| Recall, common word | 8 | 2106 ms | 466 ms |
| Recall, common word | 32 | 7449 ms | 1231 ms |
| Recall, rare word | 1 | 227 ms | not re-measured |
| Recall with `as_of`, common word | 1 | not read | 440 ms |
| Recall with `as_of`, common word | 32 | not read | 8566 ms |

Vector search only, one client, by `hnsw.ef_search`, with a further manual check on 12 queries:

| ef_search | Median | Median disk reads | Top-50 overlap with ef 1000 |
|---:|---:|---:|---:|
| 50 | 348 ms | 1720 | 0.80 |
| 100 | 232 ms | 1825 | 0.80 |
| 200 (current) | 346 ms | 1522 | 0.87 |
| 1000 | 2337 ms | 9724 | 1.00 |

The disk reads suggest the index does not fit in cache on this VM. This is a hypothesis: more memory was
not tried. Lowering `ef_search` lost quality with no clear speed gain, so it stays at 200.

Not measured then: 1000 small scopes, the hub entity, results on a quiet machine, and results with more memory.

The text cap ranks only the newest 1000 matches, so older matches of a very common word can no longer
come from text search. Reproduce with `deploy/loadtest`.

## Many people with a small memory

Date: 2026-12-28, for `specs/cloud-limits.md`. Not run on the VPS, which has 2 slower processors for
everything, the models included. Expect higher times there.

**Database, without models.** Shape `d`: 200 people, each a tenant with 1,000 facts, 1,073 MB in all, so
5.4 MB a person. pgvector:pg17 in Docker on an M1 Pro, limited to 2 processors. 300 recalls per row, each
for another person than the one before.

| Query | p95, 1 client | p95, 8 clients | p95, 32 clients |
|---|---:|---:|---:|
| Recall, rare word | 17 ms | 99 ms | 299 ms |
| Recall, common word | 24 ms | 178 ms | 501 ms |
| Recall, five words | 17 ms | 91 ms | 290 ms |

Quality: the 10 nearest facts of vector search were the same as those of an exact scan for all 100 people
compared. For the one person whose plan was read, PostgreSQL took the facts through `facts_scope_idx` and
sorted them, without the HNSW index, so the result was exact.

**Whole server, with models.** Recall over HTTP on one real memory of 1,185 facts, a release build run
natively on the same Mac with all 10 processors, the embedder and `jina-reranker-v1-turbo-en`, limits per
person raised out of the way.

| Clients | Recalls | p50 | p95 | Recalls a second | Kept the fused order |
|---:|---:|---:|---:|---:|---:|
| 1 | 60 | 99 ms | 125 ms | 9.9 | 0 |
| 8 | 64 | 665 ms | 831 ms | 11.1 | 0 |
| 32 | 256 | 1568 ms | 2159 ms | 19.1 | 103 |
| 1, reranker off | 60 | 26 ms | 32 ms | 37.9 | all |
| 8, reranker off | 64 | 101 ms | 112 ms | 78.0 | all |
| 32, reranker off | 256 | 398 ms | 431 ms | 79.9 | all |

The reranker is the limit: there is one model, and recalls wait for it. After 1.5 seconds a recall
answers without it, so more people at once means a worse order of facts before it means errors. No
request failed. Other programs were running on the Mac (load average 12 to 23).

Before sign-up is opened, repeat the second table on the VPS.
