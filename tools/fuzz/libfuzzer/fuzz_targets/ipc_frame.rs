#![no_main]

// The target checks the size of what a refused frame allocates.
#[global_allocator]
static ALLOCATOR: vapor_fuzz::LargestAllocation = vapor_fuzz::LargestAllocation;

libfuzzer_sys::fuzz_target!(|data: &[u8]| vapor_fuzz::ipc_frame(data));
