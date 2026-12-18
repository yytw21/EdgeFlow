# Third-Party Notices

EdgeFlow is licensed under the MIT License (see [LICENSE](LICENSE)). This project incorporates or depends on the following third-party open-source components:

## Windows Desktop (Rust)

| Crate | Version | License | Repository |
| :--- | :--- | :--- | :--- |
| `aes-gcm` | 0.10.3 | Apache-2.0 OR MIT | https://github.com/RustCrypto/AEADs |
| `getrandom` | 0.2.17 | MIT OR Apache-2.0 | https://github.com/rust-random/getrandom |
| `hkdf` | 0.12.4 | MIT OR Apache-2.0 | https://github.com/RustCrypto/KDFs/ |
| `hmac` | 0.12.1 | MIT OR Apache-2.0 | https://github.com/RustCrypto/MACs |
| `serde` | 1.0.230 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | https://github.com/serde-rs/json |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes |
| `x25519-dalek` | 2.0.1 | BSD-3-Clause | https://github.com/dalek-cryptography/curve25519-dalek/tree/main/x25519-dalek |
| `zeroize` | 1.9.2 | Apache-2.0 OR MIT | https://github.com/RustCrypto/utils |

## Android App (Kotlin)

| Artifact | Version | License | Purpose |
| :--- | :--- | :--- | :--- |
| `androidx.appcompat:appcompat` | 1.7.0 | Apache-2.0 | AndroidX AppCompat UI support |
| `org.bouncycastle:bcprov-jdk18on` | 1.79 | MIT (Bouncy Castle License) | Constant-time X25519 on API 29+ |
| `com.google.zxing:core` | 3.5.3 | Apache-2.0 | QR code decoding for scan-to-pair |
| `junit:junit` *(test only)* | 4.13.2 | EPL-1.0 | Unit testing |
