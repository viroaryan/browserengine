function run() { const bodies = []; for (let i = 0; i < 5; i++) bodies.push({ x: i, y: i * 0.5, z: -i, vx: 0, vy: 0, vz: 0, m: 1 + i });
  for (let step = 0; step < 20000; step++) {
    for (let i = 0; i < bodies.length; i++) { const bi = bodies[i];
      for (let j = i + 1; j < bodies.length; j++) { const bj = bodies[j];
        const dx = bi.x - bj.x, dy = bi.y - bj.y, dz = bi.z - bj.z; const d2 = dx * dx + dy * dy + dz * dz + 0.01;
        const mag = 0.001 / (d2 * Math.sqrt(d2));
        bi.vx -= dx * bj.m * mag; bi.vy -= dy * bj.m * mag; bi.vz -= dz * bj.m * mag;
        bj.vx += dx * bi.m * mag; bj.vy += dy * bi.m * mag; bj.vz += dz * bi.m * mag; } }
    for (const b of bodies) { b.x += 0.01 * b.vx; b.y += 0.01 * b.vy; b.z += 0.01 * b.vz; } }
  let e = 0; for (const b of bodies) e += b.m * (b.vx * b.vx + b.vy * b.vy + b.vz * b.vz); return Math.round(e * 1e6); }
run();
