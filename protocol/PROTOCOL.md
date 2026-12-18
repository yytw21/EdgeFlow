# EdgeLink/3 Protocol

Reference implementations:

- Rust: `crates/edgeflow-protocol/src/secure.rs` and `crates/edgeflow-net/src/link_session.rs`
- Kotlin: `android-app/.../transport/EdgeLinkCrypto.kt` and `EdgeFlowConnectionService.kt`

Both are pinned to the same test vectors.

## Ports (all on the phone)

| Port | Transport | Purpose |
| :--- | :--- | :--- |
| 27204 | UDP | Discovery. The PC sends the ASCII string `EDGELINK_DISCOVER_V3`. The phone replies with JSON `{proto:"edgelink/3", device_id, name, pubkey, edgeflow_ctrl_port, edgeflow_udp_port, hid_tier}`. All of it is public information. |
| 27210 | TCP | Handshake, then the encrypted control channel |
| 27212 | UDP | Encrypted real-time plane (HID, audio) |
| 27183 / 27184 | TCP | Optional L2 agent. Bound to loopback only; the PC reaches it through `adb forward`. |

The PC opens no listening ports for phones. Its only listener is the local web panel on `127.0.0.1:27280`, which requires a token.

## Handshake

**Handshake frame format:** `[len:u32 BE][type:u8][payload]`, where `len` counts the type byte and the payload, and is at most 16 KiB.

**Message types:**

| Type | Name |
| :--- | :--- |
| `0x01` | HELLO |
| `0x02` | PAIR_CONFIRM |
| `0x03` | AUTH_CONFIRM |
| `0x05` | REVEAL |
| `0x06` | PAIR_REJECT |

```
PC  -> phone  HELLO   {proto, role:"pc", name, device_id, static_pub, commit}
                       commit = SHA256("EdgeLink/3 commit" || eph_pub_pc || nonce16)
phone -> PC   HELLO   {proto, role:"phone", name, device_id, static_pub, eph_pub,
                       trusts_peer, hid_tier, w, h}
PC  -> phone  REVEAL  {eph_pub, nonce, trusts_peer}      (phone checks the commitment)
```

**`device_id` rule:** `device_id` must equal `hex(SHA256(static_pub)[0..8])`. The fingerprint shown to users is `SHA256(static_pub)[0..6]`, formatted as `XXXX-XXXX-XXXX`.

**Key schedule:**

```
TH  = SHA256("EdgeLink/3 transcript" || for each raw msg in (pc HELLO, phone HELLO, REVEAL): len:u32 BE || msg)
PRK = HKDF-Extract(salt = TH, ikm = X25519(eph, eph') || X25519(static, static'))
```

Each key or code is `HKDF-Expand(PRK, label, length)` with these labels:

| Label | Length | Output |
| :--- | :--- | :--- |
| `edgelink3 tcp pc->phone` | 32 | TCP key, PC to phone |
| `edgelink3 tcp phone->pc` | 32 | TCP key, phone to PC |
| `edgelink3 udp pc->phone` | 32 | UDP key, PC to phone |
| `edgelink3 udp phone->pc` | 32 | UDP key, phone to PC |
| `edgelink3 confirm pc` | 32 | PC confirmation key |
| `edgelink3 confirm phone` | 32 | Phone confirmation key |
| `edgelink3 code pc` | 8 | Read as a u64 (BE) mod 10^6. Shown on the PC; typed on the phone. |
| `edgelink3 code phone` | 8 | Read as a u64 (BE) mod 10^6. Shown on the phone; typed on the PC. |

X25519 results that are all zero (low-order points) abort the handshake.

### Mode selection

**Trusted mode** applies when both `trusts_peer` flags are true. The PC sends `false` when the user enabled *always verify*.

1. Each side sends `AUTH_CONFIRM = HMAC(confirm_self, TH || "trusted")` as an encrypted frame. The PC sends first.
2. The receiver verifies the MAC; a failure closes the connection.

**Pairing mode** applies otherwise.

1. Both devices show a popup with the peer's name, ID, fingerprint and IP, plus their own code.
2. Each user types the code shown on the **other** device. The code is checked locally in constant time, with 5 attempts and a 180 s timeout.
3. After the user confirms, each side sends `PAIR_CONFIRM = HMAC(confirm_self, TH || "paired")`. To refuse, a side sends `PAIR_REJECT` instead.
4. The session starts only when both PAIR_CONFIRMs have been sent and verified. Both sides then store the peer's static public key.

**Scan mode** (pairing mode started from a QR code, `scan: true` in the PC HELLO; see `crates/edgeflow-protocol/src/scan_pair.rs`).

1. The PC shows a QR code `EFP1;K:<key hash>;T:<token>;S:<hotspot ssid>;P:<hotspot passphrase>;;`. `K` is the first 16 bytes of SHA-256 of the PC static public key and `T` is a random 16-byte token, both unpadded base64url. `S`/`P` are optional and escaped like `WIFI:` QR codes. The token is single-use and expires after 5 minutes.
2. The phone scans it. If the PC does not reach it within 5 s, it joins the hotspot (Android `WifiNetworkSpecifier`, local-only network, app sockets bound to it).
3. While the code is shown, the PC handshakes with discovered phones using `scan: true`. A phone without a ticket whose `K` matches the PC static key replies `PAIR_REJECT` without prompting its user.
4. The phone that scanned sends `PAIR_CONFIRM = HMAC(confirm_phone, TH || "scan:" || hex(token))`. The PC accepts only this form in scan mode.
5. The PC user checks the device details and clicks 「确认设备」; the PC then sends its normal `PAIR_CONFIRM` (`"paired"`), which the phone verifies.

Why this is enough:
- `dh_ss` binds the keys to the PC static key that the phone pinned through `K`.
- The token never crosses the network.
- `TH` and the confirm keys differ on each leg of a relay. A man in the middle can neither impersonate the PC to the phone nor produce the phone's MAC for the PC.

`acoustic: true` in the PC HELLO asks the phone to use the optional acoustic code exchange during a code-mode prompt (off by default).

The commitment forces the PC to fix its ephemeral key before it sees the phone's. A man in the middle therefore gets one guess: it matches both 6-digit codes with probability 10^-6, and every failure is visible to both users.

## Encrypted TCP frames

```
[len:u32 BE][ctr:u64 BE][AES-256-GCM(type:u8 || payload) || tag16]
nonce = dir:u32 BE || ctr:u64 BE     (dir: 1 = PC->phone, 2 = phone->PC)
AAD   = len || ctr                    (the first 12 bytes)
```

`len` counts `ctr`, the ciphertext and the tag, and is at most 4 MiB. Each direction starts at `ctr` = 0. A frame whose counter is not exactly the expected next value is fatal, which rejects replay and reordering.

| Type | Message | Direction |
| :--- | :--- | :--- |
| `0x20` | CAM_CTRL (JSON) | PC→phone |
| `0x21` | PLI | PC→phone |
| `0x30` | DRAG_FILE_START (`id:u32 size:u64 name_len:u16 name mime_len:u16 mime`) | PC→phone |
| `0x31` | DRAG_FILE_CHUNK (`id:u32 offset:u64 data`) | PC→phone |
| `0x32` | DRAG_FILE_COMMIT_DROP (`id:u32 x:u16 y:u16`) | PC→phone |
| `0x33` | DRAG_FILE_ABORT (`id:u32`) | PC→phone |
| `0x40` / `0x41` | PING `t1:u64` (sender µs) / PONG `t1 t2 t3` (receive and send µs of the replier; old peers echo `t1` only) | both |
| `0x50` | NOTIFICATION (`title\|body`) | both |
| `0x51` | CLIPBOARD_SYNC | both |
| `0x52` | HID_REVERSE (touchpad, keyboard, air mouse) | phone→PC |
| `0x53` / `0x54` | VIDEO_NALU / VIDEO_JPEG | phone→PC |
| `0x55` | CAM_ROTATE | phone→PC |
| `0x56` | KEY_IME_STATE | PC→phone |
| `0x57` | HID_REVERSE_TS (`pts_us:u64` phone send time + HID_REVERSE payload) | phone→PC |
| `0x60` | L1_HID_INPUT | PC→phone |
| `0x61` | TIER_UPDATE | phone→PC |
| `0x62` | ADB_PORT_REPORT | phone→PC |

## Latency measurement

The PC syncs clocks NTP-style from PING/PONG:

- `offset = ((t2 - t1) + (t3 - t4)) / 2` (phone minus PC)
- `rtt = (t4 - t1) - (t3 - t2)`

It trusts only the lowest-RTT exchange of the last 16, so the offset error is at most `min_rtt / 2`.

For every `HID_REVERSE_TS` (and UDP stream `0x02`, using the header PTS), the PC records `t_injected - (pts - offset)`. When moves are merged under congestion, the merged event keeps the oldest timestamp. See `docs/BENCHMARK.md`.

## Encrypted UDP datagrams

The 16-byte header is sent in clear and used as AAD:

| Offset | Field | Size |
| :--- | :--- | :--- |
| 0..1 | Magic `0xEF20` | 2 B |
| 2 | StreamID | 1 B |
| 3 | Flags (must include `0x08` ENCRYPTED; `0x01` keyframe, `0x02` EOF) | 1 B |
| 4..7 | Seq (per stream, starting at 1) | 4 B |
| 8..15 | PTS in µs | 8 B |

The rest of the datagram is `AES-256-GCM(payload) || tag16`, with `nonce = 'E' 'F' 'U' stream_id 0 0 0 0 seq:u32 BE`.

Each receiver keeps a 64-entry sliding replay window per stream. The phone learns the PC's UDP address only from datagrams that authenticate and that come from the authenticated PC's IP.

| Stream | Use |
| :--- | :--- |
| `0x00` | Hole-punch heartbeat (PC→phone, empty) |
| `0x01` | HID forward (PC→phone) |
| `0x02` | HID reverse (phone→PC) |
| `0x04` | Audio, 10 ms IMA-ADPCM (both directions) |
