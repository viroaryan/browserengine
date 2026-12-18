//! Round 34: `Intl.Segmenter` words the way browsers split them (ICU's word rules and its
//! Thai, Lao, Khmer, Burmese and Chinese/Japanese dictionaries), and string building by
//! repeated `+`. Expected values are what Node (ICU 78) prints.

use priti12::{Value, Vm};

fn run(code: &str) -> String {
    let mut vm = Vm::new();
    match vm.eval_script(code) {
        Ok(Value::String(s)) => s.to_string(),
        Ok(other) => format!("{other:?}"),
        Err(e) => format!("threw {}", vm.describe_error(&e)),
    }
}

#[test]
fn words_thai() {
    assert_eq!(run("[...new Intl.Segmenter('th',{granularity:'word'}).segment('สวัสดีครับ ผมชื่อสมชาย ภาษาไทยง่ายนิดเดียวๆ')].map(x=>x.segment+(x.isWordLike?'*':'')).join('|')"), "สวัสดี*|ครับ*| |ผม*|ชื่อ*|สมชาย*| |ภาษา*|ไทย*|ง่าย*|นิด*|เดียวๆ*");
}

#[test]
fn words_lao() {
    assert_eq!(run("[...new Intl.Segmenter('lo',{granularity:'word'}).segment('ຂ້ອຍຮັກເຈົ້າຫຼາຍ')].map(x=>x.segment).join('|')"), "ຂ້ອຍ|ຮັກ|ເຈົ້າ|ຫຼາຍ");
}

#[test]
fn words_khmer() {
    assert_eq!(run("[...new Intl.Segmenter('km',{granularity:'word'}).segment('ខ្ញុំស្រលាញ់អ្នកណាស់')].map(x=>x.segment).join('|')"), "ខ្ញុំ|ស្រលាញ់|អ្នក|ណាស់");
}

#[test]
fn words_burmese() {
    assert_eq!(run("[...new Intl.Segmenter('my',{granularity:'word'}).segment('မြန်မာနိုင်ငံသည်အာရှတိုက်တွင်ရှိသည်')].map(x=>x.segment).join('|')"), "မြန်မာနိုင်ငံ|သည်|အာ|ရှ|တိုက်|တွင်|ရှိ|သည်");
}

#[test]
fn words_zh() {
    assert_eq!(run("[...new Intl.Segmenter('zh',{granularity:'word'}).segment('我们都是中国人，今天天气很好。')].map(x=>x.segment+(x.isWordLike?'*':'')).join('|')"), "我们*|都是*|中国人*|，|今天*|天气*|很好*|。");
}

#[test]
fn words_ja() {
    assert_eq!(run("[...new Intl.Segmenter('ja',{granularity:'word'}).segment('今日は良い天気ですね。ラーメンを食べたいです！ｶﾀｶﾅも')].map(x=>x.segment+(x.isWordLike?'*':'')).join('|')"), "今日*|は*|良い*|天気*|です*|ね*|。|ラーメン*|を*|食*|べた*|い*|です*|！|ｶﾀｶﾅ*|も*");
}

#[test]
fn words_ko() {
    assert_eq!(run("[...new Intl.Segmenter('ko',{granularity:'word'}).segment('한국어 문장입니다abc 한1')].map(x=>x.segment+(x.isWordLike?'*':'')).join('|')"), "한국어*| |문장입니다*|abc*| |한*|1*");
}

#[test]
fn words_status() {
    assert_eq!(run("[...new Intl.Segmenter('en',{granularity:'word'}).segment('a_b __ _ 1_ 3.5 can\\'t ⺀⺀ 〆 ア_ 漢ー')].map(x=>x.segment+(x.isWordLike?'*':'')).join('|')"), "a_b*| |__*| |_| |1_*| |3.5*| |can't*| |⺀*|⺀*| |〆*| |ア_*| |漢*|ー*");
}

#[test]
fn words_containing() {
    assert_eq!(run("(()=>{const s=new Intl.Segmenter('ja',{granularity:'word'}).segment('東京都に住んでいます'); return [0,2,3,5,9,10].map(i=>{const d=s.containing(i); return d?d.segment+'@'+d.index:'u'}).join(',')})()"), "東京@0,都@2,に@3,んで@5,ます@8,u");
}

#[test]
fn words_mixed() {
    assert_eq!(run("[...new Intl.Segmenter('en',{granularity:'word'}).segment('ไทยabc日本語123ລາວ')].map(x=>x.segment).join('|')"), "ไทยabc|日本語|123ລາວ");
}

#[test]
fn appends_to_shared_strings_keep_every_version() {
    // Each version of `w` is kept, so appends happen while the old value is still held.
    let code = "let w = ''; const fs = []; for (let i = 0; i < 3000; i++) { w += 'ab'; fs.push(w); }
        let ok = true; for (let i = 0; i < 3000; i++) ok = ok && fs[i] === 'ab'.repeat(i + 1);
        let p = 'x'; const a = p + 'y', b = p + 'z', c = a + 'q';
        String(ok) + a + b + c + (a + a) + w.length";
    assert_eq!(run(code), "truexyxzxyqxyxy6000");
}

#[test]
fn appends_build_the_same_string_as_join() {
    let code = "function f() { let u = '', v = ''; const parts = [];
          for (let i = 0; i < 20000; i++) { u = u + '<li>' + i + '</li>'; v += String.fromCharCode(0x3040 + i % 80); parts.push('<li>' + i + '</li>'); }
          const o = { s: '' }; for (let i = 0; i < 5000; i++) o.s += 'é😀';
          return [u === parts.join(''), v.length, v.charCodeAt(19999), o.s.length, o.s.slice(-3)].join(); }
        f()";
    assert_eq!(run(code), "true,20000,12431,15000,é😀");
}

#[test]
fn a_throwing_compound_add_leaves_the_variable() {
    let code = "function f() { let s = 'a'; try { s += Symbol(); } catch (e) {} let t = 1; try { t += Symbol(); } catch (e) {}
          let u = 'q'; try { u += { toString() { throw 1; } }; } catch (e) {} return [s, t, u].join(); } f()";
    assert_eq!(run(code), "a,1,q");
}
