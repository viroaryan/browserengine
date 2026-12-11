// Real-world workloads. Each case loads library bundles (paths relative to the package
// directory) and runs `test`, which must store a string in `globalThis.__result`
// (synchronously, or later from promises/timers). Results are compared with Node.
const J = 'JSON.stringify';
export const cases = [
  {
    name: 'lodash',
    files: ['lodash-4.17.21/package/lodash.js'],
    test: `
      var users = [{ user: 'barney', age: 36, active: true, tags: ['a','b'] }, { user: 'fred', age: 40, active: false, tags: ['b'] },
                   { user: 'pebbles', age: 1, active: true, tags: [] }, { user: 'dino', age: 7, active: true, tags: ['c','a'] }];
      var out = {};
      out.chain = _.chain(users).filter('active').sortBy(['age']).map(function (u) { return u.user + ':' + u.age; }).value();
      out.group = _.groupBy(users, function (u) { return u.age > 10 ? 'adult' : 'kid'; });
      out.tpl = _.template('<% _.forEach(users, function(u) { %><li><%- u.user %> (<%= u.age %>)</li><% }); %>')({ users: users });
      out.deep = _.merge({ a: [{ b: 2 }, { d: 4 }] }, { a: [{ c: 3 }, { e: 5 }] });
      out.clone = _.isEqual(_.cloneDeep(users), users);
      out.uniq = _.uniqBy(_.flatMap(users, 'tags'));
      out.debounced = typeof _.debounce(function () {}, 10);
      out.str = [_.camelCase('Foo Bar_baz-qux'), _.kebabCase('fooBarBaz'), _.startCase('--foo-bar--'), _.escape('<a href="x">&</a>'), _.pad('abc', 9, '_-')];
      out.math = [_.sum([1,2,3,4]), _.meanBy(users, 'age'), _.range(0, 20, 5), _.chunk(_.range(7), 3)];
      out.memo = (function () { var n = 0; var f = _.memoize(function (x) { n++; return x * 2; }); f(2); f(2); f(3); return n; })();
      out.zip = _.zipObject(['a','b','c'], [1,2,3]);
      out.big = _.reduce(_.range(100000), function (s, x) { return s + (x % 7); }, 0);
      __result = ${J}(out);`,
  },
  {
    name: 'underscore',
    files: ['underscore-1.13.7/package/underscore-umd-min.js'],
    test: `
      var out = {};
      out.a = _.chain([3,1,2,5,4]).sortBy(_.identity).map(function (x) { return x * x; }).filter(function (x) { return x > 3; }).value();
      out.b = _.template('Hello <%= name %>! <% _.each(items, function(i){ %>[<%- i %>]<% }) %>')({ name: 'World', items: ['<x>', 'y'] });
      out.c = _.countBy([1,2,3,4,5], function (n) { return n % 2 == 0 ? 'even' : 'odd'; });
      out.d = _.pluck(_.where([{a:1,b:2},{a:1,b:3},{a:2,b:4}], {a:1}), 'b');
      out.e = _.intersection([1,2,3,4], [2,4,6], [4,2]);
      __result = ${J}(out);`,
  },
  {
    name: 'react-ssr',
    files: ['react-18.3.1/package/umd/react.production.min.js', 'react-dom-18.3.1/package/umd/react-dom-server-legacy.browser.production.min.js'],
    test: `
      var h = React.createElement;
      var Theme = React.createContext('light');
      function Item(props) { var s = React.useState(props.n * 2); return h('li', { className: 'item ' + (props.n % 2 ? 'odd' : 'even'), 'data-n': props.n }, 'Item ', props.n, ' = ', s[0]); }
      function List(props) {
        var theme = React.useContext(Theme);
        var memo = React.useMemo(function () { return props.items.reduce(function (a, b) { return a + b; }, 0); }, [props.items]);
        return h('section', { style: { color: theme === 'dark' ? 'white' : 'black', fontSize: 14 } },
          h('h1', null, props.title, ' <escaped> & "quoted"'),
          h('ul', null, props.items.map(function (n) { return h(Item, { key: n, n: n }); })),
          h(React.Fragment, null, h('p', { dangerouslySetInnerHTML: { __html: '<b>raw</b>' } }), h('input', { type: 'checkbox', defaultChecked: true, readOnly: true })),
          h('footer', null, 'sum=', memo));
      }
      class Clock extends React.Component { render() { return h('time', { dateTime: '2024-01-01' }, this.props.label); } }
      var app = h(Theme.Provider, { value: 'dark' }, h('div', { id: 'root' }, h(List, { title: 'Numbers', items: [1,2,3,4,5,6,7,8] }), h(Clock, { label: 'now' })));
      var html = ReactDOMServer.renderToString(app);
      var big = [];
      for (var i = 0; i < 2000; i++) big.push(i);
      var bigHtml = ReactDOMServer.renderToStaticMarkup(h(List, { title: 'Big', items: big }));
      __result = html + '\\n' + bigHtml.length + ':' + bigHtml.slice(-120);`,
  },
  {
    name: 'vue-reactivity-compile',
    files: ['vue-3.5.13/package/dist/vue.global.prod.js'],
    test: `
      var out = [];
      var state = Vue.reactive({ count: 1, items: [1, 2, 3], nested: { a: { b: 1 } } });
      var double = Vue.computed(function () { return state.count * 2; });
      var total = Vue.computed(function () { return state.items.reduce(function (a, b) { return a + b; }, 0); });
      var seen = [];
      Vue.watchEffect(function () { seen.push(state.count + ':' + state.nested.a.b); });
      state.count = 5; state.items.push(10); state.nested.a.b = 7;
      out.push(double.value, total.value);
      var r = Vue.ref({ x: 1 }); var tr = Vue.toRaw(state); out.push(Vue.isReactive(state), Vue.isRef(r), tr === Vue.toRaw(tr));
      var render = Vue.compile('<div :class="{ active: ok }"><span v-for="i in list" :key="i">{{ i * 2 }}</span><p v-if="ok">yes {{ msg.toUpperCase() }}</p><p v-else>no</p></div>');
      out.push(typeof render);
      Promise.resolve().then(function () { return Vue.nextTick(); }).then(function () {
        out.push(seen.join(','));
        __result = JSON.stringify(out);
      });`,
  },
  {
    name: 'preact-hooks',
    files: ['preact-10.25.4/package/dist/preact.umd.js'],
    test: `
      var h = preact.h;
      var v = h('div', { id: 'x' }, h('span', null, 'a'), 'b', [h('i', { key: 1 }), h('i', { key: 2 })]);
      var c = preact.cloneElement(v, { title: 't' });
      __result = JSON.stringify([v.type, v.props.id, v.props.children.length, c.props.title, preact.toChildArray(v.props.children).length, typeof preact.Component, typeof preact.createContext('x').Provider]);`,
  },
  {
    name: 'marked',
    files: ['marked-15.0.4/package/marked.min.js'],
    test: `
      var md = '# Title\\n\\nSome *emphasis* and **strong** text with \`code\` and a [link](http://x.y "t").\\n\\n' +
        '- item 1\\n- item 2\\n  - nested\\n\\n1. one\\n2. two\\n\\n> quote\\n> more\\n\\n\`\`\`js\\nvar x = 1 < 2;\\n\`\`\`\\n\\n| a | b |\\n|---|:-:|\\n| 1 | 2 |\\n\\n<div>html</div>\\n\\n~~del~~ www.example.com\\n';
      var big = '';
      for (var i = 0; i < 300; i++) big += md;
      var html = marked.parse(md);
      var bigHtml = marked.parse(big);
      __result = html + '\\n' + bigHtml.length;`,
  },
  {
    name: 'handlebars',
    files: ['handlebars-4.7.8/package/dist/handlebars.min.js'],
    test: `
      Handlebars.registerHelper('upper', function (s) { return String(s).toUpperCase(); });
      Handlebars.registerPartial('person', '<b>{{name}}</b> ({{age}})');
      var tpl = Handlebars.compile('<h1>{{upper title}}</h1>{{#each people}}{{#if @first}}first:{{/if}}{{> person}}{{#unless @last}}, {{/unless}}{{/each}} {{{raw}}} {{escaped}} {{#with info}}{{x}}-{{y}}{{/with}}');
      __result = tpl({ title: 'people', people: [{ name: 'A', age: 1 }, { name: 'B', age: 2 }, { name: 'C', age: 3 }], raw: '<i>r</i>', escaped: '<i>e</i>', info: { x: 1, y: 2 } });`,
  },
  {
    name: 'moment',
    files: ['moment-2.30.1/package/min/moment.min.js'],
    test: `
      var m = moment.utc('2024-02-29T13:45:30.123Z');
      __result = JSON.stringify([m.format(), m.format('dddd, MMMM Do YYYY, h:mm:ss a'), m.clone().add(1, 'year').format('YYYY-MM-DD'),
        m.clone().subtract(3, 'months').startOf('month').toISOString(), m.diff(moment.utc('2020-01-01'), 'days'), m.isLeapYear(), m.week(), m.dayOfYear(),
        moment.duration(3725, 'seconds').humanize(), moment.utc('2024-01-01').from(moment.utc('2024-03-15')), m.valueOf(), moment.utc('12/25/2023', 'MM/DD/YYYY').format('LL')]);`,
  },
  {
    name: 'dayjs',
    files: ['dayjs-1.11.13/package/dayjs.min.js'],
    test: `
      var d = dayjs('2024-02-29T13:45:30.123');
      __result = JSON.stringify([d.format('YYYY-MM-DD HH:mm:ss.SSS'), d.add(1, 'month').format('YYYY-MM-DD'), d.startOf('week').format('ddd YYYY-MM-DD'),
        d.diff(dayjs('2023-01-01'), 'day'), d.isBefore(dayjs('2025-01-01')), d.daysInMonth(), d.day(), d.subtract(1, 'year').format('MMMM D')]);`,
  },
  {
    name: 'acorn-parse-jquery',
    files: ['acorn-8.14.0/package/dist/acorn.js', { path: 'jquery-3.7.1/package/dist/jquery.js', asText: true }],
    test: `
      var src = globalThis.__text0;
      var ast = acorn.parse(src, { ecmaVersion: 2022, locations: true });
      var counts = {};
      (function walk(n) {
        if (!n || typeof n.type !== 'string') return;
        counts[n.type] = (counts[n.type] || 0) + 1;
        for (var k in n) { var v = n[k]; if (k === 'loc') continue; if (Array.isArray(v)) v.forEach(walk); else if (v && typeof v === 'object') walk(v); }
      })(ast);
      var keys = Object.keys(counts).sort();
      __result = keys.map(function (k) { return k + '=' + counts[k]; }).join(' ') + ' end=' + ast.end + ' lines=' + ast.loc.end.line;`,
  },
  {
    name: 'esprima-tokenize',
    files: ['esprima-4.0.1/package/dist/esprima.js'],
    test: `
      var code = 'var answer = 6 * 7; function f(a, b = 2, ...c) { return a ? b : c.map(x => x ** 2); } class K extends Object { get g() { return 1; } } const re = /a[b-c]+/gi; let t = 1;';
      var toks = esprima.tokenize(code);
      var ast = esprima.parseScript('var answer = 6 * 7; if (a) { b(); } else { for (var i = 0; i < 10; i++) c[i] = i; }');
      __result = JSON.stringify([toks.length, toks.slice(0, 8), ast.body.length, ast.body[1].type]);`,
  },
  {
    name: 'immutable',
    files: ['immutable-5.0.3/package/dist/immutable.min.js'],
    test: `
      var I = Immutable;
      var m1 = I.Map({ a: 1, b: 2, c: 3 }); var m2 = m1.set('b', 50);
      var l = I.List(I.Range(0, 1000)).map(function (x) { return x * 2; }).filter(function (x) { return x % 3 === 0; });
      var deep = I.fromJS({ a: { b: [1, 2, { c: 3 }] } }).setIn(['a', 'b', 2, 'c'], 42);
      var s = I.Set([1, 2, 3]).union([3, 4]).subtract([1]);
      var seq = I.Seq({ x: 1, y: 2 }).map(function (v) { return v * 10; }).toObject();
      var om = I.OrderedMap([['z', 1], ['a', 2]]).sortBy(function (v, k) { return k; });
      __result = JSON.stringify([m1.get('b'), m2.get('b'), m1.equals(I.Map({ a: 1, b: 2, c: 3 })), l.size, l.last(), deep.toJS(), s.toArray().sort(), seq, om.keySeq().toArray(), I.is(I.List([1]), I.List([1]))]);`,
  },
  {
    name: 'rxjs',
    files: ['rxjs-7.8.1/package/dist/bundles/rxjs.umd.min.js'],
    test: `
      var op = rxjs.operators; var out = [];
      rxjs.range(1, 20).pipe(op.filter(function (x) { return x % 2; }), op.map(function (x) { return x * 10; }), op.scan(function (a, b) { return a + b; }, 0), op.take(6)).subscribe(function (v) { out.push(v); });
      rxjs.zip(rxjs.of('a', 'b', 'c'), rxjs.of(1, 2, 3)).pipe(op.toArray()).subscribe(function (v) { out.push(JSON.stringify(v)); });
      var subj = new rxjs.BehaviorSubject(0); var got = []; subj.pipe(op.distinctUntilChanged()).subscribe(function (v) { got.push(v); }); subj.next(0); subj.next(1); subj.next(1); subj.next(2); out.push(got.join(''));
      rxjs.merge(rxjs.timer(30).pipe(op.map(function () { return 'slow'; })), rxjs.timer(10).pipe(op.map(function () { return 'fast'; }))).pipe(op.toArray())
        .subscribe(function (v) { out.push(v.join('>')); });
      rxjs.from(Promise.resolve(7)).pipe(op.mergeMap(function (x) { return rxjs.of(x, x + 1); }), op.toArray()).subscribe(function (v) {
        out.push(v.join(','));
      });
      rxjs.interval(5).pipe(op.take(4), op.toArray()).subscribe(function (v) { out.push('interval:' + v.join('')); __result = out.join(' | '); });`,
  },
  {
    name: 'zod',
    files: ['zod-3.24.1/package/lib/index.umd.js'],
    test: `
      var z = Zod;
      var User = z.object({ name: z.string().min(2), email: z.string().email(), age: z.number().int().positive().optional(), tags: z.array(z.enum(['a', 'b'])).default([]),
        role: z.union([z.literal('admin'), z.literal('user')]), meta: z.record(z.string(), z.number()) }).strict();
      var ok = User.safeParse({ name: 'Bob', email: 'bob@example.com', role: 'user', meta: { x: 1 } });
      var bad = User.safeParse({ name: 'B', email: 'nope', age: -1.5, role: 'root', meta: { x: 'y' }, extra: 1 });
      var T = z.string().transform(function (s) { return s.length; }).pipe(z.number().max(5));
      __result = JSON.stringify([ok.success, ok.data, bad.success, bad.error.issues.map(function (i) { return i.code + '@' + i.path.join('.'); }), T.safeParse('abc'), T.safeParse('abcdefg').success]);`,
  },
  {
    name: 'd3-data',
    files: ['d3-7.9.0/package/dist/d3.min.js'],
    test: `
      var data = d3.csvParse('name,value,group\\nA,10,x\\nB,25,y\\nC,7,x\\nD,40,y\\nE,13,x');
      var x = d3.scaleLinear().domain(d3.extent(data, function (d) { return +d.value; })).range([0, 500]).nice();
      var band = d3.scaleBand().domain(data.map(function (d) { return d.name; })).range([0, 300]).padding(0.1);
      var line = d3.line().x(function (d, i) { return i * 10; }).y(function (d) { return +d.value; }).curve(d3.curveMonotoneX);
      var arcs = d3.pie().value(function (d) { return +d.value; })(data).map(function (a) { return d3.arc().innerRadius(10).outerRadius(50)(a); });
      var root = d3.hierarchy({ name: 'r', children: [{ name: 'a', size: 3 }, { name: 'b', children: [{ name: 'c', size: 5 }, { name: 'd', size: 2 }] }] }).sum(function (d) { return d.size || 0; });
      d3.treemap().size([100, 100])(root);
      var rolled = Array.from(d3.rollup(data, function (v) { return d3.sum(v, function (d) { return +d.value; }); }, function (d) { return d.group; }));
      __result = JSON.stringify([x.ticks(5), x(25), band('C'), band.bandwidth(), line(data), arcs[1], root.leaves().map(function (l) { return [l.data.name, l.x0, l.y0, l.x1, l.y1]; }),
        rolled, d3.format(',.2f')(1234567.891), d3.format('.1%')(0.4567), d3.timeFormat('%Y-%m-%d')(new Date(2024, 0, 15)), d3.color('steelblue').darker(1).formatHex(), d3.interpolateRgb('red', 'blue')(0.3),
        d3.quantile([1, 3, 5, 7, 9], 0.25), d3.bisectLeft([1, 2, 4, 8], 5)]);`,
  },
  {
    name: 'three-math',
    files: [{ path: 'three-0.170.0/package/build/three.cjs', cjs: 'THREE' }],
    test: `
      var v = new THREE.Vector3(1, 2, 3).applyAxisAngle(new THREE.Vector3(0, 1, 0), Math.PI / 4).multiplyScalar(2);
      var m = new THREE.Matrix4().makeRotationFromEuler(new THREE.Euler(0.1, 0.2, 0.3)).setPosition(1, 2, 3);
      var q = new THREE.Quaternion().setFromRotationMatrix(m);
      var box = new THREE.BoxGeometry(1, 2, 3, 2, 2, 2); box.computeBoundingSphere();
      var sphere = new THREE.SphereGeometry(1, 16, 12);
      var scene = new THREE.Scene(); var mesh = new THREE.Mesh(box, new THREE.MeshBasicMaterial({ color: 0xff0000 })); mesh.position.set(1, 1, 1); scene.add(mesh); scene.updateMatrixWorld(true);
      var ray = new THREE.Raycaster(new THREE.Vector3(1, 1, -10), new THREE.Vector3(0, 0, 1)); var hits = ray.intersectObject(mesh);
      var r6 = function (n) { return Math.round(n * 1e6) / 1e6; };
      __result = JSON.stringify([v.toArray().map(r6), m.elements.map(r6), q.toArray().map(r6), box.attributes.position.count, box.index.count, r6(box.boundingSphere.radius),
        sphere.attributes.position.count, hits.length, hits.length && r6(hits[0].distance), new THREE.Color('hsl(120, 50%, 50%)').getHexString()]);`,
  },
  {
    name: 'typescript-transpile',
    files: ['typescript-5.7.2/package/lib/typescript.js'],
    test: `
      var src = 'interface P { x: number; y?: string }\\nenum Color { Red = 1, Green, Blue }\\nabstract class Shape<T extends P> { constructor(protected readonly p: T) {} abstract area(): number; }\\n' +
        'class Sq extends Shape<P> { area(): number { return this.p.x ** 2; } }\\nexport async function* gen(n: number): AsyncGenerator<number> { for (let i = 0; i < n; i++) yield i; }\\n' +
        'const f = <T,>(a: T[]): T | undefined => a?.[0] ?? undefined;\\nnamespace NS { export const v = 1; }\\nlet t: [string, number] = ["a", 1]; const o = { ...t, k: Color.Green } as const;\\n';
      var r1 = ts.transpileModule(src, { compilerOptions: { target: ts.ScriptTarget.ES5, module: ts.ModuleKind.CommonJS } });
      var r2 = ts.transpileModule(src, { compilerOptions: { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.ESNext } });
      __result = r1.outputText + '\\n=====\\n' + r2.outputText;`,
  },
  {
    name: 'babel-transform',
    files: ['standalone-7.26.4/package/babel.min.js'],
    test: `
      var src = 'const App = ({ items = [] }) => { const [s, setS] = useState(0); return <ul className="x">{items.map(i => <li key={i}>{i ?? "?"}</li>)}</ul>; };\\n' +
        'class A { #p = 1; static s = 2; get v() { return this.#p; } async *g() { for await (const x of y) yield x?.z; } }\\nlet { a, ...rest } = obj; const t = \\\`a\\\${b}c\\\`; export default App;';
      var out = Babel.transform(src, { presets: ['env', 'react'], filename: 'a.jsx' }).code;
      __result = out;`,
  },
  {
    name: 'prettier-format',
    files: ['prettier-3.4.2/package/standalone.js', 'prettier-3.4.2/package/plugins/babel.js', 'prettier-3.4.2/package/plugins/estree.js'],
    test: `
      var code = 'const a={b:1,c:[1,2,3].map(x=>x*2),d:function(){return "s"}};if(a){console.log(a.b)}else{for(let i=0;i<10;i++){a.c.push(i)}}\\nclass X extends Y{constructor(){super();this.z=async()=>{await q}}}';
      prettier.format(code, { parser: 'babel', plugins: prettierPlugins }).then(function (r) { __result = r; }, function (e) { __result = 'REJECTED ' + e; });`,
  },
];
