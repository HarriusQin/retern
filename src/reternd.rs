// Compile the shared dispatch as a standalone server. Cargo fixes the role at
// build time, so neither PATH nor argv[0] can select another executable.
include!("main.rs");
