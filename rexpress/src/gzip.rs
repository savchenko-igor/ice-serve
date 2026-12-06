const WINDOW: usize = 32 * 1024;
const MIN_TABLE: usize = 256;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_CHAIN: usize = 64;
const NIL: u32 = u32::MAX;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13,
];

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255];
    deflate_into(data, &mut out);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

fn deflate_into(data: &[u8], out: &mut Vec<u8>) {
    let mut w = BitWriter { out, acc: 0, bits: 0 };
    w.put(1, 1);
    w.put(1, 2);

    let mut matcher = Matcher::new(data.len());

    let mut i = 0;
    while i < data.len() {
        let (len, dist) = matcher.longest_match(data, i);
        if len >= MIN_MATCH {
            put_match(&mut w, len, dist);
            for p in i..i + len {
                matcher.insert(data, p);
            }
            i += len;
        } else {
            put_symbol(&mut w, u32::from(data[i]));
            matcher.insert(data, i);
            i += 1;
        }
    }

    put_symbol(&mut w, 256);
    w.finish();
}

struct Matcher {
    head: Vec<u32>,
    prev: Vec<u32>,
    hash_shift: u32,
    window_mask: usize,
}

impl Matcher {
    fn new(len: usize) -> Self {
        debug_assert!(len < NIL as usize, "gzip input over 4 GB");
        let window = len.next_power_of_two().clamp(MIN_TABLE, WINDOW);
        let hash_bits = window.trailing_zeros();
        Self {
            head: vec![NIL; 1 << hash_bits],
            prev: vec![NIL; window],
            hash_shift: 32 - hash_bits,
            window_mask: window - 1,
        }
    }

    fn hash(&self, data: &[u8], p: usize) -> usize {
        let v = u32::from(data[p]) << 16 | u32::from(data[p + 1]) << 8 | u32::from(data[p + 2]);
        (v.wrapping_mul(2_654_435_761) >> self.hash_shift) as usize
    }

    fn insert(&mut self, data: &[u8], p: usize) {
        if p + MIN_MATCH > data.len() {
            return;
        }
        let h = self.hash(data, p);
        self.prev[p & self.window_mask] = self.head[h];
        self.head[h] = p as u32;
    }

    fn longest_match(&self, data: &[u8], i: usize) -> (usize, usize) {
        if i + MIN_MATCH > data.len() {
            return (0, 0);
        }
        let max_len = (data.len() - i).min(MAX_MATCH);
        let mut best = (0, 0);
        let mut candidate = self.head[self.hash(data, i)];

        for _ in 0..MAX_CHAIN {
            if candidate == NIL {
                break;
            }
            let pos = candidate as usize;
            if pos >= i || i - pos > WINDOW {
                break;
            }
            let len = data[pos..]
                .iter()
                .zip(&data[i..i + max_len])
                .take_while(|(a, b)| a == b)
                .count();
            if len > best.0 {
                best = (len, i - pos);
                if len == max_len {
                    break;
                }
            }
            let next = self.prev[pos & self.window_mask];
            if next == NIL || next as usize >= pos {
                break;
            }
            candidate = next;
        }
        best
    }
}

fn put_match(w: &mut BitWriter, len: usize, dist: usize) {
    let li = LENGTH_BASE.iter().rposition(|&b| usize::from(b) <= len).unwrap();
    put_symbol(w, 257 + li as u32);
    w.put((len - usize::from(LENGTH_BASE[li])) as u32, u32::from(LENGTH_EXTRA[li]));

    let di = DIST_BASE.iter().rposition(|&b| usize::from(b) <= dist).unwrap();
    w.put_huffman(di as u32, 5);
    w.put((dist - usize::from(DIST_BASE[di])) as u32, u32::from(DIST_EXTRA[di]));
}

fn put_symbol(w: &mut BitWriter, sym: u32) {
    match sym {
        0..=143 => w.put_huffman(0x30 + sym, 8),
        144..=255 => w.put_huffman(0x190 + sym - 144, 9),
        256..=279 => w.put_huffman(sym - 256, 7),
        _ => w.put_huffman(0xC0 + sym - 280, 8),
    }
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter<'_> {
    fn put(&mut self, value: u32, count: u32) {
        self.acc |= u64::from(value) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn put_huffman(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    fn finish(self) {
        if self.bits > 0 {
            self.out.push(self.acc as u8);
        }
    }
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gunzip(gz: &[u8]) -> Vec<u8> {
        assert_eq!(&gz[..3], &[0x1f, 0x8b, 8]);
        let body = &gz[10..gz.len() - 8];
        let mut r = BitReader { data: body, pos: 0 };
        assert_eq!(r.bits(1), 1, "BFINAL");
        assert_eq!(r.bits(2), 1, "BTYPE");

        let mut out: Vec<u8> = Vec::new();
        loop {
            let sym = r.fixed_symbol();
            match sym {
                0..=255 => out.push(sym as u8),
                256 => break,
                _ => {
                    let li = (sym - 257) as usize;
                    let len = usize::from(LENGTH_BASE[li]) + r.bits(u32::from(LENGTH_EXTRA[li])) as usize;
                    let di = r.huffman(5) as usize;
                    let dist = usize::from(DIST_BASE[di]) + r.bits(u32::from(DIST_EXTRA[di])) as usize;
                    let start = out.len() - dist;
                    for k in 0..len {
                        out.push(out[start + k]);
                    }
                }
            }
        }

        let tail = &gz[gz.len() - 8..];
        assert_eq!(u32::from_le_bytes(tail[..4].try_into().unwrap()), crc32(&out), "crc");
        assert_eq!(u32::from_le_bytes(tail[4..].try_into().unwrap()), out.len() as u32, "isize");
        out
    }

    struct BitReader<'a> {
        data: &'a [u8],
        pos: usize,
    }

    impl BitReader<'_> {
        fn bit(&mut self) -> u32 {
            let b = (self.data[self.pos / 8] >> (self.pos % 8)) & 1;
            self.pos += 1;
            u32::from(b)
        }
        fn bits(&mut self, n: u32) -> u32 {
            (0..n).fold(0, |acc, k| acc | self.bit() << k)
        }
        fn huffman(&mut self, n: u32) -> u32 {
            (0..n).fold(0, |acc, _| acc << 1 | self.bit())
        }
        fn fixed_symbol(&mut self) -> u32 {
            let mut code = self.huffman(7);
            if code <= 0x17 {
                return 256 + code;
            }
            code = code << 1 | self.bit();
            match code {
                0x30..=0xBF => return code - 0x30,
                0xC0..=0xC7 => return 280 + code - 0xC0,
                _ => {}
            }
            code = code << 1 | self.bit();
            144 + code - 0x190
        }
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn roundtrip() {
        let html = "<li class=\"item\">H\u{e9}llo, w\u{f6}rld!</li>\n".repeat(500);
        let mut inputs: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"a".to_vec(),
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_vec(),
            html.clone().into_bytes(),
            (0..=255u8).cycle().take(100_000).collect(),
        ];
        let mut x = 0x1234_5678u32;
        inputs.push(
            (0..70_000)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    x as u8
                })
                .collect(),
        );

        for data in &inputs {
            assert_eq!(&gunzip(&gzip(data)), data, "len {}", data.len());
        }
        let packed = gzip(html.as_bytes());
        assert!(packed.len() * 10 < html.len(), "html should compress several times over: {} -> {}", html.len(), packed.len());
    }
}
