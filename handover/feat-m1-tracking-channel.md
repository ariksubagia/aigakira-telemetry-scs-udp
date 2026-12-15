# Handover: feat/m1-tracking-channel

- **Date:** 2026-12-15
- **Milestone:** M1
- **State:** ready for review, **needs in-game check**

## 1. Goal and status

The plugin sends job data to the Trukari daemon over a signed local channel.
Protocol: `docs/tracking-channel.md`. The daemon side is in
`aigakira-trukari-dev`, same branch name.

| Step | Status |
|---|---|
| Protocol document with test vector | done |
| Plugin: transport, handshake, signatures, records, reconnect | done |
| All coach stages, customer priorities, ceilings from the daemon | done |
| Check with a small fake game (section 4) | done |
| Check in the real games | **not done**, steps in section 4 |

## 2. Decisions and deviations

- **Proton uses loopback TCP instead of a pipe.** Tried first: a Wine program
  neither finds a pipe nor opens a Unix socket of a native Linux program.
- **Tokio (one thread) for the channel.** Blocking pipe calls cannot be
  cancelled in safe Rust, and a thread that still runs when the game unloads
  the DLL would crash it. The module stays `#![forbid(unsafe_code)]`.
- **No built-in secret.** It could be read out of the file. The key comes from
  X25519 for each connection; the process check is in the daemon.
- **`state` reuses the UDP object**, so recordings and channel look the same to
  job detection.
- **Events, jobs and coach routes are confirmed records**, so a daemon restart
  loses nothing (last 256).
- `[tracking] trukari = false` in the settings file turns the channel off.

## 3. Next steps and blockers

- Next: the in-game check below. The m1-01 check is also still open; both can
  be done in the same runs.
- After 256 unconfirmed records the oldest are dropped. The daemon sees the gap
  in `rec`.
- Not verified: the real games, real Windows (only Wine), Steam's container and
  Flatpak Steam, FPS.

## 4. How to test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
tools/build.sh
```

Result at handover: 40 tests passed, no Clippy warnings, DLL and `.so` built
with two exports.

Release builds loaded by a fake game (official SDK 1.17 headers, programs named
`eurotrucks2` and `amtrucks`) against the real daemon:

| Setup | Handshake, 9 records each for ETS2 and ATS | Other program name |
|---|---|---|
| Native Linux, Unix socket | passed | refused |
| Proton 8.0, 9.0, 10.0, 11.0, Experimental, TCP | passed | refused |
| Wine 11.23, TCP | passed | refused |
| Windows daemon and game in Wine 11.23, named pipe | passed (ETS2 only) | refused |
| Daemon killed, records created, daemon started again (native) | all 9 arrived once | - |

The Proton runs started its Wine directly, without Steam's container.

### In the game

Preparation: `tools/install-game-plugin.sh`; in `aigakira-trukari-dev` run
`cargo run --release -p trukari-companion-daemon` in a terminal.

| # | Do this | Expect |
|---|---|---|
| 1 | Start ETS2 under Proton | daemon: `game connected ... process="eurotrucks2"`; `game.log.txt`: `connected to Trukari` |
| 2 | Take and deliver a short job, with a toll or fine | `tracking record` lines: `Job` with data, the events, `Job { .. None }` |
| 3 | Stop the daemon (Ctrl+C) during a job, get a fine, start it again | connected again within about 3 s; the fine arrives once |
| 4 | ETS2 coach job | `Bus` with all `stops`, again at each stop |
| 5 | ATS: freight job and car job | as 2; the car job has `prio_*` values |
| 6 | Quit the game with the daemon running | `game closed the tracking channel`; the game closes normally, `worker joined: true` |
| 7 | Start the daemon only after the game | connected within about 3 s |
| 8 | FPS with and without the daemon | no difference |
| 9 | Native Linux game and real Windows, if available: 1, 2, 6 | same; Windows uses the pipe |

If 1 fails with "not from the game", note the name in the message.

## 5. Crash safety

| Check | Status |
|---|---|
| No panicking code outside tests | yes, denied by Clippy |
| Entry points touched | SDK callbacks: `catch_unwind` in `scs-sdk-plugin`. New thread `aigakira-tracking`: `supervise`, restarts after a panic and keeps its records |
| Game thread | only `try_lock`, `try_send` and `notify_one`; never waits |
| Unloading | every connect, read and write can be cancelled; the thread is joined within 500 ms, also if the daemon hangs |
| Sizes | 4 KB per message from the daemon, 256 records, 32 coach stops |
| Failure tests | hanging daemon with full queue and shutdown, no daemon, forged and changed messages, random input, bad settings, reconnect |
| Known crash risks left | if the thread does not end in 500 ms it is left running, as with the UDP thread; not seen in any test |
