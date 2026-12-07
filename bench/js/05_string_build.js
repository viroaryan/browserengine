function run() { let s = ''; for (let i = 0; i < 200000; i++) { s += String.fromCharCode(97 + (i % 26)); } return s.length; }
run();
