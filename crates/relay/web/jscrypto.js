// Pure-JS SHA-256 and AES-256-GCM, used only where WebCrypto (crypto.subtle) is unavailable:
// browsers hide it on plain-HTTP origins such as a relay on the LAN (http://192.168.x.x).
// Same wire format as the agent: base64(iv[12] || ciphertext || tag[16]).
// Checked byte for byte against WebCrypto by crates/relay/web/jscrypto.test.mjs.
"use strict";
(function (root) {
  // ---------- SHA-256 ----------
  const K = new Uint32Array([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3,
    0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208,
    0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
  ]);
  function sha256(msg) {
    const len = msg.length, bitLen = len * 8;
    const padded = new Uint8Array(((len + 9 + 63) >> 6) << 6);
    padded.set(msg);
    padded[len] = 0x80;
    const dv = new DataView(padded.buffer);
    dv.setUint32(padded.length - 8, Math.floor(bitLen / 0x100000000));
    dv.setUint32(padded.length - 4, bitLen >>> 0);
    const h = new Uint32Array([0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19]);
    const w = new Uint32Array(64);
    const rotr = (x, n) => (x >>> n) | (x << (32 - n));
    for (let off = 0; off < padded.length; off += 64) {
      for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4);
      for (let i = 16; i < 64; i++) {
        const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
        const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
        w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
      }
      let [a, b, c, d, e, f, g, hh] = h;
      for (let i = 0; i < 64; i++) {
        const t1 = (hh + (rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25)) + ((e & f) ^ (~e & g)) + K[i] + w[i]) >>> 0;
        const t2 = ((rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22)) + ((a & b) ^ (a & c) ^ (b & c))) >>> 0;
        hh = g; g = f; f = e; e = (d + t1) >>> 0; d = c; c = b; b = a; a = (t1 + t2) >>> 0;
      }
      h[0] += a; h[1] += b; h[2] += c; h[3] += d; h[4] += e; h[5] += f; h[6] += g; h[7] += hh;
    }
    const out = new Uint8Array(32), odv = new DataView(out.buffer);
    for (let i = 0; i < 8; i++) odv.setUint32(i * 4, h[i]);
    return out;
  }

  // ---------- AES-256 (encryption only: GCM never needs the inverse cipher) ----------
  const SBOX = new Uint8Array(256);
  (function () {
    // multiplicative inverse in GF(2^8), then the affine transform
    let p = 1, q = 1;
    do {
      p = p ^ ((p << 1) & 0xff) ^ (p & 0x80 ? 0x1b : 0);
      q ^= q << 1; q ^= q << 2; q ^= q << 4; q &= 0xff; if (q & 0x80) q ^= 0x09;
      const x = q ^ ((q << 1) | (q >> 7)) ^ ((q << 2) | (q >> 6)) ^ ((q << 3) | (q >> 5)) ^ ((q << 4) | (q >> 4));
      SBOX[p] = (x ^ 0x63) & 0xff;
    } while (p !== 1);
    SBOX[0] = 0x63;
  })();
  const xtime = (b) => ((b << 1) ^ (b & 0x80 ? 0x1b : 0)) & 0xff;

  function expandKey(key) {
    const w = new Uint8Array(240);
    w.set(key);
    let rcon = 1;
    for (let i = 32; i < 240; i += 4) {
      let t0 = w[i - 4], t1 = w[i - 3], t2 = w[i - 2], t3 = w[i - 1];
      if (i % 32 === 0) {
        [t0, t1, t2, t3] = [SBOX[t1] ^ rcon, SBOX[t2], SBOX[t3], SBOX[t0]];
        rcon = xtime(rcon);
      } else if (i % 32 === 16) {
        [t0, t1, t2, t3] = [SBOX[t0], SBOX[t1], SBOX[t2], SBOX[t3]];
      }
      w[i] = w[i - 32] ^ t0; w[i + 1] = w[i - 31] ^ t1; w[i + 2] = w[i - 30] ^ t2; w[i + 3] = w[i - 29] ^ t3;
    }
    return w;
  }

  function encryptBlock(w, input) {
    const s = new Uint8Array(16);
    for (let i = 0; i < 16; i++) s[i] = input[i] ^ w[i];
    for (let round = 1; round <= 14; round++) {
      for (let i = 0; i < 16; i++) s[i] = SBOX[s[i]];
      // ShiftRows (state is column-major: s[r + 4c])
      let t = s[1]; s[1] = s[5]; s[5] = s[9]; s[9] = s[13]; s[13] = t;
      t = s[2]; s[2] = s[10]; s[10] = t; t = s[6]; s[6] = s[14]; s[14] = t;
      t = s[15]; s[15] = s[11]; s[11] = s[7]; s[7] = s[3]; s[3] = t;
      if (round < 14) {
        for (let c = 0; c < 16; c += 4) {
          const a0 = s[c], a1 = s[c + 1], a2 = s[c + 2], a3 = s[c + 3], all = a0 ^ a1 ^ a2 ^ a3;
          s[c] ^= all ^ xtime(a0 ^ a1); s[c + 1] ^= all ^ xtime(a1 ^ a2); s[c + 2] ^= all ^ xtime(a2 ^ a3); s[c + 3] ^= all ^ xtime(a3 ^ a0);
        }
      }
      const k = round * 16;
      for (let i = 0; i < 16; i++) s[i] ^= w[k + i];
    }
    return s;
  }

  // ---------- GCM ----------
  function gmul(x, y) {
    // GF(2^128) multiplication, bit-reflected per the GCM spec
    const z = new Uint8Array(16), v = y.slice();
    for (let i = 0; i < 128; i++) {
      if (x[i >> 3] & (0x80 >> (i & 7))) for (let j = 0; j < 16; j++) z[j] ^= v[j];
      const lsb = v[15] & 1;
      for (let j = 15; j > 0; j--) v[j] = (v[j] >>> 1) | ((v[j - 1] & 1) << 7);
      v[0] >>>= 1;
      if (lsb) v[0] ^= 0xe1;
    }
    return z;
  }
  function ghash(h, data) {
    let y = new Uint8Array(16);
    const blocks = Math.ceil(data.length / 16);
    for (let b = 0; b < blocks; b++) {
      for (let i = 0; i < 16; i++) y[i] ^= data[b * 16 + i] || 0;
      y = gmul(y, h);
    }
    // length block: 64-bit AAD length (0) || 64-bit ciphertext length in bits
    const len = new Uint8Array(16), bits = data.length * 8, dv = new DataView(len.buffer);
    dv.setUint32(8, Math.floor(bits / 0x100000000)); dv.setUint32(12, bits >>> 0);
    for (let i = 0; i < 16; i++) y[i] ^= len[i];
    return gmul(y, h);
  }
  function ctr(w, j0, data) {
    const out = new Uint8Array(data.length), cb = j0.slice(), dv = new DataView(cb.buffer);
    for (let off = 0; off < data.length; off += 16) {
      dv.setUint32(12, (dv.getUint32(12) + 1) >>> 0);
      const ks = encryptBlock(w, cb);
      for (let i = 0; i < 16 && off + i < data.length; i++) out[off + i] = data[off + i] ^ ks[i];
    }
    return out;
  }
  function gcmSetup(key, iv) {
    const w = expandKey(key), h = encryptBlock(w, new Uint8Array(16)), j0 = new Uint8Array(16);
    j0.set(iv); j0[15] = 1; // 96-bit IV
    return { w, h, j0 };
  }
  function gcmEncrypt(key, iv, plain) {
    const { w, h, j0 } = gcmSetup(key, iv);
    const c = ctr(w, j0, plain), s = ghash(h, c), ek = encryptBlock(w, j0);
    const out = new Uint8Array(c.length + 16);
    out.set(c);
    for (let i = 0; i < 16; i++) out[c.length + i] = s[i] ^ ek[i];
    return out;
  }
  function gcmDecrypt(key, iv, data) {
    if (data.length < 16) throw new Error("ciphertext too short");
    const { w, h, j0 } = gcmSetup(key, iv);
    const c = data.subarray(0, data.length - 16), tag = data.subarray(data.length - 16);
    const s = ghash(h, c), ek = encryptBlock(w, j0);
    let diff = 0;
    for (let i = 0; i < 16; i++) diff |= tag[i] ^ s[i] ^ ek[i];
    if (diff) throw new Error("authentication failed");
    return ctr(w, j0, c);
  }

  root.jscrypto = { sha256, gcmEncrypt, gcmDecrypt };
})(typeof globalThis !== "undefined" ? globalThis : this);
