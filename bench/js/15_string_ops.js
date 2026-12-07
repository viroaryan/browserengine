function run() { const base = 'The quick brown fox jumps over the lazy dog. '; let s = base.repeat(200); let n = 0;
  for (let r = 0; r < 200; r++) { const parts = s.split(' '); n += parts.length; n += s.indexOf('lazy', r);
    n += parts.join('-').toUpperCase().length; n += s.slice(r, r + 50).trim().length; n += s.replaceAll('fox', 'cat').length; } return n; }
run();
