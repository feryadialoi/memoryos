#include "fx_kernel.h"
#include <float.h>
#include <math.h>
#include <stdlib.h>
#include <string.h>

#if (defined(__x86_64__) || defined(_M_X64)) && (defined(__GNUC__) || defined(__clang__))
#define FX_X86 1
#include <immintrin.h>
#define FX_TARGET(x) __attribute__((target(x)))
#define FX_AVX512 FX_TARGET("avx512f,avx512bw,avx512dq,avx512vl,avx512vnni,avx2,fma")
#endif

#if defined(__GNUC__) || defined(__clang__)
#define FX_PREFETCH(p) __builtin_prefetch(p)
#else
#define FX_PREFETCH(p) ((void)(p))
#endif

/* Slack for float rounding in the bounds, relative to the magnitudes involved. */
#define FX_EPS 4e-6f

static int fx_portable = 0;
void fx_force_portable(int on) { fx_portable = on; }

static int has_avx512(void) {
#ifdef FX_X86
  static int state = -1;
  if (state < 0)
    state = __builtin_cpu_supports("avx512f") && __builtin_cpu_supports("avx512bw") &&
            __builtin_cpu_supports("avx512dq") && __builtin_cpu_supports("avx512vl") &&
            __builtin_cpu_supports("avx512vnni");
  return state && !fx_portable;
#else
  return 0;
#endif
}
const char *fx_isa(void) { return has_avx512() ? "avx512vnni" : "portable"; }

/* ---- small linear algebra ------------------------------------------------------------------- */

static float dot_c(const float *a, const float *b, int n) {
  float s[8] = {0};
  int i = 0;
  for (; i + 8 <= n; i += 8)
    for (int j = 0; j < 8; j++) s[j] += a[i + j] * b[i + j];
  for (; i < n; i++) s[0] += a[i] * b[i];
  return ((s[0] + s[1]) + (s[2] + s[3])) + ((s[4] + s[5]) + (s[6] + s[7]));
}
static void axpy_c(float *y, const float *x, float a, int n) {
  for (int i = 0; i < n; i++) y[i] += a * x[i];
}
#ifdef FX_X86
FX_AVX512 static float dot_512(const float *a, const float *b, int n) {
  __m512 s0 = _mm512_setzero_ps(), s1 = s0;
  int i = 0;
  for (; i + 32 <= n; i += 32) {
    s0 = _mm512_fmadd_ps(_mm512_loadu_ps(a + i), _mm512_loadu_ps(b + i), s0);
    s1 = _mm512_fmadd_ps(_mm512_loadu_ps(a + i + 16), _mm512_loadu_ps(b + i + 16), s1);
  }
  for (; i < n; i += 16) {
    __mmask16 m = n - i >= 16 ? 0xffff : (__mmask16)((1u << (n - i)) - 1);
    s0 = _mm512_fmadd_ps(_mm512_maskz_loadu_ps(m, a + i), _mm512_maskz_loadu_ps(m, b + i), s0);
  }
  return _mm512_reduce_add_ps(_mm512_add_ps(s0, s1));
}
FX_AVX512 static void axpy_512(float *y, const float *x, float a, int n) {
  __m512 va = _mm512_set1_ps(a);
  for (int i = 0; i < n; i += 16) {
    __mmask16 m = n - i >= 16 ? 0xffff : (__mmask16)((1u << (n - i)) - 1);
    _mm512_mask_storeu_ps(y + i, m, _mm512_fmadd_ps(va, _mm512_maskz_loadu_ps(m, x + i),
                                                    _mm512_maskz_loadu_ps(m, y + i)));
  }
}
#endif
static float fdot(const float *a, const float *b, int n) {
#ifdef FX_X86
  if (has_avx512()) return dot_512(a, b, n);
#endif
  return dot_c(a, b, n);
}
static void faxpy(float *y, const float *x, float a, int n) {
#ifdef FX_X86
  if (has_avx512()) { axpy_512(y, x, a, n); return; }
#endif
  axpy_c(y, x, a, n);
}
float fx_l2(const float *v, int n) { return sqrtf(fdot(v, v, n)); }

static uint64_t rng_next(uint64_t *s) { /* splitmix64 */
  uint64_t z = (*s += 0x9e3779b97f4a7c15ull);
  z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ull;
  z = (z ^ (z >> 27)) * 0x94d049bb133111ebull;
  return z ^ (z >> 31);
}
static float rng_gauss(uint64_t *s) {
  double u = (double)((rng_next(s) >> 11) + 1) / 9007199254740993.0;
  double v = (double)(rng_next(s) >> 11) / 9007199254740992.0;
  return (float)(sqrt(-2 * log(u)) * cos(6.283185307179586 * v));
}

/* Makes row i of m orthonormal to rows 0..i. Falls back to fresh random rows when degenerate. */
static void orthonormalise_row(float *m, int i, int dim, uint64_t *seed) {
  float *v = m + (size_t)i * dim;
  for (;;) {
    float before = fx_l2(v, dim);
    if (before > 1e-20f) {
      for (int j = 0; j < dim; j++) v[j] /= before;
      for (int pass = 0; pass < 3; pass++)
        for (int j = 0; j < i; j++) {
          const float *u = m + (size_t)j * dim;
          faxpy(v, u, -fdot(v, u, dim), dim);
        }
      float after = fx_l2(v, dim);
      if (after > 1e-3f) {
        for (int j = 0; j < dim; j++) v[j] /= after;
        float again = fx_l2(v, dim);
        for (int j = 0; j < dim; j++) v[j] /= again;
        return;
      }
    }
    for (int j = 0; j < dim; j++) v[j] = rng_gauss(seed);
  }
}

/* ---- training ------------------------------------------------------------------------------- */

/* Eigenvectors of the symmetric matrix a (n * n, destroyed), as the rows of a, with eigenvalues in
** d, unsorted. Householder reduction and implicit QL, after the public-domain EISPACK routines. */
static int eigh(double *a, int n, double *d) {
  double *e = malloc((size_t)n * sizeof(double));
  if (!e) return 1;
#define A(i, j) a[(size_t)(i) * n + (j)]
  for (int i = n - 1; i > 0; i--) {
    int l = i - 1;
    double h = 0, scale = 0;
    if (l > 0) for (int k = 0; k <= l; k++) scale += fabs(A(i, k));
    if (scale == 0) e[i] = A(i, l);
    else {
      for (int k = 0; k <= l; k++) { A(i, k) /= scale; h += A(i, k) * A(i, k); }
      double f = A(i, l), g = f >= 0 ? -sqrt(h) : sqrt(h);
      e[i] = scale * g;
      h -= f * g;
      A(i, l) = f - g;
      for (int j = 0; j <= l; j++) e[j] = 0;
      for (int j = 0; j <= l; j++) { /* e = A*u using the lower triangle, row by row */
        double u = A(i, j), s = 0;
        const double *r = &A(j, 0);
        const double *ui = &A(i, 0);
        for (int k = 0; k < j; k++) { s += r[k] * ui[k]; e[k] += r[k] * u; }
        e[j] += s + r[j] * u;
      }
      f = 0;
      for (int j = 0; j <= l; j++) { e[j] /= h; f += e[j] * A(i, j); }
      double hh = f / (h + h);
      for (int j = 0; j <= l; j++) e[j] -= hh * A(i, j);
      for (int j = 0; j <= l; j++) {
        double u = A(i, j), w = e[j];
        double *r = &A(j, 0);
        const double *ui = &A(i, 0);
        for (int k = 0; k <= j; k++) r[k] -= u * e[k] + w * ui[k];
      }
    }
    d[i] = h;
  }
  d[0] = e[0] = 0;
  /* Accumulate: afterwards the COLUMNS of a are the basis; worked on as rows below. */
  for (int i = 0; i < n; i++) {
    if (d[i] != 0) {
      double *g = e + 0; /* scratch is not available: compute per column block */
      (void)g;
      double *tmp = calloc((size_t)i + 1, sizeof(double));
      if (!tmp) { free(e); return 1; }
      for (int k = 0; k < i; k++) { double u = A(i, k); const double *r = &A(k, 0); for (int j = 0; j < i; j++) tmp[j] += u * r[j]; }
      for (int k = 0; k < i; k++) { double u = A(i, k) / d[i]; double *r = &A(k, 0); for (int j = 0; j < i; j++) r[j] -= tmp[j] * u; }
      free(tmp);
    }
    d[i] = A(i, i);
    A(i, i) = 1;
    for (int j = 0; j < i; j++) A(j, i) = A(i, j) = 0;
  }
  for (int i = 0; i < n; i++) for (int j = 0; j < i; j++) { double x = A(i, j); A(i, j) = A(j, i); A(j, i) = x; }
  /* Rows of a are now the basis vectors; QL rotates neighbouring rows. */
  for (int i = 1; i < n; i++) e[i - 1] = e[i];
  e[n - 1] = 0;
  for (int l = 0; l < n; l++) {
    for (int iter = 0; iter < 60; iter++) {
      int m = l;
      for (; m < n - 1; m++) {
        double dd = fabs(d[m]) + fabs(d[m + 1]);
        if (fabs(e[m]) <= 1e-15 * dd) break;
      }
      if (m == l) break;
      double g = (d[l + 1] - d[l]) / (2 * e[l]), r = hypot(g, 1);
      g = d[m] - d[l] + e[l] / (g + (g >= 0 ? r : -r));
      double s = 1, c = 1, p = 0;
      int i = m - 1;
      for (; i >= l; i--) {
        double f = s * e[i], b = c * e[i];
        r = hypot(f, g);
        e[i + 1] = r;
        if (r == 0) { d[i + 1] -= p; e[m] = 0; break; }
        s = f / r; c = g / r;
        g = d[i + 1] - p;
        r = (d[i] - g) * s + 2 * c * b;
        p = s * r;
        d[i + 1] = g + p;
        g = c * r - b;
        double *x = &A(i, 0), *y = &A(i + 1, 0);
        for (int k = 0; k < n; k++) { double t = y[k]; y[k] = s * x[k] + c * t; x[k] = c * x[k] - s * t; }
      }
      if (r == 0 && i >= l) continue;
      d[l] -= p;
      e[l] = g;
      e[m] = 0;
    }
  }
#undef A
  free(e);
  return 0;
}

void fx_transform_free(fx_transform *t) {
  free(t->mean); free(t->rot); free(t->step8);
  memset(t, 0, sizeof(*t));
}

/* Picks how many directions get a sign bit: fewer make the first pass cheaper, more make it reject
** more. Costs are measured on the sample, with sample vectors as queries. z: n * dim, strongest
** direction first. Any answer is correct; only speed depends on it. */
int fx_bits_override = 0;
static int choose_bits(const float *z, int n, int dim) {
  if (fx_bits_override) return fx_bits_override;
  int most = dim / 32 * 32, best = most, nq = n < 24 ? n : 24;
  if (n < 256) return most;
  double cost_best = 1e300;
  float *dist = malloc((size_t)n * 4), *zn = malloc((size_t)n * 8);
  if (!dist || !zn) { free(dist); free(zn); return most; }
  float *zt = zn + n;
  for (int i = 0; i < n; i++) zn[i] = fx_l2(z + (size_t)i * dim, dim);
  for (int m = most; m >= 64; m -= 32) {
    for (int i = 0; i < n; i++) zt[i] = fx_l2(z + (size_t)i * dim + m, dim - m);
    double survive = 0;
    for (int a = 0; a < nq; a++) {
      int qi = (int)((int64_t)a * n / nq);
      const float *q = z + (size_t)qi * dim;
      float near = FLT_MAX;
      for (int i = 0; i < n; i++) {
        if (i == qi) { dist[i] = FLT_MAX; continue; }
        dist[i] = zn[i] * zn[i] + zn[qi] * zn[qi] - 2 * fdot(q, z + (size_t)i * dim, dim);
        if (dist[i] < near) near = dist[i];
      }
      float hq = sqrtf(fmaxf(zn[qi] * zn[qi] - zt[qi] * zt[qi], 0));
      for (int i = 0; i < n; i++) {
        if (i == qi) continue;
        float hx = sqrtf(fmaxf(zn[i] * zn[i] - zt[i] * zt[i], 0));
        float err = 2 * (hq * hx * 0.76f * FX_Z / sqrtf((float)m) + zt[i] * zt[qi]);
        /* the bound sits err below an estimate that itself scatters: half of it is typical */
        survive += dist[i] - err <= near;
      }
    }
    survive /= (double)nq * n;
    double cost = (m / 8 + 6) + survive * dim * 1.5;
    if (cost < cost_best) { cost_best = cost; best = m; }
  }
  free(dist); free(zn);
  return best;
}

int fx_transform_train(fx_transform *t, int dim, const float *sample, int n, uint64_t seed) {
  memset(t, 0, sizeof(*t));
  if (dim < 32 || n < 1) return -1;
  t->dim = dim;
  t->mean = calloc(dim, 4);
  t->rot = malloc((size_t)dim * dim * 4);
  t->step8 = malloc((size_t)dim * 4);
  double *acc = calloc(dim, sizeof(double)), *ev = malloc(dim * sizeof(double));
  double *cov = calloc((size_t)dim * dim, sizeof(double));
  float *c = malloc((size_t)n * dim * 4), *z = malloc((size_t)n * dim * 4);
  float *pc = malloc((size_t)dim * dim * 4), *fc = calloc((size_t)dim * dim, 4);
  int *order = malloc(dim * sizeof(int));
  int rc = 1;
  if (!t->mean || !t->rot || !t->step8 || !acc || !ev || !cov || !c || !z || !pc || !fc || !order) goto done;
  for (int i = 0; i < n; i++)
    for (int j = 0; j < dim; j++) acc[j] += sample[(size_t)i * dim + j];
  for (int j = 0; j < dim; j++) t->mean[j] = (float)(acc[j] / n);
  for (int i = 0; i < n; i++) {
    float *x = c + (size_t)i * dim;
    for (int j = 0; j < dim; j++) x[j] = sample[(size_t)i * dim + j] - t->mean[j];
    for (int j = 0; j < dim; j++) faxpy(fc + (size_t)j * dim, x, x[j], j + 1);
  }
  for (int i = 0; i < dim; i++) for (int j = 0; j <= i; j++) cov[(size_t)i * dim + j] = cov[(size_t)j * dim + i] = fc[(size_t)i * dim + j] / n;
  if (eigh(cov, dim, ev)) goto done;
  for (int j = 0; j < dim; j++) {
    int i = j;
    while (i > 0 && ev[order[i - 1]] < ev[j]) { order[i] = order[i - 1]; i--; }
    order[i] = j;
  }
  for (int j = 0; j < dim; j++) {
    for (int i = 0; i < dim; i++) pc[(size_t)j * dim + i] = (float)cov[(size_t)order[j] * dim + i];
    orthonormalise_row(pc, j, dim, &seed);
  }
  int nz = n > 2048 ? 2048 : n;
  for (int i = 0; i < nz; i++)
    for (int j = 0; j < dim; j++)
      z[(size_t)i * dim + j] = fdot(c + (size_t)(int)((int64_t)i * n / nz) * dim, pc + (size_t)j * dim, dim);
  t->bits = choose_bits(z, nz, dim);

  /* A random basis of the kept space. */
  memset(t->rot, 0, (size_t)dim * dim * 4);
  for (int i = 0; i < t->bits; i++) {
    for (int j = 0; j < t->bits; j++) faxpy(t->rot + (size_t)i * dim, pc + (size_t)j * dim, rng_gauss(&seed), dim);
    orthonormalise_row(t->rot, i, dim, &seed);
  }
  for (int i = t->bits; i < dim; i++) {
    memcpy(t->rot + (size_t)i * dim, pc + (size_t)i * dim, (size_t)dim * 4);
    orthonormalise_row(t->rot, i, dim, &seed);
  }
  for (int j = 0; j < dim; j++) {
    double s = 0;
    for (int i = 0; i < nz; i++) {
      double y = fdot(c + (size_t)(int)((int64_t)i * n / nz) * dim, t->rot + (size_t)j * dim, dim);
      s += y * y;
    }
    t->step8[j] = ((float)sqrt(s / nz) + 1e-12f) * (9.0f / 254);
  }
  rc = 0;
done:
  free(acc); free(ev); free(cov); free(c); free(z); free(pc); free(fc); free(order);
  if (rc) fx_transform_free(t);
  return rc;
}

static void rotate(const fx_transform *t, const float *x, float *tmp, float *y) {
  int d = t->dim;
  for (int j = 0; j < d; j++) tmp[j] = x[j] - t->mean[j];
  for (int j = 0; j < d; j++) y[j] = fdot(tmp, t->rot + (size_t)j * d, d);
}

void fx_encode(const fx_transform *t, const float *x, float *tmp, uint8_t *row) {
  int d = t->dim;
  float *y = tmp + d;
  rotate(t, x, tmp, y);
  double n2 = 0, e2 = 0;
  for (int j = 0; j < d; j++) {
    float c = rintf(y[j] / t->step8[j]);
    c = c > 127 ? 127 : c < -127 ? -127 : c;
    ((int8_t *)row)[j] = (int8_t)c;
    double e = (double)y[j] - (double)c * t->step8[j];
    e2 += e * e;
    n2 += (double)y[j] * y[j];
  }
  float out[2] = {(float)n2, (float)(sqrt(e2) * (1 + 1e-6)) + FX_EPS * (float)sqrt(n2)};
  memcpy(row + d, out, 8);
}

/* ---- blocks --------------------------------------------------------------------------------- */

static size_t up64(size_t n) { return (n + 63) & ~(size_t)63; }
size_t fx_block_bytes(int cap, const fx_transform *t) {
  return (size_t)cap / FX_GROUP * FX_GROUP_BYTES(t->bits) + up64((size_t)cap * t->dim) + 2 * up64((size_t)cap * 4);
}
void fx_block_init(fx_block *b, void *mem, int cap, const fx_transform *t) {
  uint8_t *p = mem;
  memset(b, 0, sizeof(*b));
  b->cap = cap;
  b->dim = t->dim;
  b->bits = t->bits;
  b->head = p; p += (size_t)cap / FX_GROUP * FX_GROUP_BYTES(t->bits);
  b->full = (int8_t *)p; p += up64((size_t)cap * t->dim);
  b->norm2 = (float *)p; p += up64((size_t)cap * 4);
  b->err8 = (float *)p;
}

/* Bytes of a group's numbers, after its sign bits: |y|^2 (u16), then the estimator's factor, its
** error and the norm of the weak directions (u8 each). */
#define K_N 0
#define K_F 64
#define K_E 96
#define K_T 128

typedef struct side { float n2, f, e, t; } side;

static void side_numbers(const fx_transform *t, const int8_t *c, float n2, float e8, side *o) {
  int m = t->bits, d = t->dim;
  /* One step for all kept dimensions would do; they differ slightly, so decode exactly. */
  float s1 = 0, h2 = 0;
  for (int j = 0; j < m; j++) {
    float y = c[j] * t->step8[j];
    s1 += fabsf(y);
    h2 += y * y;
  }
  float t2 = 0;
  for (int j = m; j < d; j++) {
    float y = c[j] * t->step8[j];
    t2 += y * y;
  }
  float slack = FX_EPS * sqrtf(n2);
  o->n2 = n2;
  o->f = s1 > 0 ? h2 / s1 : 0;
  /* with rho = s1 / (sqrt(m) |y|): |y| sqrt(1/rho^2 - 1) = sqrt(m h2^2 / s1^2 - h2) */
  float perp2 = m * o->f * o->f - h2;
  o->e = (perp2 > 0 ? sqrtf(perp2) : 0) * (FX_Z / sqrtf((float)(m - 1))) * (1 + 1e-5f) + slack;
  /* e8 is orthogonal to nothing in particular: charge it in full, against the whole query */
  o->t = sqrtf(t2) * (1 + 1e-5f) + slack;
  (void)e8;
}

void fx_block_load(fx_block *b, const fx_transform *t, const uint8_t *rows, const uint8_t *live) {
  int d = b->dim, m = b->bits;
  float nlo = FLT_MAX, nhi = 0, flo = FLT_MAX, fhi = 0, emax = 0, tmax = 0, e8max = 0;
  side *s = malloc((size_t)b->cap * sizeof(side));
  side one;
  for (int i = 0; i < b->cap; i++) {
    if (!(live[i >> 3] >> (i & 7) & 1)) {
      memset(b->full + (size_t)i * d, 0, d);
      b->norm2[i] = b->err8[i] = 0;
      if (s) memset(&s[i], 0, sizeof(side));
      continue;
    }
    const uint8_t *row = rows + (size_t)i * FX_ROW_BYTES(d);
    memcpy(b->full + (size_t)i * d, row, d);
    memcpy(&b->norm2[i], row + d, 4);
    memcpy(&b->err8[i], row + d + 4, 4);
    side *p = s ? &s[i] : &one;
    side_numbers(t, (const int8_t *)row, b->norm2[i], b->err8[i], p);
    nlo = fminf(nlo, p->n2); nhi = fmaxf(nhi, p->n2);
    flo = fminf(flo, p->f); fhi = fmaxf(fhi, p->f);
    emax = fmaxf(emax, p->e); tmax = fmaxf(tmax, p->t);
    e8max = fmaxf(e8max, b->err8[i]);
  }
  if (nlo > nhi) nlo = nhi = flo = fhi = 0;
  b->n0 = nlo;
  b->nstep = (nhi - nlo) / 65535.0f;
  b->f0 = flo;
  b->fstep = (fhi - flo) / 255.0f;
  /* The factor is rounded to the nearest step; |sum(sign * r)| <= sqrt(m) * |r|. */
  float fslack = (b->fstep * 0.5f + fhi * 1e-6f) * sqrtf((float)m) * (1 + 1e-5f);
  b->estep = (emax + fslack) / 255.0f * (1 + 1e-5f) + 1e-30f;
  b->tstep = tmax / 255.0f * (1 + 1e-5f) + 1e-30f;
  b->e8max = e8max;
  memset(b->head, 0, (size_t)b->cap / FX_GROUP * FX_GROUP_BYTES(m));
  for (int i = 0; i < b->cap; i++) {
    if (!(live[i >> 3] >> (i & 7) & 1)) continue;
    const int8_t *c = b->full + (size_t)i * d;
    side *p = s ? &s[i] : &one;
    if (!s) side_numbers(t, c, b->norm2[i], b->err8[i], p);
    uint8_t *g = b->head + (size_t)(i / FX_GROUP) * FX_GROUP_BYTES(m);
    int lane = i % FX_GROUP;
    /* Table u = 4 dimensions. Tables 2v and 2v+1 share 32 bytes: low and high nibble. */
    for (int u = 0; u < m / 4; u++) {
      unsigned nib = (c[u * 4] >= 0) | (c[u * 4 + 1] >= 0) << 1 | (c[u * 4 + 2] >= 0) << 2 | (c[u * 4 + 3] >= 0) << 3;
      g[(u / 2) * 32 + lane] |= (uint8_t)(u & 1 ? nib << 4 : nib);
    }
    uint8_t *k = g + (size_t)m / 8 * FX_GROUP;
    float nq = b->nstep > 0 ? floorf((p->n2 - nlo) / b->nstep) - 1 : 0;
    ((uint16_t *)(k + K_N))[lane] = (uint16_t)(nq < 0 ? 0 : nq > 65535 ? 65535 : nq);
    float fq = b->fstep > 0 ? rintf((p->f - flo) / b->fstep) : 0;
    k[K_F + lane] = (uint8_t)(fq < 0 ? 0 : fq > 255 ? 255 : fq);
    float eq = ceilf((p->e + fslack) / b->estep), tq = ceilf(p->t / b->tstep);
    k[K_E + lane] = (uint8_t)(eq > 255 ? 255 : eq);
    k[K_T + lane] = (uint8_t)(tq > 255 ? 255 : tq);
  }
  free(s);
}

/* ---- queries -------------------------------------------------------------------------------- */

void fx_query_free(fx_query *q) { free(q->r); free(q->w8); free(q->lut); memset(q, 0, sizeof(*q)); }

int fx_query_init(fx_query *q, const fx_transform *t, const float *x) {
  int d = t->dim;
  memset(q, 0, sizeof(*q));
  q->t = t;
  q->r = malloc((size_t)d * 4 * 2);
  q->w8 = calloc(((size_t)d + 63) & ~(size_t)63, 2);
  q->lut = malloc((size_t)t->bits * 4);
  if (!q->r || !q->w8 || !q->lut) { fx_query_free(q); return 1; }
  rotate(t, x, q->r + d, q->r);
  q->head_norm = fx_l2(q->r, t->bits) * (1 + 1e-6f);
  q->tail_norm = fx_l2(q->r + t->bits, d - t->bits) * (1 + 1e-6f);
  q->norm2 = fdot(q->r, q->r, d);
  q->norm = sqrtf(q->norm2) * (1 + 1e-6f);

  /* Tables of sum(+-r) over 4 dimensions, rounded to 8 bits with one common scale. */
  int nt = t->bits / 4;
  float widest = 0, low = 0;
  for (int u = 0; u < nt; u++) {
    const float *r = q->r + u * 4;
    float a = fabsf(r[0]) + fabsf(r[1]) + fabsf(r[2]) + fabsf(r[3]);
    widest = fmaxf(widest, a);
    low -= a;
  }
  q->lut_scale = 2 * widest / 255 + 1e-30f;
  q->lut_bias = low;
  float lut_err = 0;
  for (int u = 0; u < nt; u++) {
    const float *r = q->r + u * 4;
    float a = fabsf(r[0]) + fabsf(r[1]) + fabsf(r[2]) + fabsf(r[3]), worst = 0;
    for (int v = 0; v < 16; v++) {
      float x = a + (v & 1 ? r[0] : -r[0]) + (v & 2 ? r[1] : -r[1]) + (v & 4 ? r[2] : -r[2]) + (v & 8 ? r[3] : -r[3]);
      float code = rintf(x / q->lut_scale);
      code = code > 255 ? 255 : code < 0 ? 0 : code;
      q->lut[u * 16 + v] = (uint8_t)code;
      worst = fmaxf(worst, fabsf(x - code * q->lut_scale));
    }
    lut_err += worst;
  }
  q->lut_err = lut_err * (1 + 1e-5f) + FX_EPS * -low;

  /* r . decoded8 = s8 * sum(w8 * code), off by at most err8 */
  float m = 0;
  for (int j = 0; j < d; j++) m = fmaxf(m, fabsf(q->r[j] * t->step8[j]));
  /* dim * 127 * 2047 stays far inside int32 up to 8192 dimensions */
  q->s8 = m / 2047 + 1e-30f;
  double err = 0;
  for (int j = 0; j < d; j++) {
    float v = q->r[j] * t->step8[j];
    q->w8[j] = (int16_t)rintf(v / q->s8);
    /* The error meets a code of at most 127, but codes are spread like the data: use the norm. */
    double e = (double)v - (double)q->w8[j] * q->s8;
    err += (e / t->step8[j]) * (e / t->step8[j]);
  }
  q->err8 = (float)sqrt(err) * (1 + 1e-5f) + FX_EPS * q->norm; /* times |decoded y| */
  return 0;
}

/* ---- candidates ----------------------------------------------------------------------------- */

int fx_topk_init(fx_topk *k, int n, const fx_query *q, const fx_block *blocks) {
  memset(k, 0, sizeof(*k));
  k->q = q;
  k->blocks = blocks;
  k->capcands = 8192;
  k->cands = malloc(k->capcands * sizeof(fx_cand));
  k->k = n;
  k->bound = FLT_MAX;
  k->caphits = 1024 + (size_t)n * 4;
  k->heap = malloc((size_t)n * 4);
  k->hits = malloc(k->caphits * sizeof(fx_hit));
  if (!k->heap || !k->hits || !k->cands) { fx_topk_free(k); return 1; }
  return 0;
}
static size_t drop_hits(fx_topk *k);
void fx_topk_free(fx_topk *k) { free(k->cands); free(k->heap); free(k->hits); memset(k, 0, sizeof(*k)); }

static void topk_add(fx_topk *k, float lb, float ub, int block, int slot) {
  if (lb > k->bound) return;
  if (k->nhits == k->caphits) {
    drop_hits(k);
    if (k->nhits * 2 > k->caphits) {
      fx_hit *h = realloc(k->hits, k->caphits * 2 * sizeof(fx_hit));
      if (!h) { k->oom = 1; return; }
      k->hits = h;
      k->caphits *= 2;
    }
  }
  k->hits[k->nhits++] = (fx_hit){lb, ub, block, slot};
  float *h = k->heap; /* max-heap of the k smallest upper bounds */
  int i;
  if (k->nheap < k->k) {
    i = k->nheap++;
    while (i > 0 && h[(i - 1) / 2] < ub) { h[i] = h[(i - 1) / 2]; i = (i - 1) / 2; }
    h[i] = ub;
    if (k->nheap == k->k) k->bound = h[0];
  } else if (ub < h[0]) {
    i = 0;
    for (;;) {
      int c = 2 * i + 1;
      if (c >= k->nheap) break;
      if (c + 1 < k->nheap && h[c + 1] > h[c]) c++;
      if (h[c] <= ub) break;
      h[i] = h[c];
      i = c;
    }
    h[i] = ub;
    k->bound = h[0];
  }
}
static size_t drop_hits(fx_topk *k) {
  size_t n = 0;
  for (size_t i = 0; i < k->nhits; i++)
    if (k->hits[i].lb <= k->bound) k->hits[n++] = k->hits[i];
  return k->nhits = n;
}

/* ---- scanning ------------------------------------------------------------------------------- */

static int32_t dot8_c(const int8_t *c, const int16_t *w, int d) {
  int32_t s = 0;
  for (int j = 0; j < d; j++) s += (int32_t)c[j] * w[j];
  return s;
}
#ifdef FX_X86
FX_AVX512 static int32_t dot8_512(const int8_t *c, const int16_t *w, int d) {
  __m512i s = _mm512_setzero_si512();
  int j = 0;
  for (; j + 32 <= d; j += 32)
    s = _mm512_dpwssd_epi32(s, _mm512_cvtepi8_epi16(_mm256_loadu_si256((const void *)(c + j))),
                            _mm512_loadu_si512(w + j));
  if (j < d) {
    __mmask32 m = (__mmask32)((1ull << (d - j)) - 1);
    s = _mm512_dpwssd_epi32(s, _mm512_cvtepi8_epi16(_mm256_maskz_loadu_epi8(m, c + j)),
                            _mm512_loadu_si512(w + j));
  }
  return _mm512_reduce_add_epi32(s);
}
#endif

/* The second look: 8-bit codes of every dimension. */
static void look2(fx_topk *k, const fx_cand *c, size_t n) {
  const fx_query *q = k->q;
  k->n_stage2 += n;
  for (size_t i = 0; i < n; i++) {
    if (i + 6 < n) {
      const fx_block *f = &k->blocks[c[i + 6].block];
      const char *p = (const char *)f->full + (size_t)c[i + 6].slot * f->dim;
      for (int o = 0; o < f->dim; o += 64) FX_PREFETCH(p + o);
    }
    if (c[i].lb > k->bound) continue;
    const fx_block *b = &k->blocks[c[i].block];
    int s = c[i].slot, d = b->dim;
    const int8_t *code = b->full + (size_t)s * d;
    int32_t dot;
#ifdef FX_X86
    if (has_avx512()) dot = dot8_512(code, q->w8, d);
    else
#endif
      dot = dot8_c(code, q->w8, d);
    float n2 = b->norm2[s];
    float est = q->norm2 + n2 - 2 * (q->s8 * (float)dot);
    float err = 2 * (q->norm * b->err8[s] + q->err8 * (sqrtf(n2) + b->err8[s])) +
                FX_EPS * (q->norm2 + n2);
    topk_add(k, est - err, est + err, c[i].block, s);
  }
}

#define BEST 128
/* Looks at the most promising candidates first, then drops those the tighter bound rules out. */
static void examine_best(fx_topk *k) {
  fx_cand *c = k->cands;
  size_t n = k->ncands, m = BEST;
  if (n <= 2 * m) { look2(k, c, n); k->ncands = 0; return; }
  /* quickselect: the m smallest lower bounds to the front */
  size_t lo = 0, hi = n - 1;
  while (lo < hi) {
    float p = c[lo + (hi - lo) / 2].lb;
    size_t i = lo, j = hi;
    for (;;) {
      while (c[i].lb < p) i++;
      while (c[j].lb > p) j--;
      if (i >= j) break;
      fx_cand x = c[i]; c[i++] = c[j]; c[j--] = x;
    }
    if (m <= j) hi = j; else if (m > j + 1) lo = j + 1; else break;
  }
  look2(k, c, m);
  size_t w = 0;
  for (size_t i = m; i < n; i++) if (c[i].lb <= k->bound) c[w++] = c[i];
  k->ncands = w;
}
static void make_room(fx_topk *k) {
  examine_best(k);
  if (k->ncands * 4 > k->capcands * 3) {
    if (k->capcands < (size_t)1 << 20) {
      fx_cand *c = realloc(k->cands, k->capcands * 2 * sizeof(fx_cand));
      if (c) { k->cands = c; k->capcands *= 2; return; }
    }
    look2(k, k->cands, k->ncands);
    k->ncands = 0;
  }
}
size_t fx_topk_finish(fx_topk *k) {
  float before = FLT_MAX;
  while (k->ncands) {
    before = k->bound;
    examine_best(k);
    /* The bound has settled: everything left needs its look, in memory order. */
    if (k->bound == before && k->ncands) { look2(k, k->cands, k->ncands); k->ncands = 0; }
  }
  return drop_hits(k);
}

typedef struct head_const { float base, sf, f0, fs, e, t; } head_const;
/* lower bound = base + n * nstep - (sf * sum + bias) * 2 * factor - e * E - t * T */

static uint32_t group_c(const fx_query *q, const fx_block *b, const uint8_t *g, const head_const *h,
                        float bound, float *lbs) {
  const uint8_t *k = g + (size_t)b->bits / 8 * FX_GROUP;
  uint32_t m = 0;
  for (int i = 0; i < FX_GROUP; i++) {
    unsigned s = 0;
    for (int v = 0; v < b->bits / 8; v++) {
      uint8_t p = g[v * 32 + i];
      s += q->lut[v * 32 + (p & 15)] + q->lut[v * 32 + 16 + (p >> 4)];
    }
    float dot = (float)s * q->lut_scale + q->lut_bias;
    float lb = h->base + ((const uint16_t *)(k + K_N))[i] * b->nstep - dot * (h->f0 + h->fs * k[K_F + i]) -
               h->e * k[K_E + i] - h->t * k[K_T + i];
    lbs[i] = lb;
    m |= (uint32_t)(lb <= bound) << i;
  }
  return m;
}
#ifdef FX_X86
FX_AVX512 static __mmask16 bound_512(__m256i sum, const uint8_t *k, int hi, const fx_query *q,
                                     const fx_block *b, const head_const *h, __m512 bound, float *lbs) {
  __m512 dot = _mm512_fmadd_ps(_mm512_cvtepi32_ps(_mm512_cvtepu16_epi32(sum)), _mm512_set1_ps(q->lut_scale),
                               _mm512_set1_ps(q->lut_bias));
#define U8(o) _mm512_cvtepi32_ps(_mm512_cvtepu8_epi32(_mm_load_si128((const void *)(k + (o) + hi * 16))))
  __m512 n = _mm512_cvtepi32_ps(_mm512_cvtepu16_epi32(_mm256_load_si256((const void *)(k + K_N + hi * 32))));
  __m512 lb = _mm512_fmadd_ps(n, _mm512_set1_ps(b->nstep), _mm512_set1_ps(h->base));
  __m512 f = _mm512_fmadd_ps(U8(K_F), _mm512_set1_ps(h->fs), _mm512_set1_ps(h->f0));
  lb = _mm512_fnmadd_ps(dot, f, lb);
  lb = _mm512_fnmadd_ps(U8(K_E), _mm512_set1_ps(h->e), lb);
  lb = _mm512_fnmadd_ps(U8(K_T), _mm512_set1_ps(h->t), lb);
#undef U8
  _mm512_storeu_ps(lbs + hi * 16, lb);
  return _mm512_cmp_ps_mask(lb, bound, _CMP_LE_OQ);
}
FX_AVX512 static uint32_t group_512(const fx_query *q, const fx_block *b, const uint8_t *g,
                                    const head_const *h, float bound, float *lbs) {
  const __m512i nib = _mm512_set1_epi8(15);
  /* a0/a1: 16-bit sums where the odd byte of each pair still carries the even one's overflow */
  __m512i a0 = _mm512_setzero_si512(), a1 = a0, a2 = a0, a3 = a0;
  int nb = b->bits / 8, v = 0;
  for (; v + 2 <= nb; v += 2) {
    __m512i c = _mm512_loadu_si512(g + v * 32);
    __m512i l = _mm512_loadu_si512(q->lut + v * 32); /* tables 2v, 2v+1, 2v+2, 2v+3 */
    __m512i lo = _mm512_shuffle_epi8(_mm512_shuffle_i64x2(l, l, 0xA0), _mm512_and_si512(c, nib));
    __m512i hi = _mm512_shuffle_epi8(_mm512_shuffle_i64x2(l, l, 0xF5), _mm512_and_si512(_mm512_srli_epi16(c, 4), nib));
    a0 = _mm512_add_epi16(a0, lo);
    a1 = _mm512_add_epi16(a1, _mm512_srli_epi16(lo, 8));
    a2 = _mm512_add_epi16(a2, hi);
    a3 = _mm512_add_epi16(a3, _mm512_srli_epi16(hi, 8));
  }
  a0 = _mm512_add_epi16(a0, a2);
  a1 = _mm512_add_epi16(a1, a3);
  a0 = _mm512_sub_epi16(a0, _mm512_slli_epi16(a1, 8)); /* even bytes only */
  __m256i even = _mm256_add_epi16(_mm512_castsi512_si256(a0), _mm512_extracti64x4_epi64(a0, 1));
  __m256i odd = _mm256_add_epi16(_mm512_castsi512_si256(a1), _mm512_extracti64x4_epi64(a1, 1));
  __m256i lo = _mm256_unpacklo_epi16(even, odd), hi = _mm256_unpackhi_epi16(even, odd);
  __m256i s0 = _mm256_permute2x128_si256(lo, hi, 0x20), s1 = _mm256_permute2x128_si256(lo, hi, 0x31);
  const uint8_t *k = g + (size_t)b->bits / 8 * FX_GROUP;
  __m512 bd = _mm512_set1_ps(bound);
  return bound_512(s0, k, 0, q, b, h, bd, lbs) | (uint32_t)bound_512(s1, k, 1, q, b, h, bd, lbs) << 16;
}
#endif

void fx_scan(fx_topk *k, int id, const uint8_t *mask) {
  const fx_query *q = k->q;
  const fx_block *b = &k->blocks[id];
  head_const h;
  float n0 = b->n0 * (1 - FX_EPS), fmax = b->f0 + 255 * b->fstep;
  h.base = q->norm2 * (1 - 2 * FX_EPS) + n0 - 2 * (q->lut_err * fmax + q->norm * b->e8max) -
           FX_EPS * (n0 + 65535 * b->nstep);
  h.f0 = 2 * b->f0;
  h.fs = 2 * b->fstep;
  h.e = 2 * q->head_norm * b->estep;
  h.t = 2 * q->tail_norm * b->tstep;
  size_t gb = FX_GROUP_BYTES(b->bits);
  float lbs[FX_GROUP];
  for (int i = 0; i < b->cap / FX_GROUP; i++) {
    const uint8_t *lp = mask + i * 4;
    uint32_t live = lp[0] | (uint32_t)lp[1] << 8 | (uint32_t)lp[2] << 16 | (uint32_t)lp[3] << 24;
    if (!live) continue;
    const uint8_t *g = b->head + (size_t)i * gb;
#ifdef FX_X86
    if (has_avx512()) live &= group_512(q, b, g, &h, k->bound, lbs);
    else
#endif
      live &= group_c(q, b, g, &h, k->bound, lbs);
    if (!live) continue;
    if (k->ncands + FX_GROUP > k->capcands) make_room(k);
    fx_cand *c = k->cands + k->ncands;
#if defined(__GNUC__) || defined(__clang__)
    for (; live; live &= live - 1) {
      int s = __builtin_ctz(live);
      *c++ = (fx_cand){lbs[s], id, i * FX_GROUP + s};
    }
#else
    for (int s = 0; live; s++, live >>= 1) if (live & 1) *c++ = (fx_cand){lbs[s], id, i * FX_GROUP + s};
#endif
    k->ncands = (size_t)(c - k->cands);
  }
  /* A bound is needed as early as possible. */
  if (k->nheap < k->k && k->ncands >= BEST) examine_best(k);
}
