function range(n) {
  const out = [];
  for (let i = 0; i <= n; i++) {
    out.push(i);
  }
  return out;
}

function sum(xs) {
  return xs.reduce((a, b) => a + b, 0);
}

module.exports = { range, sum };
