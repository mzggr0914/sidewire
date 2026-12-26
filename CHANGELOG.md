# Changelog

## Unreleased

## 1.3.0

- Complete paths containing spaces and shell metacharacters in the Windows local shell editor. Unique quoted paths get a closing quote automatically.
- Show live transfer progress, speed and ETA for push, pull and APK uploads, with per-device rows for multi-device pushes and a `--no-progress` option.
- Stage regular file transfers alongside the destination and replace each file only after a successful transfer.
- Close active secure sessions and their tunnels on pairing removal in the WebUI or desktop CLI. The Android wire protocol stays at 1.4.
- Update Rust dependencies including Snow 0.10.3 and Postcard 1.2.0, remove unused heapless support and update Vite, pnpm and D8.

Update the KernelSU module and desktop CLI together, then restart any running `sidewire server`. File replacement requires write access to the destination directory and space for the incoming file. SideWire refuses to replace symlinks and special files.

## 1.2.1

- Install or update SideWire without rebooting on KernelSU builds with Hot install support. The WebUI is available immediately. An update restarts an already running daemon, and installations honor the Autostart setting.
- Start Android shell PTY sessions in `/data/local/tmp` for the shell identity and `/` for root.

## 1.2.0

- Removed `clipboard push` and `clipboard pull`. Use `sidewire clipboard set "text"` to write to Android and `sidewire clipboard get` to read to stdout. Scripts that sync the PC clipboard must handle the PC clipboard explicitly.
- Windows Terminal now edits ordinary commands locally at Android shell prompts. Programs and password prompts use the remote PTY. Protocol 1.4 peers keep active network shells responsive with a session-scoped CPU wake lock and device activity frames.
- Preserve Korean text, emoji and multiline paste with bidirectional PTY flow control and nonblocking Android PTY I/O. Enter waits for pending Tab completion, and background output preserves UTF-8 characters split across frames.
- Fix file pulls interrupted by short Android pipe reads and use the KernelSU module update feed.
- Improve WebUI responsiveness during daemon restarts and leave the PC host field blank until an address is saved.
- Stop pairing PIN creation if the device cannot read enough random bytes.
- Add Dependabot updates and a weekly pnpm audit, clarify build instructions and request the installed CLI version in bug reports.

## 1.1.0

- use Bash and Linux or WSL for the default build and release commands
- build the KernelSU module on Ubuntu in CI while keeping native Windows and macOS builds

## 1.0.8

- use the remote shell's interactive editor on Windows so pasted commands and prompts share the same output stream
- update Rust and WebUI dependencies, including the Noise library, while preserving compatibility with existing SideWire peers
- update CI tooling, Android NDK to r30, and D8 to 9.5.33

## 1.0.7

- support installing test-only APKs with `sidewire install -t` or `--allow-test`

## 1.0.6

- use process-specific temporary files when trimming the Android daemon log
- standardize CI and release builds on pnpm 12.3.4 through the pnpm setup action
- support native pnpm executables as well as command shims in Windows build scripts
- enforce Prettier formatting separately from Rust formatting and format the clipboard helper and supported sources
- update the security support policy to the latest stable release and add a Korean translation

## 1.0.5

- allow single-file pull into an existing local directory while preserving the remote file name

## 1.0.4

- correct the documented wire protocol version to 1.2 in both READMEs
- update the module homepage and support links to the current repository

## 1.0.3

- re-release 1.0.2 with release immutability enabled; no functional changes

## 1.0.2

- can run commands through shell

## 1.0.1

- add KernelSU Modules Repo metadata and publish the stable release from the official organization

## 1.0.0

- add protocol 1.2 receive-window flow control for file chunks while preserving protocol 1.1 fallback behavior
- parallelize recursive file transfers with bounded `--jobs` concurrency and batch remote directory creation
- reduce transport hot-path contention by removing async locks from per-frame stream routing
- harden stream cancellation, writer shutdown, and secure-frame buffering under stalled or canceled transfers
- reduce Android outbound idle overhead with handshake-aware reconnect backoff, rate-limited failure logs, and startup log trimming
- keep the Android clipboard helper persistent across requests to avoid repeated `app_process`/JVM startup overhead
- standardize CI and release WebUI builds on pnpm 12.3.4

## 0.9.9

- use the configured SideWire device name as the Android PTY hostname so shell prompts show names like `A32` instead of `android`

## 0.9.8

- force the extensionless Android `sidewirectl` script to LF in Windows release checkouts and reject CRLF during packaging
- resolve the WebUI controller from active or staged KernelSU module paths so controls work immediately after install/update
- isolate logical-stream backpressure so a stalled PTY, logcat, or transfer cannot block the shared transport reader
- add protocol 1.1 stream cancellation with protocol 1.0 fallback behavior
- tolerate transient heartbeat delays and replace stale sessions when an outbound device reconnects
- make file push accept remote directories like ADB and surface destination errors before streaming the file

## 0.9.7

- keep Windows logcat/PTY/exec streaming alive across invalid or split UTF-8 bytes
- preserve raw stream bytes when stdout/stderr are redirected instead of attached to a Windows console

## 0.9.6

- detached WebUI-started Android daemon from the manager app cgroup via KernelSU module actions
- kept boot autostart on the direct KernelSU service path

## 0.9.5

- added negotiated connection heartbeats and faster outbound reconnects
- fixed Android shell identity execution under KernelSU
- fixed clipboard get/set/clear on Samsung Android 13 and provisioned the helper for shell access
- made Windows local control Named Pipe startup more resilient to transient disconnects
- relicensed SideWire under GNU GPL v3 (`GPL-3.0-only`)
- added native macOS host builds for Apple Silicon and Intel

## 0.9.4

- made pairing independent of the desktop server lifecycle
- improved outbound reconnect behavior after pairing
- fixed pairing PIN generation on Android shell arithmetic
- added WebUI log auto-scroll and pairing copy cleanup

## 0.9.3

- fixed stale daemon recovery across module upgrades
- made pairing-listener bind failures fatal instead of leaving a half-working daemon

## 0.9.2

- removed ANSI control sequences from module logs

## 0.9.1

- improved Windows Named Pipe startup errors
- treated a missing daemon log as a normal empty state

## 0.9.0

- added clipboard support
- replaced local TCP control with Windows Named Pipe / Unix socket IPC
- added protocol 1.0 capability negotiation
- hardened pairing and moved Android trust state to persistent storage
