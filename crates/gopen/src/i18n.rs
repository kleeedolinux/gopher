//! Tiny string table (same scheme as crates/gfiles/src/i18n.rs): English source strings,
//! Portuguese (Brazil) translations.
use std::sync::atomic::{AtomicBool, Ordering};

use gcore::windows::Win32::Globalization::GetUserDefaultUILanguage;

static PT: AtomicBool = AtomicBool::new(false);

/// Pick the language: `force` ("en" / "pt") wins, else the Windows display language.
pub fn init(force: Option<&str>) {
    let pt = match force {
        Some("pt") => true,
        Some("en") => false,
        // Primary language id 0x16 = Portuguese.
        _ => (unsafe { GetUserDefaultUILanguage() } & 0x3ff) == 0x16,
    };
    PT.store(pt, Ordering::Relaxed);
}

/// Translate a UI string. Unknown strings come back unchanged.
pub fn tr(s: &'static str) -> &'static str {
    if !PT.load(Ordering::Relaxed) {
        return s;
    }
    match s {
        "Open with" => "Abrir com",
        "How do you want to open this file?" => "Como você deseja abrir este arquivo?",
        "Other options" => "Outras opções",
        "More apps" => "Mais aplicativos",
        "Look for another app on this PC" => "Procurar outro aplicativo neste PC",
        "Always use this app to open {} files" => "Sempre usar este aplicativo para abrir arquivos {}",
        "Cancel" => "Cancelar",
        "Can't open this file." => "Não foi possível abrir este arquivo.",
        _ => s,
    }
}
