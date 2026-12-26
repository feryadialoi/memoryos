/* SQLite with both search engines, in a thread of its own so the page stays responsive. */
const X_OK = 0, ROW = 100, DONE = 101;
let x, db = [], qbuf, questions, NQ, info;
const utf = new TextDecoder(), enc = new TextEncoder();
const u8 = () => new Uint8Array(x.memory.buffer);
const dv = () => new DataView(x.memory.buffer);
const str = p => { const m = u8(); let e = p; while (m[e]) e++; return utf.decode(m.subarray(p, e)); };
const cstr = s => { const b = enc.encode(s), p = x.malloc(b.length + 1), m = u8(); m.set(b, p); m[p + b.length] = 0; return p; };
const post = (type, d) => postMessage({ type, ...d });

const wasi = {
  random_get(p, n) { crypto.getRandomValues(u8().subarray(p, p + n)); return 0; },
  clock_time_get(id, prec, p) { dv().setBigUint64(p, BigInt(Math.round((id ? performance.now() : Date.now()) * 1e6)), true); return 0; },
  proc_exit(c) { throw Error('engine stopped: ' + c); },
  environ_sizes_get(a, b) { dv().setUint32(a, 0, true); dv().setUint32(b, 0, true); return 0; },
  environ_get() { return 0; }, args_sizes_get(a, b) { dv().setUint32(a, 0, true); dv().setUint32(b, 0, true); return 0; },
  args_get() { return 0; }
};
const imports = new Proxy(wasi, { get: (o, k) => o[k] || (() => 52) });

async function read(name, tick) {
  const r = await fetch(name);
  if (!r.ok) throw Error(`${name}: ${r.status}`);
  if (!r.body) { const b = new Uint8Array(await r.arrayBuffer()); tick(b.length); return b; }
  const rd = r.body.getReader(), parts = [];
  let n = 0;
  for (;;) {
    const { done, value } = await rd.read();
    if (done) break;
    parts.push(value); n += value.length; tick(value.length);
  }
  const b = new Uint8Array(n);
  let at = 0;
  for (const p of parts) { b.set(p, at); at += p.length; }
  return b;
}

function prepare(e, sql) {
  const z = cstr(sql), out = x.malloc(4);
  const rc = x.sqlite3_prepare_v2(db[e], z, -1, out, 0), st = dv().getUint32(out, true);
  x.free(z); x.free(out);
  if (rc !== X_OK) throw Error(str(x.sqlite3_errmsg(db[e])));
  return st;
}
function exec(e, sql) { run(e, sql); }

/* args: numbers, or 'v' for the vector waiting in qbuf. */
function run(e, sql, args = [], max = 1e9) {
  const st = prepare(e, sql);
  if (!st) throw Error('Write one SQL statement first.');
  try {
    const cols = [], rows = [], n = x.sqlite3_column_count(st);
    const wants = x.sqlite3_bind_parameter_count(st);
    for (let i = 0; i < wants; i++) {
      const a = args[i];
      if (a === 'v') x.sqlite3_bind_blob(st, i + 1, qbuf, 384 * 4, 0);
      else if (a !== undefined) x.sqlite3_bind_int64(st, i + 1, BigInt(a));
    }
    for (let i = 0; i < n; i++) cols.push(str(x.sqlite3_column_name(st, i)));
    const t0 = performance.now();
    let rc, more = false;
    while ((rc = x.sqlite3_step(st)) === ROW) {
      if (rows.length >= max) { more = true; break; }
      const r = [];
      for (let i = 0; i < n; i++) {
        const t = x.sqlite3_column_type(st, i);
        r.push(t === 5 ? null : t === 1 || t === 2 ? x.sqlite3_column_double(st, i)
          : t === 4 ? `(${x.sqlite3_column_bytes(st, i)} bytes)` : str(x.sqlite3_column_text(st, i)));
      }
      rows.push(r);
    }
    const ms = performance.now() - t0;
    if (rc !== DONE && !more) throw Error(str(x.sqlite3_errmsg(db[e])));
    return { cols, rows, ms, more };
  } finally { x.sqlite3_finalize(st); }
}

async function load() {
  info = await (await fetch('data.json')).json();
  const wasm = fetch('engine.wasm').then(r => { if (!r.ok) throw Error('engine.wasm: ' + r.status); return r.arrayBuffer(); });
  const total = Object.values(info.files).reduce((a, b) => a + b, 0);
  let got = 0, last = 0;
  const tick = n => { got += n; if (got - last > 2e5 || got === total) { last = got; post('progress', { step: 'download', done: got, total }); } };
  const names = Object.keys(info.files), f = {};
  await Promise.all(names.map(async n => f[n] = await read(n, tick)));
  const { instance } = await WebAssembly.instantiate(await wasm, { wasi_snapshot_preview1: imports });
  x = instance.exports;
  x._initialize?.();
  db = [x.demo_open(0), x.demo_open(1)];
  if (!db[0] || !db[1]) throw Error('the database did not open');
  qbuf = x.malloc(384 * 4);
  questions = f['questions.bin']; NQ = questions.length / 384;
  const titles = utf.decode(f['titles.txt']).split('\n'), qs = utf.decode(f['questions.txt']).split('\n');
  const days = new Int32Array(f['days.bin'].buffer);
  post('titles', { titles, questions: qs, days });

  const t0 = performance.now();
  exec(0, 'PRAGMA synchronous=OFF'); exec(0, 'PRAGMA journal_mode=MEMORY');
  for (const e of [0, 1]) exec(e, 'PRAGMA cache_size=-32000');
  exec(0, 'CREATE TABLE papers (id INTEGER PRIMARY KEY, title TEXT NOT NULL, day INTEGER NOT NULL)');
  exec(0, 'CREATE VIRTUAL TABLE paper_vectors USING vec0(embedding float[384] distance_metric=cosine, day integer)');
  exec(0, 'BEGIN');
  const st = prepare(0, 'INSERT INTO papers VALUES (?, ?, ?)');
  for (let i = 0; i < titles.length; i++) {
    const z = enc.encode(titles[i]), p = x.malloc(z.length + 1);
    u8().set(z, p);
    x.sqlite3_bind_int64(st, 1, BigInt(i + 1));
    x.sqlite3_bind_text(st, 2, p, z.length, 0);
    x.sqlite3_bind_int64(st, 3, BigInt(days[i]));
    x.sqlite3_step(st); x.sqlite3_reset(st); x.free(p);
  }
  x.sqlite3_finalize(st);
  const ins = prepare(0, 'INSERT INTO paper_vectors(rowid, embedding, day) VALUES (?, ?, ?)');
  let id = 1;
  for (const n of names.filter(n => n.startsWith('vectors'))) {
    const v = f[n];
    for (let at = 0; at < v.length; at += 1024 * 384) {
      const part = v.subarray(at, Math.min(v.length, at + 1024 * 384)), rows = part.length / 384;
      const p = x.malloc(part.length + rows * 4);
      u8().set(part, p);
      for (let i = 0; i < rows; i++) dv().setInt32(p + part.length + i * 4, days[id - 1 + i], true);
      const rc = x.demo_insert(ins, p, rows, p + part.length, 384, id);
      x.free(p);
      if (rc !== X_OK) throw Error(str(x.sqlite3_errmsg(db[0])));
      id += rows;
      post('progress', { step: 'store', done: id - 1, total: info.rows });
    }
    delete f[n];
  }
  x.sqlite3_finalize(ins);
  exec(0, 'COMMIT');
  const t1 = performance.now();
  post('progress', { step: 'index', done: 0, total: 1 });
  exec(1, 'BEGIN');
  let left = run(1, "SELECT swiftvec_index('paper_vectors', 1)").rows[0][0];
  const all = left + 1;
  while (left) {
    post('progress', { step: 'index', done: all - left, total: all });
    left = run(1, "SELECT swiftvec_index('paper_vectors', 4)").rows[0][0];
  }
  exec(1, 'COMMIT');
  const t2 = performance.now();
  /* The first search reads the index into memory. */
  ask('q', 0);
  const w = run(1, SQL.fast(false), ['v']);
  post('ready', { rows: info.rows, total: info.total, storeMs: t1 - t0, indexMs: t2 - t1, firstMs: w.ms,
    isa: str(x.fx_isa()), memory: x.memory.buffer.byteLength });
}

const SQL = {
  /* MemoryOS today: compare the question with every stored row, one lookup per row. */
  today: f => `SELECT p.id, vec_distance_cosine(v.embedding, ?1) AS distance
FROM papers p JOIN paper_vectors v ON v.rowid = p.id${f ? '\nWHERE p.day BETWEEN ?2 AND ?3' : ''}
ORDER BY distance LIMIT 10`,
  /* The same words for sqlite-vec and for the new engine. */
  stock: f => `SELECT rowid, distance FROM paper_vectors
WHERE embedding MATCH ?1 AND k = 10${f ? ' AND day BETWEEN ?2 AND ?3' : ''}
ORDER BY distance`
};
SQL.fast = SQL.stock;

function ask(kind, i) {
  if (kind === 'q') {
    const p = x.malloc(384);
    u8().set(questions.subarray(i * 384, i * 384 + 384), p);
    x.demo_unpack(p, 384, qbuf);
    x.free(p);
  } else {
    const st = prepare(0, 'SELECT embedding FROM paper_vectors WHERE rowid = ?');
    x.sqlite3_bind_int64(st, 1, BigInt(i + 1));
    x.sqlite3_step(st);
    const b = x.sqlite3_column_blob(st, 0);
    u8().copyWithin(qbuf, b, b + 384 * 4);
    x.sqlite3_finalize(st);
  }
}

onmessage = ({ data: m }) => {
  const id = m.id;
  try {
    if (m.type === 'search') {
      ask(m.kind, m.i);
      const f = m.from != null, args = f ? ['v', m.from, m.to] : ['v'];
      const sql = SQL[m.engine](f), e = m.engine === 'fast' ? 1 : 0, times = [];
      let r;
      /* The fast engines run several times: one run is shorter than the browser's clock can measure well. */
      for (let k = 0; k < (m.repeat || 1); k++) { r = run(e, sql, args); times.push(r.ms); }
      times.sort((a, b) => a - b);
      post('answer', { id, engine: m.engine, sql, ms: times[times.length >> 1], runs: times.length, rows: r.rows });
    } else if (m.type === 'sql') {
      ask(m.kind, m.i);
      const n = (m.sql.match(/\?/g) || []).length;
      const t = run(m.engine, m.sql, Array(n).fill('v'), 200);
      post('table', { id, ...t });
    }
  } catch (err) { post('fail', { id, message: err.message }); }
};
load().catch(err => post('fail', { message: err.message }));
