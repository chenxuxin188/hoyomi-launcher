//! The launcher's version and how versions are ordered (semantic versioning:
//! `0.7.0-beta < 0.7.1-beta < 1.0.0-rc.1 < 1.0.0`). VERSIONING.md says
//! which versions there are; the tests here hold this one to it.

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
        // The line in VERSIONING.md: every version under it comes after
        // the ones from before it.
        let ruled = ["0.1.0-beta.6.1", "0.7.0-beta", "0.7.1-beta", "0.8.0-beta", "1.0.0-rc.1", "1.0.0-rc.2", "1.0.0", "1.0.1"];
        for pair in ruled.windows(2) {
            assert_eq!(compare(pair[0], pair[1]), Ordering::Less, "{} < {}", pair[0], pair[1]);
        }
        assert_eq!(compare("v0.1.0-beta.1", "0.1.0-beta.1"), Ordering::Equal);
        assert_eq!(compare("0.1.0+build5", "0.1.0"), Ordering::Equal);
        assert!(is_prerelease("0.1.0-beta.1") && !is_prerelease("0.1.0"));
    }

    /// Whether `v` has one of the forms VERSIONING.md allows.
    fn ruled(v: &str) -> bool {
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
        let (core, stage) = match v.split_once('-') {
            Some((core, stage)) => (core, Some(stage)),
            None => (v, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        let beta = parts.first() == Some(&"0");
        parts.len() == 3
            && parts.iter().all(|p| number(p))
            && match stage {
                // Before the first stable version, and only then.
                Some("beta") => beta,
                Some(rc) => !beta && rc.strip_prefix("rc.").is_some_and(|n| number(n) && n != "0"),
                None => !beta,
            }
    }

    #[test]
    fn the_forms_a_version_may_have() {
        for good in ["0.6.2-beta", "0.10.0-beta", "1.0.0-rc.1", "2.3.4-rc.12", "1.0.0", "12.0.3"] {
            assert!(ruled(good), "{}", good);
        }
        for bad in ["0.1.0-beta.6", "0.1.0-beta.6.1", "0.6.2", "1.0.0-beta", "1.0.0-rc", "1.0.0-rc.0", "1.0-rc.1", "1.0.0.1", "01.0.0", "1.0.0-alpha", "1.0.0+5", "v1.0.0", ""] {
            assert!(!ruled(bad), "{}", bad);
        }
    }

    #[test]
    fn this_version_is_one_that_may_be_released() {
        assert!(ruled(CURRENT), "{} is not a version VERSIONING.md allows", CURRENT);
        // And one the changelog says something of: that is the text of its
        // release, and the release is not made without it.
        for (name, changelog) in [("CHANGELOG.md", include_str!("../CHANGELOG.md")), ("CHANGELOG.zh-CN.md", include_str!("../CHANGELOG.zh-CN.md"))] {
            assert!(changelog.contains(&format!("## [{}] - ", CURRENT)), "{} has no section for {}", name, CURRENT);
            assert!(changelog.contains(&format!("[{}]: https://", CURRENT)), "{} has no link for {}", name, CURRENT);
        }
    }
}
