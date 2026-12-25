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

    /// What build.rs writes into the exe for Windows to show, read back from
    /// this test program: cargo links it with the same resources as the
    /// launcher itself. (The workflows ask the launcher's own exe as well.)
    #[cfg(windows)]
    #[test]
    fn the_exe_says_what_it_is_and_which_version() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FF_PRERELEASE, VS_FIXEDFILEINFO};
        use windows_sys::Win32::System::LibraryLoader::{FindResourceW, GetModuleHandleW};
        use windows_sys::Win32::UI::WindowsAndMessaging::RT_GROUP_ICON;

        let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
        let exe: Vec<u16> = std::env::current_exe().unwrap().as_os_str().encode_wide().chain(Some(0)).collect();
        let size = unsafe { GetFileVersionInfoSizeW(exe.as_ptr(), std::ptr::null_mut()) };
        assert!(size > 0, "the exe has no version resource");
        // In whole u32s: what is read out of it is u16s and u32s in place.
        let mut block = vec![0u32; (size as usize).div_ceil(4)];
        assert!(unsafe { GetFileVersionInfoW(exe.as_ptr(), 0, size, block.as_mut_ptr().cast()) } != 0);
        let find = |what: &str| {
            let (mut at, mut len) = (std::ptr::null_mut(), 0u32);
            let found = unsafe { VerQueryValueW(block.as_ptr().cast(), wide(what).as_ptr(), &mut at, &mut len) };
            assert!(found != 0 && len > 0, "the version resource has no {}", what);
            (at, len as usize)
        };
        let text = |name: &str| {
            let (at, len) = find(&format!("\\StringFileInfo\\040904B0\\{}", name));
            let units = unsafe { std::slice::from_raw_parts(at as *const u16, len) };
            String::from_utf16_lossy(units).trim_end_matches('\0').to_string()
        };
        assert_eq!(text("ProductVersion"), CURRENT);
        assert_eq!(text("FileVersion"), CURRENT);
        assert_eq!(text("ProductName"), "hoyoMI Launcher");
        assert_eq!(text("FileDescription"), "hoyoMI Launcher");
        // The same in numbers, which have no room for `-beta`: a flag says it.
        let fixed = unsafe { &*(find("\\").0 as *const VS_FIXEDFILEINFO) };
        let ([major, minor, patch], _) = parse(CURRENT);
        assert_eq!((fixed.dwFileVersionMS as u64, fixed.dwFileVersionLS as u64), (major << 16 | minor, patch << 16));
        assert_eq!((fixed.dwProductVersionMS, fixed.dwProductVersionLS), (fixed.dwFileVersionMS, fixed.dwFileVersionLS));
        assert_eq!(fixed.dwFileFlags & fixed.dwFileFlagsMask & VS_FF_PRERELEASE != 0, is_prerelease(CURRENT));
        // The icon goes in beside it, under the number the tray asks for.
        let icon = unsafe { FindResourceW(GetModuleHandleW(std::ptr::null()), std::ptr::without_provenance(1), RT_GROUP_ICON) };
        assert!(!icon.is_null(), "the exe has no icon numbered 1");
    }

    /// Each workflow names the compiler it builds with, and there is nothing
    /// in GitHub's workflows by which one could take it from the other.
    #[test]
    fn the_workflows_build_with_one_compiler() {
        let named = |workflow: &str| {
            let line = workflow.lines().map(str::trim).find(|l| l.starts_with("RUSTUP_TOOLCHAIN:")).expect("no RUSTUP_TOOLCHAIN");
            line["RUSTUP_TOOLCHAIN:".len()..].trim().trim_matches('"').to_string()
        };
        let ci = named(include_str!("../.github/workflows/ci.yml"));
        let release = named(include_str!("../.github/workflows/release.yml"));
        assert_eq!(ci, release, "ci.yml and release.yml name different compilers");
        // By its whole number: `stable` or `1.100` would move by themselves.
        let number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        assert!(ci.split('.').count() == 3 && ci.split('.').all(number), "{} is not one compiler", ci);
        // And not one older than Cargo.toml says the launcher needs.
        assert_ne!(compare(&ci, env!("CARGO_PKG_RUST_VERSION")), Ordering::Less, "{} is older than rust-version", ci);
    }
}
