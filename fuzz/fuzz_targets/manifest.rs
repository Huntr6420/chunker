#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    chunker_fuzz::fuzz_manifest_bytes(data);
});
