//! Pure-Rust Zero-Dependency QR Code Matrix Generator (Byte mode, ECC Level L, Versions 1..6).
//! Used for Android Wireless Debugging QR (`WIFI:T:ADB;S:...;P:...;;`) and Hotspot QR (`WIFI:T:WPA;S:...;P:...;;`).

const FORMAT_INFO_L: [u16; 8] = [
    0x77C4, 0x72F3, 0x7DAA, 0x789D, 0x662F, 0x6318, 0x6C41, 0x6976,
];

// (version, total_codewords, data_codewords, ec_codewords_per_block, num_blocks)
const VERSION_PARAMS: [(usize, usize, usize, usize); 6] = [
    (1, 26, 19, 7),
    (2, 44, 34, 10),
    (3, 70, 55, 15),
    (4, 100, 80, 20),
    (5, 134, 108, 26),
    (6, 172, 136, 36), // 2 blocks of 68+18 for v6 if needed; using single-block RS up to v5 + 2-block for v6
];

const ALIGNMENT_POS: [&[usize]; 6] = [
    &[],
    &[6, 18],
    &[6, 22],
    &[6, 26],
    &[6, 30],
    &[6, 34],
];

pub struct QrMatrix {
    pub size: usize,
    pub modules: Vec<bool>, // true = dark
}

impl QrMatrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.modules[y * self.size + x]
    }
}

pub fn encode_qr(text: &str) -> Option<QrMatrix> {
    let data = text.as_bytes();
    // Pick smallest version 1..=5 (single RS block, capacity up to 106 bytes)
    let (ver, total_cw, data_cw, ec_cw) = VERSION_PARAMS
        .iter()
        .take(5)
        .copied()
        .find(|&(_, _, dcw, _)| data.len() + 2 <= dcw)?;

    let mut bits: Vec<u8> = Vec::with_capacity(data_cw * 8);
    let push_bits = |b: &mut Vec<u8>, val: u32, len: usize| {
        for i in (0..len).rev() {
            b.push(((val >> i) & 1) as u8);
        }
    };

    // Byte mode indicator (0100) + 8-bit character count
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, 8);
    for &byte in data {
        push_bits(&mut bits, byte as u32, 8);
    }
    // Terminator (up to 4 zeros)
    let max_bits = data_cw * 8;
    for _ in 0..4.min(max_bits.saturating_sub(bits.len())) {
        bits.push(0);
    }
    while bits.len() % 8 != 0 {
        bits.push(0);
    }
    let mut codewords = Vec::with_capacity(total_cw);
    for chunk in bits.chunks_exact(8) {
        let mut b = 0u8;
        for &bit in chunk {
            b = (b << 1) | bit;
        }
        codewords.push(b);
    }
    let pad_bytes = [0xECu8, 0x11u8];
    let mut pad_idx = 0;
    while codewords.len() < data_cw {
        codewords.push(pad_bytes[pad_idx % 2]);
        pad_idx += 1;
    }

    let ec = rs_encode(&codewords, ec_cw);
    codewords.extend_from_slice(&ec);

    let size = 17 + ver * 4;
    let mut grid = vec![None::<bool>; size * size];
    let mut reserved = vec![false; size * size];

    place_finder(&mut grid, &mut reserved, size, 0, 0);
    place_finder(&mut grid, &mut reserved, size, size - 7, 0);
    place_finder(&mut grid, &mut reserved, size, 0, size - 7);

    // Timing patterns
    for i in 8..(size - 8) {
        let dark = i % 2 == 0;
        set_reserved(&mut grid, &mut reserved, size, i, 6, dark);
        set_reserved(&mut grid, &mut reserved, size, 6, i, dark);
    }

    // Dark module
    set_reserved(&mut grid, &mut reserved, size, 8, 4 * ver + 9, true);

    // Alignment patterns
    let pos = ALIGNMENT_POS[ver - 1];
    for &ay in pos {
        for &ax in pos {
            if reserved[ay * size + ax] {
                continue;
            }
            place_alignment(&mut grid, &mut reserved, size, ax, ay);
        }
    }

    // Reserve format info areas
    for i in 0..9 {
        if i != 6 {
            reserved[8 * size + i] = true;
            reserved[i * size + 8] = true;
        }
    }
    for i in 0..8 {
        reserved[8 * size + (size - 1 - i)] = true;
        reserved[(size - 1 - i) * size + 8] = true;
    }

    // Place data bits in zigzag
    let mut bit_stream = Vec::with_capacity(codewords.len() * 8);
    for &cw in &codewords {
        for i in (0..8).rev() {
            bit_stream.push(((cw >> i) & 1) != 0);
        }
    }
    let mut bit_idx = 0;
    let mut x = size as isize - 1;
    let mut upward = true;
    while x > 0 {
        if x == 6 {
            x -= 1;
        }
        for step in 0..size {
            let y = if upward { size - 1 - step } else { step };
            for dx in [0isize, -1isize] {
                let cx = (x + dx) as usize;
                let idx = y * size + cx;
                if !reserved[idx] {
                    let bit = bit_stream.get(bit_idx).copied().unwrap_or(false);
                    grid[idx] = Some(bit);
                    bit_idx += 1;
                }
            }
        }
        x -= 2;
        upward = !upward;
    }

    // Evaluate all 8 masks and pick lowest penalty
    let mut best_modules = vec![false; size * size];
    let mut best_score = u32::MAX;
    for mask in 0..8usize {
        let mut cand = vec![false; size * size];
        for y in 0..size {
            for x in 0..size {
                let idx = y * size + x;
                let mut v = grid[idx].unwrap_or(false);
                if !reserved[idx] && mask_bit(mask, x, y) {
                    v = !v;
                }
                cand[idx] = v;
            }
        }
        apply_format_info(&mut cand, size, FORMAT_INFO_L[mask]);
        let score = penalty_score(&cand, size);
        if score < best_score {
            best_score = score;
            best_modules = cand;
        }
    }

    Some(QrMatrix {
        size,
        modules: best_modules,
    })
}

fn mask_bit(mask: usize, x: usize, y: usize) -> bool {
    match mask {
        0 => (x + y) % 2 == 0,
        1 => y % 2 == 0,
        2 => x % 3 == 0,
        3 => (x + y) % 3 == 0,
        4 => (y / 2 + x / 3) % 2 == 0,
        5 => ((x * y) % 2) + ((x * y) % 3) == 0,
        6 => (((x * y) % 2) + ((x * y) % 3)) % 2 == 0,
        _ => (((x + y) % 2) + ((x * y) % 3)) % 2 == 0,
    }
}

fn set_reserved(grid: &mut [Option<bool>], reserved: &mut [bool], size: usize, x: usize, y: usize, dark: bool) {
    let idx = y * size + x;
    grid[idx] = Some(dark);
    reserved[idx] = true;
}

fn place_finder(grid: &mut [Option<bool>], reserved: &mut [bool], size: usize, ox: usize, oy: usize) {
    for dy in 0..7 {
        for dx in 0..7 {
            let dark = dx == 0 || dx == 6 || dy == 0 || dy == 6 || ((2..=4).contains(&dx) && (2..=4).contains(&dy));
            set_reserved(grid, reserved, size, ox + dx, oy + dy, dark);
        }
    }
    // Separators
    for i in 0..8 {
        if ox + 7 < size && oy + i < size {
            set_reserved(grid, reserved, size, ox + 7, oy + i, false);
        }
        if ox > 0 && oy + i < size {
            set_reserved(grid, reserved, size, ox - 1, oy + i, false);
        }
        if oy + 7 < size && ox + i < size {
            set_reserved(grid, reserved, size, ox + i, oy + 7, false);
        }
        if oy > 0 && ox + i < size {
            set_reserved(grid, reserved, size, ox + i, oy - 1, false);
        }
    }
}

fn place_alignment(grid: &mut [Option<bool>], reserved: &mut [bool], size: usize, cx: usize, cy: usize) {
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dark = dx.abs() == 2 || dy.abs() == 2 || (dx == 0 && dy == 0);
            set_reserved(grid, reserved, size, (cx as isize + dx) as usize, (cy as isize + dy) as usize, dark);
        }
    }
}

fn apply_format_info(m: &mut [bool], size: usize, fmt: u16) {
    let bit = |i: usize| -> bool { ((fmt >> i) & 1) != 0 };
    for i in 0..6 {
        m[8 * size + i] = bit(14 - i);
        m[(size - 1 - i) * size + 8] = bit(i);
    }
    m[8 * size + 7] = bit(8);
    m[8 * size + 8] = bit(7);
    m[7 * size + 8] = bit(6);
    for i in 0..6 {
        m[(5 - i) * size + 8] = bit(5 - i);
    }
    for i in 0..8 {
        m[8 * size + (size - 8 + i)] = bit(7 - i);
    }
    m[(size - 7) * size + 8] = bit(6);
}

fn penalty_score(m: &[bool], size: usize) -> u32 {
    let mut score = 0u32;
    for y in 0..size {
        let mut run = 1u32;
        for x in 1..size {
            if m[y * size + x] == m[y * size + x - 1] {
                run += 1;
                if run == 5 { score += 3; } else if run > 5 { score += 1; }
            } else {
                run = 1;
            }
        }
    }
    for x in 0..size {
        let mut run = 1u32;
        for y in 1..size {
            if m[y * size + x] == m[(y - 1) * size + x] {
                run += 1;
                if run == 5 { score += 3; } else if run > 5 { score += 1; }
            } else {
                run = 1;
            }
        }
    }
    score
}

// GF(256) Reed-Solomon with primitive polynomial 0x11D
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_generator(ec_len: usize) -> Vec<u8> {
    let mut g = vec![1u8];
    let mut alpha_pow = 1u8;
    for _ in 0..ec_len {
        let mut next = vec![0u8; g.len() + 1];
        for i in 0..g.len() {
            next[i] ^= g[i];
            next[i + 1] ^= gf_mul(g[i], alpha_pow);
        }
        g = next;
        alpha_pow = gf_mul(alpha_pow, 2);
    }
    g
}

fn rs_encode(data: &[u8], ec_len: usize) -> Vec<u8> {
    let gen = rs_generator(ec_len);
    let mut rem = vec![0u8; ec_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ec_len - 1] = 0;
        for i in 0..ec_len {
            rem[i] ^= gf_mul(gen[i + 1], factor);
        }
    }
    rem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_qr_encode_adb_wifi() {
        let qr = encode_qr("WIFI:T:ADB;S:EdgeFlow-1234;P:998877;;").unwrap();
        assert!(qr.size >= 25);
        assert!(qr.get(0, 0));
        assert!(qr.get(6, 0));
        assert!(qr.get(3, 3));
        assert!(!qr.get(1, 1));
    }
}

#[cfg(test)]
mod scan_fixture {
    /// Writes a realistic scan-to-pair QR code as rows of 0/1 for the Android test that decodes
    /// it with zxing (`ScanQrDecodeTest`): `EDGEFLOW_WRITE_QR_FIXTURE=<path> cargo test`.
    #[test]
    fn scan_pair_qr_fixture() {
        let ticket = edgeflow_protocol::scan_pair::ScanTicket {
            key_hash: core::array::from_fn(|i| i as u8 * 17),
            token: core::array::from_fn(|i| 255 - i as u8),
            ssid: Some("DESKTOP-SU5G6QF 4821".into()),
            passphrase: Some("7r#Kq9;x".into()),
        };
        let text = ticket.encode();
        assert!(text.len() <= 106, "{} bytes", text.len());
        let m = super::encode_qr(&text).expect("fits");
        let mut out = format!("{text}\n");
        for y in 0..m.size {
            out.extend((0..m.size).map(|x| if m.get(x, y) { '1' } else { '0' }));
            out.push('\n');
        }
        if let Ok(path) = std::env::var("EDGEFLOW_WRITE_QR_FIXTURE") {
            std::fs::write(path, out).unwrap();
        }
    }
}
