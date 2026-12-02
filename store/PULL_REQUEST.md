## Plugin update

| | |
|---|---|
| Plugin ID | `io.github.yuzhi.opcua` (existing catalog entry, first published at `0.1.0` by merged PR #323) |
| Version | `0.3.2` |
| Publisher | `yuzhi` (unchanged — this is a version update, not a new listing or an identity transfer) |
| License | MIT (`LICENSE` inside the package); statically links MPL-2.0 dependencies — see `THIRD-PARTY` inside the package |
| Source | https://github.com/bobocha214/dbx-plugin-opcua/tree/v0.3.2 |
| Release | https://github.com/bobocha214/dbx-plugin-opcua/releases/tag/v0.3.2 |

`plugins/io.github.yuzhi.opcua.json` and `catalog/` were not edited by hand; the
only added file is `candidates/io.github.yuzhi.opcua.json`. `verified` is left to
maintainers.

## What's new in 0.3.2

- **An unreachable PLC no longer blocks the workbench.** `connection/connect` used to
  return an error whenever the dial failed, and that call is what decides whether the
  host opens the page at all — so an offline device, a wrong IP or an untrusted
  certificate left users with no page and no way to correct the address that lives
  inside it. It now returns `success: true` with `connected: false`, the transport
  error and a message pointing at the 设备 panel, matching the contract the Modbus
  plugin uses. `connection/test` still fails honestly: that call asks "is it
  reachable", so it must not answer `ok` for a server that does not respond.
- **Bounded connect attempts.** Endpoint discovery and the TCP connect had no
  deadline of their own, so a firewalled host could stall the host's open-workbench
  call for ~20s. They are now capped at 8s; the handshake that follows keeps its
  own 10s budget.
- **The device panel opens itself** when the boot-time auto-connect fails, instead of
  leaving a toast and an empty tree.
- **Build fixes** from the 0.3.1 follow-up: the `#[cfg(unix)]` write path was missing
  a `PermissionsExt` import (E0599 on every Unix target — Windows never compiles that
  branch, which is why only `windows-x64` produced an artifact on the first v0.3.1
  attempt), and `backend/Cargo.lock` must keep its `[[patch.unused]] dbx-plugin-sdk`
  record because the packaging CLI injects that patch and builds with `--locked`.
  CI now compiles the crate with `cargo check --all-targets --locked` on ubuntu,
  windows and macos for every push, and fails if that lock record disappears.

## What shipped in 0.3.1 (included)

- **A saved connection is a named workspace.** The create-connection form asks for
  a name only; host, port, user name and the certificate switch live in a 设备 panel
  inside the workbench. `device/connect` binds that device's session to the DBX
  connection id, so `opcua/*` calls still carry just the connection id.
- **Plugin-managed device registry** so MCP clients can address several PLCs without
  the host connection centre: `add_device` / `configure_device` / `list_devices` /
  `remove_device` / `connect_device` / `disconnect_device`.
- **Batch writes** (`write_many`, up to 100 points) with per-point results, plus the
  existing single-point `write`.
- Switching devices is a single click in the device list; the watch board is cleared
  and re-read from the new device, and in-flight reads for the previous device are
  discarded instead of painting stale values.

## Response to the review of 0.3.0 (shipped in 0.3.1)

| Point | What changed |
| --- | --- |
| 1. Device passwords left the host secret store and landed in a readable file | Fixed. The XOR-obfuscated `password_enc` field is gone from the registry entirely; `devices.json` now holds only non-sensitive fields (id, name, host, port, user name, trust flag, note). Passwords live in the sidecar process memory for the session only and are dropped on exit. The shared-location fallback (`std::env::temp_dir()`) is removed: with no per-user directory the registry stays in memory. On Unix the directory is created `0700` and the file written `0600` (`backend/src/paths.rs`). |
| 2. PLC passwords entered the model context through `add_device` / `configure_device` | Fixed. Both schemas no longer declare `password` / `secret` / `trust_insecure`, and the handlers reject those arguments with an explicit error (`devices::reject_credentials`). Credentials can only be typed by a human in the workbench. |
| 3. Write-back verification was claimed but did not exist | Fixed, not just reworded. `execute_ops` now reads each node back after a successful write and compares it (`values_match`: numeric, boolean and string normalisation). Outcomes are `verified` / `verify_failed` / `unverified` / `rejected` / `unknown`; only a matching read-back yields `verified`, and the message text follows the outcome. Tool descriptions were rewritten to match. |
| 4. Device tools were unconfirmed and could enable `trust_insecure` over MCP | Fixed. `add_device`, `configure_device`, `remove_device`, `connect_device` and `disconnect_device` all require `confirm: true` and otherwise return a `requiresConfirmation` summary without doing anything. `trust_insecure` cannot be set over MCP at all — it stays a workbench-only switch. |
| 5. Release notes described changes that never happened | Corrected. The 0.3.0 notes no longer claim that `host.ai`, the AI button or the permission set were removed (0.2.2 never had either), and the 0.2.2 block is no longer duplicated into 0.3.0. See the store candidate's `releaseNotes`. |
| Suggested: client key pair in a fixed, shared `/tmp` path | Fixed. `pki_dir()` is now `<user data dir>/dbx-opcua/pki`, created `0700`; there is no temp fallback — the sidecar refuses to start rather than write a private key somewhere another account can read. The stale directory from earlier builds was deleted locally. |
| Suggested: disconnect / remove left the event loop running | Fixed. `device/disconnect`, MCP `disconnect_device` and MCP `remove_device` now call `_loop_handle.abort()`, and both removal paths call `unbind_session_everywhere()` so no workbench connection is left pointing at a dead session. |
| Suggested: `window.confirm()` silently returns false in the plugin frame | Fixed. Confirmation is now an in-page dialog (`#modal`, plain DOM) used for "discard unsaved edits" and "delete device"; a regression test asserts `window.confirm` is never called. |

## Security notes

- **Default: certificate verification on.** No chain/hostname bypass unless the user
  opts in per device from the workbench (`trust_insecure`, default **off**), which
  logs an explicit MITM warning before enabling `trust_server_certs(true)`. MCP cannot
  flip this switch.
- **Credentials**: passwords reach the sidecar from the workbench form, are held in
  memory for the session, and are never written to disk, never returned in tool
  output (`hasPassword` is a boolean), and never accepted as MCP tool arguments.
- **On-disk state**: `devices.json` (non-sensitive fields) and the OPC UA client PKI
  material, both under the per-user data directory — `%LOCALAPPDATA%\dbx-opcua\` on
  Windows, `$XDG_DATA_HOME/dbx-opcua/` (or `~/.local/share/dbx-opcua/`) on Unix, mode
  `0700`/`0600`. No shared temp directory is used anywhere.
- **Endpoint selection** uses `connect_to_matching_endpoint`, so the security policy is
  whatever the selected endpoint declares; only `SecurityPolicy#None` endpoints are
  usable today (`Sign` / `SignAndEncrypt` are not implemented).
- **Write safety**: writes require `confirm: true`, are read back and compared, and are
  never retried automatically when the outcome is unknown.

## Capabilities

- **Connection provider** — workspace name only. Capabilities: `test`, `connect`,
  `disconnect`. `connection/connect` opens the workspace and does not dial an endpoint.
- **Workbench ("OPC UA browser")** — three-column layout with draggable dividers; a
  device panel (list + host/port/user/password/trust form) drives `device/connect`;
  the watch board polls watched points and supports in-place edit + explicit 写入.
- Sidecar methods: `plugin/initialize`, `connection/test`, `connection/connect`,
  `connection/disconnect`, `opcua/root`, `opcua/browse`, `opcua/read`,
  `opcua/readMany`, `opcua/write`, `mcp/tools`, `mcp/call`, `device/list`,
  `device/add`, `device/configure`, `device/remove`, `device/connect`,
  `device/disconnect`.
- **MCP / AI** — 12 tools: `roots`, `browse`, `read`, `read_many` (read-only);
  `write`, `write_many` (confirm-gated, read-back verified); `add_device`,
  `configure_device`, `list_devices`, `remove_device`, `connect_device`,
  `disconnect_device` (confirm-gated; no credential parameters). `browse` is capped at
  200 entries; results are capped at 192 KiB with credential-shaped strings redacted.
- Not implemented: method calls (`Call`), subscriptions / monitored items, historical
  reads, `Sign` / `SignAndEncrypt`.
- Icons: `assets/plugin.svg` is the official OPC UA wordmark SVG (512×512 canvas, the
  mark embedded as one base64 PNG — no external references, no `<script>`, no remote
  fonts); all three manifest icon slots point at it. `ui/icon.svg` is the same file with
  its `viewBox` cropped to the mark (`24 204 464 104`) so the title bar can show it as a
  96×22 lockup.

## Permissions, data access, and network access

Manifest permissions: `host.workbench`, `host.connections:read`.

- `host.workbench` — renders the plugin UI inside the host workbench sandbox.
- `host.connections:read` — reads the sanitized connection list so the UI can pass a
  `connectionId` to the sidecar.
- **Not requested:** `host.ai`, `host.storage`, `host.binary`, filesystem or clipboard
  permissions. The workbench has no AI entry; AI runs in the DBX panel over the same MCP
  tools.
- **Network** — outbound `opc.tcp://host:port` to endpoints the user configured
  (default 4840). Nothing else: no telemetry, no discovery service, no third-party API.
  The sidecar listens on no port and accepts no inbound connections.
- **Filesystem** — no user files read or written; only the plugin's own state directory
  described above.

## Native sidecar behavior

Rust sidecar (`bin/<target>/dbx-plugin-opcua`), one binary per platform, built from
`backend/src`.

- Transport: `stdio-jsonl` JSON-RPC 2.0 over stdin/stdout; logs go to stderr, written
  line-atomically.
- Subprocesses: none. Privileges: the current OS user's.
- Dependencies: `async-opcua-client` / `async-opcua-types` 0.19.0, `serde`, `serde_json`,
  `tokio` — pure Rust, no OpenSSL and no C toolchain. `backend/Cargo.lock` is committed so
  CI builds resolve the same versions.
- Sessions open on `connection/connect` (workspace) and `device/connect` / MCP
  `device_id`, and close on disconnect, device removal or sidecar exit. Session entries
  carry a connection-identity fingerprint; a mismatch forces a fresh handshake.
  Disconnect/remove abort the event loop rather than only dropping its handle.

## Build provenance

Candidates are the unsigned `.dbxp` assets attached to release `v0.3.2`, built by
`t8y2/dbx/.github/workflows/plugin-release-reusable.yml` on one native runner per
target — five targets: `linux-x64`, `linux-arm64`, `windows-x64`, `darwin-x64`,
`darwin-arm64`. SHA-256 and size are pinned to the bytes the release workflow uploaded;
`release-candidates.json` on the release carries the same values.

## License

MIT for the plugin code; the statically linked OPC UA crates are MPL-2.0 and a
`THIRD-PARTY` notice ships inside the package.

## Homepage or support URL

https://github.com/bobocha214/dbx-plugin-opcua

## Confirmation

- [x] The candidate packages are unsigned and match the disclosed source tag.
- [x] I have not included private keys, tokens, credentials, or proprietary data.
- [x] The candidates are listed in `candidates/io.github.yuzhi.opcua.json`;
      `plugins/` and `catalog/` were not edited manually.
- [x] `verified` is left to the maintainers.
