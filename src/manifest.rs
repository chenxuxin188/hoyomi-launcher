//! The signed list of what the launcher may update to.
//!
//! GitHub is hard to reach from some networks, so the launcher also asks
//! public mirrors of it. A mirror is somebody else's server and could hand
//! out anything; what makes its answer worth as much as GitHub's own is this
//! list, which says which version is the latest and what the SHA-256 of its
//! exe is, and is signed with a key only the project has (Ed25519). The
//! public half of the key is built into the launcher (`update-key.pub`).
//!
//! The list is one small file, made when a version is released (`hoyomi
//! sign-update`, see `.github/workflows/release.yml`) and published on the
//! `update` branch of the repository:
//!
//! ```text
//! hoyomi-update 1 <signature, hex>
//! {"generated":1798100000,"stable":null,"prerelease":{"version":"0.1.0-beta.6","size":9400320,"sha256":"..."},"mirrors":["https://gh-proxy.com/"]}
//! ```
//!
//! The signature is over everything after the first line break, so the file
//! is checked and then read as it came, byte for byte.

use crate::{util, version};
use anyhow::{anyhow, bail, Context, Result};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::path::Path;

/// How the file begins. The number is the format's version.
const HEAD: &str = "hoyomi-update 1 ";
/// Signed together with the list, so that a signature made for anything
/// else with the same key is not one for a list.
const DOMAIN: &[u8] = b"hoyomi-update-manifest-v1\n";
/// A list is a few hundred bytes.
pub const LARGEST: usize = 64 << 10;
/// The environment variable `sign-update` takes the private key from.
const KEY_VAR: &str = "HOYOMI_UPDATE_KEY";

/// The public key lists are checked against: 32 bytes as hex, written by
/// `hoyomi new-update-key`. Empty until the project has made its key.
const PUBLIC_KEY: &str = include_str!("../update-key.pub");
/// The mirrors this build knows: prefixes a GitHub address is appended to.
const MIRRORS: &str = include_str!("../update-mirrors.txt");

/// One version that can be updated to.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub version: String,
    /// Of `hoyomi.exe`, in bytes.
    pub size: u64,
    /// Of `hoyomi.exe`, lower-case hex.
    pub sha256: String,
}

impl Entry {
    fn sound(&self) -> bool {
        util::plain_name(&self.version, 64) && self.sha256.len() == 64 && self.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Manifest {
    /// When it was made, Unix time.
    pub generated: i64,
    /// The latest release, and the latest pre-release if that is newer.
    pub stable: Option<Entry>,
    pub prerelease: Option<Entry>,
    /// Mirrors to try, as the project knew them when this was made: how a
    /// launcher released long ago hears of those that have come and gone.
    pub mirrors: Vec<String>,
}

impl Manifest {
    /// What a launcher of version `current` should update to, if anything:
    /// a pre-release follows pre-releases as well, a release only releases.
    pub fn newer_than(&self, current: &str) -> Option<&Entry> {
        self.open_to(current).into_iter().max_by(|a, b| version::compare(&a.version, &b.version))
    }

    /// The entry for version `wanted`, if a launcher of version `current`
    /// may update to it.
    pub fn offers(&self, current: &str, wanted: &str) -> Option<&Entry> {
        self.open_to(current).into_iter().find(|e| e.version == wanted)
    }

    /// The entries a launcher of version `current` may update to.
    fn open_to(&self, current: &str) -> Vec<&Entry> {
        let pre = self.prerelease.as_ref().filter(|_| version::is_prerelease(current));
        let newer = |e: &&Entry| e.sound() && version::compare(&e.version, current) == Ordering::Greater;
        [self.stable.as_ref(), pre].into_iter().flatten().filter(newer).collect()
    }

    /// The same list with `entry` as the latest of its kind.
    fn with(mut self, entry: Entry, prerelease: bool) -> Manifest {
        let slot = if prerelease { &mut self.prerelease } else { &mut self.stable };
        let older = |have: &Entry| version::compare(&have.version, &entry.version) != Ordering::Greater;
        if slot.as_ref().is_none_or(older) {
            *slot = Some(entry);
        }
        // A pre-release older than the release is of no use to anybody.
        if let (Some(s), Some(p)) = (&self.stable, &self.prerelease) {
            if version::compare(&p.version, &s.version) != Ordering::Greater {
                self.prerelease = None;
            }
        }
        self
    }
}

/// Whether `prefix` can be a mirror: `https://<host>/`, nothing more.
pub fn is_mirror(prefix: &str) -> bool {
    let Some(host) = prefix.strip_prefix("https://").and_then(|rest| rest.strip_suffix('/')) else { return false };
    let plain = host.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    plain && host.contains('.') && !host.starts_with(['.', '-']) && prefix.len() <= 80
}

/// The mirrors built into this launcher.
pub fn built_in_mirrors() -> Vec<String> {
    MIRRORS.lines().map(str::trim).filter(|l| is_mirror(l)).map(str::to_string).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok()).collect()
}

/// The key built into this launcher, if the project has one yet.
pub fn public_key() -> Option<Vec<u8>> {
    let line = PUBLIC_KEY.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'))?;
    unhex(line).filter(|key| key.len() == 32)
}

/// The list in `file`, if it is one signed with the project's key.
pub fn verify(file: &[u8]) -> Result<Manifest> {
    let key = public_key().ok_or_else(|| anyhow!("this build has no key to check update lists against"))?;
    verify_with(file, &key)
}

fn verify_with(file: &[u8], key: &[u8]) -> Result<Manifest> {
    if file.len() > LARGEST {
        bail!("too large to be an update list");
    }
    let split = file.iter().position(|b| *b == b'\n').ok_or_else(|| anyhow!("not an update list"))?;
    let (head, list) = (&file[..split], &file[split + 1..]);
    let signature = std::str::from_utf8(head)
        .ok()
        .and_then(|h| h.trim_end_matches('\r').strip_prefix(HEAD))
        .and_then(unhex)
        .ok_or_else(|| anyhow!("not an update list"))?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&[DOMAIN, list].concat(), &signature)
        .map_err(|_| anyhow!("the update list is not signed by this project"))?;
    let mut manifest: Manifest = serde_json::from_slice(list).context("the update list cannot be read")?;
    manifest.mirrors.retain(|m| is_mirror(m));
    manifest.mirrors.truncate(8);
    Ok(manifest)
}

fn sign(manifest: &Manifest, pkcs8: &[u8]) -> Result<Vec<u8>> {
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|e| anyhow!("the signing key cannot be used: {}", e))?;
    let list = serde_json::to_vec(manifest)?;
    let signature = pair.sign(&[DOMAIN, &list[..]].concat());
    let mut file = format!("{}{}\n", HEAD, hex(signature.as_ref())).into_bytes();
    file.extend_from_slice(&list);
    Ok(file)
}

fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

/// `hoyomi new-update-key --key <file> [--pub <file>]`: make the project's
/// signing key. The private half goes to `--key`, a file to keep to
/// yourself (it is what goes into the release workflow's secret) and is not
/// shown; the public half goes to `update-key.pub`, to be committed.
pub fn new_key_cli(args: &[String]) -> Result<()> {
    let usage = "usage: hoyomi new-update-key --key <file to keep secret> [--pub update-key.pub]";
    let key_file = Path::new(option(args, "--key").context(usage)?);
    let pub_file = Path::new(option(args, "--pub").unwrap_or("update-key.pub"));
    if key_file.exists() {
        bail!("{} exists already: a key is not overwritten", key_file.display());
    }
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).map_err(|e| anyhow!("{}", e))?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|e| anyhow!("{}", e))?;
    let public = hex(pair.public_key().as_ref());
    std::fs::write(key_file, hex(pkcs8.as_ref())).with_context(|| format!("cannot write {}", key_file.display()))?;
    let note = "# The public half of the key that update lists are signed with (see src/manifest.rs).\n\
                # Made by `hoyomi new-update-key`. Launchers built with it accept lists signed\n\
                # with the private half only: losing that half means no more updates for them.\n";
    std::fs::write(pub_file, format!("{}{}\n", note, public)).with_context(|| format!("cannot write {}", pub_file.display()))?;
    println!("public key  {}  (written to {})", public, pub_file.display());
    println!("private key written to {}", key_file.display());
    println!("Put the contents of that file into the repository secret UPDATE_SIGNING_KEY,");
    println!("keep a copy somewhere safe, and commit {}.", pub_file.display());
    Ok(())
}

/// `hoyomi sign-update --exe <file> --version <v> [--prerelease]
/// [--previous <list>] --out <file>`: make the signed list for a release.
/// The private key is taken from the environment (`HOYOMI_UPDATE_KEY`).
/// `--previous` is the list published so far, whose other entry is kept.
pub fn sign_cli(args: &[String]) -> Result<()> {
    let usage = "usage: hoyomi sign-update --exe <file> --version <v> [--prerelease] [--previous <list>] --out <file>";
    let (exe, version, out) = (option(args, "--exe").context(usage)?, option(args, "--version").context(usage)?, option(args, "--out").context(usage)?);
    let prerelease = args.iter().any(|a| a == "--prerelease");
    let key = std::env::var(KEY_VAR).ok().and_then(|k| unhex(&k)).with_context(|| format!("{} is not set to a signing key", KEY_VAR))?;
    let pair = Ed25519KeyPair::from_pkcs8(&key).map_err(|e| anyhow!("the signing key cannot be used: {}", e))?;
    // Signed with another key than the one built in, no launcher would take it.
    if public_key().as_deref() != Some(pair.public_key().as_ref()) {
        bail!("the signing key is not the one whose public half is in update-key.pub");
    }
    let data = std::fs::read(exe).with_context(|| format!("cannot read {}", exe))?;
    let entry = Entry {
        version: version.trim_start_matches(['v', 'V']).to_string(),
        size: data.len() as u64,
        sha256: hex(&<sha2::Sha256 as sha2::Digest>::digest(&data)),
    };
    if !entry.sound() || version::is_prerelease(&entry.version) != prerelease {
        bail!("{} is not a version, or not of the kind it is said to be", entry.version);
    }
    let before = match option(args, "--previous").map(std::fs::read) {
        Some(Ok(file)) => verify(&file).unwrap_or_else(|e| {
            println!("the previous list is not used: {:#}", e);
            Manifest::default()
        }),
        _ => Manifest::default(),
    };
    let mut manifest = before.with(entry, prerelease);
    manifest.generated = util::now_unix();
    manifest.mirrors = built_in_mirrors();
    let file = sign(&manifest, &key)?;
    verify(&file).context("the list just signed does not check")?;
    std::fs::write(out, &file).with_context(|| format!("cannot write {}", out))?;
    println!("{}", String::from_utf8_lossy(&file[file.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1)..]));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> (Vec<u8>, Vec<u8>) {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
        let public = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap().public_key().as_ref().to_vec();
        (pkcs8.as_ref().to_vec(), public)
    }

    fn entry(version: &str) -> Entry {
        Entry { version: version.into(), size: 9_000_000, sha256: "ab".repeat(32) }
    }

    #[test]
    fn only_a_list_signed_by_the_project_is_read() {
        let (private, public) = key();
        let manifest = Manifest {
            generated: 1_798_100_000,
            stable: None,
            prerelease: Some(entry("0.1.0-beta.6")),
            mirrors: vec!["https://gh-proxy.com/".into(), "http://plain.example/".into(), "https://evil.example/x?".into()],
        };
        let file = sign(&manifest, &private).unwrap();
        let read = verify_with(&file, &public).unwrap();
        assert_eq!(read.prerelease, manifest.prerelease);
        // What cannot be a mirror is not taken for one, signed or not.
        assert_eq!(read.mirrors, ["https://gh-proxy.com/"]);

        // Another version, another checksum, a byte more or less: not the list that was signed.
        let text = String::from_utf8(file.clone()).unwrap();
        for changed in [text.replace("beta.6", "beta.7"), text.replace("abab", "abac"), format!("{} ", text), text[..text.len() - 1].to_string()] {
            assert!(verify_with(changed.as_bytes(), &public).is_err(), "{}", changed);
        }
        // Signed with somebody else's key.
        let (other, _) = key();
        assert!(verify_with(&sign(&manifest, &other).unwrap(), &public).is_err());
        // Not a list at all.
        for junk in [&b""[..], b"<html>not found</html>", b"hoyomi-update 1 zz\n{}", b"hoyomi-update 1 \n{}", &vec![b'a'; LARGEST + 1]] {
            assert!(verify_with(junk, &public).is_err());
        }
        // A line break as Windows writes it, should a mirror change it, breaks nothing it need not.
        let crlf = text.replacen('\n', "\r\n", 1);
        assert!(verify_with(crlf.as_bytes(), &public).is_ok());
    }

    #[test]
    fn a_release_follows_releases_and_a_beta_both() {
        let list = Manifest { stable: Some(entry("0.1.0")), prerelease: Some(entry("0.2.0-beta.1")), ..Default::default() };
        let to = |current: &str| list.newer_than(current).map(|e| e.version.as_str());
        assert_eq!(to("0.1.0-beta.5"), Some("0.2.0-beta.1"));
        assert_eq!(to("0.0.9"), Some("0.1.0"));
        assert_eq!(to("0.1.0"), None);
        assert_eq!(to("0.2.0-beta.1"), None);
        assert_eq!(to("0.3.0"), None);
        // What may be put in place is what is offered, not just anything listed.
        assert!(list.offers("0.1.0-beta.5", "0.1.0").is_some() && list.offers("0.1.0-beta.5", "0.2.0-beta.1").is_some());
        assert!(list.offers("0.1.0", "0.2.0-beta.1").is_none(), "a release does not go to a beta");
        assert!(list.offers("0.2.0", "0.1.0").is_none(), "nor anything back");
        assert!(list.offers("0.0.1", "0.0.2").is_none());
        // An entry that cannot be right is as good as none.
        let bad = Manifest { stable: Some(Entry { version: "9.9.9\\..\\x".into(), ..entry("9.9.9") }), ..Default::default() };
        assert_eq!(bad.newer_than("0.1.0"), None);
        let short = Manifest { stable: Some(Entry { sha256: "abcd".into(), ..entry("9.9.9") }), ..Default::default() };
        assert_eq!(short.newer_than("0.1.0"), None);
    }

    #[test]
    fn a_new_release_takes_its_place_in_the_list() {
        let list = Manifest::default().with(entry("0.1.0-beta.6"), true);
        assert_eq!((list.stable.clone(), list.prerelease.clone().map(|e| e.version)), (None, Some("0.1.0-beta.6".into())));
        // The next beta replaces it; an older one signed again does not.
        let list = list.with(entry("0.1.0-beta.7"), true).with(entry("0.1.0-beta.6"), true);
        assert_eq!(list.prerelease.as_ref().unwrap().version, "0.1.0-beta.7");
        // The release it led up to leaves no beta to follow.
        let list = list.with(entry("0.1.0"), false);
        assert_eq!((list.stable.as_ref().unwrap().version.as_str(), &list.prerelease), ("0.1.0", &None));
        // And the beta after that is listed next to it.
        let list = list.with(entry("0.2.0-beta.1"), true);
        assert_eq!(list.newer_than("0.1.0-beta.7").unwrap().version, "0.2.0-beta.1");
        assert_eq!(list.newer_than("0.0.1").unwrap().version, "0.1.0");
    }

    #[test]
    fn what_can_be_a_mirror() {
        for good in ["https://gh-proxy.com/", "https://edgeone.gh-proxy.com/", "https://ghproxy.net/"] {
            assert!(is_mirror(good), "{}", good);
        }
        for bad in ["http://gh-proxy.com/", "https://gh-proxy.com", "https://gh-proxy.com/x/", "https://user@host.com/", "https://localhost/", "https://GH-PROXY.com/", "https://a.b/?", ""] {
            assert!(!is_mirror(bad), "{}", bad);
        }
        let built_in = built_in_mirrors();
        assert!(!built_in.is_empty() && built_in.len() <= 8, "{:?}", built_in);
    }

    #[test]
    fn the_key_built_in_is_a_key_or_none() {
        // Empty until the project has made one; never something else.
        let line = PUBLIC_KEY.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#'));
        assert_eq!(line.is_some(), public_key().is_some());
        assert_eq!(unhex("00ff10"), Some(vec![0, 255, 16]));
        assert_eq!(unhex("0g"), None);
        assert_eq!(unhex("abc"), None);
    }
}
