function P(x) { this.x = x; }
P.prototype.add = function (y) { return new P(this.x + y); };
function run() { let p = new P(0); for (let i = 0; i < 500000; i++) p = p.add(1); return p.x; }
run();
