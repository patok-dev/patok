//! The engine's start-command rejection texts the shell must recognise
//! verbatim (the headless driver maps them to its outcomes), shared here so
//! the two sides never drift apart on copied string literals.

/// The `Build` start command's rejection when a build session is active.
pub const BUILD_ALREADY_RUNNING: &str = "a build is already running";

/// The build start's rejection when the task store holds no pending task;
/// the engine appends the task file's name.
pub const NO_PENDING_TASKS: &str = "no pending tasks";

/// The pinned-profile build start's rejection when the task file does not
/// exist; the engine appends the file's name. Distinct from
/// [`NO_PENDING_TASKS`], which always means the file was read.
pub const NO_TASK_FILE: &str = "no task file";
