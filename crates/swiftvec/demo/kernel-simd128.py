"""Adds the WebAssembly simd128 path to a copy of fx_kernel.c: python kernel-simd128.py in.c out.c"""
import sys
s = open(sys.argv[1]).read()

def after(mark, add, count=1):
    global s
    assert s.count(mark) == count, (mark, s.count(mark))
    s = s.replace(mark, mark + add)

def swap(old, new):
    global s
    assert s.count(old) == 1, (old, s.count(old))
    s = s.replace(old, new)

swap('#if defined(__GNUC__) || defined(__clang__)\n#define FX_PREFETCH',
     '#ifdef __wasm_simd128__\n#define FX_WASM 1\n#include <wasm_simd128.h>\n#endif\n\n'
     '#if defined(__GNUC__) || defined(__clang__)\n#define FX_PREFETCH')
swap('const char *fx_isa(void) { return has_avx512()',
     '#ifdef FX_WASM\nconst char *fx_isa(void) { return fx_portable ? "portable" : "simd128"; }\n#else\n'
     'const char *fx_isa(void) { return has_avx512()')
i = s.index('\n', s.index('const char *fx_isa(void) { return has_avx512()'))
s = s[:i] + '\n#endif' + s[i:]

swap('/* The second look: 8-bit codes of every dimension. */', '''#ifdef FX_WASM
static int32_t dot8_wasm(const int8_t *c, const int16_t *w, int d) {
  v128_t s0 = wasm_i32x4_splat(0), s1 = s0;
  int j = 0;
  for (; j + 16 <= d; j += 16) {
    v128_t v = wasm_v128_load(c + j);
    s0 = wasm_i32x4_add(s0, wasm_i32x4_dot_i16x8(wasm_i16x8_extend_low_i8x16(v), wasm_v128_load(w + j)));
    s1 = wasm_i32x4_add(s1, wasm_i32x4_dot_i16x8(wasm_i16x8_extend_high_i8x16(v), wasm_v128_load(w + j + 8)));
  }
  s0 = wasm_i32x4_add(s0, s1);
  int32_t s = wasm_i32x4_extract_lane(s0, 0) + wasm_i32x4_extract_lane(s0, 1) +
              wasm_i32x4_extract_lane(s0, 2) + wasm_i32x4_extract_lane(s0, 3);
  for (; j < d; j++) s += (int32_t)c[j] * w[j];
  return s;
}
#endif

/* The second look: 8-bit codes of every dimension. */''')
swap('''    if (has_avx512()) dot = dot8_512(code, q->w8, d);
    else
#endif
''', '''    if (has_avx512()) dot = dot8_512(code, q->w8, d);
    else
#endif
#ifdef FX_WASM
    if (!fx_portable) dot = dot8_wasm(code, q->w8, d);
    else
#endif
''')
swap('void fx_scan(fx_topk *k, int id,', '''#ifdef FX_WASM
static uint32_t group_wasm(const fx_query *q, const fx_block *b, const uint8_t *g,
                           const head_const *h, float bound, float *lbs) {
  const v128_t nib = wasm_i8x16_splat(15), bd = wasm_f32x4_splat(bound);
  const uint8_t *k = g + (size_t)b->bits / 8 * FX_GROUP;
  int nb = b->bits / 8;
  uint32_t m = 0;
  for (int half = 0; half < 2; half++) {
    v128_t w[4] = {wasm_i32x4_splat(0), wasm_i32x4_splat(0), wasm_i32x4_splat(0), wasm_i32x4_splat(0)};
    /* 16-bit sums hold 256 tables at most: 256 * 255 < 65536. */
    for (int v = 0; v < nb;) {
      int stop = v + 128 < nb ? v + 128 : nb;
      v128_t a = wasm_i16x8_splat(0), o = a;
      for (; v < stop; v++) {
        v128_t c = wasm_v128_load(g + v * 32 + half * 16);
        v128_t lo = wasm_i8x16_swizzle(wasm_v128_load(q->lut + v * 32), wasm_v128_and(c, nib));
        v128_t hi = wasm_i8x16_swizzle(wasm_v128_load(q->lut + v * 32 + 16), wasm_u8x16_shr(c, 4));
        /* a gathers even + 256 * odd, modulo 65536; o the odd bytes alone */
        a = wasm_i16x8_add(a, wasm_i16x8_add(lo, hi));
        o = wasm_i16x8_add(o, wasm_i16x8_add(wasm_u16x8_shr(lo, 8), wasm_u16x8_shr(hi, 8)));
      }
      a = wasm_i16x8_sub(a, wasm_i16x8_shl(o, 8));
      v128_t s0 = wasm_i16x8_shuffle(a, o, 0, 8, 1, 9, 2, 10, 3, 11);
      v128_t s1 = wasm_i16x8_shuffle(a, o, 4, 12, 5, 13, 6, 14, 7, 15);
      w[0] = wasm_i32x4_add(w[0], wasm_u32x4_extend_low_u16x8(s0));
      w[1] = wasm_i32x4_add(w[1], wasm_u32x4_extend_high_u16x8(s0));
      w[2] = wasm_i32x4_add(w[2], wasm_u32x4_extend_low_u16x8(s1));
      w[3] = wasm_i32x4_add(w[3], wasm_u32x4_extend_high_u16x8(s1));
    }
    for (int p = 0; p < 4; p++) {
      int i = half * 16 + p * 4;
#define U8(at) wasm_f32x4_convert_i32x4(wasm_u32x4_extend_low_u16x8(wasm_u16x8_extend_low_u8x16(wasm_v128_load32_zero(k + (at) + i))))
#define MUL(x, f) wasm_f32x4_mul(x, wasm_f32x4_splat(f))
      v128_t dot = wasm_f32x4_add(MUL(wasm_f32x4_convert_i32x4(w[p]), q->lut_scale), wasm_f32x4_splat(q->lut_bias));
      v128_t n = wasm_f32x4_convert_i32x4(wasm_u32x4_load16x4(k + K_N + i * 2));
      v128_t lb = wasm_f32x4_add(wasm_f32x4_splat(h->base), MUL(n, b->nstep));
      lb = wasm_f32x4_sub(lb, wasm_f32x4_mul(dot, wasm_f32x4_add(wasm_f32x4_splat(h->f0), MUL(U8(K_F), h->fs))));
      lb = wasm_f32x4_sub(lb, MUL(U8(K_E), h->e));
      lb = wasm_f32x4_sub(lb, MUL(U8(K_T), h->t));
#undef U8
#undef MUL
      wasm_v128_store(lbs + i, lb);
      m |= (uint32_t)wasm_i32x4_bitmask(wasm_f32x4_le(lb, bd)) << i;
    }
  }
  return m;
}
#endif

void fx_scan(fx_topk *k, int id,''')
swap('''    if (has_avx512()) live &= group_512(q, b, g, &h, k->bound, lbs);
    else
#endif
''', '''    if (has_avx512()) live &= group_512(q, b, g, &h, k->bound, lbs);
    else
#endif
#ifdef FX_WASM
    if (!fx_portable) live &= group_wasm(q, b, g, &h, k->bound, lbs);
    else
#endif
''')
open(sys.argv[2], 'w').write(s)
