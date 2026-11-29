//! Veltipa : gestionnaire d'historique du presse-papiers inspiré de CopyQ.

#[macro_use]
mod i18n;

mod app;
mod clipboard;
mod crypto;
mod history;
mod hotkey;
mod icons;
mod keyboard;
mod keychain;
mod logging;
mod login_item;
mod media;
mod paste;
mod pasteboard;
mod platform;
mod settings;
mod single_instance;
mod storage;
mod theme;
mod tray;

use eframe::egui;
use std::sync::{Arc, Mutex};

fn main() -> eframe::Result<()> {
    if std::env::args().any(|a| a == "--login-item-selftest") {
        std::process::exit(login_item::selftest());
    }
    if std::env::args().any(|a| a == "--keychain-selftest") {
        std::process::exit(keychain::selftest());
    }
    if let Some(pos) = std::env::args().position(|a| a == "--paste-selftest") {
        let text = std::env::args()
            .nth(pos + 1)
            .unwrap_or_else(|| "veltipa".into());
        std::process::exit(paste::selftest(&text));
    }
    if std::env::args().any(|a| a == "--media-selftest") {
        std::process::exit(clipboard::media_selftest());
    }
    logging::init();
    log::info!("lancement au démarrage : {:?}", login_item::status());

    let instance = match single_instance::acquire(&history::data_dir()) {
        single_instance::Instance::Primary(p) => p,
        // Une autre instance tourne : elle vient d'afficher sa fenêtre.
        single_instance::Instance::Secondary => return Ok(()),
    };
    // Avant toute création ou modification de la base, établir si une nouvelle
    // clé peut être créée sans mettre en danger des données existantes.
    #[cfg(target_os = "macos")]
    let key_ready = keychain::shared_key().map(|_| ());
    #[cfg(not(target_os = "macos"))]
    let key_ready: Result<(), String> = Ok(());
    let history = match key_ready.and_then(|()| {
        storage::Store::open(
            storage::default_db_path(),
            Some(history::legacy_json_path()),
            Some(media::images_dir()),
            // La clé est partagée entre la base et les images.
            Box::new(keychain::shared_key),
        )
    }) {
        Ok((store, items)) => history::History::with_store(store, items),
        Err(e) => {
            // L'app reste utilisable (historique en mémoire seulement) plutôt que de planter.
            log::error!("base indisponible, historique non sauvegardé : {e}");
            history::History::default()
        }
    };
    let history = Arc::new(Mutex::new(history));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Veltipa")
            .with_inner_size([540.0, 640.0])
            .with_min_inner_size([380.0, 360.0])
            // Barre de titre transparente : le contenu va jusqu'en haut,
            // seuls les trois boutons de fenêtre macOS restent visibles.
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false),
        ..Default::default()
    };

    eframe::run_native(
        "Veltipa",
        options,
        Box::new(move |cc| {
            instance.serve(cc.egui_ctx.clone());
            Ok(Box::new(app::CopyApp::new(cc, history)))
        }),
    )
}
