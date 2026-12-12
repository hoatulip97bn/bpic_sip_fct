//! Station user accounts for the console's engineer gate.
//!
//! CYG's TM gates its UI behind `Login_UserName` / `Login_Password` /
//! `Login_Authority` (decompiled `DetailViewController UpdateStatus:`:
//! authority 0 enables a control, anything else hides it; no user renders
//! "None"). BPIC keeps that shape with two roles instead of an int ladder:
//! Operator and Engineer. Credentials live in `<data-dir>/users.toml` —
//! never in the binary, never in a journal.
//!
//! A password is stored as `sha256(salt || ":" || password)` with a random
//! per-user salt (both hex). That is station-console grade: no plaintext on
//! disk, and identical passwords hash differently per user. It is not a
//! substitute for OS-level authentication — which is why the file is chmod
//! 600 on unix and the store is created only by an explicit `bpic users add`.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a signed-in user is allowed to open.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Operator,
    Engineer,
}

impl Role {
    /// The header/display tag — text, never colour alone.
    pub fn tag(&self) -> &'static str {
        match self {
            Role::Operator => "OPR",
            Role::Engineer => "ENG",
        }
    }

    /// Parse CLI input leniently (case-insensitive, short forms).
    pub fn from_name(s: &str) -> Option<Role> {
        match s.to_ascii_lowercase().as_str() {
            "operator" | "opr" => Some(Role::Operator),
            "engineer" | "eng" => Some(Role::Engineer),
            _ => None,
        }
    }
}

/// One account. `salt`/`hash` are hex; the password itself is never stored.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    pub role: Role,
    pub salt: String,
    pub hash: String,
}

#[derive(Default, Serialize, Deserialize)]
pub struct UserStore {
    #[serde(default)]
    pub users: Vec<User>,
}

/// `sha256(salt_bytes || b":" || password)`, hex.
pub fn hash_password(salt_hex: &str, password: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let salt = hex::decode(salt_hex).ok()?;
    let mut h = Sha256::new();
    h.update(&salt);
    h.update(b":");
    h.update(password.as_bytes());
    Some(hex::encode(h.finalize()))
}

fn random_salt() -> Option<String> {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.try_fill_bytes(&mut bytes).ok()?;
    Some(hex::encode(bytes))
}

impl UserStore {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("users.toml")
    }

    /// Load the store. A missing file is an empty store (first run — the
    /// console then says how to create accounts); a *broken* file is an
    /// error, never a silently empty one: configured accounts must not
    /// vanish because of a typo.
    pub fn load(data_dir: &Path) -> Result<UserStore, String> {
        let p = Self::path(data_dir);
        if !p.exists() {
            return Ok(UserStore::default());
        }
        let text = std::fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))?;
        toml::from_str(&text).map_err(|e| format!("parse {}: {e}", p.display()))
    }

    /// Save atomically (tmp + rename, so a crash mid-write cannot truncate
    /// the account list) and restrict permissions on unix.
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let p = Self::path(data_dir);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = p.with_extension("toml.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
        restrict(&tmp);
        std::fs::rename(&tmp, &p).map_err(|e| format!("rename to {}: {e}", p.display()))?;
        Ok(())
    }

    pub fn find(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|u| u.name == name)
    }

    /// Add an account. A duplicate name is refused, never silently replaced:
    /// replacing credentials is a deliberate act (`users rm` first).
    pub fn add(&mut self, name: &str, role: Role, password: &str) -> Result<(), String> {
        validate_name(name)?;
        if password.is_empty() {
            return Err(String::from("empty password refused"));
        }
        if self.find(name).is_some() {
            return Err(format!(
                "user '{name}' already exists — remove it first (bpic users rm --name {name})"
            ));
        }
        let salt = random_salt().ok_or(String::from("cannot generate a salt (OsRng unavailable)"))?;
        let hash = hash_password(&salt, password).ok_or(String::from("hashing failed"))?;
        self.users.push(User {
            name: name.to_string(),
            role,
            salt,
            hash,
        });
        Ok(())
    }

    /// Remove an account; true when something was removed.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.users.len();
        self.users.retain(|u| u.name != name);
        self.users.len() < before
    }

    /// Verify credentials; `Some(role)` on success. The comparison is
    /// constant-time so a wrong password cannot leak how much of the stored
    /// hash was right by timing.
    pub fn verify(&self, name: &str, password: &str) -> Option<Role> {
        let u = self.find(name)?;
        let h = hash_password(&u.salt, password)?;
        if h.len() != u.hash.len() {
            return None;
        }
        let mut diff = 0u8;
        for (a, b) in h.bytes().zip(u.hash.bytes()) {
            diff |= a ^ b;
        }
        (diff == 0).then_some(u.role)
    }
}

fn validate_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid user name '{name}' — 1..=64 of letters, digits, _ - ."
        ))
    }
}

#[cfg(unix)]
fn restrict(p: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_p: &Path) {}

/// Read a password from the tty without echoing it (raw mode, one `*` per
/// character). When stdin is not a terminal this *fails* with guidance
/// instead of silently reading a pipe: a password typed into a script's
/// stdin is a different threat model, and `--password-stdin` says so.
pub fn prompt_password(prompt: &str) -> Result<String, String> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind};
    use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    use std::io::Write;

    if !std::io::stdin().is_terminal() {
        return Err(format!(
            "{prompt}needs a terminal — re-run with --password-stdin"
        ));
    }
    print!("{prompt}");
    std::io::stdout().flush().ok();
    enable_raw_mode().map_err(|e| e.to_string())?;
    let mut out = String::new();
    let result = (|| -> Result<(), String> {
        loop {
            match event::read().map_err(|e| e.to_string())? {
                Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                    KeyCode::Enter => break,
                    KeyCode::Esc => return Err(String::from("cancelled")),
                    KeyCode::Backspace => {
                        if out.pop().is_some() {
                            print!("\u{8} \u{8}");
                            std::io::stdout().flush().ok();
                        }
                    }
                    KeyCode::Char(c) => {
                        out.push(c);
                        print!("*");
                        std::io::stdout().flush().ok();
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        Ok(())
    })();
    let _ = disable_raw_mode();
    println!();
    result?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_accepts_the_right_password_and_rejects_everything_else() {
        let mut s = UserStore::default();
        s.add("eng1", Role::Engineer, "hunter2").unwrap();
        assert_eq!(s.verify("eng1", "hunter2"), Some(Role::Engineer));
        assert_eq!(s.verify("eng1", "hunter3"), None);
        assert_eq!(s.verify("eng2", "hunter2"), None);
        assert_eq!(s.verify("ENG1", "hunter2"), None, "names are exact");
        assert_eq!(s.verify("", "hunter2"), None);
    }

    #[test]
    fn the_same_password_hashes_differently_per_user() {
        let mut s = UserStore::default();
        s.add("a1", Role::Operator, "same-pass").unwrap();
        s.add("a2", Role::Operator, "same-pass").unwrap();
        let u1 = s.find("a1").unwrap();
        let u2 = s.find("a2").unwrap();
        assert_ne!(u1.salt, u2.salt);
        assert_ne!(u1.hash, u2.hash);
        // and both still verify
        assert!(s.verify("a1", "same-pass").is_some());
        assert!(s.verify("a2", "same-pass").is_some());
    }

    #[test]
    fn a_duplicate_name_is_refused_not_replaced() {
        let mut s = UserStore::default();
        s.add("eng1", Role::Engineer, "pw1").unwrap();
        let err = s.add("eng1", Role::Operator, "pw2").unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(s.verify("eng1", "pw1"), Some(Role::Engineer));
        assert_eq!(s.verify("eng1", "pw2"), None);
        assert_eq!(s.users.len(), 1);
    }

    #[test]
    fn invalid_names_and_empty_passwords_are_refused() {
        let mut s = UserStore::default();
        assert!(s.add("", Role::Operator, "pw").is_err());
        assert!(s.add("bad name", Role::Operator, "pw").is_err());
        assert!(s.add("ok_name-1.x", Role::Operator, "pw").is_ok());
        assert!(s.add("other", Role::Operator, "").is_err());
    }

    #[test]
    fn store_round_trips_through_toml() {
        let dir = std::env::temp_dir().join(format!(
            "bpic-users-roundtrip-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = UserStore::default();
        s.add("eng1", Role::Engineer, "pw").unwrap();
        s.add("op1", Role::Operator, "pw2").unwrap();
        s.save(&dir).unwrap();
        let loaded = UserStore::load(&dir).unwrap();
        assert_eq!(loaded.users.len(), 2);
        assert_eq!(loaded.verify("eng1", "pw"), Some(Role::Engineer));
        assert_eq!(loaded.verify("op1", "pw2"), Some(Role::Operator));
        // the plaintext password is nowhere in the file
        let text = std::fs::read_to_string(dir.join("users.toml")).unwrap();
        assert!(!text.contains("pw"));
        // a missing file is an empty store, not an error
        let empty = UserStore::load(&dir.join("nope")).unwrap();
        assert!(empty.users.is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_broken_store_is_an_error_not_an_empty_store() {
        let dir = std::env::temp_dir().join(format!("bpic-users-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("users.toml"), "this is not toml [[").unwrap();
        assert!(UserStore::load(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn role_parsing_is_lenient_on_input_and_exact_on_disk() {
        assert_eq!(Role::from_name("ENG"), Some(Role::Engineer));
        assert_eq!(Role::from_name("operator"), Some(Role::Operator));
        assert_eq!(Role::from_name("opr"), Some(Role::Operator));
        assert_eq!(Role::from_name("admin"), None);
        let text = r#"[[users]]
name = "x"
role = "engineer"
salt = "00"
hash = "00"
"#;
        let s: UserStore = toml::from_str(text).unwrap();
        assert_eq!(s.users[0].role, Role::Engineer);
    }
}
