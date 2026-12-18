//! Integer columns in logical history and its indexes. Each column starts
//! with an absolute value. Equal steps cost one length and one signed step.
//! The caller supplies a bounded count before any allocation.
use crate::wire::{put_varint, Reader};
use crate::{Error, Result};

fn signed(x: u64) -> u64 {
    (x << 1) ^ ((x as i64 >> 63) as u64)
}

fn unsigned(x: u64) -> u64 {
    (x >> 1) ^ 0u64.wrapping_sub(x & 1)
}

pub(crate) fn put(out: &mut Vec<u8>, values: impl IntoIterator<Item = u64>) {
    let mut values = values.into_iter();
    let Some(mut prev) = values.next() else {
        return;
    };
    put_varint(out, prev);
    let steps: Vec<_> = values
        .map(|v| {
            let step = signed(v.wrapping_sub(prev));
            prev = v;
            step
        })
        .collect();
    let mut i = 0;
    while i < steps.len() {
        let start = i;
        if steps.get(i + 1) == Some(&steps[i]) {
            i += 2;
            while i < steps.len() && steps[i] == steps[start] {
                i += 1;
            }
            put_varint(out, ((i - start) as u64) * 2 + 1);
            put_varint(out, steps[start]);
        } else {
            i += 1;
            while i < steps.len() && steps.get(i + 1) != Some(&steps[i]) {
                i += 1;
            }
            put_varint(out, (i - start) as u64 * 2);
            for &step in &steps[start..i] {
                put_varint(out, step);
            }
        }
    }
}

pub(crate) fn read(r: &mut Reader, n: usize) -> Result<Vec<u64>> {
    let mut values = Vec::with_capacity(n);
    if n == 0 {
        return Ok(values);
    }
    let mut prev = r.varint()?;
    values.push(prev);
    while values.len() < n {
        let code = r.varint()?;
        let count = usize::try_from(code >> 1).map_err(|_| Error::Corrupt)?;
        if count == 0 || count > n - values.len() {
            return Err(Error::Corrupt);
        }
        let repeated = code & 1 != 0;
        let mut step = 0;
        for i in 0..count {
            if i == 0 || !repeated {
                step = unsigned(r.varint()?);
            }
            prev = prev.wrapping_add(step);
            values.push(prev);
        }
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_preserve_resets_and_full_width_values() {
        let values = [0, u64::MAX, 0, 1, 2, 7, 1 << 63, 7, 6, 5, 4, 4, 4, 2];
        for n in 0..=values.len() {
            let mut bytes = vec![];
            put(&mut bytes, values[..n].iter().copied());
            let mut r = Reader::new(&bytes);
            assert_eq!(read(&mut r, n).unwrap(), values[..n]);
            r.finish().unwrap();
            for k in 0..bytes.len() {
                assert_eq!(read(&mut Reader::new(&bytes[..k]), n), Err(Error::Corrupt));
            }
        }
        for code in [0, 1, 4, 5] {
            assert_eq!(
                read(&mut Reader::new(&[0, code, 1, 1]), 2),
                Err(Error::Corrupt)
            );
        }
    }
}
