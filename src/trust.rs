//! The certificate authorities Windows keeps, for HTTPS.
//!
//! HTTPS trusts the authorities built in (webpki-roots) and, through this
//! file, those in the Windows certificate store as well: where a virus
//! scanner, a GitHub accelerator or a company proxy reads HTTPS with a
//! certificate of its own, that one is in the store, and a browser on the
//! same PC works.
//!
//! The store is read here, once, rather than by a crate at every client
//! that is built: nothing that is in it may keep the launcher from
//! starting. A certificate Windows cannot say the uses of, or one the TLS
//! code cannot read, is left out, and so is the whole store if it cannot be
//! opened; the authorities built in are trusted either way.
//!
//! Windows keeps two such stores. The user's holds the PC's as well, and
//! any program can add an authority of its own to it without asking. The
//! PC's own can be added to with administrator rights only: that is the
//! one for what is done with those rights (see `with_machine`).

use std::sync::OnceLock;

/// The use "proves to a client who a server is" (RFC 5280, id-kp-serverAuth).
const FOR_SERVERS: &str = "1.3.6.1.5.5.7.3.1";

/// Whose store of trusted root authorities.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Whose {
    /// The user's, which holds those of the PC as well.
    User,
    /// The PC's alone: what only an administrator can have put there.
    Machine,
}

/// `builder` for a client that trusts the authorities Windows keeps as
/// well as those built in.
pub fn with_windows(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    with(builder, Whose::User)
}

/// `builder` for a client that trusts, beside the authorities built in,
/// those Windows keeps for the PC, and not those it keeps for the user
/// alone. For a run that has administrator rights and decides by what a
/// server says what is put into the launcher's folder: an authority that
/// took those rights to add (a company's proxy, a virus scanner that reads
/// HTTPS) is trusted there as it is everywhere else on the PC, one that
/// any program could add is not.
pub fn with_machine(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    with(builder, Whose::Machine)
}

fn with(mut builder: reqwest::ClientBuilder, whose: Whose) -> reqwest::ClientBuilder {
    for authority in authorities(whose) {
        builder = builder.add_root_certificate(authority.clone());
    }
    builder
}

/// The authorities of a store that vouch for servers, as read the first
/// time one of that store is asked for: a store nobody asks for is not
/// read, and the PC's own is asked for only in a run with administrator
/// rights.
fn authorities(whose: Whose) -> &'static [reqwest::Certificate] {
    static USER: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();
    static MACHINE: OnceLock<Vec<reqwest::Certificate>> = OnceLock::new();
    let (kept, name) = match whose {
        Whose::User => (&USER, "the Windows store"),
        Whose::Machine => (&MACHINE, "the Windows store of this PC alone"),
    };
    kept.get_or_init(|| {
        let found = store(whose);
        let taken: Vec<reqwest::Certificate> = found.iter().filter_map(|der| readable(der)).collect();
        crate::note!(
            "{} certificate authorities of {} are trusted beside those built in ({} could not be read)",
            taken.len(),
            name,
            found.len() - taken.len()
        );
        taken
    })
}

/// The certificate in `der`, if the TLS code can read it as an authority.
/// A client is not built at all with one among its authorities that it
/// cannot (stores hold very old ones, and what programs put there), so
/// each is tried here first, the way the client will.
fn readable(der: &[u8]) -> Option<reqwest::Certificate> {
    rustls::RootCertStore::empty().add(rustls::pki_types::CertificateDer::from(der)).ok()?;
    reqwest::Certificate::from_der(der).ok()
}

/// What a certificate in the store may be used for.
#[derive(Debug, PartialEq)]
enum Uses {
    /// Anything: nothing was set for it.
    All,
    /// These (object identifiers) and nothing else. None at all: the user
    /// has turned the certificate off.
    Only(Vec<String>),
}

/// Whether a certificate with these uses may vouch for a server. One that
/// the user has turned off, or allowed for other things only (signing
/// programs, say), is no authority for HTTPS in a browser either.
fn for_servers(uses: &Uses) -> bool {
    match uses {
        Uses::All => true,
        Uses::Only(these) => these.iter().any(|one| one == FOR_SERVERS),
    }
}

/// The certificates (DER) in the store of trusted root authorities of the
/// user, which holds those of the PC as well, or of the PC alone (`whose`),
/// that are in their time and may vouch for servers.
#[cfg(windows)]
fn store(whose: Whose) -> Vec<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CertCloseStore, CertEnumCertificatesInStore, CertOpenStore, CertVerifyTimeValidity, CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG,
        CERT_SYSTEM_STORE_CURRENT_USER, CERT_SYSTEM_STORE_LOCAL_MACHINE,
    };
    let location = match whose {
        Whose::User => CERT_SYSTEM_STORE_CURRENT_USER,
        Whose::Machine => CERT_SYSTEM_STORE_LOCAL_MACHINE,
    };
    let name: Vec<u16> = "ROOT\0".encode_utf16().collect();
    let mut found = Vec::new();
    // SAFETY: the name is a string with a zero at its end that lives past
    // the call. Each certificate is looked at only until the next is asked
    // for, which is when Windows lets go of it; its bytes are copied.
    unsafe {
        let store = CertOpenStore(CERT_STORE_PROV_SYSTEM_W, 0, 0, location | CERT_STORE_READONLY_FLAG, name.as_ptr().cast());
        if store.is_null() {
            return found;
        }
        let mut next = CertEnumCertificatesInStore(store, std::ptr::null());
        while !next.is_null() {
            let cert = &*next;
            let in_time = CertVerifyTimeValidity(std::ptr::null(), cert.pCertInfo) == 0;
            if in_time && !cert.pbCertEncoded.is_null() && uses(next).is_some_and(|uses| for_servers(&uses)) {
                found.push(std::slice::from_raw_parts(cert.pbCertEncoded, cert.cbCertEncoded as usize).to_vec());
            }
            next = CertEnumCertificatesInStore(store, next);
        }
        CertCloseStore(store, 0);
    }
    found
}

#[cfg(not(windows))]
fn store(_whose: Whose) -> Vec<Vec<u8>> {
    Vec::new()
}

/// What Windows says the certificate `cert` may be used for: what is in
/// the certificate itself, narrowed by what the user has set for it.
/// `None`: Windows cannot say (the certificate says it in a way that
/// cannot be read), and it is left out.
///
/// # Safety
/// `cert` is a certificate Windows handed out and has not let go of.
#[cfg(windows)]
unsafe fn uses(cert: *const windows_sys::Win32::Security::Cryptography::CERT_CONTEXT) -> Option<Uses> {
    use windows_sys::Win32::Foundation::{GetLastError, CRYPT_E_NOT_FOUND};
    use windows_sys::Win32::Security::Cryptography::{CertGetEnhancedKeyUsage, CTL_USAGE};
    let mut bytes = 0u32;
    if CertGetEnhancedKeyUsage(cert, 0, std::ptr::null_mut(), &mut bytes) == 0 {
        return None;
    }
    // The answer is a structure followed by what it points to. Room for it
    // in whole words, so that the structure lies as it must.
    let word = std::mem::size_of::<u64>();
    let mut room = vec![0u64; (bytes as usize).div_ceil(word).max(std::mem::size_of::<CTL_USAGE>().div_ceil(word))];
    let usage = room.as_mut_ptr().cast::<CTL_USAGE>();
    if CertGetEnhancedKeyUsage(cert, 0, usage, &mut bytes) == 0 {
        return None;
    }
    let count = (*usage).cUsageIdentifier as usize;
    if count == 0 {
        // No uses listed says one of two things, told apart by the error
        // left behind: nothing was ever set, or everything was taken away.
        return match GetLastError() {
            e if e == CRYPT_E_NOT_FOUND as u32 => Some(Uses::All),
            0 => Some(Uses::Only(Vec::new())),
            _ => None,
        };
    }
    // As many names as Windows says, which cannot be more than there is
    // room for in what it filled.
    let listed = (*usage).rgpszUsageIdentifier;
    if listed.is_null() || count > bytes as usize / std::mem::size_of::<*mut u8>() {
        return None;
    }
    let mut these = Vec::with_capacity(count);
    for at in 0..count {
        let one = *listed.add(at);
        if one.is_null() {
            return None;
        }
        these.push(std::ffi::CStr::from_ptr(one.cast()).to_string_lossy().into_owned());
    }
    Some(Uses::Only(these))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_authority_for_servers_is_taken_from_the_store() {
        let only = |these: &[&str]| Uses::Only(these.iter().map(|one| one.to_string()).collect());
        assert!(for_servers(&Uses::All));
        assert!(for_servers(&only(&[FOR_SERVERS])));
        assert!(for_servers(&only(&["1.3.6.1.5.5.7.3.2", FOR_SERVERS, "1.3.6.1.5.5.7.3.3"])));
        // For clients and for signing programs only; and one turned off.
        assert!(!for_servers(&only(&["1.3.6.1.5.5.7.3.2", "1.3.6.1.5.5.7.3.3"])));
        assert!(!for_servers(&only(&["1.3.6.1.5.5.7.3.10"])), "no other use that begins the same");
        assert!(!for_servers(&only(&[])));
    }

    #[test]
    fn what_cannot_be_read_as_a_certificate_is_left_out() {
        assert!(readable(b"").is_none());
        assert!(readable(b"not a certificate").is_none());
        // A sequence that ends before what it says it holds.
        assert!(readable(&[0x30, 0x82, 0x03, 0x00, 0x30, 0x82]).is_none());
        // With such a one among them no client would be built at all.
        let with = reqwest::Client::builder().add_root_certificate(reqwest::Certificate::from_der(b"not a certificate").unwrap());
        assert!(with.build().is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_client_is_built_whatever_the_store_of_this_pc_holds() {
        // Every Windows has authorities in its store, Microsoft's own
        // among them.
        let found = store(Whose::User);
        assert!(!found.is_empty());
        let kept = authorities(Whose::User);
        assert!(!kept.is_empty() && kept.len() <= found.len(), "{} of {}", kept.len(), found.len());
        assert!(with_windows(reqwest::Client::builder()).build().is_ok());
        // Read once: the same ones the second time, not the store again.
        assert!(std::ptr::eq(kept, authorities(Whose::User)));
    }

    #[cfg(windows)]
    #[test]
    fn the_store_of_the_pc_alone_is_what_a_run_with_administrator_rights_goes_by() {
        // Microsoft's own are the PC's, whoever is signed in.
        let (machine, user) = (store(Whose::Machine), store(Whose::User));
        assert!(!machine.is_empty());
        // Nothing is the PC's that the user's store, which holds the PC's
        // as well, knows nothing of: but for what the user has turned off
        // for themselves, which is theirs to do.
        let known = machine.iter().filter(|der| user.contains(der)).count();
        assert!(known > 0, "none of the {} authorities of the PC are in the user's store of {}", machine.len(), user.len());
        let kept = authorities(Whose::Machine);
        assert!(!kept.is_empty() && kept.len() <= machine.len(), "{} of {}", kept.len(), machine.len());
        assert!(with_machine(reqwest::Client::builder()).build().is_ok());
        // Each store is read once and kept apart from the other.
        assert!(std::ptr::eq(kept, authorities(Whose::Machine)));
        assert!(!std::ptr::eq(kept, authorities(Whose::User)));
    }
}
