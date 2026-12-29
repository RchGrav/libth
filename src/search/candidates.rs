//! Store a row only at its longest matching prefix. Dropping that bucket
//! releases the row text, the occurrence and the vector allocation together.
use super::Hit;

pub(super) struct Record {
    pub hit: Hit,
    pub end_at: u64,
    pub alt: bool,
    pub text: String,
}

pub(super) struct Candidates {
    query: String,
    buckets: Vec<Vec<Record>>,
    // The shortest prefix we can still restore without reading the archive.
    floor: usize,
    scanned: usize,
}

impl Default for Candidates {
    fn default() -> Self {
        Self {
            query: String::new(),
            buckets: vec![vec![]],
            floor: 0,
            scanned: 0,
        }
    }
}

pub(super) fn fold(text: &str) -> String {
    let mut s = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_whitespace() {
            if !s.ends_with(' ') { s.push(' '); }
        } else if !matches!(c, '!'..='#' | '%'..='*' | ','..='/' | ':' | ';' | '?' | '@' |
            '['..=']' | '_' | '{' | '}' | '–' | '—' | '‘' | '’' | '“' | '”' | '…' | '。' | '，') {
            s.extend(c.to_lowercase());
        }
    }
    s
}

fn depth(text: &str, query: &str, mut common: usize) -> usize {
    if common == query.len() { return common; }
    let text = fold(text);
    for c in query[common..].chars() {
        let end = common + c.len_utf8();
        if !text.contains(&query[..end]) {
            break;
        }
        common = end;
    }
    common
}

impl Candidates {
    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn matches(&self) -> &[Record] {
        &self.buckets[self.query.len()]
    }

    pub fn retained(&self) -> usize {
        self.buckets.iter().map(Vec::len).sum()
    }

    pub fn floor_chars(&self) -> usize {
        self.query[..self.floor].chars().count()
    }

    /// Retain only the settled part of a growing recording. Its rejected
    /// prefixes remain unavailable until a complete scan restores them.
    pub fn start(&mut self, append_from: Option<u64>) {
        if let Some(at) = append_from {
            for bucket in &mut self.buckets {
                bucket.retain(|r| r.hit.at < at);
            }
        } else {
            self.buckets = (0..=self.query.len()).map(|_| Vec::new()).collect();
            self.floor = 0;
        }
        self.scanned = self.retained();
    }

    #[cfg(test)]
    pub fn add(&mut self, hit: Hit, text: String) -> Option<usize> {
        self.add_span(hit, hit.at, false, text)
    }

    pub fn add_span(&mut self, hit: Hit, end_at: u64, alt: bool, text: String) -> Option<usize> {
        self.scanned += 1;
        let n = depth(&text, &self.query, 0);
        if n < self.floor {
            return None;
        }
        let bucket = &mut self.buckets[n];
        let index = bucket.len();
        bucket.push(Record {
            hit,
            end_at: end_at.max(hit.at),
            alt,
            text,
        });
        (n == self.query.len()).then_some(index)
    }

    /// Return true if an edit crosses a discarded prefix. The worker then
    /// starts a new outward traversal with the current selection and filters.
    pub fn refine(&mut self, query: String) -> bool {
        let query = fold(&query);
        let common: usize = self
            .query
            .chars()
            .zip(query.chars())
            .take_while(|(a, b)| a == b)
            .map(|(c, _)| c.len_utf8())
            .sum();
        self.query = query;
        if common < self.floor {
            self.start(None);
            return true;
        }
        let prior = self.buckets.split_off(common);
        self.buckets.resize_with(self.query.len() + 1, Vec::new);
        for mut bucket in prior {
            if common == self.query.len() {
                self.buckets[common].append(&mut bucket);
            } else {
                for record in bucket {
                    let n = depth(&record.text, &self.query, common);
                    self.buckets[n].push(record);
                }
            }
        }
        false
    }

    /// Reclaim only after traversal. The first three characters replace
    /// empty, one- and two-character prefixes. At any depth, release broad
    /// prefixes (at least 85%) once at most half the candidates remain.
    pub fn reclaim(&mut self) {
        let mut remaining = self.retained();
        if remaining == self.matches().len() {
            return;
        }
        let selective = self.matches().len() <= self.scanned / 2;
        for (key, (i, c)) in self.query.char_indices().enumerate() {
            if key >= 3 && (!selective || remaining < self.scanned - self.scanned * 15 / 100) {
                break;
            }
            let bucket = &mut self.buckets[i];
            if !bucket.is_empty() {
                remaining -= bucket.len();
                *bucket = Vec::new();
                self.floor = i + c.len_utf8();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(broad: usize, selective: usize) -> Candidates {
        let mut cache = Candidates::default();
        for n in 0..100 {
            let text = if n < selective {
                "test-c"
            } else if n < broad {
                "test-b"
            } else {
                "toast"
            };
            cache.add(
                Hit {
                    line: n as u64,
                    ..Default::default()
                },
                text.into(),
            );
        }
        cache
    }

    #[test]
    fn broad_prefixes_release_their_text_at_the_thresholds() {
        for (broad, final_count, floor, retained) in
            [(85, 50, 5, 50), (84, 50, 2, 84), (85, 51, 2, 85)]
        {
            let mut c = cache(broad, final_count);
            assert!(!c.refine("test-c".into()));
            assert_eq!(c.retained(), 100);
            c.reclaim();
            assert_eq!(c.matches().len(), final_count);
            assert_eq!(c.retained(), retained);
            assert_eq!(c.floor_chars(), floor);
            for bucket in &c.buckets[..c.floor] {
                assert_eq!(bucket.capacity(), 0);
            }
            assert_eq!(c.refine("test-".into()), floor == 5);
            if floor < 5 {
                assert_eq!(c.matches().len(), broad)
            }
        }
    }

    #[test]
    fn prefixes_use_unicode_characters_and_keep_rejected_rows_available_for_undo() {
        let mut c = Candidates::default();
        for text in ["unrelated", "東", "東🙂", "東🙂西 apple", "東🙂西 pear"] {
            c.add(Hit::default(), text.into());
        }
        c.refine("東🙂西 pear".into());
        c.reclaim();
        assert_eq!((c.floor_chars(), c.retained()), (3, 2));
        assert!(!c.refine("東🙂西".into()));
        assert_eq!(c.matches().len(), 2);
        assert!(!c.refine("東🙂西 apple".into()));
        assert_eq!(c.matches()[0].text, "東🙂西 apple");
        assert!(c.refine("東🙂南".into()));
        assert_eq!((c.floor_chars(), c.retained()), (0, 0));
    }
}
