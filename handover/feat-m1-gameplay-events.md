# Handover: feat/m1-gameplay-events

- **Date:** 2026-12-15
- **Milestone:** M1
- **State:** ready for review, **needs in-game check**

## 1. Goal and status

The plugin reports gameplay events and full-rate tracking values over UDP.

| Step | Status |
|---|---|
| Gameplay events: delivered, cancelled, fined, ferry, train, toll | done |
| Coach (ETS2) and car (ATS) job events and job info | done |
| Overspeed counters, mandatory break, Convoy time offset | done |
| `udp_listen.py --events` and `--record`, `fake_game.py` events, README | done |
| Check in the real games | **not done**, steps in section 4 |

## 2. Decisions and deviations

- **`schema` stays `aigakira.scs.telemetry/1`**, new `schema_rev: 2`. TouchMe
  and Touch Portal compare `schema` exactly and would reject a new value.
- **Events repeat for 5 s with an id**, because UDP can lose a datagram.
- **Datagram limit 3072 -> 4096 bytes**, the receive buffer of map and
  overlay. Events that do not fit take turns.
- **`rest_stop_min` is `null` when the game gives no value.** Before, it was 0
  until the first value, or kept the last one.
- **Overspeed time is real seconds** on the SDK clock that stops in pause. A
  stretch of at least the grace time counts in full. The ceilings are in
  `[tracking]` of the settings file and in every datagram.
- **`src/sdk_ext.rs`:** coach, car and break names come from the official SDK
  1.17 headers; the Rust crate only knows SDK 1.14.
- Car jobs use the existing `job` object with `kind: "car"`, so map and
  overlay show them too.
- Fixed on the way: a discrete change was not sent at once when the worker
  was busy in that frame; a panicked worker stayed dead until restart.
- New branch `staging`, cut from `main`.
- Not reformatted: the repo has no `rustfmt.toml` and the old code is not in
  `cargo fmt` style.

## 3. Next steps and blockers

- Next: the in-game check below.
- The UDP `bus` object only has the current stage. All stages, and the
  customer priorities of car jobs, belong in the tracking channel.
- The overspeed ceiling for ATS is the truck one, also while driving a car.
- Not verified: anything in the real game, Windows without Proton.

## 4. How to test

```bash
cargo test
cargo clippy --all-targets -- -D warnings
tools/build.sh
```

- Result at handover: 30 tests passed, no Clippy warnings, DLL and `.so`
  built with two exports. The `.so` also ran in a small fake game built
  against the official SDK 1.17 headers (ETS2 schema 1.22 and 1.9, ATS 1.8):
  all values arrived, no type mismatch, clean shutdown.

### In the game

Preparation: `tools/install-game-plugin.sh`. Remove an old
`aigakira_telemetry_ets2_udp.dll` from `plugins/` if there is one, otherwise
two versions send at once. Then, per run:

```bash
python3 tools/udp_listen.py --events --record ets2-freight.jsonl
```

If Touch Portal uses port 45454, add a free port to `targets` and use `--port`.

| # | Do this | Expect |
|---|---|---|
| 1 | ETS2: short freight job with a toll, a fine and, if possible, a ferry and a train | one `EVENT` line each, then `job.delivered` with `distance_km` and `cargo_damage` |
| 2 | ETS2: take a job and cancel it | `job.cancelled` with `penalty` |
| 3 | Drive over 100 km/h for 5 s, then for 15 s | `over_counted_s` stays 0, then jumps to about 10 and runs on |
| 4 | Drive 5 minutes with fatigue on, then off (new recording) | note whether `rest_stop_min` counts down, stands still or is `null`; same for `mandatory_break_min` |
| 5 | ETS2: coach job with at least 3 stops | `bus` changes at each stop, `prev_arrived_min` is filled, then `bus_job.completed` |
| 6 | ATS: freight job | as 1 |
| 7 | ATS: one parcel job with several drops, one car delivery | `job.kind` = `car`; note if each drop is its own `car_job.delivered` |
| 8 | ATS: drive an Atlas route without a job | note any `EVENT` of type `other` |
| 9 | Native Linux build, if installed: repeat 1 | same events as under Proton |
| 10 | TruckersMP: start a session | note which `*mp*.dll` is loaded (`grep -i mp.dll /proc/<game pid>/maps`) and which events arrive |

Keep the recordings; they are the test data for job detection.

## 5. Crash safety

| Check | Status |
|---|---|
| No panicking code outside tests | yes, now denied by Clippy (`[lints.clippy]`) |
| Entry points touched | SDK callbacks (`event`, `channel`, `initialize`): `catch_unwind` in `scs-sdk-plugin`. UDP worker thread: `supervise`, restarts after a panic |
| Panic hook | yes, `src/panics.rs`; the message goes to `game.log.txt` |
| Failure tests | forced worker panic, random bits in all encoder inputs, NaN/infinite speed, clock jumps, full event log, bad settings |
| Known crash risks left | none known |
