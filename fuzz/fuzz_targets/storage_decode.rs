#![no_main]
use libfuzzer_sys::fuzz_target;

// IndexedDB data read back from disk: a damaged or truncated profile file must fail to
// load, not crash the browser. Byte 0 picks the decoder.
fuzz_target!(|data: &[u8]| {
    use nirvana_storage::idb::DatabaseData;
    use nirvana_storage::{IdbKey, KeyPath};
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    match pick % 3 {
        0 => {
            let _ = DatabaseData::decode(rest);
        }
        1 => {
            let mut pos = 0;
            while pos < rest.len() {
                let before = pos;
                if IdbKey::decode(rest, &mut pos).is_err() || pos <= before {
                    break;
                }
            }
        }
        _ => {
            let mut pos = 0;
            let _ = KeyPath::decode(rest, &mut pos);
        }
    }
});
