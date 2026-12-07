function risky(i) { if (i % 10 === 0) throw new Error('bad ' + i); return i; }
function run() { let ok = 0, bad = 0; for (let i = 0; i < 200000; i++) { try { ok += risky(i); } catch (e) { bad += e.message.length; } finally { ok++; } } return ok + bad; }
run();
