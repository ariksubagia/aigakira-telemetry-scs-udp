#!/usr/bin/env python3
"""Sends fake aigakira.scs.telemetry/1 datagrams, so receivers (the Touch Portal
plugin, udp_listen.py) can be tested without running ETS2.

    python3 tools/fake_game.py                  # 127.0.0.1:45454 at 30 Hz, like the game plugin
    python3 tools/fake_game.py --port 50000 --hz 10

Speed ramps 0..120 km/h, gears follow speed, the right blinker toggles every
5 s, hazards every 13 s, cruise is on above 60 km/h. Gameplay events (toll,
fine, ferry, delivery) follow each other every 10 s. Ctrl+C sends a final
alive=false datagram, like the real game plugin on exit.
"""
import argparse
import json
import math
import random
import socket
import time

SCHEMA = "aigakira.scs.telemetry/1"


EVENTS = [
    {"type": "player.tollgate.paid", "amount": 12},
    {"type": "player.fined", "offence": "speeding", "amount": 550},
    {"type": "player.use.ferry", "amount": 402, "src": "Rostock", "src_id": "rostock", "dst": "Trelleborg",
     "dst_id": "trelleborg"},
    {"type": "job.delivered", "revenue": 15420, "xp": 812, "distance_km": 1050.4, "time_min": 930,
     "cargo_damage": 0.0213, "auto_park": False, "auto_load": True},
]


def events(t, now_ms):
    """One event every 10 s, repeated for 5 s like the game plugin does."""
    n, since = int(t // 10), t % 10
    if n == 0 or since >= 5:
        return []
    return [{"id": n, "ts": now_ms - int(since * 1000), "game_time_min": 1470 + n * 10, **EVENTS[(n - 1) % len(EVENTS)]}]


def payload(seq, sid, t, alive=True):
    kmh = round(60 + 60 * math.sin(t / 10), 1)
    gear = max(1, min(12, int(kmh / 10) + 1))
    cruise = kmh > 60
    blink = int(t * 2) % 2 == 0
    rblinker = int(t / 5) % 2 == 1
    hazard = int(t / 13) % 2 == 1
    fuel = max(0.0, 600 - t)
    # Drive a smooth loop near Berlin in ETS2 world coordinates (metres).
    angle = t * 0.08
    radius = 2200.0
    pos_x = round(10800.0 + radius * math.cos(angle), 2)
    pos_z = round(-15000.0 + radius * math.sin(angle), 2)
    # Tangent vector: dx = -sin(angle), dz = cos(angle).
    # SCS heading: 0 = North (-Z), 0.25 = West (-X), 0.5 = South (+Z), 0.75 = East (+X).
    dx = -math.sin(angle)
    dz = math.cos(angle)
    bearing_rad = math.atan2(dx, -dz)
    scs_heading = round(((-bearing_rad / (2 * math.pi)) % 1.0), 4)
    rem_km = round(max(1.2, 185.0 - t * 0.4), 1)
    eta_real_s = round(rem_km * 14.0, 1)
    now_ms = int(time.time() * 1000)
    return {
        "schema": SCHEMA, "schema_rev": 2, "seq": seq, "sid": sid, "ts": now_ms, "age_ms": 5,
        "alive": alive, "game": "ets2", "game_ver": "1.18", "paused": False, "truck": True,
        "drive": {"speed_ms": round(kmh / 3.6, 2), "speed_kmh": kmh, "rpm": round(900 + kmh * 8),
                  "rpm_max": 2500.0, "gear": gear, "dgear": gear, "gear_label": str(gear),
                  "gears_fwd": 12, "gears_rev": 2},
        "input": {"steer": round(0.3 * math.sin(t), 3), "throttle": 0.5, "brake": 0.0, "clutch": 0.0},
        "effective": {"steer": round(0.3 * math.sin(t), 3), "throttle": 0.5, "brake": 0.0, "clutch": 0.0},
        "fuel": {"l": round(fuel, 1), "cap_l": 800.0, "pct": round(fuel / 8, 1), "range_km": round(fuel * 3),
                 "avg_l100km": 31.4, "warn": fuel < 80},
        "cruise": {"on": cruise, "set_ms": 22.22 if cruise else 0.0, "set_kmh": 80.0 if cruise else 0.0},
        "ind": {"lblinker": False, "rblinker": rblinker, "hazard": hazard,
                "lblinker_lamp": hazard and blink, "rblinker_lamp": (rblinker or hazard) and blink,
                "park_brake": kmh < 1, "engine_brake": False, "retarder": int(t / 3) % 5, "retarder_steps": 4,
                "engine": True, "electric": True, "wipers": False, "diff_lock": False},
        "lights": {"parking": True, "low": True, "high": False, "beacon": False, "brake": False,
                   "reverse": False, "aux_front": 0, "aux_roof": 0},
        "warn": {"air": False, "air_emerg": False, "oil": False, "water": False, "battery": False,
                 "adblue": False},
        "nav": {
            "limit_kmh": 80.0,
            "distance_km": rem_km,
            "eta_real_s": eta_real_s,
            "eta_at_ms": now_ms + int(eta_real_s * 1000),
        },
        "pos": {
            "x": pos_x, "y": 42.0, "z": pos_z,
            "heading": scs_heading, "pitch": 0.0, "roll": 0.0,
        },
        "game_time_min": 1470 + int(t), "rest_stop_min": 275, "mandatory_break_min": 120, "mp_offset_min": 0,
        "bus": None,
        "over": {"ceiling_kmh": 100.0, "grace_s": 10.0, "run_s": 0.0, "total_s": 0.0, "counted_s": 0.0,
                 "max_kmh": 120.0},
        "events": events(t, now_ms),
        "job": {
            "kind": "freight",
            "src_city": "Berlin", "src_city_id": "berlin",
            "src_company": "Tradeaux", "src_company_id": "tradeaux",
            "dst_city": "Paris", "dst_city_id": "paris",
            "dst_company": "Stokes", "dst_company_id": "stokes",
            "cargo": "Electronics", "cargo_id": "electronics",
            "cargo_mass_kg": 12500.0, "cargo_unit_mass_kg": 1250.0,
            "cargo_unit_count": 10, "cargo_loaded": True,
            "income": 15420, "delivery_min": 2880, "planned_km": 1050,
            "market": "freight_market", "special": False,
        },
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--host", default="127.0.0.1")
    ap.add_argument("--port", type=int, action="append", help="repeatable; default 45454")
    ap.add_argument("--hz", type=float, default=30)
    args = ap.parse_args()
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    targets = [(args.host, p) for p in (args.port or [45454])]
    sid, seq, start = random.getrandbits(32), 0, time.monotonic()
    print(f"sending to {', '.join(f'udp://{h}:{p}' for h, p in targets)} at {args.hz} Hz (Ctrl+C to stop)")
    try:
        while True:
            data = json.dumps(payload(seq, sid, time.monotonic() - start)).encode()
            for t in targets:
                sock.sendto(data, t)
            seq += 1
            time.sleep(1 / args.hz)
    except KeyboardInterrupt:
        data = json.dumps(payload(seq, sid, time.monotonic() - start, alive=False)).encode()
        for t in targets:
            sock.sendto(data, t)
        print(f"\nsent {seq + 1} datagrams (last one alive=false)")


if __name__ == "__main__":
    main()
