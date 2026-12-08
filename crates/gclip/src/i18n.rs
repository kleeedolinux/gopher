//! Tiny string table: English source strings, Portuguese (Brazil) translations.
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
        "Clipboard" => "Área de transferência",
        "Clear all" => "Limpar tudo",
        "Nothing here yet" => "Nada aqui ainda",
        "Copy something and it will show up here." => "Copie algo e ele aparecerá aqui.",
        "Clipboard history is off" => "O histórico está desativado",
        "Nothing you copy is being kept." => "Nada do que você copia está sendo guardado.",
        "Turn on" => "Ativar",
        "Turn on clipboard history" => "Ativar o histórico da área de transferência",
        "Turn off clipboard history" => "Desativar o histórico da área de transferência",
        "Image" => "Imagem",
        _ => s,
    }
}
