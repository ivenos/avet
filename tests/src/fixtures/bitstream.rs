use std::collections::HashMap;

fn start_code(data: &[u8], from: usize) -> Option<usize> {
    data.get(from..)?
        .windows(3)
        .position(|window| window == [0, 0, 1])
        .map(|found| from + found)
}

// Soft 2:3 pulldown as DGPulldown writes it: 29.97 fps interlaced, the progressive pictures repeat fields.
pub fn pulldown(film: &[u8]) -> Vec<u8> {
    const FIELDS: [(u8, u8); 4] = [(1, 1), (0, 0), (0, 1), (1, 0)];
    let mut d = film.to_vec();
    let (mut i, mut pic) = (0, -1_i64);
    while let Some(found) = start_code(&d, i)
        && found + 8 < d.len()
    {
        i = found;
        let code = d[i + 3];
        let ext = d[i + 4] >> 4;
        if code == 0xB3 {
            d[i + 7] = (d[i + 7] & 0xF0) | 4;
        } else if code == 0x00 {
            pic += 1;
        } else if code == 0xB5 && ext == 1 {
            d[i + 5] &= !0x08;
        } else if code == 0xB5 && ext == 8 {
            let (tff, rff) = FIELDS[pic.rem_euclid(4) as usize];
            d[i + 7] = (d[i + 7] & 0x7D) | (tff << 7) | (rff << 1) | 0x41;
            d[i + 8] |= 0x80;
        }
        i += 4;
    }
    d
}

// CEA-608 as ATSC broadcasts carry it, in GA94 user data before each picture's first slice from frame FROM on:
// HELLO pops on at frame SHOW - 2 and off at frame SHOW + 60.
pub fn captions(plain: &[u8], show: i64, from: i64) -> Vec<u8> {
    const SAY: [[u8; 2]; 11] = [
        [0x14, 0x20],
        [0x14, 0x20],
        [0x14, 0x2E],
        [0x14, 0x2E],
        [0x14, 0x70],
        [0x14, 0x70],
        [b'H', b'E'],
        [b'L', b'L'],
        [b'O', b' '],
        [0x14, 0x2F],
        [0x14, 0x2F],
    ];
    let odd = |byte: u8| {
        if byte.count_ones() % 2 == 1 {
            byte
        } else {
            byte | 0x80
        }
    };
    let mut at = HashMap::new();
    if show != 0 {
        for (index, pair) in SAY.iter().enumerate() {
            at.insert(show - SAY.len() as i64 + index as i64, *pair);
        }
        at.insert(show + 60, [0x14, 0x2C]);
        at.insert(show + 61, [0x14, 0x2C]);
    }
    let mut d = plain.to_vec();
    let (mut i, mut pic, mut open) = (0, -1_i64, false);
    while let Some(found) = start_code(&d, i)
        && found + 4 < d.len()
    {
        i = found;
        let code = d[i + 3];
        if code == 0x00 {
            pic += 1;
            open = pic >= from;
        } else if open && (0x01..=0xAF).contains(&code) {
            let [a, b] = at.get(&pic).copied().unwrap_or([0, 0]);
            let mut cc = b"\x00\x00\x01\xB2GA94\x03\x41\xFF".to_vec();
            cc.extend([0xFC, odd(a), odd(b), 0xFF]);
            let length = cc.len();
            d.splice(i..i, cc);
            i += length;
            open = false;
        }
        i += 4;
    }
    d
}

fn u16(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_be_bytes());
}

fn u32(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_be_bytes());
}

fn segment(out: &mut Vec<u8>, pts: u32, kind: u8, length: u16) {
    out.extend(b"PG");
    u32(out, pts);
    u32(out, 0);
    out.push(kind);
    u16(out, length);
}

// PGS, one (START_MS, END_MS, CR) per subtitle: a 120x20 box, half white, half colored.
pub fn pgs(events: &[(u32, u32, u8)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut n = 0;
    for &(start, end, cr) in events {
        let (start, end) = (start * 90, end * 90);
        segment(&mut out, start, 22, 19);
        u16(&mut out, 320);
        u16(&mut out, 180);
        out.push(16);
        u16(&mut out, n);
        out.extend([128, 0, 0, 1]);
        u16(&mut out, 0);
        out.extend([0, 0]);
        u16(&mut out, 100);
        u16(&mut out, 150);
        segment(&mut out, start, 23, 10);
        out.extend([1, 0]);
        u16(&mut out, 100);
        u16(&mut out, 150);
        u16(&mut out, 120);
        u16(&mut out, 20);
        segment(&mut out, start, 20, 12);
        out.extend([0, 0, 1, 235, 128, 128, 255, 2, cr, 200, 60, 255]);
        segment(&mut out, start, 21, 131);
        u16(&mut out, 0);
        out.extend([0, 192, 0, 0, 124]);
        u16(&mut out, 120);
        u16(&mut out, 20);
        for row in 0..20 {
            out.extend([0, 192, 120, if row < 10 { 1 } else { 2 }, 0, 0]);
        }
        segment(&mut out, start, 128, 0);
        segment(&mut out, end, 22, 11);
        u16(&mut out, 320);
        u16(&mut out, 180);
        out.push(16);
        u16(&mut out, n + 1);
        out.extend([0, 0, 0, 0]);
        segment(&mut out, end, 23, 10);
        out.extend([1, 0]);
        u16(&mut out, 100);
        u16(&mut out, 150);
        u16(&mut out, 120);
        u16(&mut out, 20);
        segment(&mut out, end, 128, 0);
        n += 2;
    }
    out
}
