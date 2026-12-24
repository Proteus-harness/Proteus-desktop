use proteus_codex_client::{Client, Error, Launch, Limits};
use serde_json::{Value, json};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    path::PathBuf,
};

thread_local! {
    static MAX_REQUEST: Cell<Option<usize>> = const { Cell::new(None) };
}

struct SizeProbe;

fn observe(size: usize) {
    let _ = MAX_REQUEST.try_with(|slot| {
        if let Some(previous) = slot.get() {
            slot.set(Some(previous.max(size)));
        }
    });
}

unsafe impl GlobalAlloc for SizeProbe {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        observe(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        observe(size);
        unsafe { System.realloc(ptr, layout, size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: SizeProbe = SizeProbe;

#[test]
fn rejected_large_text_does_not_allocate_a_second_copy_and_next_request_works() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let client = Client::spawn(Launch {
        program: "python3".into(),
        args: vec![
            "-u".into(),
            root.join("tests/peer.py").to_str().unwrap().to_owned(),
        ],
        cwd: root,
        limits: Limits {
            max_line_bytes: 4096,
            ..Limits::default()
        },
    })
    .unwrap();
    let text = Value::String("a".repeat(2 * 1024 * 1024));
    MAX_REQUEST.with(|slot| slot.set(Some(0)));
    let result = client.request("echo", text);
    let largest = MAX_REQUEST.with(|slot| slot.replace(None)).unwrap();
    assert_eq!(
        result,
        Err(Error::Protocol("outgoing frame exceeds byte limit".into()))
    );
    assert!(
        largest < 64 * 1024,
        "outbound encoder requested {largest} bytes"
    );
    assert_eq!(
        client.request("echo", json!("next message")).unwrap(),
        json!("next message")
    );
}
