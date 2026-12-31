//! One catalog for both sprite atlases. Compile-time paths, no runtime file reads.
macro_rules! catalog {
    ($($name:literal),+ $(,)?) => {
        pub const PATHS: &[&str] = &[$(concat!("icons/", $name, ".svg")),+];

        pub fn glyph(name: &str) -> Option<(&'static str, &'static [u8])> {
            match name {
                $($name => Some((concat!("icons/", $name, ".svg"),
                    include_bytes!(concat!("icons/", $name, ".svg")).as_slice())),)+
                _ => None,
            }
        }
    };
}

catalog!(
    "archive",
    "arrow-down",
    "arrow-up",
    "blocks",
    "brain",
    "chart-column",
    "check",
    "chevron-down",
    "chevron-left",
    "chevron-right",
    "circle-alert",
    "circle-stop",
    "circle-x",
    "clipboard-paste",
    "copy",
    "cpu",
    "database",
    "ellipsis",
    "file",
    "folder-open",
    "folder-plus",
    "folder",
    "gauge",
    "loader-circle",
    "logs",
    "message-square",
    "messages-square",
    "monitor",
    "palette",
    "pencil",
    "pin",
    "plus",
    "rotate-cw",
    "search",
    "send",
    "server",
    "settings-2",
    "settings",
    "smartphone",
    "square",
    "undo-2",
    "unlink",
    "wifi",
    "x",
);

pub fn load(path: &str) -> Option<&'static [u8]> {
    let name = path.strip_prefix("icons/")?.strip_suffix(".svg")?;
    glyph(name).map(|(_, bytes)| bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_unique_and_resolve_only_inside_the_catalog() {
        assert!(PATHS.windows(2).all(|pair| pair[0] < pair[1]));
        for path in PATHS {
            let svg = std::str::from_utf8(load(path).unwrap()).unwrap();
            assert!(
                svg.contains("<svg") && svg.contains("currentColor"),
                "{path}"
            );
        }
        for path in [
            "unknown",
            "icons/../x.svg",
            "icons/check",
            "icons/check.png",
        ] {
            assert!(load(path).is_none());
        }
    }
}
