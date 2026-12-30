#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| vapor_fuzz::git_files(data));
