# T2.4 Implementation Todo

## 1. Core (patok-core)
- [ ] Add `ProfileAction` enum in `settings/mod.rs`
- [ ] Add `validate_profile_name` function in `settings/mod.rs`
- [ ] Add `EngineEvent::ProfilesChanged` in `event/engine.rs`
- [ ] Add `Snapshot.profiles` and `Snapshot.profile` fields

## 2. Config (patok-config)
- [ ] Add `ProfileInfo` struct and fields to `DaemonConfig` in `daemon.rs`
- [ ] Add profile override tracking in `load_daemon`
- [ ] Add `daemon_help` arms for profile actions
- [ ] Add persist functions in `persist.rs`:
  - `select_daemon_profile`
  - `create_daemon_profile`
  - `rename_daemon_profile`
  - `delete_daemon_profile`
- [ ] Update `write_profile_field` to not delete empty profile tables
- [ ] Export new items from `lib.rs`

## 3. Wire and server
- [ ] Add `ProfileCommand` and `RenameProfile` to proto
- [ ] Add wire mappings in `patok-wire/src/lib.rs`
- [ ] Add server handler in `server.rs`

## 4. Engine
- [ ] Add `apply_profile_action` in `engine/settings.rs`
- [ ] Add `profiles` to `Central` state in `state.rs`
- [ ] Initialize profiles in `config.rs`
- [ ] Emit `ProfilesChanged` event in `swap_settings`
- [ ] Fill snapshot fields in `commands.rs`

## 5. TUI
- [ ] Add `FieldKind` variants for profile actions in `overlay.rs`
- [ ] Add `HideWhen::DefaultProfile`
- [ ] Add state: `profiles`, `active_profile`, `rename_from`, `armed_delete`
- [ ] Add `Action::Profile` variant
- [ ] Add profile handling in `run.rs`
- [ ] Add profile override mapping
- [ ] Add UI rendering in `ui/settings.rs`
- [ ] Update drift test exemptions

## 6. Tests and docs
- [ ] Add persist tests
- [ ] Add config tests
- [ ] Add engine tests
- [ ] Add TUI tests
- [ ] Regenerate snapshots
- [ ] Update README

## Verification
- [ ] Run all checks from AGENTS.md
