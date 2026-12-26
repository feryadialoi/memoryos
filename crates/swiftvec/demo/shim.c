/* Runs SQLite inside a web page: a VFS that has no files (the database is SQLite's own shared
** in-memory one, "file:/demo?vfs=memdb"), and two ways to open it:
**   demo_open(0)  stock sqlite-vec 0.1.9
**   demo_open(1)  the new engine
** Both connections read the same table from the same memory. */
#include "sqlite3.h"
#include <string.h>
#include <stdlib.h>
#include <math.h>
#include <time.h>
#include <unistd.h>

int stock_vec_init(sqlite3 *, char **, const void *);
int sqlite3_swiftvec_init(sqlite3 *, char **, const void *);

static int v_open(sqlite3_vfs *v, const char *n, sqlite3_file *f, int fl, int *o) { f->pMethods = 0; return SQLITE_CANTOPEN; }
static int v_delete(sqlite3_vfs *v, const char *n, int s) { return SQLITE_OK; }
static int v_access(sqlite3_vfs *v, const char *n, int f, int *out) { *out = 0; return SQLITE_OK; }
static int v_path(sqlite3_vfs *v, const char *n, int c, char *out) { sqlite3_snprintf(c, out, "%s", n); return SQLITE_OK; }
static int v_random(sqlite3_vfs *v, int n, char *out) { getentropy(out, n > 256 ? 256 : n); return n; }
static int v_sleep(sqlite3_vfs *v, int us) { return us; }
static int v_time(sqlite3_vfs *v, sqlite3_int64 *t) { *t = (sqlite3_int64)time(0) * 1000 + 210866760000000ll; return SQLITE_OK; }
static int v_timef(sqlite3_vfs *v, double *t) { *t = time(0) / 86400.0 + 2440587.5; return SQLITE_OK; }
static int v_err(sqlite3_vfs *v, int n, char *z) { return 0; }
static sqlite3_vfs vfs = {2, sizeof(sqlite3_file), 512, 0, "none", 0, v_open, v_delete, v_access, v_path,
                          0, 0, 0, 0, v_random, v_sleep, v_timef, v_err, v_time};
int sqlite3_os_init(void) { return sqlite3_vfs_register(&vfs, 1); }
int sqlite3_os_end(void) { return SQLITE_OK; }

sqlite3 *demo_open(int engine) {
  sqlite3 *db = 0;
  int rc = sqlite3_open_v2("file:/demo?vfs=memdb", &db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_URI, 0);
  if (rc == SQLITE_OK) rc = engine ? sqlite3_swiftvec_init(db, 0, 0) : stock_vec_init(db, 0, 0);
  return rc == SQLITE_OK ? db : 0;
}

/* The page ships each vector as 8-bit steps; the table gets length-1 floats, as MemoryOS stores. */
void demo_unpack(const signed char *c, int n, float *out) {
  double s = 0;
  for (int i = 0; i < n; i++) s += c[i] * c[i];
  float f = s > 0 ? (float)(1 / sqrt(s)) : 0;
  for (int i = 0; i < n; i++) out[i] = c[i] * f;
}
int demo_insert(sqlite3_stmt *st, const signed char *c, int n, const int *day, int dim, int first_id) {
  float *v = malloc(dim * 4);
  int rc = SQLITE_OK;
  for (int i = 0; i < n && rc == SQLITE_OK; i++) {
    demo_unpack(c + (size_t)i * dim, dim, v);
    sqlite3_bind_int64(st, 1, first_id + i);
    sqlite3_bind_blob(st, 2, v, dim * 4, SQLITE_STATIC);
    sqlite3_bind_int64(st, 3, day[i]);
    sqlite3_step(st);
    rc = sqlite3_reset(st);
  }
  free(v);
  return rc;
}
