function run() { const data = []; for (let i = 0; i < 2000; i++) data.push({ id: i, name: 'item' + i, tags: ['a', 'b', 'c'], nested: { x: i / 3, y: [i, i + 1], ok: i % 2 === 0 } });
  let n = 0; for (let r = 0; r < 10; r++) { const s = JSON.stringify(data); n += JSON.parse(s).length + s.length; } return n; }
run();
