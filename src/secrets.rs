//! Passwords in the OS keyring (Windows Credential Manager, Secret Service on Linux).
//! Service "db-xctr", account = connection name. Calls may block (D-Bus, unlock prompts):
//! run them off the UI thread.

/// The keyring, behind a trait so unit tests never touch the real one.
pub trait Secrets: Send + Sync {
    /// `Ok(None)`: no entry. `Err`: the keyring cannot be used.
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, password: &str) -> Result<(), String>;
    /// A missing entry is not an error.
    fn delete(&self, account: &str) -> Result<(), String>;
}

pub const SERVICE: &str = "db-xctr";

pub struct OsKeyring;

fn entry(account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, account).map_err(|e| match keyring::Entry::store_status() {
        // Say why the store failed (e.g. no D-Bus session), not just that there is none.
        Err(init) => format!("no OS keyring: {init}"),
        Ok(()) => e.to_string(),
    })
}

impl Secrets for OsKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match entry(account)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, account: &str, password: &str) -> Result<(), String> {
        entry(account)?
            .set_password(password)
            .map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        match entry(account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// What saving a connection does to its keyring entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Store this password under the (new) name.
    Set(String),
    /// Keep the stored password; move it if the name changed.
    Keep,
    /// Delete the stored password.
    Remove,
}

/// Applies `change` for a connection named `old` (None: new connection) now named `new`.
pub fn apply(s: &dyn Secrets, old: Option<&str>, new: &str, change: &Change) -> Result<(), String> {
    let renamed = old.filter(|&o| o != new);
    match change {
        Change::Set(p) => s.set(new, p)?,
        Change::Keep => {
            if let Some(o) = renamed
                && let Some(p) = s.get(o)?
            {
                s.set(new, &p)?;
            }
        }
        Change::Remove => {
            if old.is_some() {
                s.delete(new)?;
            }
        }
    }
    if let Some(o) = renamed {
        s.delete(o)?;
    }
    Ok(())
}

/// In-memory keyring for tests; `unavailable` makes every call fail like a headless Linux.
#[derive(Default)]
pub struct FakeKeyring {
    pub entries: std::sync::Mutex<std::collections::BTreeMap<String, String>>,
    pub unavailable: bool,
}

impl FakeKeyring {
    fn check(&self) -> Result<(), String> {
        match self.unavailable {
            true => Err("no secret service".into()),
            false => Ok(()),
        }
    }
}

impl Secrets for FakeKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        self.check()?;
        Ok(self.entries.lock().unwrap().get(account).cloned())
    }
    fn set(&self, account: &str, password: &str) -> Result<(), String> {
        self.check()?;
        self.entries
            .lock()
            .unwrap()
            .insert(account.into(), password.into());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.check()?;
        self.entries.lock().unwrap().remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(k: &FakeKeyring) -> Vec<(String, String)> {
        k.entries.lock().unwrap().clone().into_iter().collect()
    }

    #[test]
    fn apply_set_keep_move_remove() {
        let k = FakeKeyring::default();
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        apply(&k, None, "a", &Change::Set("pw".into())).unwrap();
        assert_eq!(keys(&k), [pair("a", "pw")]);
        // Rename keeps the password under the new name.
        apply(&k, Some("a"), "b", &Change::Keep).unwrap();
        assert_eq!(keys(&k), [pair("b", "pw")]);
        // Rename with a new password.
        apply(&k, Some("b"), "c", &Change::Set("new".into())).unwrap();
        assert_eq!(keys(&k), [pair("c", "new")]);
        // Keep without a rename and without an entry: nothing.
        apply(&k, Some("x"), "x", &Change::Keep).unwrap();
        assert_eq!(keys(&k).len(), 1);
        apply(&k, Some("c"), "c", &Change::Remove).unwrap();
        assert!(keys(&k).is_empty());
        // A new connection without a saved password does not touch the keyring.
        let off = FakeKeyring {
            unavailable: true,
            ..Default::default()
        };
        assert!(apply(&off, None, "n", &Change::Remove).is_ok());
        assert!(apply(&off, None, "n", &Change::Set("p".into())).is_err());
    }

    /// Writes, reads and deletes a real OS keyring entry.
    #[test]
    #[ignore]
    fn real_keyring_round_trip() {
        let account = "db-xctr-test-entry-delete-me";
        let k = OsKeyring;
        k.set(account, "pw-Zx81").unwrap();
        let got = k.get(account);
        k.delete(account).unwrap();
        assert_eq!(got, Ok(Some("pw-Zx81".into())));
        assert_eq!(k.get(account), Ok(None));
        assert!(k.delete(account).is_ok());
    }
}
