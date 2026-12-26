/* swiftvec: answering a vec0 KNN query from the index. Included by sqlite-vec.c after its own KNN
** scan, which still answers for tables without an index and for rows that are not indexed yet. */

typedef struct fx_result { f32 distance; i64 rowid; i64 order; } fx_result;

static int fx_result_cmp(const void *a, const void *b) {
  const fx_result *x = a, *y = b;
  int nx = x->distance != x->distance, ny = y->distance != y->distance;
  if (nx != ny) return nx - ny; /* undefined distances last */
  if (!nx && x->distance != y->distance) return x->distance < y->distance ? -1 : 1;
  return x->order < y->order ? -1 : x->order > y->order;
}

static f32 fx_distance(const struct VectorColumnDefinition *c, const void *a, const void *b) {
  return c->distance_metric == VEC0_DISTANCE_METRIC_L2 ? distance_l2_sqr_float(a, b, &c->dimensions)
                                                       : distance_cosine_float(a, b, &c->dimensions);
}

/* 64 comparisons at a time, in a form compilers vectorise. */
#define FX_COMPARE(type, op)                                             \
  for (int w = 0; w < cap / 64; w++) {                                   \
    const type *v = (const type *)data + w * 64;                         \
    u8 hit[64];                                                          \
    u64 bits = 0;                                                        \
    for (int i = 0; i < 64; i++) hit[i] = v[i] op target;                \
    for (int i = 0; i < 64; i++) bits |= (u64)hit[i] << i;               \
    u64 m;                                                               \
    memcpy(&m, mask + w * 8, 8);                                         \
    m &= bits;                                                           \
    memcpy(mask + w * 8, &m, 8);                                         \
  }
#define FX_COMPARE_ANY(type)                                             \
  switch (op) {                                                          \
  case VEC0_METADATA_OPERATOR_EQ: FX_COMPARE(type, ==) break;            \
  case VEC0_METADATA_OPERATOR_GT: FX_COMPARE(type, >) break;             \
  case VEC0_METADATA_OPERATOR_LE: FX_COMPARE(type, <=) break;            \
  case VEC0_METADATA_OPERATOR_LT: FX_COMPARE(type, <) break;             \
  case VEC0_METADATA_OPERATOR_GE: FX_COMPARE(type, >=) break;            \
  case VEC0_METADATA_OPERATOR_NE: FX_COMPARE(type, !=) break;            \
  default: return SQLITE_INTERNAL;                                       \
  }

/* Clears the bits of `mask` whose rows fail one metadata constraint. */
static int fx_filter(vec0_vtab *p, fx_index *x, int id, int m, vec0_metadata_operator op,
                     sqlite3_value *value, struct Array *aMetadataIn, int argv_idx, u8 *mask) {
  const fx_side *s = &x->side[id];
  const void *data = s->meta[m];
  int cap = x->cap;
  switch (p->metadata_columns[m].kind) {
  case VEC0_METADATA_COLUMN_KIND_BOOLEAN: {
    int target = sqlite3_value_int(value);
    int set = (target && op == VEC0_METADATA_OPERATOR_EQ) || (!target && op == VEC0_METADATA_OPERATOR_NE);
    for (int i = 0; i < cap / 8; i++) mask[i] &= (u8)(set ? ((const u8 *)data)[i] : ~((const u8 *)data)[i]);
    return SQLITE_OK;
  }
  case VEC0_METADATA_COLUMN_KIND_INTEGER: {
    i64 lo = s->lo[m], hi = s->hi[m], target = 0;
    if (op == VEC0_METADATA_OPERATOR_IN) {
      const struct Array *in = NULL;
      for (size_t i = 0; aMetadataIn && i < aMetadataIn->length; i++) {
        struct Vec0MetadataIn *e = &((struct Vec0MetadataIn *)aMetadataIn->z)[i];
        if (e->argv_idx == argv_idx) in = &e->array;
      }
      if (!in) return SQLITE_INTERNAL;
      /* The caller sorted the list. */
      const i64 *list = in->z;
      for (int i = 0; i < cap; i++) {
        if (!(mask[i >> 3] >> (i & 7) & 1)) continue;
        i64 v = ((const i64 *)data)[i];
        size_t a = 0, b = in->length;
        while (a < b) { size_t c = a + (b - a) / 2; if (list[c] < v) a = c + 1; else b = c; }
        if (a == in->length || list[a] != v) mask[i >> 3] &= (u8)~(1 << (i & 7));
      }
      return SQLITE_OK;
    }
    target = sqlite3_value_int64(value);
    /* The range of values in the block settles most blocks at once. */
    int all = 0, none = 0;
    switch (op) {
    case VEC0_METADATA_OPERATOR_EQ: none = target < lo || target > hi; all = lo == hi && lo == target; break;
    case VEC0_METADATA_OPERATOR_NE: all = target < lo || target > hi; none = lo == hi && lo == target; break;
    case VEC0_METADATA_OPERATOR_GT: all = lo > target; none = hi <= target; break;
    case VEC0_METADATA_OPERATOR_GE: all = lo >= target; none = hi < target; break;
    case VEC0_METADATA_OPERATOR_LT: all = hi < target; none = lo >= target; break;
    case VEC0_METADATA_OPERATOR_LE: all = hi <= target; none = lo > target; break;
    default: break;
    }
    if (none) { memset(mask, 0, cap / 8); return SQLITE_OK; }
    if (all) return SQLITE_OK;
    FX_COMPARE_ANY(i64)
    return SQLITE_OK;
  }
  case VEC0_METADATA_COLUMN_KIND_FLOAT: {
    double target = sqlite3_value_double(value);
    FX_COMPARE_ANY(double)
    return SQLITE_OK;
  }
  case VEC0_METADATA_COLUMN_KIND_TEXT: {
    /* Long strings are only in the database, so this goes through sqlite-vec, chunk by chunk. */
    int n = p->chunk_size / 8;
    u8 *b = sqlite3_malloc(n);
    if (!b) return SQLITE_NOMEM;
    int rc = SQLITE_OK;
    for (int c = 0; c < x->chunks_per_block && rc == SQLITE_OK; c++) {
      u8 *part = mask + c * n;
      int any = 0;
      for (int i = 0; i < n; i++) any |= part[i];
      if (!any) continue;
      memset(b, 0, n);
      rc = vec0_metadata_filter_text(p, value, (const u8 *)data + (size_t)c * p->chunk_size * VEC0_METADATA_TEXT_VIEW_BUFFER_LENGTH,
                                     p->chunk_size, op, b, m, (int)(fx_first_chunk(x, id) + c), aMetadataIn, argv_idx);
      for (int i = 0; i < n; i++) part[i] &= b[i];
    }
    sqlite3_free(b);
    return rc;
  }
  }
  return SQLITE_INTERNAL;
}

/* Bitmap over chunk ids 0..last that satisfy the PARTITION KEY constraints. */
static int fx_partitions(vec0_vtab *p, const char *idxStr, int argc, sqlite3_value **argv, i64 last, u8 *out) {
  sqlite3_stmt *s = NULL;
  int rc = vec0_chunks_iter(p, idxStr, argc, argv, &s);
  while (rc == SQLITE_OK && (rc = sqlite3_step(s)) == SQLITE_ROW) {
    i64 id = sqlite3_column_int64(s, 0);
    if (id >= 0 && id <= last) out[id >> 3] |= (u8)(1 << (id & 7));
    rc = SQLITE_OK;
  }
  int brc = sqlite3_finalize(s);
  return rc == SQLITE_DONE ? brc : rc;
}

/* Reads one original vector. *blob is kept open between calls. */
static int fx_read_vector(vec0_vtab *p, int column, i64 chunk_id, i64 offset, sqlite3_blob **blob, f32 *out) {
  int n = (int)p->vector_columns[column].dimensions * 4;
  int rc = *blob ? sqlite3_blob_reopen(*blob, chunk_id)
                 : sqlite3_blob_open(p->db, p->schemaName, p->shadowVectorChunksNames[column], "vectors", chunk_id, 0, blob);
  if (rc != SQLITE_OK) return rc;
  return sqlite3_blob_read(*blob, out, n, (int)(offset * n));
}

/* Answers the query if the table has an index; *handled is 0 otherwise. */
static int fx_knn(vec0_vtab *p, int column, struct Array *arrayRowidsIn, struct Array *aMetadataIn,
                  const char *idxStr, int argc, sqlite3_value **argv, void *queryVector, i64 k,
                  i64 **out_rowids, f32 **out_distances, i64 *out_used, int *handled) {
  const struct VectorColumnDefinition *col = &p->vector_columns[column];
  fx_index *x;
  int exists = 0, c = 0, partitioned = 0, filtered = arrayRowidsIn != NULL;
  *handled = 0;
  int rc = fx_get(p, &x);
  if (rc != SQLITE_OK || !x || !fx_column_ok(col)) return rc;
  if ((rc = fx_flush(p)) != SQLITE_OK) return rc;
  rc = fx_exists(p, &exists);
  if (rc != SQLITE_OK || !exists) return rc;
  while (x->cols[c] != column) c++;
  for (int i = 0; i < argc; i++) {
    char kind = idxStr[1 + i * 4];
    if (kind == VEC0_IDXSTR_KIND_KNN_DISTANCE_CONSTRAINT) {
      /* The nearest rows below a limit are the nearest rows, cut off; those above one are not. */
      char op = idxStr[1 + i * 4 + 1];
      if (op != VEC0_DISTANCE_CONSTRAINT_LT && op != VEC0_DISTANCE_CONSTRAINT_LE) return SQLITE_OK;
    }
    if (kind == VEC0_IDXSTR_KIND_KNN_PARTITON_CONSTRAINT) partitioned = 1;
    if (kind == VEC0_IDXSTR_KIND_METADATA_CONSTRAINT) filtered = 1;
  }
  int dim = (int)col->dimensions;
  f32 *q = sqlite3_malloc64((sqlite3_uint64)dim * 4 * 2);
  if (!q) return SQLITE_NOMEM;
  memcpy(q, queryVector, (size_t)dim * 4);
  if (!fx_prepared(col, q, q + dim)) { sqlite3_free(q); return SQLITE_OK; }
  rc = fx_refresh(p, x);
  if (rc != SQLITE_OK) { sqlite3_free(q); return rc; }

  fx_query fq;
  fx_topk top;
  memset(&fq, 0, sizeof(fq));
  memset(&top, 0, sizeof(top));
  u8 *mask = sqlite3_malloc(x->cap / 8), *parts = NULL;
  fx_result *res = NULL;
  size_t nres = 0;
  sqlite3_blob *blob = NULL;
  i64 last_chunk = fx_first_chunk(x, x->nblocks);
  if (!mask) { rc = SQLITE_NOMEM; goto done; }
  if (partitioned) {
    parts = sqlite3_malloc64(last_chunk / 8 + 1);
    if (!parts) { rc = SQLITE_NOMEM; goto done; }
    memset(parts, 0, last_chunk / 8 + 1);
    if ((rc = fx_partitions(p, idxStr, argc, argv, last_chunk, parts)) != SQLITE_OK) goto done;
  }
  for (size_t i = 0; aMetadataIn && i < aMetadataIn->length; i++) {
    struct Vec0MetadataIn *e = &((struct Vec0MetadataIn *)aMetadataIn->z)[i];
    if (p->metadata_columns[e->metadata_idx].kind == VEC0_METADATA_COLUMN_KIND_INTEGER)
      qsort(e->array.z, e->array.length, sizeof(i64), _cmp);
  }
  if (fx_query_init(&fq, &x->t[c], q + dim) || fx_topk_init(&top, (int)k, &fq, x->kb[c])) { rc = SQLITE_NOMEM; goto done; }

  int capres = 0;
  for (int id = 0; id < x->nblocks; id++) {
    fx_side *s = &x->side[id];
    if (!s->loaded) continue;
    memcpy(mask, s->valid, x->cap / 8);
    if (partitioned) {
      i64 first = fx_first_chunk(x, id);
      for (int j = 0; j < x->chunks_per_block; j++)
        if (!(parts[(first + j) >> 3] >> ((first + j) & 7) & 1)) memset(mask + j * (p->chunk_size / 8), 0, p->chunk_size / 8);
    }
    if (filtered) {
      for (int i = 0; i < argc && rc == SQLITE_OK; i++) {
        int at = 1 + i * 4;
        if (idxStr[at] == VEC0_IDXSTR_KIND_METADATA_CONSTRAINT)
          rc = fx_filter(p, x, id, idxStr[at + 1] - 'A', idxStr[at + 2], argv[i], aMetadataIn, i, mask);
      }
      if (rc != SQLITE_OK) goto done;
      if (arrayRowidsIn)
        for (int i = 0; i < x->cap; i++)
          if ((mask[i >> 3] >> (i & 7) & 1) && !bsearch(&s->rowids[i], arrayRowidsIn->z, arrayRowidsIn->length, sizeof(i64), _cmp))
            mask[i >> 3] &= (u8)~(1 << (i & 7));
    }
    for (int i = 0; i < s->nodd; i++) {
      int slot = s->odd[i] & 0xffffff;
      if (s->odd[i] >> 24 != c || !(mask[slot >> 3] >> (slot & 7) & 1)) continue;
      mask[slot >> 3] &= (u8)~(1 << (slot & 7));
      if ((int)nres == capres) {
        capres = capres * 2 + 64;
        fx_result *r = sqlite3_realloc64(res, (sqlite3_uint64)capres * sizeof(*res));
        if (!r) { rc = SQLITE_NOMEM; goto done; }
        res = r;
      }
      res[nres++].order = (i64)id * x->cap + slot;
    }
    fx_scan(&top, id, mask);
  }
  size_t hits = fx_topk_finish(&top);
  if (top.oom) { rc = SQLITE_NOMEM; goto done; }
  {
    fx_result *r = sqlite3_realloc64(res, (nres + hits + (size_t)k + 1) * sizeof(*res));
    if (!r) { rc = SQLITE_NOMEM; goto done; }
    res = r;
  }
  for (size_t i = 0; i < hits; i++) res[nres++].order = (i64)top.hits[i].block * x->cap + top.hits[i].slot;
  for (size_t i = 0; i < nres; i++) {
    int id = (int)(res[i].order / x->cap), slot = (int)(res[i].order % x->cap);
    rc = fx_read_vector(p, column, fx_first_chunk(x, id) + slot / p->chunk_size, slot % p->chunk_size, &blob, q + dim);
    if (rc != SQLITE_OK) goto done;
    res[i].distance = fx_distance(col, q + dim, q);
    res[i].rowid = x->side[id].rowids[slot];
  }

  if (x->fill_next < x->fill_end) {
    /* Rows that are not indexed yet: sqlite-vec's own scan over just their chunks. */
    i64 *r2 = NULL, n2 = 0;
    f32 *d2 = NULL;
    sqlite3_stmt *s = NULL;
    p->fx_first = fx_first_chunk(x, x->fill_next);
    p->fx_last = fx_first_chunk(x, x->fill_end) - 1;
    rc = vec0_chunks_iter(p, idxStr, argc, argv, &s);
    p->fx_first = p->fx_last = 0;
    if (rc == SQLITE_OK)
      rc = vec0Filter_knn_chunks_iter(p, s, (struct VectorColumnDefinition *)col, column, arrayRowidsIn, aMetadataIn, idxStr,
                                      argc, argv, queryVector, k, &r2, &d2, &n2);
    sqlite3_finalize(s);
    if (rc != SQLITE_OK) goto done;
    for (i64 i = 0; i < n2; i++) res[nres++] = (fx_result){d2[i], r2[i], INT64_MAX - n2 + i};
    sqlite3_free(r2);
    sqlite3_free(d2);
  }

  qsort(res, nres, sizeof(*res), fx_result_cmp);
  if (nres > (size_t)k) nres = (size_t)k;
  for (int i = 0; i < argc; i++) {
    if (idxStr[1 + i * 4] != VEC0_IDXSTR_KIND_KNN_DISTANCE_CONSTRAINT) continue;
    f32 target = (f32)sqlite3_value_double(argv[i]);
    int strict = idxStr[1 + i * 4 + 1] == VEC0_DISTANCE_CONSTRAINT_LT;
    size_t n = 0;
    while (n < nres && (strict ? res[n].distance < target : res[n].distance <= target)) n++;
    nres = n;
  }
  *out_rowids = sqlite3_malloc64((nres + 1) * sizeof(i64));
  *out_distances = sqlite3_malloc64((nres + 1) * sizeof(f32));
  if (!*out_rowids || !*out_distances) {
    sqlite3_free(*out_rowids);
    sqlite3_free(*out_distances);
    rc = SQLITE_NOMEM;
    goto done;
  }
  for (size_t i = 0; i < nres; i++) { (*out_rowids)[i] = res[i].rowid; (*out_distances)[i] = res[i].distance; }
  *out_used = (i64)nres;
  *handled = 1;
done:
  sqlite3_blob_close(blob);
  sqlite3_free(q);
  sqlite3_free(mask);
  sqlite3_free(parts);
  sqlite3_free(res);
  fx_topk_free(&top);
  fx_query_free(&fq);
  return rc;
}

/* swiftvec_index('table'), swiftvec_index('table', blocks): indexes rows that were stored before the index
** existed, creating it if needed, up to `blocks` blocks of about 1024 rows (default: all). Returns
** how many blocks remain. Searches are correct before, during and after. */
static void fx_vec_index(sqlite3_context *ctx, int argc, sqlite3_value **argv) {
  sqlite3 *db = sqlite3_context_db_handle(ctx);
  const char *name = (const char *)sqlite3_value_text(argv[0]);
  i64 n = argc > 1 ? sqlite3_value_int64(argv[1]) : INT64_MAX, left = 0;
  if (!name) { sqlite3_result_error(ctx, "swiftvec_index: a vec0 table name is needed", -1); return; }
  /* Connects the table if this connection has not used it yet. */
  sqlite3_stmt *s = NULL;
  char *z = sqlite3_mprintf("SELECT rowid FROM \"%w\" LIMIT 0", name);
  int rc = z ? sqlite3_prepare_v2(db, z, -1, &s, NULL) : SQLITE_NOMEM;
  sqlite3_free(z);
  vec0_vtab *p = rc == SQLITE_OK ? fx_find(sqlite3_user_data(ctx), name) : NULL;
  if (!p) {
    sqlite3_finalize(s);
    sqlite3_result_error(ctx, "swiftvec_index: no such vec0 table", -1);
    return;
  }
  /* One savepoint, so that a failure leaves nothing half done. */
  fx_index *x;
  int exists = 0;
  rc = fx_get(p, &x);
  if (rc == SQLITE_OK && x) {
    rc = sqlite3_exec(db, "SAVEPOINT fx_vec_index", NULL, NULL, NULL);
    if (rc == SQLITE_OK) {
      x->state = 0;
      rc = fx_flush(p);
      if (rc == SQLITE_OK) rc = fx_exists(p, &exists);
      if (rc == SQLITE_OK && !exists) rc = fx_create(p, x);
      if (rc == SQLITE_OK) rc = fx_write_state(p, x);
      if (rc == SQLITE_OK) rc = fx_fill(p, x, n, &left);
      if (rc != SQLITE_OK) sqlite3_exec(db, "ROLLBACK TO fx_vec_index", NULL, NULL, NULL);
      x->state = 0;
      fx_finalize(p);
      int brc = sqlite3_exec(db, "RELEASE fx_vec_index", NULL, NULL, NULL);
      if (rc == SQLITE_OK) rc = brc;
    }
  }
  sqlite3_finalize(s);
  if (rc != SQLITE_OK) sqlite3_result_error_code(ctx, rc);
  else sqlite3_result_int64(ctx, left);
}
