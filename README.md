# aigakira-trukari-telemetry

SCS Telemetry SDK plugin for **Euro Truck Simulator 2** (and ATS), built in
Rust, that streams truck telemetry as compact JSON over UDP. It builds as a
Windows x64 DLL for the game under **Steam Proton** (Wine sockets are native
Linux sockets, so `127.0.0.1` reaches Linux receivers) and as a Linux `.so`
for the **native Linux** game.

For an in-game HUD overlay, install the companion **`aigakira-trukari-overlay`**
plugin, which listens on `127.0.0.1:45455` (one of the default UDP targets).
For a live phone/browser GPS map, install **`aigakira-scs-map`**, which listens
on `127.0.0.1:45457`.

```
ETS2 game thread (Proton)                      background thread                 Linux / Overlay
──────────────────────────                     ─────────────────                 ───────────────
SDK channel callbacks ──► Snapshot (plain Copy struct)
FrameEnd / Paused / Started / Config
        │  Mutex::try_lock (never waits)  ──►  latest snapshot ──► serde_json ──► UDP ──► 127.0.0.1:45454 (Touch Portal)
        └─ sync_channel(1).try_send on a    ──►  wake: send now                  ├──► 127.0.0.1:45455 (aigakira-trukari-overlay)
           discrete change (blinker, cruise…)    else every 1/Hz s               └──► 127.0.0.1:45457 (aigakira-scs-map)
```

Every datagram goes to each configured receiver. A UDP port can only be bound
by one program, so list several if needed.

* **SDK integration:** [`scs-sdk-plugin`](https://crates.io/crates/scs-sdk-plugin)
  0.1.1, a typed, safe wrapper. Its `export_plugin!` macro generates exactly
  `scs_telemetry_init` and `scs_telemetry_shutdown`, and its runtime wraps
  **every** foreign entry point (init, each channel/event callback, shutdown)
  in `catch_unwind`. Every module is `#![forbid(unsafe_code)]`. The release
  profile keeps `panic = "unwind"` on purpose, because with `abort` that panic
  containment could not work.
* **Non-blocking:** callbacks only copy values into a struct. Handing it to the
  worker uses `try_lock` and `try_send`, so the game thread never waits on the
  worker or on the network.
* **Compact and checked:** a normal datagram is about 950–1350 bytes
  (unit-tested `<= 4096` even in the worst case with every string and event slot full).
  Every datagram carries `schema`, `seq`, `sid` and `age_ms`.

## Build (Windows DLL for Proton, Linux .so for the native game)

```bash
# one-time toolchain setup
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # if Rust is missing
rustup target add x86_64-pc-windows-gnu
sudo pacman -S mingw-w64-gcc          # Debian/Ubuntu: sudo apt install gcc-mingw-w64-x86-64

# unit tests (run natively on Linux: JSON encoding, size bound, UDP worker)
cargo test

# build both and stage dist/aigakira-trukari-telemetry.{dll,so}
tools/build.sh

# or build individually:
# the DLL (game under Proton)
cargo build --release --target x86_64-pc-windows-gnu
ls -l target/x86_64-pc-windows-gnu/release/aigakira_trukari_telemetry.dll

# the .so (native Linux game); exports the same two symbols
cargo build --release
nm -D --defined-only target/release/libaigakira_trukari_telemetry.so | grep scs_
```

`.cargo/config.toml` sets the MinGW linker and `+crt-static`, so the DLL needs
no `libgcc_s_seh-1.dll` or `libwinpthread-1.dll`.

MSVC alternative (no MinGW, uses the Windows SDK through `cargo-xwin`):

```bash
cargo install cargo-xwin
rustup target add x86_64-pc-windows-msvc
cargo xwin build --release --target x86_64-pc-windows-msvc
```

### Verify the exported symbols and imports

```bash
DLL=dist/aigakira-trukari-telemetry.dll

file "$DLL"        # PE32+ executable (DLL) ... x86-64, for MS Windows

# exactly two exports are expected: scs_telemetry_init, scs_telemetry_shutdown
x86_64-w64-mingw32-objdump -p "$DLL" | sed -n '/\[Ordinal\/Name Pointer\] Table/,/^$/p'
# or: llvm-readobj --coff-exports "$DLL"
# or: llvm-objdump -p "$DLL" | grep -A4 'Export Table'

# imports should be Windows system DLLs only (KERNEL32, ntdll, WS2_32, USER32,
# GDI32, d3d11, dxgi, api-ms-win-*, msvcrt/ucrt, bcryptprimitives...), never
# libgcc/libwinpthread. d3dcompiler_47 is loaded at runtime, not imported.
x86_64-w64-mingw32-objdump -p "$DLL" | grep 'DLL Name'
```

## Install

```bash
tools/install-game-plugin.sh --dry-run   # show what goes where
tools/install-game-plugin.sh             # build both and install into every ETS2/ATS in your Steam libraries
```

It installs the DLL into `bin/win_x64/plugins/` of Proton installs and the
`.so` into `bin/linux_x64/plugins/` of native installs (the game folder only has
the directory for the platform Steam installed). Manually:

```bash
ETS2="$HOME/.local/share/Steam/steamapps/common/Euro Truck Simulator 2"
# Proton (Windows build of the game):
mkdir -p "$ETS2/bin/win_x64/plugins"
cp dist/aigakira-trukari-telemetry.dll "$ETS2/bin/win_x64/plugins/"
# native Linux build of the game:
mkdir -p "$ETS2/bin/linux_x64/plugins"
cp dist/aigakira-trukari-telemetry.so "$ETS2/bin/linux_x64/plugins/"
```

The plugin must be **inside `plugins/`**, not next to the game executable.
Restart the game after installing.

## Settings file

On its first start the plugin creates **`aigakira_telemetry.toml` next to
itself**, i.e. in the same `plugins/` folder. `game.log.txt` shows the path:

```
[aigakira-udp] created settings file …/bin/win_x64/plugins/aigakira_telemetry.toml
```

```toml
[udp]
enabled = true
targets = ["127.0.0.1:45454", "127.0.0.1:45455", "127.0.0.1:45457"]   # one or more "host:port"
hz = 30                                             # 1–120

[tracking]
trukari = true             # connect to the Trukari daemon if it runs on this PC
ceiling_ets2_kmh = 100.0   # speed ceilings for the overspeed counters
ceiling_ats_mph = 70.0
grace_s = 10.0             # shorter stretches are not counted
```

* Changing values needs a game restart.
* While the Trukari daemon is connected, its ceilings and grace time replace
  the ones in this file.
* Invalid values fall back to defaults with a warning in `game.log.txt`. If
  the file is unreadable or not valid TOML, all defaults are used.

### Environment overrides (optional)

Proton and the native game both pass environment variables through. Set them
in Steam: **ETS2 → Properties → Launch Options**. They override `[udp]`:

```
AIGAKIRA_UDP_TARGET=127.0.0.1:45454,192.168.1.20:45454 AIGAKIRA_UDP_HZ=30 %command%
```

| Variable              | Default (from the file)                 | Meaning |
|-----------------------|-----------------------------------------|-----------------------------------------------|
| `AIGAKIRA_UDP_TARGET` | `127.0.0.1:45454,127.0.0.1:45455,127.0.0.1:45457` | Comma-separated receivers (`host:port` / `[v6]:port`, up to 8). Each gets every datagram from its own socket. |
| `AIGAKIRA_UDP_HZ`     | `30`                                    | Periodic rate, 1–120. Discrete changes are always sent immediately. |

## Tracking channel (Trukari)

Jobs for Trukari do not use UDP. A second thread connects to the Trukari
daemon through a named pipe (Windows), a Unix socket (native Linux) or
`127.0.0.1:28459` (Proton, where Windows pipes cannot reach Linux programs).
Every message is signed with a key made for that connection, and events are
kept until the daemon confirms them. Without a daemon the thread tries again
every 2 seconds; the game never waits for it. Protocol:
[docs/tracking-channel.md](docs/tracking-channel.md).

`game.log.txt` shows `[aigakira-udp] connected to Trukari`.

## Wire format (`aigakira.scs.telemetry/1`)

`schema` only changes when a field is removed or changes its meaning. New
fields raise `schema_rev` instead, so existing receivers keep working: ignore
fields you do not know. Use a receive buffer of at least 4096 bytes.

One JSON object per datagram (whitespace added here):

```json
{"schema":"aigakira.scs.telemetry/1","schema_rev":3,"seq":1834,"sid":2718281828,"ts":1763577600123,
 "age_ms":12,"alive":true,"game":"ets2","game_ver":"1.18","paused":false,"truck":true,
 "drive":{"speed_ms":22.21,"speed_kmh":80.0,"rpm":1150.0,"rpm_max":2500.0,"gear":10,"dgear":10,
          "gear_label":"10","gears_fwd":12,"gears_rev":2},
 "input":{"steer":0.0,"throttle":0.0,"brake":0.0,"clutch":0.0},
 "effective":{"steer":-0.004,"throttle":0.41,"brake":0.0,"clutch":0.0},
 "fuel":{"l":512.3,"cap_l":800.0,"pct":64.0,"range_km":1630.0,"avg_l100km":31.4,"warn":false},
 "cruise":{"on":true,"set_ms":22.22,"set_kmh":80.0},
 "ind":{"lblinker":false,"rblinker":true,"hazard":false,"lblinker_lamp":false,"rblinker_lamp":true,
        "park_brake":false,"engine_brake":false,"retarder":0,"retarder_steps":4,
        "engine":true,"electric":true,"wipers":false,"diff_lock":false},
 "axle":{"truck_active":true,"truck_indicator":false,"trailer_active":true,"trailer_indicator":false},
 "lights":{"parking":true,"low":true,"high":false,"beacon":false,"brake":false,"reverse":false,
           "aux_front":0,"aux_roof":0},
 "warn":{"air":false,"air_emerg":false,"oil":false,"water":false,"battery":false,"adblue":false},
 "nav":{"limit_kmh":80.0,"distance_km":42.7,"eta_real_s":3600.0,"eta_at_ms":1763581200123},
 "pos":{"x":12345.67,"y":42.15,"z":-8901.23,"heading":0.25,"pitch":0.0,"roll":0.0},
 "job":{"kind":"freight","src_city":"Berlin","src_city_id":"berlin","src_company":"Tradeaux","src_company_id":"tradeaux",
        "dst_city":"Paris","dst_city_id":"paris","dst_company":"Stokes","dst_company_id":"stokes",
        "cargo":"Electronics","cargo_id":"electronics","cargo_mass_kg":12500.0,"cargo_unit_mass_kg":1250.0,
        "cargo_unit_count":10,"cargo_loaded":true,"income":15420,"delivery_min":2880,"planned_km":1050,
        "market":"freight_market","special":false},
 "game_time_min":1470,"rest_stop_min":275,"mandatory_break_min":120,"mp_offset_min":0,"bus":null,
 "over":{"ceiling_kmh":100.0,"grace_s":10.0,"run_s":0.0,"total_s":14.2,"counted_s":12.1,"max_kmh":104.3},
 "events":[{"id":3,"ts":1763577600010,"game_time_min":1470,"type":"player.fined","offence":"speeding","amount":550}]}
```

| Field | Notes |
|---|---|
| `schema_rev` | `3` since the lift axles were added; `2` since gameplay events were added (0.6.0); missing before. |
| `axle` | Lift axles (ETS2 1.17+, ATS 1.04+). `truck_active` / `trailer_active`: `true` = the axle is down and carries load, `false` = lifted (the control, so what the driver set). `truck_indicator` / `trailer_indicator`: the dashboard lamp. All `null` without a truck or on a game without the channels; the trailer values mean something only while a trailer is attached. `ind.wipers` and `ind.engine_brake` are the wiper and engine brake switches. |
| `seq` | +1 per datagram. A gap means loss; a backwards step with the same `sid` means reordering. |
| `sid` | Changes on every plugin load. Reset your `seq` tracking when it changes. |
| `age_ms` | Time since the game thread last published. It rises during loading screens or stalls, so treat > ~1000 as stale. |
| `ts` | Unix wall-clock timestamp in milliseconds; the overlay displays it as UTC. |
| `alive` | `false` only in the final datagram, sent from `scs_telemetry_shutdown`. |
| `paused` | SDK pause state: `true` in the main menu, the ESC menu and loading screens. The plugin starts paused. |
| `truck` | `false` when no truck configuration is active (main menu or profile selection). All values are then safe defaults. |
| `ind.lblinker` / `rblinker` / `hazard` | **Logical switch** state: steady `true` while switched on. |
| `ind.*blinker_lamp` | Lamp actually lit, so it blinks. When hazards are on, both lamps blink. |
| `cruise.on` | Derived from `truck.cruise_control` (m/s, `0` = disabled). `set_*` are `0` when off. |
| `ind.retarder` | `0` = off … `retarder_steps` (from the truck configuration). |
| `rest_stop_min` | Time until the next rest stop, in in-game minutes. This is a countdown value, not an indication that the truck is currently resting; `null` when unsupported (ETS2 before schema 1.09) or while the game gives no value. |
| `mandatory_break_min` | In-game minutes until the mandatory break. `null` before ETS2 1.21 / ATS 1.08 or while the game gives no value. |
| `mp_offset_min` | Convoy time offset in in-game minutes, `0` outside Convoy. |
| `game_time_min` | Absolute in-game minutes since the first day; the overlay displays day and `HH:MM`. `null` when unsupported (ETS2 before schema 1.09). |
| `nav.distance_km` | Remaining distance to the active navigation target, in km (typically the job destination); `null` when unsupported (ETS2 before schema 1.12). |
| `nav.eta_real_s` | Estimated real seconds remaining, derived from the Route Advisor ETA divided by `local.scale`; scale defaults to 1 on 1:1 maps where the SDK omits it. |
| `nav.eta_at_ms` | Estimated Unix arrival timestamp in milliseconds, null while paused or when no ETA is available. It targets the active navigation destination. |
| `pos` | Truck world coordinates (`x`, `y`, `z` in metres) and orientation (`heading`, `pitch`, `roll`) from `truck.world.placement`. |
| `job` | Active job metadata (`kind` is `freight`, or `car` for ATS courier and car delivery jobs; `src_*` departure city/company, `dst_*` destination city/company, `cargo*`, `income`, `delivery_min`, `planned_km`, `market`, `special`), or `null` when no job is active. |
| `bus` | Active ETS2 coach job and its current stage, or `null`: `stages`, `stage` (from 0), `market`, `income`, `planned_km`, stops `src*`/`dst*`, planned and actual times (`departure_min`/`departed_min`, `arrival_min`/`arrived_min`, absolute like `game_time_min`), planned `passengers_in`/`passengers_out`, `prev_arrival_min`/`prev_arrived_min` of the stage before, `satisfaction` 0–1. |
| `over` | Time above the speed ceiling from `[tracking]`, measured every frame in real seconds without pauses. `run_s` current stretch, `total_s` everything, `counted_s` only stretches of at least `grace_s`. Totals grow for the whole session: take the difference over a job. |
| `events` | Gameplay events, see below. |
| `lights.aux_*` | `0` = off, `1` = dimmed, `2` = full. |
| `null` values | The channel doesn't exist in the running game's telemetry schema (e.g. `hazard` before ETS2 schema 1.17, `adblue` in ATS). |

### Gameplay events

Each event is repeated in every datagram for 5 seconds, because UDP may lose
one. Handle each `id` once per `sid`; a gap in the ids means one was missed.
`type` is the SDK event name. Amounts are in the game's currency. A delivery
value the game did not send is left out; other missing values are `null`.

| `type` | Fields |
|---|---|
| `job.delivered` | `revenue`, `xp`, `distance_km`, `time_min`, `cargo_damage` (0–1), `auto_park`, `auto_load` |
| `car_job.delivered` (ATS) | `revenue`, `xp`, `distance_km`, `time_min`, `cargo_damage`, `vehicle_damage` |
| `bus_job.completed` (ETS2) | `revenue`, `xp`, `distance_km`, `time_min`, `satisfaction` (0–1) |
| `job.cancelled`, `car_job.cancelled`, `bus_job.cancelled` | `penalty` |
| `player.fined` | `offence` (SDK text, e.g. `speeding_camera`), `amount` |
| `player.tollgate.paid` | `amount` |
| `player.use.ferry`, `player.use.train` | `amount`, `src`, `src_id`, `dst`, `dst_id` |
| `other` | `name`: an event this version does not know |

Events need ETS2 schema 1.14 or ATS 1.01; on older games the list stays empty.

Floats are rounded (2–3 decimals for controls, 1 for km/h). `NaN` and `±inf` are
sent as `0`, so the output is always valid JSON. Speeds are negative in reverse.

Every channel name and type was checked against the `scs-sdk` 0.1.1 descriptors
and the raw `scs-sdk-sys` header constants; see the table at the top of
[src/snapshot.rs](src/snapshot.rs). Because routing goes through typed
descriptors, a field whose type differs from the SDK type fails to compile.

## Linux receiver

```bash
python3 tools/udp_listen.py              # one status line per datagram
python3 tools/udp_listen.py --changes    # only discrete state changes (best for testing toggles)
python3 tools/udp_listen.py --raw        # raw JSON
python3 tools/udp_listen.py --events --record run.jsonl   # gameplay events; save every datagram
```

The receiver reports invalid JSON, oversize datagrams, dropped and out-of-order
packets, plugin restarts and stale data. A minimal receiver looks like this:

```python
import json, socket
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(("127.0.0.1", 45454))
while True:
    p = json.loads(s.recv(4096))
    print(p["seq"], p["drive"]["speed_kmh"], p["ind"]["hazard"], p["cruise"])
```

Shell-only check: `socat -u UDP-RECV:45454 STDOUT` or `nc -ul 127.0.0.1 45454`.

## Verification checklist

Paths below assume ETS2 (Steam app id `227300`); for ATS use `270880` and
"American Truck Simulator".

```bash
LOG="$HOME/.local/share/Steam/steamapps/compatdata/227300/pfx/drive_c/users/steamuser/Documents/Euro Truck Simulator 2/game.log.txt"
# Proton with the game in another Steam library: replace ~/.local/share/Steam with that library path.
# Native Linux game:
# LOG="$HOME/.local/share/Euro Truck Simulator 2/game.log.txt"
```

1. **Before launching:** `cargo test` passes, the export check shows exactly
   two exports, and the DLL is in `bin/win_x64/plugins/`.
2. **Start the receiver:** `python3 tools/udp_listen.py --changes`.
3. **Launch ETS2.** On the first start with a new SDK plugin, the game shows an
   "Advanced SDK features" dialog; accept it.
4. **Check `game.log.txt`:** `grep -iE 'telemetry|aigakira' "$LOG"`. Expect:
   * the SDK loading the plugin from `plugins/…dll`;
   * the framework's line with the plugin name `aigakira-telemetry-udp`, the
     game, the API version and the subscription counts;
   * `[aigakira-udp] settings: …/plugins/aigakira_telemetry.toml` (or `created settings file …` the first time);
   * `[aigakira-udp] in-game overlay disabled in settings`, or `in-game overlay enabled (Direct3D 11)` / `(OpenGL (GLX))`;
   * `[aigakira-udp] v0.4.4 streaming JSON to udp://127.0.0.1:45454 at 30 Hz …`;
   * `[aigakira-udp] capabilities: Caps { … }` (all `true` on current ETS2).

   No such lines means the DLL is in the wrong folder or failed to load. A
   framework init error names the failing subscription.
5. **Main menu:** datagrams arrive with `paused=true`, `truck=false`, zero
   speed and gear `N`, and `age_ms` stays small. Steady output means the
   menu edge case works.
6. **Load a profile and enter the truck:** `truck=true`. When the simulation
   runs, `paused=false`.
7. **Toggle while parked, watching `--changes`:**
   | Action (default keys) | Expected change |
   |---|---|
   | Left blinker `[` | `lblinker=true`; `lblinker_lamp` blinks (summary mode) |
   | Right blinker `]` | `rblinker=true` |
   | Hazards `F` | `hazard=true`; both lamps blink |
   | Parking brake `Space` | `park_brake` toggles |
   | Engine on/off `E` | `engine` toggles |
   | Lights `L`, high beam `K`, beacon `O` | `light.parking` / `light.low` / `light.high` / `light.beacon` |
   | Engine brake `B` | `engine_brake` toggles |
   | Retarder up/down `;` / `'` | `retarder` changes 0…`retarder_steps` |
8. **Drive:** in summary mode, check km/h against the dashboard, `gear_label`
   against the gear display, and that throttle and brake respond. Enable cruise
   control (`C`) above 30 km/h: `cruise_on=true` and `cruise_kmh` match the HUD.
   Adjust it with the cruise +/− keys and `cruise_kmh` follows. Brake: `cruise_on=false`.
9. **Pause (ESC):** `paused=true`. Values freeze at their last state and no
   errors appear. Resume: `paused=false`.
10. **Loading edge case:** during a long load, such as a ferry or train, or
    teleporting to a service station, the receiver may warn
    `stale: game thread silent …`; it recovers afterwards. There must be no
    invalid-JSON or oversize warnings.
11. **Quit to main menu:** `truck=false` and values reset to defaults.
12. **Exit the game:** the receiver prints `plugin shut down cleanly`
    (`alive=false`). `game.log.txt` shows
    `[aigakira-udp] stopped: N datagrams sent, … worker joined: true`.
    `send errors` is non-zero only if the receiver was not running.
13. **Robustness:** launch with no receiver running. The game must behave
    normally, because sends to a closed port are only counted. Also launch with
    `AIGAKIRA_UDP_TARGET=garbage`: the log shows a warning and the plugin falls
    back to the default target.

## Troubleshooting

* **Nothing in the log:** the folder must be `bin/win_x64/plugins` (64-bit),
  not `bin/win_x86`.
* **The log shows a load failure:** run the import check above. Any
  `libgcc_s_seh-1.dll` or `libwinpthread-1.dll` import means `+crt-static` was
  not applied; build from the project root so `.cargo/config.toml` is picked up.
* **No datagrams, but the log says streaming:** check the port and the
  `AIGAKIRA_UDP_TARGET` value. Run `ss -ulpn | grep 45454` to confirm the
  receiver is bound. Flatpak Steam shares the host network, so loopback still
  works there.
