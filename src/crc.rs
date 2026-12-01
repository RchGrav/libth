//! §12.2: CRC-32C (Castagnoli), the checksum on every record header and
//! payload. Why this one: it is the checksum hardware computes (SSE 4.2,
//! ARMv8), so a faster implementation can replace this table later without
//! changing a byte of any archive.

const POLY: u32 = 0x82f6_3b78; // reflected

const TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ POLY } else { crc >> 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for b in bytes {
        crc = TABLE[((crc ^ *b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_standard_vector() {
        assert_eq!(super::crc32c(b"123456789"), 0xe306_9283); // §12.2
        assert_eq!(super::crc32c(b""), 0);
    }
}
