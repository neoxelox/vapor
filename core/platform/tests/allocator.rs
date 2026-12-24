//! The arenas belong to the whole process, so each case runs in a process
//! of its own: this test starts itself again.
#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::process::Command;
use std::sync::{Arc, Barrier};

const THREADS: usize = 8;

#[test]
fn many_threads_share_two_arenas_unless_the_environment_says_another_number() {
    let arenas_with = |limit: Option<&str>| -> usize {
        let mut child = Command::new(std::env::current_exe().expect("this test"));
        child.args(["count_the_arenas", "--exact", "--ignored", "--nocapture"]);
        child.env_remove("MALLOC_ARENA_MAX");
        if let Some(limit) = limit {
            child.env("MALLOC_ARENA_MAX", limit);
        }
        let output = child.output().expect("the child runs");
        let said = String::from_utf8_lossy(&output.stdout);
        said.lines()
            .find_map(|line| line.split_once("arenas: "))
            .unwrap_or_else(|| panic!("no count in {said}"))
            .1
            .trim()
            .parse()
            .expect("a number")
    };
    assert_eq!(arenas_with(None), 2);
    assert_eq!(arenas_with(Some("")), 2);
    assert_eq!(arenas_with(Some("5")), 5);
}

#[test]
#[ignore = "a child of the test above"]
fn count_the_arenas() {
    vapor_platform::allocator::share_arenas();
    // Each thread takes memory while all the others hold theirs.
    let together = Arc::new(Barrier::new(THREADS));
    let threads: Vec<_> = (0..THREADS)
        .map(|_| {
            let together = together.clone();
            std::thread::spawn(move || {
                together.wait();
                let held = vec![1_u8; 10_000];
                together.wait();
                held.len()
            })
        })
        .collect();
    for thread in threads {
        assert_eq!(thread.join().expect("a thread"), 10_000);
    }
    println!("arenas: {}", books().matches("<heap nr=").count());
}

/// What the allocator says of itself, as XML.
fn books() -> String {
    let mut text: *mut libc::c_char = std::ptr::null_mut();
    let mut length: libc::size_t = 0;
    // SAFETY: the stream writes into a buffer that it makes, and puts its
    // address and its length into the two variables, which outlive it. The
    // buffer is whole once the stream is closed, and is freed one time.
    unsafe {
        let stream = libc::open_memstream(&raw mut text, &raw mut length);
        assert!(!stream.is_null());
        assert_eq!(libc::malloc_info(0, stream), 0);
        assert_eq!(libc::fclose(stream), 0);
        let books = std::slice::from_raw_parts(text.cast::<u8>(), length).to_vec();
        libc::free(text.cast());
        String::from_utf8(books).expect("text")
    }
}
