function run() { const words = []; for (let i = 0; i < 5000; i++) words.push('user' + i + '@mail' + (i % 7) + '.example.com');
  const text = words.join(' , '); const re = /([a-z]+\d+)@([a-z]+\d)\.example\.com/g; let n = 0, m;
  for (let r = 0; r < 5; r++) { re.lastIndex = 0; while ((m = re.exec(text)) !== null) n += m[1].length + m[2].length; }
  return n + text.replace(/\d+/g, '#').length; }
run();
