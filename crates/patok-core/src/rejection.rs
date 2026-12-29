//! The engine's start-command rejection texts the shell must recognise
//! verbatim (the headless driver maps them to its outcomes), shared here so
//! the two sides never drift apart on copied string literals.

/// The `Build` start command's rejection when a build session is active.
pub const BUILD_ALREADY_RUNNING: &str = "a build is already running";

/// The build start's rejection when the task store holds no pending task;
/// the engine appends the task file's name.
pub const NO_PENDING_TASKS: &str = "no pending tasks";
