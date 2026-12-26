/* swiftvec: the persistent search index behind a vec0 table. Included by sqlite-vec.c, after the
** vec0 structs and helpers it uses and before the vec0 query and write paths that call it.
**
** The tables sqlite-vec defines stay the only source of truth and keep their format, so stock
** sqlite-vec can still read the file. The index lives in three more shadow tables, written in the
** same transaction as the row, so SQLite's own journal makes them atomic together:
**
**   T_fxinfo(key, value)         stamp, the trained transforms, the range still to be indexed
**   T_fxblocks(block_id, stamp)  one row per block of about 1024 slots
**   T_fxcodesNN(id, codes)       the codes of 8 slots for vector column NN
**
** Tables below FX_MIN_ROWS rows have none of these and behave exactly like stock sqlite-vec.
**
** Searches run on a copy of the codes in memory. Every write gives its block and the whole index a
** new RANDOM stamp. A search reads the index stamp inside its own read transaction; if it equals
** the stamp of the copy, the copy is what that transaction sees, whoever wrote last and whatever
** was rolled back. Otherwise only the blocks whose stamps differ are read again.
**
** Within a transaction the codes of written rows are collected per block and stored before the
** commit (xSync) or before the next search on this connection, whichever comes first. A rollback to
** a savepoint can undo rows whose codes are waiting, or codes that were stored for rows that stay.
** So every block remembers when it was last written and stored, and what a rollback may have
** touched is computed again from the vectors that are really in the table.
**
** An index that is created on a table that already has rows covers them gradually: rows in blocks
** [fill_next, fill_end) are not indexed yet and are searched the way stock sqlite-vec does.
*/
#include "fx_kernel.h"

#ifndef FX_MIN_ROWS
#define FX_MIN_ROWS 4096
#endif
#define FX_SAMPLE 16384
#define FX_BLOCK_ROWS 1024
/* Blocks indexed on the side of each write while an older table is being taken over. */
#define FX_FILL_PER_WRITE 1

#define FX_INFO_NAME "\"%w\".\"%w_fxinfo\""
#define FX_BLOCKS_NAME "\"%w\".\"%w_fxblocks\""
#define FX_CODES_NAME "\"%w\".\"%w_fxcodes%02d\""

/* What the kernel does not need to know about a block. */
typedef struct fx_side {
  i64 stamp;
  int loaded;
  void *mem;                      /* codes of all vector columns */
  u8 *valid;                      /* cap bits */
  i64 *rowids;                    /* cap */
  int nodd;                       /* vectors without a direction or with NaN/inf: always compared */
  int32_t *odd;                   /* column << 24 | slot */
  u8 *meta[VEC0_MAX_METADATA_COLUMNS];
  i64 lo[VEC0_MAX_METADATA_COLUMNS], hi[VEC0_MAX_METADATA_COLUMNS]; /* INTEGER columns, live rows */
} fx_side;

enum { FX_S_EXISTS, FX_S_GET, FX_S_PUT, FX_S_BLOCKS, FX_S_BLOCK_PUT, FX_S_CHUNKS, FX_S_COUNT };

/* A block written in the current transaction. */
typedef struct fx_dirty {
  i64 block;
  u32 written, stored;            /* values of fx_index.clock */
  int waiting;                    /* the block needs a new stamp, and its codes must be stored */
  int recompute;                  /* codes come from the table, not from here */
  u8 *codes[VEC0_MAX_VECTOR_COLUMNS]; /* cap rows, or NULL */
  u8 *set[VEC0_MAX_VECTOR_COLUMNS];   /* cap bits: rows present in codes */
} fx_dirty;

typedef struct fx_index {
  sqlite3_stmt *stmt[FX_S_COUNT];
  sqlite3_stmt *codes[VEC0_MAX_VECTOR_COLUMNS];
  sqlite3_stmt *metas[VEC0_MAX_METADATA_COLUMNS];
  int ncols;                      /* vector columns that are indexed */
  int cols[VEC0_MAX_VECTOR_COLUMNS];
  int chunks_per_block, cap;
  /* the copy in memory */
  int have;                       /* stamp and fill range below are meaningful */
  i64 stamp, transform_stamp, fill_next, fill_end;
  fx_transform t[VEC0_MAX_VECTOR_COLUMNS];
  int nblocks, capblocks;
  fx_block *kb[VEC0_MAX_VECTOR_COLUMNS];
  fx_side *side;
  float *tmp;
  /* the current write transaction */
  int state;                      /* 0 unknown, 1 no index, 2 index, transforms and fill range known */
  u32 clock;
  u32 *savepoints;                /* clock at which savepoint i was opened */
  int nsavepoints;
  fx_dirty *dirty;
  int ndirty, capdirty, nbuffers, last;
} fx_index;

static int fx_column_ok(const struct VectorColumnDefinition *c) {
  return c->element_type == SQLITE_VEC_ELEMENT_TYPE_FLOAT32 && c->dimensions >= 32 &&
         c->dimensions <= 4096 &&
         (c->distance_metric == VEC0_DISTANCE_METRIC_L2 || c->distance_metric == VEC0_DISTANCE_METRIC_COSINE);
}

static void fx_finalize(vec0_vtab *p) {
  fx_index *x = p->fx;
  if (!x) return;
  for (int i = 0; i < FX_S_COUNT; i++) { sqlite3_finalize(x->stmt[i]); x->stmt[i] = NULL; }
  for (int i = 0; i < VEC0_MAX_VECTOR_COLUMNS; i++) { sqlite3_finalize(x->codes[i]); x->codes[i] = NULL; }
  for (int i = 0; i < VEC0_MAX_METADATA_COLUMNS; i++) { sqlite3_finalize(x->metas[i]); x->metas[i] = NULL; }
}
static void fx_side_clear(fx_side *s) {
  sqlite3_free(s->mem);
  sqlite3_free(s->valid); /* one allocation with rowids and metadata */
  sqlite3_free(s->odd);
  memset(s, 0, sizeof(*s));
}
static void fx_forget(fx_index *x) {
  for (int i = 0; i < x->nblocks; i++) fx_side_clear(&x->side[i]);
  x->nblocks = 0;
  for (int c = 0; c < x->ncols; c++) fx_transform_free(&x->t[c]);
  x->have = 0;
}
/* The vec0 tables one connection has open. */
typedef struct fx_registry { vec0_vtab *first; } fx_registry;
static void fx_register(vec0_vtab *p, void *registry) {
  p->fx_registry = registry;
  p->fx_next = p->fx_registry->first;
  p->fx_registry->first = p;
}
static vec0_vtab *fx_find(fx_registry *r, const char *name) {
  vec0_vtab *p = r->first;
  while (p && sqlite3_stricmp(p->tableName, name)) p = p->fx_next;
  return p;
}

static void fx_dirty_drop(fx_index *x, fx_dirty *d) {
  int had = 0;
  for (int c = 0; c < x->ncols; c++) {
    had |= d->codes[c] != NULL;
    sqlite3_free(d->codes[c]);
    sqlite3_free(d->set[c]);
    d->codes[c] = d->set[c] = NULL;
  }
  x->nbuffers -= had;
}
/* Forgets the transaction: it was committed or rolled back as a whole. */
static void fx_txn_end(fx_index *x) {
  if (!x) return;
  for (int i = 0; i < x->ndirty; i++) fx_dirty_drop(x, &x->dirty[i]);
  if (x->capdirty > 64) { sqlite3_free(x->dirty); x->dirty = NULL; x->capdirty = 0; }
  x->ndirty = x->nsavepoints = x->state = x->last = 0;
}

static void fx_free(vec0_vtab *p) {
  if (p->fx_registry) {
    vec0_vtab **at = &p->fx_registry->first;
    while (*at && *at != p) at = &(*at)->fx_next;
    if (*at) *at = p->fx_next;
    p->fx_registry = NULL;
  }
  fx_index *x = p->fx;
  if (!x) return;
  fx_finalize(p);
  fx_txn_end(x);
  sqlite3_free(x->dirty);
  sqlite3_free(x->savepoints);
  fx_forget(x);
  for (int c = 0; c < x->ncols; c++) sqlite3_free(x->kb[c]);
  sqlite3_free(x->side);
  sqlite3_free(x->tmp);
  sqlite3_free(x);
  p->fx = NULL;
}

/* NULL without an error when the table has nothing that can be indexed. */
static int fx_get(vec0_vtab *p, fx_index **out) {
  *out = NULL;
  if (!p->fx) {
    int n = 0, cols[VEC0_MAX_VECTOR_COLUMNS];
    size_t dim = 0;
    for (int i = 0; i < p->numVectorColumns; i++)
      if (fx_column_ok(&p->vector_columns[i])) {
        cols[n++] = i;
        if (p->vector_columns[i].dimensions > dim) dim = p->vector_columns[i].dimensions;
      }
    if (!n) return SQLITE_OK;
    fx_index *x = sqlite3_malloc(sizeof(*x));
    if (!x) return SQLITE_NOMEM;
    memset(x, 0, sizeof(*x));
    x->tmp = sqlite3_malloc64(dim * 4 * 4);
    if (!x->tmp) { sqlite3_free(x); return SQLITE_NOMEM; }
    x->ncols = n;
    memcpy(x->cols, cols, sizeof(cols));
    x->chunks_per_block = p->chunk_size >= FX_BLOCK_ROWS ? 1 : FX_BLOCK_ROWS / p->chunk_size;
    x->cap = (x->chunks_per_block * p->chunk_size + 63) / 64 * 64;
    p->fx = x;
  }
  *out = p->fx;
  return SQLITE_OK;
}

static i64 fx_block_of(fx_index *x, i64 chunk_id) { return (chunk_id - 1) / x->chunks_per_block; }
static i64 fx_first_chunk(fx_index *x, i64 block) { return block * x->chunks_per_block + 1; }
static int fx_slot(vec0_vtab *p, fx_index *x, i64 chunk_id, i64 offset) {
  return (int)((chunk_id - 1) % x->chunks_per_block * p->chunk_size + offset);
}
static i64 fx_codes_id(vec0_vtab *p, i64 chunk_id, i64 offset) {
  return chunk_id * (p->chunk_size / 8) + offset / 8;
}

/* Takes ownership of zSql. */
static int fx_prepare(vec0_vtab *p, char *zSql, sqlite3_stmt **out) {
  if (!zSql) return SQLITE_NOMEM;
  int rc = sqlite3_prepare_v3(p->db, zSql, -1, SQLITE_PREPARE_PERSISTENT, out, NULL);
  sqlite3_free(zSql);
  return rc;
}
static int fx_exec(vec0_vtab *p, char *zSql) {
  sqlite3_stmt *s = NULL;
  int rc = fx_prepare(p, zSql, &s);
  if (rc == SQLITE_OK) {
    rc = sqlite3_step(s);
    rc = rc == SQLITE_DONE || rc == SQLITE_ROW ? SQLITE_OK : rc;
  }
  int brc = sqlite3_finalize(s);
  return rc != SQLITE_OK ? rc : brc;
}
static int fx_stmt(vec0_vtab *p, int which, sqlite3_stmt **out) {
  sqlite3_stmt **s = &p->fx->stmt[which];
  if (!*s) {
    const char *d = p->schemaName, *t = p->tableName;
    char *z = NULL;
    switch (which) {
    case FX_S_EXISTS:
      z = sqlite3_mprintf("SELECT 1 FROM \"%w\".sqlite_master WHERE type = 'table' AND name = '%q_fxinfo'", d, t);
      break;
    case FX_S_GET: z = sqlite3_mprintf("SELECT value FROM " FX_INFO_NAME " WHERE key = ?1", d, t); break;
    case FX_S_PUT: z = sqlite3_mprintf("INSERT OR REPLACE INTO " FX_INFO_NAME "(key, value) VALUES (?1, ?2)", d, t); break;
    case FX_S_BLOCKS: z = sqlite3_mprintf("SELECT block_id, stamp FROM " FX_BLOCKS_NAME " ORDER BY block_id", d, t); break;
    case FX_S_BLOCK_PUT: z = sqlite3_mprintf("INSERT OR REPLACE INTO " FX_BLOCKS_NAME "(block_id, stamp) VALUES (?1, ?2)", d, t); break;
    case FX_S_CHUNKS: z = sqlite3_mprintf("SELECT chunk_id, validity, rowids FROM " VEC0_SHADOW_CHUNKS_NAME " WHERE chunk_id BETWEEN ?1 AND ?2", d, t); break;
    }
    int rc = fx_prepare(p, z, s);
    if (rc != SQLITE_OK) return rc;
  }
  *out = *s;
  return SQLITE_OK;
}

static int fx_exists(vec0_vtab *p, int *exists) {
  sqlite3_stmt *s;
  int rc = fx_stmt(p, FX_S_EXISTS, &s);
  if (rc != SQLITE_OK) return rc;
  rc = sqlite3_step(s);
  *exists = rc == SQLITE_ROW;
  int brc = sqlite3_reset(s);
  return rc == SQLITE_ROW || rc == SQLITE_DONE ? SQLITE_OK : brc;
}
static int fx_get_int(vec0_vtab *p, const char *key, i64 *v) {
  sqlite3_stmt *s;
  int rc = fx_stmt(p, FX_S_GET, &s);
  if (rc != SQLITE_OK) return rc;
  sqlite3_bind_text(s, 1, key, -1, SQLITE_STATIC);
  rc = sqlite3_step(s);
  if (rc == SQLITE_ROW) *v = sqlite3_column_int64(s, 0);
  int brc = sqlite3_reset(s);
  return rc == SQLITE_ROW ? SQLITE_OK : rc == SQLITE_DONE ? SQLITE_CORRUPT : brc;
}
static int fx_put_int(vec0_vtab *p, const char *key, i64 v) {
  sqlite3_stmt *s;
  int rc = fx_stmt(p, FX_S_PUT, &s);
  if (rc != SQLITE_OK) return rc;
  sqlite3_bind_text(s, 1, key, -1, SQLITE_STATIC);
  sqlite3_bind_int64(s, 2, v);
  sqlite3_step(s);
  return sqlite3_reset(s);
}
static i64 fx_random(void) {
  i64 v;
  sqlite3_randomness(sizeof(v), &v);
  return v;
}
static int fx_touch(vec0_vtab *p, i64 block) {
  sqlite3_stmt *s;
  int rc = fx_stmt(p, FX_S_BLOCK_PUT, &s);
  if (rc != SQLITE_OK) return rc;
  sqlite3_bind_int64(s, 1, block);
  sqlite3_bind_int64(s, 2, fx_random());
  sqlite3_step(s);
  rc = sqlite3_reset(s);
  return rc != SQLITE_OK ? rc : fx_put_int(p, "stamp", fx_random());
}

/* ---- transforms ------------------------------------------------------------------------------ */

/* Blob: int32 version, dim, bits, 0; then mean, rot, step8 as little-endian floats. */
static size_t fx_transform_floats(size_t dim) { return dim + dim * dim + dim; }

static int fx_save_transform(vec0_vtab *p, int c, const fx_transform *t) {
  size_t d = t->dim, n = 16 + fx_transform_floats(d) * 4;
  u8 *b = sqlite3_malloc64(n);
  if (!b) return SQLITE_NOMEM;
  int32_t head[4] = {1, t->dim, t->bits, 0};
  memcpy(b, head, 16);
  memcpy(b + 16, t->mean, d * 4);
  memcpy(b + 16 + d * 4, t->rot, d * d * 4);
  memcpy(b + 16 + (d + d * d) * 4, t->step8, d * 4);
  char key[24];
  sqlite3_snprintf(sizeof(key), key, "transform%02d", c);
  sqlite3_stmt *s;
  int rc = fx_stmt(p, FX_S_PUT, &s);
  if (rc != SQLITE_OK) { sqlite3_free(b); return rc; }
  sqlite3_bind_text(s, 1, key, -1, SQLITE_STATIC);
  sqlite3_bind_blob64(s, 2, b, n, sqlite3_free);
  sqlite3_step(s);
  rc = sqlite3_reset(s);
  sqlite3_clear_bindings(s);
  return rc;
}
static int fx_load_transform(vec0_vtab *p, int c, fx_transform *t) {
  char key[24];
  sqlite3_snprintf(sizeof(key), key, "transform%02d", c);
  sqlite3_stmt *s;
  int rc = fx_stmt(p, FX_S_GET, &s);
  if (rc != SQLITE_OK) return rc;
  sqlite3_bind_text(s, 1, key, -1, SQLITE_TRANSIENT);
  rc = sqlite3_step(s);
  if (rc != SQLITE_ROW) { int brc = sqlite3_reset(s); return rc == SQLITE_DONE ? SQLITE_CORRUPT : brc; }
  const u8 *b = sqlite3_column_blob(s, 0);
  size_t n = sqlite3_column_bytes(s, 0), d = p->vector_columns[c].dimensions;
  int32_t head[4] = {0};
  if (b && n >= 16) memcpy(head, b, 16);
  rc = SQLITE_CORRUPT;
  if (head[0] == 1 && (size_t)head[1] == d && n == 16 + fx_transform_floats(d) * 4 && head[2] >= 32 &&
      head[2] % 32 == 0 && (size_t)head[2] <= d) {
    memset(t, 0, sizeof(*t));
    t->dim = head[1];
    t->bits = head[2];
    t->mean = malloc(d * 4);
    t->rot = malloc(d * d * 4);
    t->step8 = malloc(d * 4);
    if (t->mean && t->rot && t->step8) {
      memcpy(t->mean, b + 16, d * 4);
      memcpy(t->rot, b + 16 + d * 4, d * d * 4);
      memcpy(t->step8, b + 16 + (d + d * d) * 4, d * 4);
      rc = SQLITE_OK;
    } else {
      fx_transform_free(t);
      rc = SQLITE_NOMEM;
    }
  }
  sqlite3_reset(s);
  return rc;
}

/* The vector the index describes: x itself, or x scaled to length 1 for cosine distance, whose
** order is that of the squared distance between the scaled vectors. 0 when there is none. */
static int fx_prepared(const struct VectorColumnDefinition *c, const float *x, float *out) {
  int d = (int)c->dimensions;
  double n2 = 0;
  for (int i = 0; i < d; i++) n2 += (double)x[i] * x[i];
  if (!(n2 < 1e30)) return 0; /* also NaN: the float arithmetic of the index could overflow */
  if (c->distance_metric == VEC0_DISTANCE_METRIC_COSINE) {
    if (n2 < 1e-30) return 0;
    double s = 1 / sqrt(n2);
    for (int i = 0; i < d; i++) out[i] = (float)(x[i] * s);
  } else memcpy(out, x, (size_t)d * 4);
  return 1;
}
static void fx_encode_row(const struct VectorColumnDefinition *c, const fx_transform *t, float *tmp,
                          const float *x, u8 *row) {
  int d = (int)c->dimensions;
  if (fx_prepared(c, x, tmp + 2 * d)) fx_encode(t, tmp + 2 * d, tmp, row);
  else {
    /* Marked by a norm that is not a number; see fx_side.odd. */
    memset(row, 0, FX_ROW_BYTES(d));
    float nan2[2] = {NAN, 0};
    memcpy(row + d, nan2, 8);
  }
}

/* ---- the copy in memory ---------------------------------------------------------------------- */

static size_t fx_meta_bytes(vec0_vtab *p, int m, size_t rows) {
  return vec0_metadata_chunk_size(p->metadata_columns[m].kind, (int)rows);
}

static int fx_load_block(vec0_vtab *p, fx_index *x, int id) {
  fx_side *s = &x->side[id];
  i64 stamp = s->stamp;
  fx_side_clear(s);
  s->stamp = stamp;
  int rc, cap = x->cap;
  i64 first = fx_first_chunk(x, id), last = first + x->chunks_per_block - 1;
  size_t n = (size_t)cap / 8 + (size_t)cap * 8;
  for (int m = 0; m < p->numMetadataColumns; m++) n += (fx_meta_bytes(p, m, cap) + 7) & ~(size_t)7;
  u8 *mem = sqlite3_malloc64(n);
  if (!mem) return SQLITE_NOMEM;
  memset(mem, 0, n);
  s->valid = mem; mem += cap / 8;
  s->rowids = (i64 *)mem; mem += (size_t)cap * 8;
  for (int m = 0; m < p->numMetadataColumns; m++) { s->meta[m] = mem; mem += (fx_meta_bytes(p, m, cap) + 7) & ~(size_t)7; }

  sqlite3_stmt *q;
  rc = fx_stmt(p, FX_S_CHUNKS, &q);
  if (rc != SQLITE_OK) return rc;
  sqlite3_bind_int64(q, 1, first);
  sqlite3_bind_int64(q, 2, last);
  while ((rc = sqlite3_step(q)) == SQLITE_ROW) {
    int at = fx_slot(p, x, sqlite3_column_int64(q, 0), 0);
    if (sqlite3_column_bytes(q, 1) != p->chunk_size / 8 || sqlite3_column_bytes(q, 2) != p->chunk_size * 8) {
      sqlite3_reset(q);
      return SQLITE_CORRUPT;
    }
    memcpy(s->valid + at / 8, sqlite3_column_blob(q, 1), p->chunk_size / 8);
    memcpy(s->rowids + at, sqlite3_column_blob(q, 2), (size_t)p->chunk_size * 8);
  }
  if ((rc = sqlite3_reset(q)) != SQLITE_OK) return rc;

  for (int m = 0; m < p->numMetadataColumns; m++) {
    if (!x->metas[m]) {
      rc = fx_prepare(p, sqlite3_mprintf("SELECT _rowid_, data FROM " VEC0_SHADOW_METADATA_N_NAME " WHERE _rowid_ BETWEEN ?1 AND ?2",
                                         p->schemaName, p->tableName, m), &x->metas[m]);
      if (rc != SQLITE_OK) return rc;
    }
    q = x->metas[m];
    size_t sz = fx_meta_bytes(p, m, p->chunk_size);
    sqlite3_bind_int64(q, 1, first);
    sqlite3_bind_int64(q, 2, last);
    while ((rc = sqlite3_step(q)) == SQLITE_ROW) {
      int at = fx_slot(p, x, sqlite3_column_int64(q, 0), 0);
      if ((size_t)sqlite3_column_bytes(q, 1) != sz) { sqlite3_reset(q); return SQLITE_CORRUPT; }
      memcpy(s->meta[m] + fx_meta_bytes(p, m, at), sqlite3_column_blob(q, 1), sz);
    }
    if ((rc = sqlite3_reset(q)) != SQLITE_OK) return rc;
    if (p->metadata_columns[m].kind == VEC0_METADATA_COLUMN_KIND_INTEGER) {
      i64 lo = INT64_MAX, hi = INT64_MIN, *v = (i64 *)s->meta[m];
      for (int i = 0; i < cap; i++)
        if (s->valid[i >> 3] >> (i & 7) & 1) { if (v[i] < lo) lo = v[i]; if (v[i] > hi) hi = v[i]; }
      s->lo[m] = lo;
      s->hi[m] = hi;
    }
  }

  size_t total = 64, big = 0;
  for (int c = 0; c < x->ncols; c++) {
    total += fx_block_bytes(cap, &x->t[c]);
    size_t row = FX_ROW_BYTES(x->t[c].dim);
    if (row > big) big = row;
  }
  s->mem = sqlite3_malloc64(total);
  u8 *rows = sqlite3_malloc64(big * cap), *live = sqlite3_malloc64(cap / 8);
  if (!s->mem || !rows || !live) { sqlite3_free(rows); sqlite3_free(live); return SQLITE_NOMEM; }
  u8 *at64 = (u8 *)(((uintptr_t)s->mem + 63) & ~(uintptr_t)63);
  for (int c = 0; c < x->ncols; c++) {
    size_t row = FX_ROW_BYTES(x->t[c].dim);
    if (!x->codes[c]) {
      rc = fx_prepare(p, sqlite3_mprintf("SELECT id, codes FROM " FX_CODES_NAME " WHERE id BETWEEN ?1 AND ?2",
                                         p->schemaName, p->tableName, x->cols[c]), &x->codes[c]);
      if (rc != SQLITE_OK) goto done;
    }
    q = x->codes[c];
    memset(live, 0, cap / 8);
    i64 id0 = fx_codes_id(p, first, 0);
    sqlite3_bind_int64(q, 1, id0);
    sqlite3_bind_int64(q, 2, fx_codes_id(p, last, p->chunk_size - 1));
    while ((rc = sqlite3_step(q)) == SQLITE_ROW) {
      i64 g = sqlite3_column_int64(q, 0) - id0;
      if ((size_t)sqlite3_column_bytes(q, 1) != row * 8) { sqlite3_reset(q); rc = SQLITE_CORRUPT; goto done; }
      memcpy(rows + (size_t)g * 8 * row, sqlite3_column_blob(q, 1), row * 8);
      live[g] = s->valid[g];
    }
    if ((rc = sqlite3_reset(q)) != SQLITE_OK) goto done;
    /* Every live row must have its code; anything else would lose it silently. */
    if (memcmp(live, s->valid, cap / 8)) { rc = SQLITE_CORRUPT; goto done; }
    for (int i = 0; i < cap; i++) {
      if (!(live[i >> 3] >> (i & 7) & 1)) continue;
      float n2;
      memcpy(&n2, rows + (size_t)i * row + row - 8, 4);
      if (n2 == n2) continue;
      live[i >> 3] &= (u8)~(1 << (i & 7));
      if (!(s->nodd & (s->nodd - 1))) {
        int32_t *o = sqlite3_realloc64(s->odd, (s->nodd ? s->nodd * 2 : 1) * sizeof(int32_t));
        if (!o) { rc = SQLITE_NOMEM; goto done; }
        s->odd = o;
      }
      s->odd[s->nodd++] = c << 24 | i;
    }
    fx_block_init(&x->kb[c][id], at64, cap, &x->t[c]);
    at64 += fx_block_bytes(cap, &x->t[c]);
    fx_block_load(&x->kb[c][id], &x->t[c], rows, live);
  }
  s->loaded = 1;
  rc = SQLITE_OK;
done:
  sqlite3_free(rows);
  sqlite3_free(live);
  return rc;
}

static int fx_grow(fx_index *x, int n) {
  if (n > x->capblocks) {
    int cap = n + n / 2 + 8;
    fx_side *s = sqlite3_realloc64(x->side, (sqlite3_uint64)cap * sizeof(fx_side));
    if (!s) return SQLITE_NOMEM;
    x->side = s;
    for (int c = 0; c < x->ncols; c++) {
      fx_block *k = sqlite3_realloc64(x->kb[c], (sqlite3_uint64)cap * sizeof(fx_block));
      if (!k) return SQLITE_NOMEM;
      x->kb[c] = k;
    }
    x->capblocks = cap;
  }
  if (n > x->nblocks) {
    memset(x->side + x->nblocks, 0, (size_t)(n - x->nblocks) * sizeof(fx_side));
    x->nblocks = n;
  }
  return SQLITE_OK;
}

/* Brings the copy in line with what the current transaction sees. */
static int fx_refresh(vec0_vtab *p, fx_index *x) {
  i64 stamp = 0, tstamp = 0;
  int rc = fx_get_int(p, "stamp", &stamp);
  if (rc != SQLITE_OK) return rc;
  if (x->have && x->stamp == stamp) return SQLITE_OK;
  rc = fx_get_int(p, "transform_stamp", &tstamp);
  if (rc != SQLITE_OK) return rc;
  if (!x->have || x->transform_stamp != tstamp) {
    fx_forget(x);
    for (int c = 0; c < x->ncols; c++) {
      rc = fx_load_transform(p, x->cols[c], &x->t[c]);
      if (rc != SQLITE_OK) { fx_forget(x); return rc; }
    }
    x->transform_stamp = tstamp;
  }
  x->have = 0; /* until everything below has succeeded */
  rc = fx_get_int(p, "fill_next", &x->fill_next);
  if (rc == SQLITE_OK) rc = fx_get_int(p, "fill_end", &x->fill_end);
  if (rc != SQLITE_OK) { fx_forget(x); return rc; }
  sqlite3_stmt *s;
  rc = fx_stmt(p, FX_S_BLOCKS, &s);
  if (rc != SQLITE_OK) { fx_forget(x); return rc; }
  i64 next = 0;
  while ((rc = sqlite3_step(s)) == SQLITE_ROW) {
    i64 id = sqlite3_column_int64(s, 0), st = sqlite3_column_int64(s, 1);
    if (id < next || id > 0x7ffffff0 / x->cap) { rc = SQLITE_CORRUPT; break; }
    if ((rc = fx_grow(x, (int)id + 1)) != SQLITE_OK) break;
    for (; next < id; next++) fx_side_clear(&x->side[next]);
    next = id + 1;
    if (x->side[id].loaded && x->side[id].stamp == st) continue;
    x->side[id].stamp = st;
    if ((rc = fx_load_block(p, x, (int)id)) != SQLITE_OK) break;
  }
  int brc = sqlite3_reset(s);
  if (rc == SQLITE_DONE || rc == SQLITE_ROW) rc = brc;
  if (rc != SQLITE_OK) { fx_forget(x); return rc; }
  for (int i = (int)next; i < x->nblocks; i++) fx_side_clear(&x->side[i]);
  x->nblocks = (int)next;
  x->stamp = stamp;
  x->have = 1;
  return SQLITE_OK;
}

/* ---- writing --------------------------------------------------------------------------------- */

static int fx_drop(vec0_vtab *p) {
  fx_index *x;
  int exists = 0, rc = fx_get(p, &x);
  if (rc != SQLITE_OK || !x) return rc;
  rc = fx_exists(p, &exists);
  fx_finalize(p);
  fx_txn_end(x);
  if (rc != SQLITE_OK || !exists) return rc;
  for (int c = 0; c < x->ncols && rc == SQLITE_OK; c++)
    rc = fx_exec(p, sqlite3_mprintf("DROP TABLE " FX_CODES_NAME, p->schemaName, p->tableName, x->cols[c]));
  if (rc == SQLITE_OK) rc = fx_exec(p, sqlite3_mprintf("DROP TABLE " FX_BLOCKS_NAME, p->schemaName, p->tableName));
  if (rc == SQLITE_OK) rc = fx_exec(p, sqlite3_mprintf("DROP TABLE " FX_INFO_NAME, p->schemaName, p->tableName));
  fx_forget(x);
  return rc;
}

/* Creates the index tables and trains on a sample of the stored vectors. No row is indexed yet. */
static int fx_create(vec0_vtab *p, fx_index *x) {
  const char *d = p->schemaName, *t = p->tableName;
  sqlite3_stmt *s = NULL;
  i64 last_chunk = 0;
  int rc = fx_exec(p, sqlite3_mprintf("CREATE TABLE " FX_INFO_NAME "(key TEXT PRIMARY KEY, value ANY) WITHOUT ROWID", d, t));
  if (rc == SQLITE_OK) rc = fx_exec(p, sqlite3_mprintf("CREATE TABLE " FX_BLOCKS_NAME "(block_id INTEGER PRIMARY KEY, stamp INTEGER NOT NULL)", d, t));
  for (int c = 0; c < x->ncols && rc == SQLITE_OK; c++)
    rc = fx_exec(p, sqlite3_mprintf("CREATE TABLE " FX_CODES_NAME "(id INTEGER PRIMARY KEY, codes BLOB NOT NULL)", d, t, x->cols[c]));
  if (rc != SQLITE_OK) return rc;
  rc = fx_prepare(p, sqlite3_mprintf("SELECT max(chunk_id), count(*) FROM " VEC0_SHADOW_CHUNKS_NAME, d, t), &s);
  i64 nchunks = 0;
  if (rc == SQLITE_OK && sqlite3_step(s) == SQLITE_ROW) { last_chunk = sqlite3_column_int64(s, 0); nchunks = sqlite3_column_int64(s, 1); }
  int brc = sqlite3_finalize(s);
  if (rc == SQLITE_OK) rc = brc;

  fx_forget(x);
  /* Whole chunks spread evenly over the table, at most 128 rows of each. */
  int per = p->chunk_size < 128 ? p->chunk_size : 128;
  i64 want = FX_SAMPLE / per, every = nchunks > want ? nchunks / want : 1;
  for (int c = 0; c < x->ncols && rc == SQLITE_OK; c++) {
    const struct VectorColumnDefinition *col = &p->vector_columns[x->cols[c]];
    size_t dim = col->dimensions;
    float *sample = sqlite3_malloc64((sqlite3_uint64)(FX_SAMPLE + per) * dim * 4);
    float *raw = sqlite3_malloc64(dim * 4);
    int n = 0;
    s = NULL;
    if (!sample || !raw) rc = SQLITE_NOMEM;
    if (rc == SQLITE_OK)
      rc = fx_prepare(p, sqlite3_mprintf("SELECT c.validity, v.vectors FROM " VEC0_SHADOW_CHUNKS_NAME " c JOIN \"%w\".\"%w\" v ON v._rowid_ = c.chunk_id WHERE c.chunk_id %% %lld = 0 OR c.chunk_id = 1",
                                         d, t, d, p->shadowVectorChunksNames[x->cols[c]], every), &s);
    while (rc == SQLITE_OK && n < FX_SAMPLE && (rc = sqlite3_step(s)) == SQLITE_ROW) {
      rc = SQLITE_OK;
      const u8 *valid = sqlite3_column_blob(s, 0), *v = sqlite3_column_blob(s, 1);
      if (sqlite3_column_bytes(s, 0) != p->chunk_size / 8 || (size_t)sqlite3_column_bytes(s, 1) != p->chunk_size * dim * 4) { rc = SQLITE_CORRUPT; break; }
      int step = p->chunk_size / per;
      for (int i = 0; i < p->chunk_size; i += step) {
        if (!(valid[i >> 3] >> (i & 7) & 1)) continue;
        memcpy(raw, v + (size_t)i * dim * 4, dim * 4);
        n += fx_prepared(col, raw, sample + (size_t)n * dim);
      }
    }
    if (rc == SQLITE_DONE) rc = SQLITE_OK;
    brc = sqlite3_finalize(s);
    if (rc == SQLITE_OK) rc = brc;
    if (rc == SQLITE_OK) {
      if (!n) { memset(sample, 0, dim * 4); n = 1; } /* only odd vectors so far */
      if (fx_transform_train(&x->t[c], (int)dim, sample, n, (uint64_t)fx_random())) rc = SQLITE_NOMEM;
      else {
        rc = fx_save_transform(p, x->cols[c], &x->t[c]);
        fx_transform_free(&x->t[c]);
      }
    }
    sqlite3_free(sample);
    sqlite3_free(raw);
  }
  if (rc == SQLITE_OK) rc = fx_put_int(p, "version", 1);
  if (rc == SQLITE_OK) rc = fx_put_int(p, "fill_next", 0);
  if (rc == SQLITE_OK) rc = fx_put_int(p, "fill_end", fx_block_of(x, last_chunk) + 1);
  if (rc == SQLITE_OK) rc = fx_put_int(p, "transform_stamp", fx_random());
  if (rc == SQLITE_OK) rc = fx_put_int(p, "stamp", fx_random());
  return rc;
}

/* Transforms and fill range as the current transaction sees them, without loading any block. */
static int fx_write_state(vec0_vtab *p, fx_index *x) {
  i64 tstamp = 0;
  int rc = fx_get_int(p, "transform_stamp", &tstamp);
  if (rc != SQLITE_OK) return rc;
  if (x->transform_stamp != tstamp || !x->t[0].rot) {
    fx_forget(x);
    for (int c = 0; c < x->ncols; c++) {
      rc = fx_load_transform(p, x->cols[c], &x->t[c]);
      if (rc != SQLITE_OK) { fx_forget(x); return rc; }
    }
    x->transform_stamp = tstamp;
  }
  rc = fx_get_int(p, "fill_next", &x->fill_next);
  return rc != SQLITE_OK ? rc : fx_get_int(p, "fill_end", &x->fill_end);
}

/* Computes the codes of a whole block from the vectors in the table. */
static int fx_fill_block(vec0_vtab *p, fx_index *x, i64 block) {
  i64 first = fx_first_chunk(x, block), last = first + x->chunks_per_block - 1;
  int rc = SQLITE_OK, any = 0;
  for (int c = 0; c < x->ncols && rc == SQLITE_OK; c++) {
    const struct VectorColumnDefinition *col = &p->vector_columns[x->cols[c]];
    size_t dim = col->dimensions, row = FX_ROW_BYTES(dim);
    u8 *codes = sqlite3_malloc64(row * 8);
    float *raw = sqlite3_malloc64(dim * 4);
    sqlite3_stmt *s = NULL, *w = NULL;
    if (!codes || !raw) rc = SQLITE_NOMEM;
    if (rc == SQLITE_OK)
      rc = fx_prepare(p, sqlite3_mprintf("SELECT c.chunk_id, c.validity, v.vectors FROM " VEC0_SHADOW_CHUNKS_NAME " c JOIN \"%w\".\"%w\" v ON v._rowid_ = c.chunk_id WHERE c.chunk_id BETWEEN %lld AND %lld",
                                         p->schemaName, p->tableName, p->schemaName, p->shadowVectorChunksNames[x->cols[c]], first, last), &s);
    if (rc == SQLITE_OK)
      rc = fx_prepare(p, sqlite3_mprintf("INSERT OR REPLACE INTO " FX_CODES_NAME "(id, codes) VALUES (?1, ?2)",
                                         p->schemaName, p->tableName, x->cols[c]), &w);
    while (rc == SQLITE_OK && (rc = sqlite3_step(s)) == SQLITE_ROW) {
      rc = SQLITE_OK;
      i64 chunk = sqlite3_column_int64(s, 0);
      const u8 *valid = sqlite3_column_blob(s, 1), *v = sqlite3_column_blob(s, 2);
      if (sqlite3_column_bytes(s, 1) != p->chunk_size / 8 || (size_t)sqlite3_column_bytes(s, 2) != p->chunk_size * dim * 4) { rc = SQLITE_CORRUPT; break; }
      for (int g = 0; g < p->chunk_size / 8 && rc == SQLITE_OK; g++) {
        if (!valid[g]) continue;
        any = 1;
        memset(codes, 0, row * 8);
        for (int i = 0; i < 8; i++) {
          if (!(valid[g] >> i & 1)) continue;
          memcpy(raw, v + (size_t)(g * 8 + i) * dim * 4, dim * 4);
          fx_encode_row(col, &x->t[c], x->tmp, raw, codes + i * row);
        }
        sqlite3_bind_int64(w, 1, fx_codes_id(p, chunk, g * 8));
        sqlite3_bind_blob(w, 2, codes, (int)(row * 8), SQLITE_STATIC);
        sqlite3_step(w);
        rc = sqlite3_reset(w);
      }
    }
    if (rc == SQLITE_DONE) rc = SQLITE_OK;
    int brc = sqlite3_finalize(s);
    if (rc == SQLITE_OK) rc = brc;
    sqlite3_finalize(w);
    sqlite3_free(codes);
    sqlite3_free(raw);
  }
  if (rc == SQLITE_OK && any) rc = fx_touch(p, block);
  return rc;
}

/* Indexes up to n more blocks. *left tells how many remain. */
static int fx_fill(vec0_vtab *p, fx_index *x, i64 n, i64 *left) {
  int rc = SQLITE_OK;
  i64 done = 0;
  while (rc == SQLITE_OK && done < n && x->fill_next < x->fill_end) {
    rc = fx_fill_block(p, x, x->fill_next);
    if (rc == SQLITE_OK) { x->fill_next++; done++; }
  }
  if (rc == SQLITE_OK && done) {
    rc = fx_put_int(p, "fill_next", x->fill_next);
    if (rc == SQLITE_OK) rc = fx_put_int(p, "stamp", fx_random());
  }
  if (left) *left = x->fill_end - x->fill_next;
  return rc;
}

/* Codes are collected for at most this many blocks at a time. */
#define FX_BUFFERS 8

/* Stores the waiting codes of one block: whole groups of 8 rows, completed from the table. */
static int fx_store(vec0_vtab *p, fx_index *x, fx_dirty *d) {
  int rc = SQLITE_OK;
  d->waiting = 0;
  d->stored = ++x->clock;
  if (d->recompute) {
    fx_dirty_drop(x, d);
    d->recompute = 0;
    /* A block that lost its last row still needs its stamp. */
    rc = fx_fill_block(p, x, d->block);
    return rc != SQLITE_OK ? rc : fx_touch(p, d->block);
  }
  i64 first = fx_first_chunk(x, d->block);
  for (int c = 0; c < x->ncols && rc == SQLITE_OK; c++) {
    if (!d->codes[c]) continue;
    size_t row = FX_ROW_BYTES(x->t[c].dim);
    sqlite3_stmt *get = NULL, *put = NULL;
    rc = fx_prepare(p, sqlite3_mprintf("SELECT codes FROM " FX_CODES_NAME " WHERE id = ?1", p->schemaName, p->tableName, x->cols[c]), &get);
    if (rc == SQLITE_OK) rc = fx_prepare(p, sqlite3_mprintf("INSERT OR REPLACE INTO " FX_CODES_NAME "(id, codes) VALUES (?1, ?2)", p->schemaName, p->tableName, x->cols[c]), &put);
    for (int g = 0; g < x->cap / 8 && rc == SQLITE_OK; g++) {
      u8 set = d->set[c][g];
      if (!set) continue;
      u8 *codes = d->codes[c] + (size_t)g * 8 * row;
      i64 id = fx_codes_id(p, first, 0) + g;
      if (set != 0xff) {
        sqlite3_bind_int64(get, 1, id);
        if (sqlite3_step(get) == SQLITE_ROW) {
          const u8 *old = sqlite3_column_blob(get, 0);
          if ((size_t)sqlite3_column_bytes(get, 0) != row * 8) { rc = SQLITE_CORRUPT; break; }
          for (int i = 0; i < 8; i++) if (!(set >> i & 1)) memcpy(codes + i * row, old + i * row, row);
        }
        if ((rc = sqlite3_reset(get)) != SQLITE_OK) break;
      }
      sqlite3_bind_int64(put, 1, id);
      sqlite3_bind_blob(put, 2, codes, (int)(row * 8), SQLITE_STATIC);
      sqlite3_step(put);
      rc = sqlite3_reset(put);
    }
    sqlite3_finalize(get);
    sqlite3_finalize(put);
  }
  fx_dirty_drop(x, d);
  return rc != SQLITE_OK ? rc : fx_touch(p, d->block);
}

/* Learns, once per transaction, whether there is an index and which blocks it covers. */
static int fx_txn_state(vec0_vtab *p, fx_index *x) {
  int exists, rc;
  if (x->state) return SQLITE_OK;
  if ((rc = fx_exists(p, &exists)) != SQLITE_OK) return rc;
  if (exists && (rc = fx_write_state(p, x)) != SQLITE_OK) return rc;
  x->state = exists ? 2 : 1;
  return SQLITE_OK;
}

/* Stores everything that is waiting. Called before a commit and before a search. */
static int fx_flush(vec0_vtab *p) {
  fx_index *x = p->fx;
  int rc = SQLITE_OK, any = 0;
  if (!x || !x->ndirty) return SQLITE_OK;
  if ((rc = fx_txn_state(p, x)) != SQLITE_OK) return rc;
  for (int i = 0; i < x->ndirty && rc == SQLITE_OK; i++) {
    fx_dirty *d = &x->dirty[i];
    if (!d->waiting) continue;
    if (x->state != 2 || (d->block >= x->fill_next && d->block < x->fill_end)) {
      /* The index, or its coverage of this block, was rolled back. */
      fx_dirty_drop(x, d);
      d->waiting = d->recompute = 0;
      d->stored = ++x->clock;
      continue;
    }
    rc = fx_store(p, x, d);
    /* The transaction may go on after a failed search, so the work must stay noted. */
    if (rc != SQLITE_OK) d->waiting = d->recompute = 1;
    any = 1;
  }
  if (rc == SQLITE_OK && any && x->fill_next < x->fill_end) rc = fx_fill(p, x, FX_FILL_PER_WRITE, NULL);
  return rc;
}

static int fx_savepoint(vec0_vtab *p, int n) {
  fx_index *x = p->fx;
  if (!x) return SQLITE_OK;
  if (n >= x->nsavepoints) {
    u32 *s = sqlite3_realloc64(x->savepoints, ((sqlite3_uint64)n + 1) * sizeof(u32));
    if (!s) return SQLITE_NOMEM;
    /* Outer savepoints this table was not told about were opened before its first write. */
    for (int i = x->nsavepoints; i < n; i++) s[i] = 0;
    x->savepoints = s;
    x->nsavepoints = n + 1;
  }
  x->savepoints[n] = x->clock;
  return SQLITE_OK;
}
static void fx_rollback_to(vec0_vtab *p, int n) {
  fx_index *x = p->fx;
  if (!x) return;
  u32 since = n < x->nsavepoints ? x->savepoints[n] : 0;
  x->state = 0;
  for (int i = 0; i < x->ndirty; i++) {
    fx_dirty *d = &x->dirty[i];
    if (d->written <= since && d->stored <= since) continue;
    fx_dirty_drop(x, d);
    d->waiting = d->recompute = 1;
    d->written = ++x->clock;
  }
}

static int fx_dirty_get(fx_index *x, i64 block, fx_dirty **out) {
  if (x->last < x->ndirty && x->dirty[x->last].block == block) { *out = &x->dirty[x->last]; return SQLITE_OK; }
  /* Sorted by block. */
  int a = 0, b = x->ndirty;
  while (a < b) { int c = (a + b) / 2; if (x->dirty[c].block < block) a = c + 1; else b = c; }
  if (a == x->ndirty || x->dirty[a].block != block) {
    if (x->ndirty == x->capdirty) {
      int cap = x->capdirty * 2 + 16;
      fx_dirty *d = sqlite3_realloc64(x->dirty, (sqlite3_uint64)cap * sizeof(fx_dirty));
      if (!d) return SQLITE_NOMEM;
      x->dirty = d;
      x->capdirty = cap;
    }
    memmove(x->dirty + a + 1, x->dirty + a, (size_t)(x->ndirty - a) * sizeof(fx_dirty));
    memset(&x->dirty[a], 0, sizeof(fx_dirty));
    x->dirty[a].block = block;
    x->ndirty++;
  }
  x->last = a;
  *out = &x->dirty[a];
  return SQLITE_OK;
}

/* Called after a row was inserted, changed or deleted. vectors[i] is the new value of vector
** column i, or NULL where it did not change; vectors itself is NULL for a delete. */
static int fx_row_written(vec0_vtab *p, i64 chunk_id, i64 offset, void *const *vectors) {
  fx_index *x;
  fx_dirty *d;
  int rc = fx_get(p, &x);
  if (rc != SQLITE_OK || !x) return rc;
  if ((rc = fx_txn_state(p, x)) != SQLITE_OK) return rc;
  if (x->state == 1) {
    /* Look only when a chunk is started, and only when there may be enough rows. */
    if (!vectors || offset != 0) return SQLITE_OK;
    i64 n = 0;
    sqlite3_stmt *s = NULL;
    rc = fx_prepare(p, sqlite3_mprintf("SELECT count(*) FROM (SELECT 1 FROM " VEC0_SHADOW_ROWIDS_NAME " LIMIT %d)",
                                       p->schemaName, p->tableName, FX_MIN_ROWS), &s);
    if (rc == SQLITE_OK && sqlite3_step(s) == SQLITE_ROW) n = sqlite3_column_int64(s, 0);
    int brc = sqlite3_finalize(s);
    if (rc == SQLITE_OK) rc = brc;
    if (rc != SQLITE_OK || n < FX_MIN_ROWS) return rc;
    rc = fx_create(p, x);
    x->state = 0;
    if (rc == SQLITE_OK) rc = fx_txn_state(p, x);
    if (rc != SQLITE_OK) return rc;
  }
  i64 block = fx_block_of(x, chunk_id);
  if (block >= x->fill_next && block < x->fill_end) return fx_fill(p, x, FX_FILL_PER_WRITE, NULL);
  if ((rc = fx_dirty_get(x, block, &d)) != SQLITE_OK) return rc;
  d->written = ++x->clock;
  d->waiting = 1;
  if (!vectors || d->recompute) return SQLITE_OK;
  int slot = fx_slot(p, x, chunk_id, offset);
  for (int c = 0; c < x->ncols; c++) {
    const float *v = vectors[x->cols[c]];
    if (!v) continue;
    size_t row = FX_ROW_BYTES(x->t[c].dim);
    if (!d->codes[c]) {
      int had = 0;
      for (int i = 0; i < x->ncols; i++) had |= d->codes[i] != NULL;
      d->codes[c] = sqlite3_malloc64(row * x->cap);
      d->set[c] = sqlite3_malloc64(x->cap / 8);
      x->nbuffers += !had && d->codes[c];
      if (!d->codes[c] || !d->set[c]) return SQLITE_NOMEM;
      memset(d->codes[c], 0, row * x->cap);
      memset(d->set[c], 0, x->cap / 8);
    }
    float *raw = x->tmp + 3 * x->t[c].dim; /* values from SQL may be unaligned */
    memcpy(raw, v, (size_t)x->t[c].dim * 4);
    fx_encode_row(&p->vector_columns[x->cols[c]], &x->t[c], x->tmp, raw, d->codes[c] + slot * row);
    d->set[c][slot >> 3] |= (u8)(1 << (slot & 7));
  }
  if (x->nbuffers > FX_BUFFERS)
    for (int i = 0; i < x->ndirty && rc == SQLITE_OK; i++)
      if (x->dirty[i].waiting && x->dirty[i].codes[0] && x->dirty[i].block != block) rc = fx_store(p, x, &x->dirty[i]);
  return rc;
}
