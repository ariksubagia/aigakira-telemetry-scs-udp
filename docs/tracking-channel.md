# Tracking channel, protocol version 1

Local channel from the telemetry plugin (client, inside the game) to the
Trukari daemon (server, background program of the driver). It carries the data
jobs are made from. The UDP stream stays for displays and is never used for
jobs.

Master copy: `docs/tracking-channel.md` in `aigakira-telemetry-scs-udp`. Copy:
`plan/appendix-tracking-channel.md` in `aigakira-trukari-dev`. Change both
together.

## What it protects against

- Stops: replayed, reordered, changed or injected messages; scripts that send
  made-up telemetry to a port; other programs connecting (process check).
- Does not stop: someone who changes the plugin or the game, or writes a
  program that speaks this protocol and passes for the game process. There is
  no secret in the plugin, because one could be read out of the file. The
  server checks every job for this reason.

Messages are signed, not encrypted: they hold nothing the UDP stream does not
already show on the same PC.

## Transport

A reliable byte stream. The daemon listens, the plugin tries the addresses of
its build in order and uses the first one that answers.

| Game | 1st | 2nd |
|---|---|---|
| Windows build | named pipe `\\.\pipe\trukari-tracking-<user>` | `127.0.0.1:28459` (TCP) |
| Linux build | Unix socket `<config>/trukari/tracking.sock` | `127.0.0.1:28459` (TCP) |

- `<user>`: `USERNAME`, every character other than ASCII letters and digits
  replaced by `_`. `<config>`: `XDG_CONFIG_HOME`, else `~/.config`.
- The daemon on Windows opens only the pipe; on Linux the socket and the TCP
  port.
- **TCP is for Proton.** A program in Wine cannot reach a pipe or a Unix socket
  of a native Linux program, but Wine sockets are Linux sockets. It is loopback
  only, with the same handshake, signatures and process check. It also covers
  the native game in a sandbox with another home folder.

### Process check

After the client hello and before its own hello, the daemon looks up the
process at the other end and closes the connection unless it is the game.

| Transport | Process from | Must be |
|---|---|---|
| Pipe | `GetNamedPipeClientProcessId` | `eurotrucks2.exe` or `amtrucks.exe` |
| Unix socket | peer credentials | same user, program `eurotrucks2` or `amtrucks` |
| TCP | `/proc/net/tcp`, then the owner of the socket in `/proc/<pid>/fd` | same user, and either as above or a Wine program started as `eurotrucks2.exe` / `amtrucks.exe` |

## Frames

All numbers are little-endian.

```
length  u32    bytes after this field
type    u8     1 client hello, 2 server hello, 16 data
body    length - 1 bytes
```

A frame body is at most 65 600 bytes to the daemon and 4 096 bytes to the
plugin. An unknown type, a wrong size or any failed check closes the
connection; there is no error message. The plugin connects again after 2 s.

## Handshake

Both sides make a new X25519 key pair for every connection.

```
client hello (44 bytes)                server hello (74 bytes)
  magic    8  "TRKTRACK"                 magic    8  "TRKTRACK"
  min      u16 lowest version            version  u16 chosen version, 0 = none fits
  max      u16 highest version           key     32  X25519 public key
  key     32  X25519 public key          tag     32  see below
```

The daemon picks the highest version both know. If there is none, it answers
with version 0, zero key and zero tag, and closes.

`HMAC(key, data)` is HMAC-SHA-256, `|` joins bytes, texts are ASCII:

```
shared     = X25519(own secret, other public)      all zero: close
transcript = client hello | server hello without tag
master     = HMAC("trukari-tracking/1", shared | transcript)
confirm    = HMAC(master, "server hello")
to_daemon  = HMAC(master, "to daemon")
to_plugin  = HMAC(master, "to plugin")
tag        = HMAC(confirm, transcript)
```

The plugin checks `tag`. The plugin proves its key with its first message,
which must be `session`.

## Data frames

```
seq      u64   0, 1, 2, ... separately per direction
payload        one JSON object, UTF-8
tag      32    HMAC(direction key, type | seq | payload)
```

The tag is checked first. `seq` must be exactly the expected number: the
stream never loses or reorders, so anything else is an attack or a bug and
closes the connection. A new connection has new keys and starts at 0.

## Messages

The JSON object has a `type`. Receivers ignore fields and types they do not
know; new ones do not need a new protocol version.

### Plugin to daemon

| `type` | Fields | When |
|---|---|---|
| `session` | `sid`, `game` (`ets2`, `ats`, `other`), `game_ver`, `plugin_ver` | first message |
| `state` | `state`: the UDP object (`aigakira.scs.telemetry/1`) with an empty `events` | 10 times a second and at once when a switch, the job or an event changes |
| `event` | `rec`, `event`: one gameplay event as in the UDP stream | once per event |
| `job` | `rec`, `job`: the UDP `job` object plus `prio_cargo`, `prio_time`, `prio_vehicle` (customer priorities of ATS car jobs, else `null`); or `null` | the game reports or ends a freight or car job |
| `bus` | `rec`, `bus`: see below, or `null` | the game reports, changes or ends a coach job |
| `bye` | none | the game closes the plugin |

`bus`: `stages` (number), `stage` (current, from 0), `market`, `income`,
`planned_km` and `stops`, one entry per stage (at most 32): `src`, `src_id`,
`dst`, `dst_id`, `departure_min`, `departed_min`, `arrival_min`,
`arrived_min`, `passengers_in`, `passengers_out`. Meanings as in the UDP `bus`
object. `seq`, `sid` and `age_ms` inside `state` count for this channel only.

### Records: nothing gets lost

`event`, `job` and `bus` are **records**. `rec` counts up from 1 within one
`sid`. The plugin keeps a record until the daemon confirms it and sends all
unconfirmed ones again, in order, after a new connection. So the daemon can
start late or restart during a job.

- The daemon confirms a record only after it is stored.
- It can get a record twice (confirmation lost): handle each `sid` + `rec`
  once.
- The plugin keeps at most 256 records and drops the oldest; the gap in `rec`
  shows it.

### Daemon to plugin

| `type` | Fields | When |
|---|---|---|
| `settings` | `ceiling_kmh`, `car_ceiling_kmh` (while an ATS car job runs), `grace_s` | after `session`, and when they change |
| `ack` | `rec`: all records up to this one are stored | after storing |

Valid values: ceilings 1 to 300, grace 0 to 600; other settings messages are
ignored. They replace `[tracking]` of the plugin's settings file until the game
closes, also in the UDP stream.

## Time limits

| What | Limit |
|---|---|
| Plugin: connect / server hello / one write | 1 s / 3 s / 2 s |
| Daemon: client hello and `session` / one write | 5 s / 2 s |
| Daemon: silence from the plugin | 15 s |
| Open connections at the daemon | 8 |

## Test vector

Plugin secret: 32 bytes `01`. Daemon secret: 32 bytes `02`. Versions 1 to 1.
Both repositories test against these frames.

```
client hello  2d0000000154524b545241434b01000100a4e09292b651c278b9772c569f5fa9bb13d906b46ab68c9df9dc2b4409f8a209
server hello  4b0000000254524b545241434b0100ce8d3ad1ccb633ec7b70c17814a5c76ecd029685050d344745ba05870e587d59b57aff460af4a27bad289135512afa42092e59a6c0674de532c7b35030196598
bye to daemon 370000001000000000000000007b2274797065223a22627965227d20b9b3f2121045c1b4135916696a77dc0f8317ed6a3751a258b08158ccec07f3
ack to plugin 3f0000001000000000000000007b2274797065223a2261636b222c22726563223a357d885994cc2bf8c58d928ea451949985d81c6042ec06d66fe0c1697df1234bafc0
```
