/* swiftvec search kernel. No SQLite dependency: plain memory in, plain memory out.
**
** Every vector x is stored as y = R(x - mean). The first `bits` rows of the rotation R span the
** strongest principal directions, in a RANDOM basis of that space; the rest are the weak directions.
** A search first reads one sign bit per kept dimension plus a few small per-vector numbers, and
** derives a LOWER BOUND on the true distance. Only vectors whose bound beats the current k-th best
** are looked at again, with 8-bit codes of all dimensions, and only those still undecided are
** compared with the original float vectors. Nothing is dropped on a guess about its rank:
**
**   weak directions      hard bound (Cauchy-Schwarz with the stored norm)
**   8-bit codes          hard bound (Cauchy-Schwarz with the stored residual norm)
**   sign bits            the RaBitQ estimator (Gao & Long, SIGMOD 2024): its error is the projection
**                        of the query on a direction that is uniformly random over the draw of the
**                        basis, so it exceeds FX_Z standard deviations with probability ~1e-8 per
**                        vector, whatever the data
*/
#ifndef FX_KERNEL_H
#define FX_KERNEL_H
#include <stddef.h>
#include <stdint.h>

#define FX_GROUP 32
#define FX_Z 5.6f
/* One group: `bits` sign bits for each of 32 vectors, then their numbers. */
#define FX_GROUP_CONST 192
#define FX_GROUP_BYTES(bits) ((size_t)(bits) / 8 * FX_GROUP + FX_GROUP_CONST)

typedef struct fx_transform {
  int dim;
  int bits;      /* dimensions that get a sign bit; a multiple of 32 */
  float *mean;   /* dim */
  float *rot;    /* dim * dim, row major, orthonormal rows */
  float *step8;  /* dim: width of one 8-bit code step */
} fx_transform;

/* What is persisted per vector: dim code bytes, then two floats. */
#define FX_ROW_BYTES(dim) ((size_t)(dim) + 8)

/* In-memory form of up to `cap` slots (a multiple of FX_GROUP). */
typedef struct fx_block {
  int cap, dim, bits;
  uint8_t *head;  /* cap / FX_GROUP groups, 64-byte aligned */
  int8_t *full;   /* cap * dim, 64-byte aligned */
  float *norm2;   /* cap: |y|^2, exact to float rounding */
  float *err8;    /* cap: |y - decoded 8-bit code|, rounded up */
  /* scales of the per-vector numbers next to the sign bits */
  float n0, nstep, f0, fstep, estep, tstep;
  float e8max;
} fx_block;

/* A query prepared for one transform. */
typedef struct fx_query {
  const fx_transform *t;
  float *r;       /* rotated query */
  float norm2, norm, head_norm, tail_norm;
  uint8_t *lut;   /* bits / 4 tables of 16 */
  float lut_scale, lut_bias, lut_err; /* sum(sign * r) = scale * sum(lut) + bias, +- err */
  int16_t *w8;
  float s8, err8;
} fx_query;

typedef struct fx_hit {
  float lb, ub;   /* bounds of the squared distance */
  int32_t block;
  int32_t slot;
} fx_hit;

typedef struct fx_cand {
  float lb;
  int32_t block;
  int32_t slot;
} fx_cand;

/* Collects candidates. bound is the k-th smallest upper bound seen so far.
** Vectors that pass the first look wait in `cands`; the most promising are examined first, so the
** bound tightens early and most of the others never need the second look. */
typedef struct fx_topk {
  const fx_query *q;
  const fx_block *blocks; /* indexed by block id */
  fx_cand *cands;
  size_t ncands, capcands;
  int k, nheap;
  float *heap;
  float bound;
  fx_hit *hits;
  size_t nhits, caphits;
  int oom;
  uint64_t n_stage2;
} fx_topk;

int fx_transform_train(fx_transform *t, int dim, const float *sample, int n, uint64_t seed);
void fx_transform_free(fx_transform *t);

void fx_encode(const fx_transform *t, const float *x, float *tmp /* 2*dim */, uint8_t *row);

size_t fx_block_bytes(int cap, const fx_transform *t);
void fx_block_init(fx_block *b, void *mem64, int cap, const fx_transform *t);
/* rows: cap * FX_ROW_BYTES; live: bitmap of slots that hold a vector. */
void fx_block_load(fx_block *b, const fx_transform *t, const uint8_t *rows, const uint8_t *live);

int fx_query_init(fx_query *q, const fx_transform *t, const float *x);
void fx_query_free(fx_query *q);

int fx_topk_init(fx_topk *k, int n, const fx_query *q, const fx_block *blocks);
void fx_topk_free(fx_topk *k);
/* Examines the waiting candidates and drops hits that cannot be in the result. Returns how many
** hits remain; k->oom is set if memory ran out, and the result is then unusable. */
size_t fx_topk_finish(fx_topk *k);

/* Adds every slot of `mask` (bitmap, cap bits) that may be among the k nearest. */
void fx_scan(fx_topk *k, int block_id, const uint8_t *mask);
/* Name of the instruction set in use. */
const char *fx_isa(void);
/* Forces the portable code path, for tests. */
void fx_force_portable(int on);

float fx_l2(const float *v, int n);
#endif
