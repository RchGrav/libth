pub type Profile = Vec<u32>;
/// Distinct terms from a recorded row, hashed as in SPEC A29.
pub fn profile(s: &str) -> Profile {
    let mut p = Vec::new();
    for t in s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2)
    {
        let h = t.bytes().fold(2166136261u32, |h, c| {
            (h ^ u32::from(c.to_ascii_lowercase())).wrapping_mul(16777619)
        });
        if !p.contains(&h) {
            p.push(h);
            if p.len() == 64 {
                break;
            }
        }
    }
    p
}
/// Apply the same similarity rule to a search row or a retained log line.
pub fn excluded(ex: &[impl AsRef<[u32]>], s: &str) -> bool {
    if ex.is_empty() {
        return false;
    }
    let p = profile(s);
    ex.iter().any(|e| {
        let e = e.as_ref();
        !e.is_empty() && 40 * e.iter().filter(|t| p.contains(t)).count() >= 9 * (e.len() + p.len())
    })
}
