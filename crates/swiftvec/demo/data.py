"""Picks the page's papers: python data.py BUILD_DIR OUT_DIR [ROWS]
Random papers of the 1,000,000 (fixed seed), oldest first. A vector is stored as 384 signed bytes, scaled by its
own largest value; cosine distance does not depend on that scale, so only the rounding is lost."""
import json, os, re, sys
import numpy as np
src, out = sys.argv[1], sys.argv[2]
rows = int(sys.argv[3]) if len(sys.argv) > 3 else 60000
parts = 4
base = np.memmap(f'{src}/base.f32', '<f4', 'r').reshape(-1, 384)
ts = np.fromfile(f'{src}/ts.i64', '<i8')
pick = np.sort(np.random.default_rng(1).choice(len(base), rows, replace=False))
pick = pick[np.argsort(ts[pick], kind='stable')]
titles = [re.sub(r'\s+', ' ', l).strip() for l in open(f'{src}/titles.txt', encoding='utf8').read().split('\n')]
qt = [re.sub(r'\s+', ' ', l).strip() for l in open(f'{src}/q_titles.txt', encoding='utf8').read().split('\n')][:2000]
def pack(v): return np.rint(v * (127 / np.abs(v).max(1, keepdims=True))).astype('i1')
o = np.argsort(pick)
v = np.empty((rows, 384), 'i1'); v[o] = pack(np.asarray(base[pick[o]]))
os.makedirs(out, exist_ok=True)
step = rows // parts
for i in range(parts): v[i * step:(i + 1) * step if i < parts - 1 else rows].tofile(f'{out}/vectors-{i + 1}.bin')
pack(np.fromfile(f'{src}/q.f32', '<f4').reshape(-1, 384)).tofile(f'{out}/questions.bin')
t = [titles[i] for i in pick]
assert not any('\n' in x or not x for x in t + qt)
open(f'{out}/titles.txt', 'w', encoding='utf8').write('\n'.join(t))
open(f'{out}/questions.txt', 'w', encoding='utf8').write('\n'.join(qt))
(ts[pick] // 86400).astype('<i4').tofile(f'{out}/days.bin')
names = [f'vectors-{i + 1}.bin' for i in range(parts)] + ['questions.bin', 'titles.txt', 'questions.txt', 'days.bin']
json.dump({'rows': rows, 'total': len(base), 'files': {n: os.path.getsize(f'{out}/{n}') for n in names}},
          open(f'{out}/data.json', 'w'), indent=1)
