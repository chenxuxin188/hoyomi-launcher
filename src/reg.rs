//! Minimal access to values under `HKEY_CURRENT_USER`, where the games keep
//! their settings (Unity PlayerPrefs) and where the launcher has its entry in
//! Windows' list of installed apps.

use std::io;

pub const REG_SZ: u32 = 1;
pub const REG_BINARY: u32 = 3;
pub const REG_DWORD: u32 = 4;

#[cfg(windows)]
mod imp {
    use super::*;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    pub struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            unsafe { RegCloseKey(self.0) };
        }
    }

    impl Key {
        /// Open an existing key below HKCU. Keys are never created: a game that
        /// has not been run yet simply has no settings to edit.
        pub fn open(subkey: &str, write: bool) -> Option<Key> {
            let mut h: HKEY = std::ptr::null_mut();
            let access = if write { KEY_QUERY_VALUE | KEY_SET_VALUE } else { KEY_QUERY_VALUE };
            let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wide(subkey).as_ptr(), 0, access, &mut h) };
            (rc == ERROR_SUCCESS).then_some(Key(h))
        }

        /// Open a key below HKCU for writing, making it if it is not there:
        /// for what is the launcher's own, never for a game's settings.
        pub fn create(subkey: &str) -> io::Result<Key> {
            let mut h: HKEY = std::ptr::null_mut();
            let rc = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    wide(subkey).as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_QUERY_VALUE | KEY_SET_VALUE,
                    std::ptr::null(),
                    &mut h,
                    std::ptr::null_mut(),
                )
            };
            if rc == ERROR_SUCCESS {
                Ok(Key(h))
            } else {
                Err(io::Error::from_raw_os_error(rc as i32))
            }
        }

        /// Open a key below HKEY_LOCAL_MACHINE, to read what Windows keeps there.
        pub fn open_machine(subkey: &str) -> Option<Key> {
            let mut h: HKEY = std::ptr::null_mut();
            let rc = unsafe {
                RegOpenKeyExW(HKEY_LOCAL_MACHINE, wide(subkey).as_ptr(), 0, KEY_QUERY_VALUE, &mut h)
            };
            (rc == ERROR_SUCCESS).then_some(Key(h))
        }

        /// The value's registry type and raw bytes.
        pub fn get(&self, name: &str) -> Option<(u32, Vec<u8>)> {
            let name = wide(name);
            let mut kind = 0u32;
            let mut len = 0u32;
            let rc = unsafe {
                RegQueryValueExW(self.0, name.as_ptr(), std::ptr::null(), &mut kind, std::ptr::null_mut(), &mut len)
            };
            if rc != ERROR_SUCCESS {
                return None;
            }
            loop {
                let mut buf = vec![0u8; len as usize];
                let mut got = len;
                let rc = unsafe {
                    RegQueryValueExW(self.0, name.as_ptr(), std::ptr::null(), &mut kind, buf.as_mut_ptr(), &mut got)
                };
                match rc {
                    ERROR_SUCCESS => {
                        buf.truncate(got as usize);
                        return Some((kind, buf));
                    }
                    // The value grew between the two calls.
                    ERROR_MORE_DATA => len = got.max(len * 2),
                    _ => return None,
                }
            }
        }

        pub fn get_dword(&self, name: &str) -> Option<u32> {
            match self.get(name)? {
                (REG_DWORD, b) if b.len() == 4 => Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                _ => None,
            }
        }

        pub fn get_binary(&self, name: &str) -> Option<Vec<u8>> {
            match self.get(name)? {
                (REG_BINARY, b) => Some(b),
                _ => None,
            }
        }

        pub fn set(&self, name: &str, kind: u32, data: &[u8]) -> io::Result<()> {
            let rc = unsafe {
                RegSetValueExW(self.0, wide(name).as_ptr(), 0, kind, data.as_ptr(), data.len() as u32)
            };
            if rc == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(rc as i32))
            }
        }

        /// Remove the value `name`. Nothing to do, and no error, where
        /// there is none.
        pub fn delete_value(&self, name: &str) -> io::Result<()> {
            match unsafe { RegDeleteValueW(self.0, wide(name).as_ptr()) } {
                ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
                rc => Err(io::Error::from_raw_os_error(rc as i32)),
            }
        }
    }

    /// Remove a key below HKCU with its values (it must hold no keys of its
    /// own). Nothing to do, and no error, where there is none.
    pub fn delete(subkey: &str) -> io::Result<()> {
        match unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide(subkey).as_ptr()) } {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            rc => Err(io::Error::from_raw_os_error(rc as i32)),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct Key;

    impl Key {
        pub fn open(_subkey: &str, _write: bool) -> Option<Key> {
            None
        }
        pub fn create(_subkey: &str) -> io::Result<Key> {
            Err(io::ErrorKind::Unsupported.into())
        }
        pub fn open_machine(_subkey: &str) -> Option<Key> {
            None
        }
        pub fn get(&self, _name: &str) -> Option<(u32, Vec<u8>)> {
            None
        }
        pub fn get_dword(&self, _name: &str) -> Option<u32> {
            None
        }
        pub fn get_binary(&self, _name: &str) -> Option<Vec<u8>> {
            None
        }
        pub fn set(&self, _name: &str, _kind: u32, _data: &[u8]) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        pub fn delete_value(&self, _name: &str) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    pub fn delete(_subkey: &str) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

pub use imp::{delete, Key};

impl Key {
    /// A text value, without the zero that ends it in the registry.
    pub fn get_string(&self, name: &str) -> Option<String> {
        match self.get(name)? {
            (REG_SZ, b) => {
                let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
                Some(String::from_utf16_lossy(&units).trim_end_matches('\0').to_string())
            }
            _ => None,
        }
    }

    pub fn set_string(&self, name: &str, value: &str) -> io::Result<()> {
        let bytes: Vec<u8> = value.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
        self.set(name, REG_SZ, &bytes)
    }

    pub fn set_dword(&self, name: &str, value: u32) -> io::Result<()> {
        self.set(name, REG_DWORD, &value.to_le_bytes())
    }
}
