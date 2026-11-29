//! Tool trait, built-ins, workspace confinement and the `Sandbox` trait. Phase 2 onwards.

/// Names and descriptions of the built-ins a plan may ask for. The implementations land in Phase 2.
pub const BUILTIN_TOOLS: &[(&str, &str)] = &[
    ("read_file", "read a file in the run workspace"),
    ("list_dir", "list a directory in the run workspace"),
    ("write_file", "write a file in the run workspace"),
    ("note", "keep a private scratch note"),
];
