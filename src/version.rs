//! The launcher's version and how versions are ordered (semantic versioning:
//! `0.1.0-beta.1 < 0.1.0-beta.2 < 0.1.0`).

use std::cmp::Ordering;

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");

pub fn is_prerelease(v: &str) -> bool {
    v.split('+').next().unwrap_or(v).contains('-')
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Ident {
    // Numeric identifiers sort below alphanumeric ones.
    Num(u64),
    Text(String),
}

fn parse(v: &str) -> ([u64; 3], Vec<Ident>) {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let v = v.split('+').next().unwrap_or(v);
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let mut nums = [0u64; 3];
    for (slot, part) in nums.iter_mut().zip(core.split('.')) {
        *slot = part.parse().unwrap_or(0);
    }
    let pre = pre
        .map(|p| {
            p.split('.')
                .map(|id| id.parse().map(Ident::Num).unwrap_or_else(|_| Ident::Text(id.to_string())))
                .collect()
        })
        .unwrap_or_default();
    (nums, pre)
}

pub fn compare(a: &str, b: &str) -> Ordering {
    let (a_core, a_pre) = parse(a);
    let (b_core, b_pre) = parse(b);
    a_core.cmp(&b_core).then_with(|| match (a_pre.is_empty(), b_pre.is_empty()) {
        (true, true) => Ordering::Equal,
        // A release is newer than any of its pre-releases.
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => a_pre.cmp(&b_pre),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering() {
        let ascending = [
            "0.1.0-alpha",
            "0.1.0-beta.1",
            "0.1.0-beta.2",
            // A release between two numbered ones.
            "0.1.0-beta.6",
            "0.1.0-beta.6.1",
            "0.1.0-beta.7",
            "0.1.0-beta.10",
            "0.1.0-rc.1",
            "0.1.0",
            "0.1.1",
            "0.2.0-beta.1",
            "1.0.0",
        ];
        for pair in ascending.windows(2) {
            assert_eq!(compare(pair[0], pair[1]), Ordering::Less, "{} < {}", pair[0], pair[1]);
            assert_eq!(compare(pair[1], pair[0]), Ordering::Greater);
        }
        assert_eq!(compare("v0.1.0-beta.1", "0.1.0-beta.1"), Ordering::Equal);
        assert_eq!(compare("0.1.0+build5", "0.1.0"), Ordering::Equal);
        assert!(is_prerelease("0.1.0-beta.1") && !is_prerelease("0.1.0"));
    }
}
