# EdgeFlow 2.0 Binary Protocol Specification

## 1. UDP Real-Time Data Plane (Single Port, Default `27200`)

16-byte fixed header (Big-Endian) + Payload (MTU <= 1350 bytes):

| Offset | Field | Size | Description |
| :--- | :--- | :--- | :--- |
| `0..1` | `Magic` | 2B | `0xEF20` |
| `2` | `StreamID` | 1B | `0x01` PC→Phone HID, `0x02` Phone→PC Touch/AirMouse, `0x03` Video NALU, `0x04` Audio PCM/Opus |
| `3` | `Flags` | 1B | `Bit0`: IDR Keyframe, `Bit1`: End-of-Frame (EOF), `Bit2`: Encrypted |
| `4..7` | `SeqNum` | 4B | Per-stream monotonic sequence number |
| `8..15` | `PTS_us` | 8B | Sender monotonic microsecond timestamp (`elapsedRealtimeNanos() / 1000`) |
| `16..N` | `Payload` | Var | Stream-specific compact binary payload |

## 2. TCP Control Plane (Default `27201`)

Length-prefixed (`u16` length + UTF-8 JSON) control messages:
- `HELLO` / `HELLO_ACK`: device role, screen size, available camera IDs, audio capability
- `CAM_START` / `CAM_STOP`: width, height, fps, bitrate, lens_id
- `CAM_CTRL`: focus `(x, y)`, torch `on/off`, switch lens
- `PLI`: request immediate IDR keyframe on packet loss
- `PING` / `PONG`: clock/RTT measurement
