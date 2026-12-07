class Shape { constructor(n) { this.n = n; } area() { return 0; } }
class Sq extends Shape { constructor(n) { super(n); } area() { return this.n * this.n; } }
class Circ extends Shape { area() { return 3 * this.n * this.n; } }
class Tri extends Shape { area() { return (this.n * this.n) / 2; } }
function run() { const shapes = []; for (let i = 0; i < 3000; i++) shapes.push(i % 3 === 0 ? new Sq(i % 10) : i % 3 === 1 ? new Circ(i % 10) : new Tri(i % 10));
  let t = 0; for (let r = 0; r < 100; r++) for (let i = 0; i < shapes.length; i++) t += shapes[i].area(); return t; }
run();
