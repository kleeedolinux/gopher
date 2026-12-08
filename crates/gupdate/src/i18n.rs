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
        "Gopher Update" => "Atualização do Gopher",
        "Installed version" => "Versão instalada",
        "Latest version" => "Versão mais recente",
        "Checking for updates..." => "Verificando atualizações...",
        "Gopher is up to date." => "O Gopher está atualizado.",
        "An update is available." => "Há uma atualização disponível.",
        "Downloading..." => "Baixando...",
        "Installing..." => "Instalando...",
        "Update installed." => "Atualização instalada.",
        "Update now" => "Atualizar agora",
        "Close" => "Fechar",
        "Update automatically" => "Atualizar automaticamente",
        "Release notes" => "Notas da versão",
        "Gopher updated" => "Gopher atualizado",
        "Version {} was installed." => "A versão {} foi instalada.",
        "Gopher update available" => "Atualização do Gopher disponível",
        "Version {} is available. Open Gopher Update to install it." => "A versão {} está disponível. Abra a Atualização do Gopher para instalar.",
        "Could not reach the update server. Check your connection." => "Não foi possível acessar o servidor de atualização. Verifique sua conexão.",
        "The update server is busy. Try again later." => "O servidor de atualização está ocupado. Tente novamente mais tarde.",
        "No release was found." => "Nenhuma versão foi encontrada.",
        "The update server sent an unexpected answer." => "O servidor de atualização enviou uma resposta inesperada.",
        "The download is damaged (checksum mismatch). Nothing was changed." => "O download está corrompido (soma de verificação incorreta). Nada foi alterado.",
        "The update package is not valid. Nothing was changed." => "O pacote de atualização não é válido. Nada foi alterado.",
        "The update could not be installed. Nothing was changed." => "Não foi possível instalar a atualização. Nada foi alterado.",
        "Another update is already running." => "Outra atualização já está em andamento.",
        "A fullscreen app is in use. Try again later." => "Um aplicativo em tela cheia está em uso. Tente novamente mais tarde.",
        "This copy was not installed by the installer; automatic updates are off" => "Cópia não instalada pelo instalador; atualizações automáticas desativadas",
        _ => s,
    }
}

/// `tr` for a string with one "{}" placeholder.
pub fn tr1(s: &'static str, arg: &str) -> String {
    tr(s).replacen("{}", arg, 1)
}
