//! Real-window input regression probe for the production chat scroller.
//! Run inside an isolated native display; see chat_scrolling/README.md.
#![allow(dead_code)]

#[path = "../vendor/proteus-ui/mod.rs"]
mod primitives;
#[path = "../src/startup_trace.rs"]
mod startup_trace;
const APP_ID: &str = "dev.proteus.chat-scrolling-fixture";

#[path = "chat_scrolling/ui.rs"]
mod ui;

// The fixture has fixed rows; snapshot anchoring only needs their identities.
mod transcript {
    pub struct Entry {
        pub key: u64,
    }
}

fn main() {
    ui::chat::run();
}
