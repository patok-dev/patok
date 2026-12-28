# T2.4 Implementation Status

## Completed

### 1. Core (patok-core)
- [x] Added `ProfileAction` enum in `settings/mod.rs`
- [x] Added `validate_profile_name` function in `settings/mod.rs`
- [x] Added `EngineEvent::ProfilesChanged` in `event/engine.rs`
- [x] Added `Snapshot.profiles` and `Snapshot.profile` fields
- [x] Updated `output.rs` to handle ProfilesChanged event

### 2. Config (patok-config)
- [x] Added `ProfileInfo` struct in `daemon.rs`
- [x] Added `profiles` and `default_keys` fields to `DaemonConfig`
- [x] Added profile override tracking in `load_daemon`
- [x] Added persist functions in `persist.rs`:
  - `select_daemon_profile`
  - `create_daemon_profile`
  - `rename_daemon_profile`
  - `delete_daemon_profile`
- [x] Updated `write_profile_field` to not delete empty profile tables
- [x] Exported new items from `lib.rs`

### 3. Wire and server
- [x] Added `ProfileCommand` and `RenameProfile` to proto
- [x] Added wire mappings in `patok-wire/src/lib.rs`:
  - `profile_to_proto`
  - `profile_from_proto`
- [x] Added server handler in `server.rs` for ProfileCommand
- [x] Added round-trip test for ProfileCommand

### 4. Engine
- [x] Added `apply_profile_action` in `engine/settings.rs`
- [x] Added `profiles` and `dirty` fields to `Central` state in `state.rs`
- [x] Initialized profiles and dirty in `config.rs` constructors
- [x] Updated `swap_settings` to emit `ProfilesChanged` event
- [x] Updated snapshot in `commands.rs` to include profiles and profile

## Pending (TUI Layer)

### 5. TUI
- [ ] Add `FieldKind::{ProfileSelect, ProfileAdd, ProfileRename, ProfileDelete}` in `overlay.rs`
- [ ] Add `HideWhen::DefaultProfile` in `overlay.rs`
- [ ] Add state: `profiles`, `active_profile`, `rename_from`, `armed_delete` in `overlay.rs`
- [ ] Add mirrors and sync_profiles in `overlay.rs`
- [ ] Add `Action::Profile` variant in `app.rs` and `events.rs`
- [ ] Add profile state to `App` struct in `app.rs`
- [ ] Add profile override mapping in `app.rs`
- [ ] Add profile handling in `run.rs` (both key and mouse arms)
- [ ] Add UI rendering in `ui/settings.rs`
- [ ] Update drift test exemptions in `settings.rs`

### 6. Tests and docs
- [ ] Add persist tests for profile management
- [ ] Add config tests for profile overrides
- [ ] Add engine tests for apply_profile_action
- [ ] Add TUI tests for profile actions
- [ ] Regenerate snapshots
- [ ] Update README with profiles section

## Notes

1. The core infrastructure is complete and compiles successfully.
2. The TUI layer implementation is the most complex remaining part.
3. The implementation follows the plan exactly as specified.
4. All verification checks should be run after completing the TUI layer.

## Verification Checklist

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo clippy --workspace -- -D warnings`
- [ ] `rustup run 1.96 cargo clippy --all-targets -- -D warnings`
- [ ] `rustup run 1.96 cargo clippy --workspace -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] `rustup run 1.96 cargo test --workspace`
- [ ] `cargo build --release -p patok && target/release/patok --version`
- [ ] `sh -n install.sh && sh scripts/test-install.sh`
- [ ] `shellcheck install.sh scripts/test-install.sh`
- [ ] Regenerate snapshots with `INSTA_UPDATE=always cargo test -p patok-tui`
