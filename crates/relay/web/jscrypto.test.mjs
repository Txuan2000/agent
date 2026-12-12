// node crates/relay/web/jscrypto.test.mjs — the pure-JS fallback must match WebCrypto byte for byte.
import { readFileSync } from "node:fs";
import { webcrypto as wc } from "node:crypto";
new Function(readFileSync(new URL("./jscrypto.js", import.meta.url), "utf8"))();
const { sha256, gcmEncrypt, gcmDecrypt } = globalThis.jscrypto;
const eq = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
let n = 0;
for (const len of [0, 1, 15, 16, 17, 55, 56, 63, 64, 65, 200, 1000, 5000]) {
  const msg = wc.getRandomValues(new Uint8Array(len));
  if (!eq(sha256(msg), new Uint8Array(await wc.subtle.digest("SHA-256", msg)))) throw new Error("sha256 differs at length " + len);
  const key = wc.getRandomValues(new Uint8Array(32)), iv = wc.getRandomValues(new Uint8Array(12));
  const k = await wc.subtle.importKey("raw", key, "AES-GCM", false, ["encrypt", "decrypt"]);
  const ref = new Uint8Array(await wc.subtle.encrypt({ name: "AES-GCM", iv }, k, msg));
  const mine = gcmEncrypt(key, iv, msg);
  if (!eq(mine, ref)) throw new Error("AES-GCM encrypt differs at length " + len);
  if (!eq(gcmDecrypt(key, iv, ref), msg)) throw new Error("AES-GCM decrypt differs at length " + len);
  if (len) {
    const bad = ref.slice(); bad[0] ^= 1;
    let threw = false; try { gcmDecrypt(key, iv, bad); } catch { threw = true; }
    if (!threw) throw new Error("tampering not detected");
  }
  n++;
}
// known answer: sha256("abc")
const abc = [...sha256(new TextEncoder().encode("abc"))].map((b) => b.toString(16).padStart(2, "0")).join("");
if (abc !== "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") throw new Error("sha256(abc) wrong: " + abc);
console.log(`ok: ${n} lengths, SHA-256 and AES-256-GCM identical to WebCrypto, tampering detected`);
