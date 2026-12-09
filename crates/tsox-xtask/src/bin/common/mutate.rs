//! Helpers shared by the insight soundness harnesses: a seeded stream and the edits.
use regex::Regex;
use tsox::LineIndex;
use tsox::insight::Item;

#[derive(Clone, Copy, PartialEq)]
#[allow(dead_code)] // each harness uses the kinds it needs
pub enum Kind {
    Signature,
    Body,
    /// The value of the first `return <expr>;` in the item becomes a string. For a function with
    /// no return annotation that changes its inferred return type, the case the signature hash
    /// has to see through the body.
    Return,
}

/// splitmix64: a seeded stream that needs no dependency.
pub struct Rng(pub u64);

impl Rng {
    pub fn seeded(seed: &str, extra: &str) -> Self {
        let mut state = 0xcbf2_9ce4_8422_2325_u64;
        for byte in seed
            .bytes()
            .chain(b":".iter().copied())
            .chain(extra.bytes())
        {
            state = (state ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        Self(state)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, (self.next() % (i as u64 + 1)) as usize);
        }
    }
}

pub fn line_range(source: &str, index: &LineIndex, item: &Item) -> (usize, usize) {
    let (first, _) = index.line_col_utf8(item.span.0, source);
    let (last, _) = index.line_col_utf8(item.span.1.saturating_sub(1).max(item.span.0), source);
    (first as usize, last as usize)
}

pub fn top(item: &Item) -> String {
    item.path.first().map(|p| p.to_string()).unwrap_or_default()
}

/// The source with one item's signature or body changed, or `None` when it has nothing to
/// change that way. The line count is kept, so line numbers stay comparable.
pub fn mutate(source: &str, item: &Item, kind: Kind) -> Option<String> {
    let (a, b) = (item.span.0 as usize, item.span.1 as usize);
    let text = source.get(a..b)?;
    let (from, to, with) = match kind {
        Kind::Signature => {
            let head_end = text.find(['{', '=']).unwrap_or(text.len());
            let re = Regex::new(r":\s*(number|string|boolean)\b").unwrap();
            let m = re.captures(&text[..head_end])?.get(1)?;
            let swap = match m.as_str() {
                "number" => "string",
                "string" => "boolean",
                _ => "number",
            };
            (m.start(), m.end(), swap)
        }
        Kind::Return => {
            let re = Regex::new(r"\breturn\s+([^;\n]+?)\s*;").unwrap();
            let m = re.captures(text)?.get(1)?;
            (m.start(), m.end(), "\"s\"")
        }
        Kind::Body => {
            let cut = text.find(['{', '='])?;
            let re = Regex::new(r#"(?:^|[^\w."'])(\d+)(?:[^\w."']|$)"#).unwrap();
            let m = re.captures(&text[cut..])?.get(1)?;
            (cut + m.start(), cut + m.end(), "\"s\"")
        }
    };
    let mut out = String::with_capacity(source.len() + 2);
    out.push_str(&source[..a + from]);
    out.push_str(with);
    out.push_str(&source[a + to..]);
    Some(out)
}
