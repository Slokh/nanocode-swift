# Migrating to the app-host SDK layer

The Rust side of this package now sits on the SDK's `nanocode-app-host` crate. Session settings, provider clients, approvals, sessions, session commands and the host wire live there; this crate supplies the platform (files, the simulated shell, SQLite, MCP, hands, runners, plan sign-ins, payments, the wallet). The Swift and TypeScript public APIs were not in production, so this change breaks them on purpose.

## Swift

- The C ABI is gone. `include/nanocode.h`, `nanocode_start`, `nanocode_send` and `nanocode_stop` are replaced by the UniFFI-generated `startBridge(start:outlet:)`, `Bridge.send(message:)`, `Bridge.stop()` and the `BridgeOutlet` protocol in the `NanocodeAppHost` module. `NanocodeRuntime` drives these for you; only code that called the C functions directly must change.
- The `nanocode_swiftFFI` module map replaces `NanocodeFFI`'s header. Link the new XCFramework built by `scripts/build-ffi.sh`; the prebuilt release named in `ffi-release.json` predates this change.
- `HostTool` takes `needsApproval:` (default `false`). When it is `true`, the approval handler set with `setApprovalHandler` is asked before the tool runs; `.allowAlways(rule:)` with the tool's name stops further asks for that runtime.
- The step-one typed surface (`startSession`, `AppSession`, `AppHost`, `AppSettings`, `AppTool`, `SessionEvent`) is removed. Use `NanocodeRuntime` with `setModel`, `setApprovalHandler` and `register`; `Examples/AppHost` shows the same flow.

## Shell

- The simulated shell is the SDK's psh workspace. The `shell` key of the start configuration, the bundled QuickJS shell and `ts-revision.json` are removed. `pip`, `wasm` and `node` no longer run in the simulated shell.

## Payments and the wallet

- Payments run in the SDK's `nanocode-app-payments` crate. The external `mpp` and `tempo-alloy` crates are removed.
- `WalletRecord` holds `account`, `keyAddress`, `expiry` and the SDK's `credentials` JSON. A wallet that an earlier build saved does not load, so the user signs in with Tempo ID again.
- Payment channels stay in `payments/channels.db` in the data directory, now written by the SDK's channel store. Reading channels that the earlier build wrote was not tested.

## Saved sessions

Saved sessions in `nanocode.sqlite` still open today: the records store and session log formats have not changed. Later steps of this restructure do not promise that, and an app may need to start from an empty data directory after updating.
