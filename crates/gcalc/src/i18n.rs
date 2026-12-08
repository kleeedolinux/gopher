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
        "Calculator" => "Calculadora",
        "Standard" => "Padrão",
        "Scientific" => "Científica",
        "Programmer" => "Programador",
        "History" => "Histórico",
        "There's no history yet" => "Ainda não há histórico",
        "Cannot divide by zero" => "Não é possível dividir por zero",
        "Result is undefined" => "Resultado indefinido",
        "Overflow" => "Estouro",
        "Invalid input" => "Entrada inválida",
        _ => s,
    }
}
