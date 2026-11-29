//! Clé de chiffrement conservée dans le trousseau macOS (élément « mot de passe
//! d'application » : service `com.amine.copyq-rs`, compte `history-encryption-key`).
//! Elle n'est jamais écrite sur disque par l'app.

use crate::crypto::{self, Cipher, Key};
use std::path::Path;
use std::sync::{Arc, OnceLock};

/// Clé lue une seule fois par lancement : une autorisation du trousseau suffit pour
/// la base (mots de passe) et les fichiers (images).
static KEY: OnceLock<Result<Key, String>> = OnceLock::new();
static CIPHER: OnceLock<Result<Arc<Cipher>, String>> = OnceLock::new();

/// Clé partagée (peut afficher une demande d'autorisation du trousseau : à éviter
/// sur le fil de l'interface).
pub fn shared_key() -> Result<Key, String> {
    KEY.get_or_init(load_or_create_key).clone()
}

/// Chiffreur partagé, construit au premier besoin.
pub fn shared_cipher() -> Result<Arc<Cipher>, String> {
    CIPHER
        .get_or_init(|| shared_key().map(|k| Arc::new(Cipher::new(&k))))
        .clone()
}

/// Chiffreur s'il est déjà prêt, sans jamais solliciter le trousseau (fil de l'interface).
pub fn cipher_if_ready() -> Option<Arc<Cipher>> {
    CIPHER.get().and_then(|r| r.as_ref().ok().cloned())
}

/// Erreur du trousseau, si la clé a été demandée et refusée.
pub fn key_error() -> Option<String> {
    KEY.get().and_then(|r| r.as_ref().err().cloned())
}

// Identifiants historiques : les modifier rendrait la clé existante introuvable.
pub const SERVICE: &str = "com.amine.copyq-rs";
pub const ACCOUNT: &str = "history-encryption-key";

// Une base ou des images existantes ne prouvent pas que l'installation est vierge.
// Refuser aussi les erreurs de lecture et les fichiers auxiliaires SQLite : une clé
// de remplacement rendrait potentiellement les données chiffrées irrécupérables.
fn ensure_virgin(dir: &Path) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("vérification des données impossible : {e}")),
    };
    for entry in entries {
        let entry = entry.map_err(|e| format!("vérification des données impossible : {e}"))?;
        // Ces deux fichiers sont créés juste avant cette vérification par notre instance.
        if entry.file_name() != "instance.lock" && entry.file_name() != "instance.sock" {
            return Err("clé absente et données existantes : création refusée pour protéger l'historique et les images".into());
        }
    }
    Ok(())
}

enum Lookup {
    Found(Vec<u8>),
    Missing,
    Unavailable(String),
}

fn resolve_key(
    lookup: Lookup,
    dir: &Path,
    mut save: impl FnMut(&Key) -> Result<(), String>,
) -> Result<Key, String> {
    match lookup {
        Lookup::Found(bytes) => bytes
            .as_slice()
            .try_into()
            .map_err(|_| format!("clé du trousseau invalide ({} octets)", bytes.len())),
        Lookup::Unavailable(e) => Err(format!("trousseau inaccessible : {e}")),
        Lookup::Missing => {
            ensure_virgin(dir)?;
            let key = crypto::generate_key();
            save(&key)?;
            log::info!("nouvelle clé de chiffrement créée dans le trousseau");
            Ok(key)
        }
    }
}

/// Lit la clé ; la crée (et l'enregistre dans le trousseau) si elle n'existe pas.
#[cfg(target_os = "macos")]
pub fn load_or_create_key() -> Result<Key, String> {
    use security_framework::passwords::{get_generic_password, set_generic_password};
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    let lookup = match get_generic_password(SERVICE, ACCOUNT) {
        Ok(bytes) => Lookup::Found(bytes),
        Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Lookup::Missing,
        Err(e) => Lookup::Unavailable(e.to_string()),
    };
    resolve_key(lookup, &crate::history::data_dir(), |key| {
        set_generic_password(SERVICE, ACCOUNT, key)
            .map_err(|e| format!("enregistrement de la clé dans le trousseau : {e}"))
    })
}

#[cfg(not(target_os = "macos"))]
pub fn load_or_create_key() -> Result<Key, String> {
    let _ = crypto::generate_key;
    Err("trousseau disponible uniquement sur macOS".into())
}

/// Auto-test lancé par la CI : `veltipa --keychain-selftest`.
pub fn selftest() -> i32 {
    let first = load_or_create_key();
    let second = load_or_create_key();
    match (&first, &second) {
        (Ok(a), Ok(b)) if a == b => {
            let c = crypto::Cipher::new(a);
            let enc = c.encrypt("test").unwrap_or_default();
            let ok = c.decrypt(&enc).as_deref() == Ok("test");
            println!(
                "clé lue deux fois à l'identique ; chiffrement : {}",
                if ok { "OK" } else { "ÉCHEC" }
            );
            println!("{}", if ok { "SUCCÈS" } else { "ÉCHEC" });
            i32::from(!ok)
        }
        _ => {
            println!(
                "ÉCHEC : {first:?} / {second:?}",
                first = first.as_ref().map(|_| "clé"),
                second = second.as_ref().map(|_| "clé")
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "veltipa-key-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn missing_key_is_created_only_for_a_virgin_install() {
        let dir = temp_dir();
        let saved = Cell::new(false);
        let key = resolve_key(Lookup::Missing, &dir, |key| {
            saved.set(true);
            assert_eq!(key.len(), 32);
            Ok(())
        });
        assert!(key.is_ok());
        assert!(saved.get());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn existing_data_prevents_replacement_of_missing_key() {
        for name in [
            "history.db",
            "history.db-wal",
            "history.json",
            "images",
            "settings.json",
        ] {
            let dir = temp_dir();
            if name == "images" {
                std::fs::create_dir(dir.join(name)).unwrap();
                std::fs::write(dir.join(name).join("image.png.enc"), b"encrypted").unwrap();
            } else {
                std::fs::write(dir.join(name), b"enc:v1:existing").unwrap();
            }
            let saved = Cell::new(false);
            assert!(resolve_key(Lookup::Missing, &dir, |_| {
                saved.set(true);
                Ok(())
            })
            .is_err());
            assert!(!saved.get());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn denied_locked_or_invalid_key_never_triggers_creation() {
        let dir = temp_dir();
        for lookup in [
            Lookup::Unavailable("accès refusé".into()),
            Lookup::Unavailable("trousseau verrouillé".into()),
            Lookup::Found(vec![1, 2]),
        ] {
            let saved = Cell::new(false);
            assert!(resolve_key(lookup, &dir, |_| {
                saved.set(true);
                Ok(())
            })
            .is_err());
            assert!(!saved.get());
        }
        let expected = [42; 32];
        assert_eq!(
            resolve_key(Lookup::Found(expected.to_vec()), &dir, |_| panic!(
                "must not save"
            ))
            .unwrap(),
            expected
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
