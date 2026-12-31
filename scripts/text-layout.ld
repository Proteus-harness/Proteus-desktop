/* Group related functions so a page fault in an ordinary chat pulls in less
   unrelated code. Separate input patterns give each family a contiguous run.
   These are ordering hints, not a list of required Rust symbols. LLD keeps
   its default placement for unmatched sections and all other segments. */
SECTIONS {
  .text : {
    *(.text.*settings*)
    *(.text.*catalog*)
    *(.text.*picker_menu*)
    *(.text.*popovers*)
    *(.text.*completion_menu*)
    *(.text.*code_action_menu*)
    *(.text.*terminal*)
    *(.text.*worktrees*)
    *(.text.*slider*)
    *(.text.*checkbox*)
    *(.text.*dialog*)
    *(.text.*highlighter*)
    *(.text.*regex_automata*)
    *(.text.*regex_syntax*)

    *(.text.*toml_edit*)
    *(.text.*winnow*)

    *(.text.*accesskit_unix*)
    *(.text.*accesskit_atspi*)
    *(.text.*zvariant*)
    *(.text.*zbus*)
    *(.text.*object_server*)

    /* Remote pairing, network discovery, TLS and the remote transport. */
    *(.text.*proteus_remote*)
    *(.text.*iroh*)
    *(.text.*noq_*)
    *(.text.*n0_dns*)
    *(.text.*netlink*)
    *(.text.*rustls*)
    *(.text.*reqwest*)
    *(.text.*hyper*)
    *(.text.*_2h2*)

    /* Keep rich views and image codecs off the plain chat path. */
    *(.text.*declarative*)
    *(.text.*render_image*)
    *(.text.*markdown*)
    *(.text.*html5ever*)
    *(.text.*_3exr*)
    *(.text.*image_webp*)
    *(.text.*tiff*)
    *(.text.*zune_jpeg*)
  }
} INSERT BEFORE .init;
