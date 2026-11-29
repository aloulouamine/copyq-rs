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

// Seules des données réellement chiffrées (lignes « enc:v1: » de la base ou de son
// journal, fichiers `.enc` des images) prouvent qu'une clé a existé : en créer une
// nouvelle les rendrait irrécupérables. Une erreur de lecture est traitée comme telle.
fn ensure_no_encrypted_data(dir: &Path) -> Result<(), String> {
    let refused = "clé absente et données chiffrées existantes : création refusée pour protéger les secrets et les images";
    let unreadable = |e: std::io::Error| format!("vérification des données impossible : {e}");
    let entries = |dir: &Path| match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|e| e.map(|e| e.path()).map_err(unreadable))
            .collect::<Result<Vec<_>, _>>(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(unreadable(e)),
    };
    for path in entries(dir)? {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("history.db") {
            let bytes = std::fs::read(&path).map_err(unreadable)?;
            if bytes
                .windows(crypto::PREFIX.len())
                .any(|w| w == crypto::PREFIX.as_bytes())
            {
                return Err(refused.into());
            }
        }
    }
    for path in entries(&dir.join("images"))? {
        if path.extension().is_some_and(|ext| ext == "enc") {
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
    mut save: impl FnMut(&Key) -> Result<(), String>,
) -> Result<Key, String> {
    match lookup {
        Lookup::Found(bytes) => bytes
            .as_slice()
            .try_into()
            .map_err(|_| format!("clé du trousseau invalide ({} octets)", bytes.len())),
        Lookup::Unavailable(e) => Err(format!("trousseau inaccessible : {e}")),
        Lookup::Missing => {
            ensure_no_encrypted_data(dir)?;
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

    fn store_history(dir: &Path, items: &[crate::history::Item]) {
        let key = crypto::generate_key();
        let (store, _) = crate::storage::Store::open(
            dir.join("history.db"),
            None,
            None,
            Box::new(move || Ok(key)),
        )
        .unwrap();
        for item in items {
            store.upsert(item);
        }
        assert!(store.close(std::time::Duration::from_secs(5)));
    }

    fn creates_key(dir: &Path) -> bool {
        let saved = Cell::new(false);
        let created = resolve_key(Lookup::Missing, dir, |_| {
            saved.set(true);
            Ok(())
        })
        .is_ok();
        assert_eq!(created, saved.get());
        created
    }

    #[test]
    fn plaintext_history_and_settings_allow_creation_of_missing_key() {
        let dir = temp_dir();
        store_history(
            &dir,
            &[
                crate::history::Item::text("texte ordinaire", 1, false),
                crate::history::Item::text("autre texte", 2, false),
            ],
        );
        std::fs::write(dir.join("settings.json"), b"{}").unwrap();
        std::fs::write(dir.join("history.json"), b"[]").unwrap();
        std::fs::create_dir(dir.join("images")).unwrap();
        assert!(creates_key(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn encrypted_secrets_prevent_replacement_of_missing_key() {
        let dir = temp_dir();
        store_history(
            &dir,
            &[
                crate::history::Item::text("texte ordinaire", 1, false),
                crate::history::Item::text("mot-de-passe", 2, true),
            ],
        );
        assert!(!creates_key(&dir));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn encrypted_images_prevent_replacement_of_missing_key() {
        let dir = temp_dir();
        std::fs::create_dir(dir.join("images")).unwrap();
        std::fs::write(dir.join("images").join("abc.png.enc"), b"chiffre").unwrap();
        assert!(!creates_key(&dir));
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
