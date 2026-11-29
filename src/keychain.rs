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

// Seules des données réellement chiffrées (lignes « enc:v1: » de la base, fichiers
// `.enc` des images) prouvent qu'une clé a existé : en créer une nouvelle les rendrait
// irrécupérables. Une base existante non encore lue, ou illisible, est traitée comme telle.
fn ensure_no_encrypted_data(dir: &Path, encrypted_rows: Option<bool>) -> Result<(), String> {
    let refused = "clé absente et données chiffrées existantes : création refusée pour protéger les secrets et les images";
    let unreadable = |e: std::io::Error| format!("vérification des données impossible : {e}");
    let has_rows = match encrypted_rows {
        Some(found) => found,
        None => dir.join("history.db").try_exists().map_err(unreadable)?,
    };
    if has_rows {
        return Err(refused.into());
    }
    let images = match std::fs::read_dir(dir.join("images")) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(unreadable(e)),
    };
    for entry in images {
        if entry
            .map_err(unreadable)?
            .path()
            .extension()
            .is_some_and(|ext| ext == "enc")
        {
            return Err(refused.into());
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
    encrypted_rows: Option<bool>,
    mut save: impl FnMut(&Key) -> Result<(), String>,
) -> Result<Key, String> {
    match lookup {
        Lookup::Found(bytes) => bytes
            .as_slice()
            .try_into()
            .map_err(|_| format!("clé du trousseau invalide ({} octets)", bytes.len())),
        Lookup::Unavailable(e) => Err(format!("trousseau inaccessible : {e}")),
        Lookup::Missing => {
            ensure_no_encrypted_data(dir, encrypted_rows)?;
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
    resolve_key(
        lookup,
        &crate::history::data_dir(),
        crate::storage::encrypted_rows(),
        |key| {
            set_generic_password(SERVICE, ACCOUNT, key)
                .map_err(|e| format!("enregistrement de la clé dans le trousseau : {e}"))
        },
    )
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

    fn creates_key(dir: &Path, encrypted_rows: Option<bool>) -> bool {
        let saved = Cell::new(false);
        let created = resolve_key(Lookup::Missing, dir, encrypted_rows, |key| {
            assert_eq!(key.len(), 32);
            saved.set(true);
            Ok(())
        })
        .is_ok();
        assert_eq!(created, saved.get());
        created
    }

    #[test]
    fn missing_key_is_created_for_a_virgin_install() {
        let dir = temp_dir();
        assert!(creates_key(&dir, None));
        assert!(creates_key(&dir.join("absent"), None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plaintext_history_and_settings_allow_creation_of_missing_key() {
        let dir = temp_dir();
        std::fs::write(dir.join("history.db"), b"enc:v1: texte ordinaire").unwrap();
        std::fs::write(dir.join("settings.json"), b"{}").unwrap();
        std::fs::write(dir.join("history.json"), b"[]").unwrap();
        std::fs::create_dir(dir.join("images")).unwrap();
        assert!(creates_key(&dir, Some(false)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn encrypted_rows_prevent_replacement_of_missing_key() {
        let dir = temp_dir();
        assert!(!creates_key(&dir, Some(true)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unread_existing_database_prevents_replacement_of_missing_key() {
        let dir = temp_dir();
        std::fs::write(dir.join("history.db"), b"").unwrap();
        assert!(!creates_key(&dir, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn encrypted_images_prevent_replacement_of_missing_key() {
        let dir = temp_dir();
        std::fs::create_dir(dir.join("images")).unwrap();
        std::fs::write(dir.join("images").join("abc.png.enc"), b"chiffre").unwrap();
        assert!(!creates_key(&dir, Some(false)));
        std::fs::remove_dir_all(dir).unwrap();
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
            assert!(resolve_key(lookup, &dir, Some(false), |_| {
                saved.set(true);
                Ok(())
            })
            .is_err());
            assert!(!saved.get());
        }
        let expected = [42; 32];
        assert_eq!(
            resolve_key(Lookup::Found(expected.to_vec()), &dir, Some(true), |_| {
                panic!("must not save")
            })
            .unwrap(),
            expected
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
