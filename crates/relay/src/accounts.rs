//! The relay's list of supporter accounts, kept in a JSON file. Only a
//! SHA-256 hash of each token is stored, never the token itself.

use crate::file;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use nh_core::gojson;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
use subtle::ConstantTimeEq;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Account {
    #[serde(default)]
    name: String,
    #[serde(rename = "token_sha256", default)]
    token_hash: String, // hex
}

#[derive(Default, Serialize, Deserialize)]
struct AccountsFile {
    #[serde(default, deserialize_with = "gojson::null_default")]
    accounts: Vec<Account>,
}

pub struct Accounts {
    path: Option<PathBuf>,
    list: Mutex<Vec<Account>>,
}

impl Accounts {
    /// Reads the list from `path`. A missing file is an empty list, which
    /// [`Accounts::add`] will create.
    pub fn load(path: &Path) -> anyhow::Result<Accounts> {
        let f: AccountsFile = file::load(path)?;
        Ok(Accounts { path: Some(path.into()), list: Mutex::new(f.accounts) })
    }

    /// An empty list that is not kept in a file.
    pub fn in_memory() -> Accounts {
        Accounts { path: None, list: Mutex::default() }
    }

    /// Creates an account called `name` and saves the file. Returns the new
    /// token, which is shown once and cannot be recovered later.
    pub fn add(&self, name: &str) -> anyhow::Result<String> {
        let name = name.trim();
        anyhow::ensure!(!name.is_empty(), "account name is empty");
        let mut list = self.list.lock().unwrap_or_else(|e| e.into_inner());
        anyhow::ensure!(!list.iter().any(|a| a.name == name), "account {name:?} already exists");
        let mut b = [0; 32];
        rand::rng().fill_bytes(&mut b);
        let token = URL_SAFE_NO_PAD.encode(b);
        let mut next = AccountsFile { accounts: list.clone() };
        next.accounts.push(Account { name: name.into(), token_hash: hash_token(&token) });
        if let Some(p) = &self.path {
            file::save(p, &next)?;
        }
        *list = next.accounts;
        Ok(token)
    }

    /// The name of the account the token belongs to.
    pub fn verify(&self, token: &str) -> Option<String> {
        if token.is_empty() {
            return None;
        }
        let h = hash_token(token);
        let mut found = None;
        // No early exit: the time does not depend on the match position.
        for a in self.list.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if bool::from(h.as_bytes().ct_eq(a.token_hash.as_bytes())) {
                found = Some(a.name.clone());
            }
        }
        found
    }
}

fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_verify() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("accounts.json");
        let acc = Accounts::load(&path).unwrap(); // a missing file is empty
        assert!(acc.verify("anything").is_none());
        let token = acc.add(" Tom ").unwrap();
        assert_eq!(acc.verify(&token).as_deref(), Some("Tom"));
        assert!(acc.verify(&format!("{token}x")).is_none());
        assert!(acc.verify("").is_none());
        assert!(acc.add("Tom").is_err() && acc.add("  ").is_err());
        assert!(!std::fs::read_to_string(&path).unwrap().contains(&token), "the file has the token itself");
        assert!(!dir.path().join("accounts.json.tmp").exists());

        let again = Accounts::load(&path).unwrap();
        assert_eq!(again.verify(&token).as_deref(), Some("Tom"));
        std::fs::write(&path, r#"{"accounts":null}"#).unwrap();
        assert!(Accounts::load(&path).unwrap().verify(&token).is_none());
        std::fs::write(&path, "nonsense").unwrap();
        assert!(Accounts::load(&path).is_err());
    }
}
