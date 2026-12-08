//! Tiny string table: English source strings, Portuguese (Brazil) translations
//! (same pattern as crates/gfiles/src/i18n.rs). Wording follows Windows 10 pt-BR.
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

/// `tr` with each "{}" replaced by the next argument.
pub fn trf(s: &'static str, args: &[&str]) -> String {
    let mut out = String::new();
    let mut parts = tr(s).split("{}");
    if let Some(first) = parts.next() {
        out.push_str(first);
    }
    for (i, p) in parts.enumerate() {
        out.push_str(args.get(i).copied().unwrap_or(""));
        out.push_str(p);
    }
    out
}

/// Translate a UI string. Unknown strings come back unchanged.
pub fn tr(s: &'static str) -> &'static str {
    if !PT.load(Ordering::Relaxed) {
        return s;
    }
    pt(s).unwrap_or(s)
}

fn pt(s: &str) -> Option<&'static str> {
    Some(match s {
        // window
        "Control Center" => "Central de Controle",
        "Find a setting" => "Localizar uma configuração",
        "Search results" => "Resultados da pesquisa",
        "No settings found." => "Nenhuma configuração encontrada.",
        "On" => "Ativado",
        "Off" => "Desativado",
        "Open" => "Abrir",
        // pages
        "System" => "Sistema",
        "Personalization" => "Personalização",
        "Network" => "Rede",
        "Apps" => "Aplicativos",
        "Time & language" => "Hora e idioma",
        "Accounts" => "Contas",
        "Devices" => "Dispositivos",
        "Privacy" => "Privacidade",
        "Update & security" => "Atualização e segurança",
        "Ease of access" => "Facilidade de acesso",
        // Gopher: shell
        "Gopher is the running shell" => "O Gopher é o shell em execução",
        "Windows Explorer is the running shell" => "O Windows Explorer é o shell em execução",
        "Another program is the running shell" => "Outro programa é o shell em execução",
        "No shell is running" => "Nenhum shell em execução",
        "Windows Explorer" => "Windows Explorer",
        "Starts at sign-in: {}" => "Inicia ao entrar: {}",
        "Switch to Explorer now" => "Mudar para o Explorer agora",
        "Closes Gopher and starts Windows Explorer. A Gopher icon next to the clock brings you back." => "Fecha o Gopher e inicia o Windows Explorer. Um ícone do Gopher ao lado do relógio traz você de volta.",
        "Switch to Explorer" => "Mudar para o Explorer",
        "Switch to Gopher now" => "Mudar para o Gopher agora",
        "Closes Windows Explorer and starts Gopher." => "Fecha o Windows Explorer e inicia o Gopher.",
        "Switch to Gopher" => "Mudar para o Gopher",
        "Return to Gopher icon" => "Ícone Voltar ao Gopher",
        "Shows a Gopher icon next to the clock while Explorer is the shell." => "Mostra um ícone do Gopher ao lado do relógio enquanto o Explorer é o shell.",
        "Show icon" => "Mostrar ícone",
        "Start Gopher" => "Iniciar o Gopher",
        "Starts the Gopher shell." => "Inicia o shell Gopher.",
        "Use Gopher at sign-in" => "Usar o Gopher ao entrar",
        "Gopher replaces Windows Explorer as the shell of this user account." => "O Gopher substitui o Windows Explorer como shell desta conta de usuário.",
        "Return to Gopher" => "Voltar ao Gopher",
        "Open Control Center" => "Abrir a Central de Controle",
        "Hide this icon" => "Ocultar este ícone",
        "Close Gopher and start Windows Explorer?\n\nA Gopher icon stays next to the clock so you can come back with one click." => {
            "Fechar o Gopher e iniciar o Windows Explorer?\n\nUm ícone do Gopher fica ao lado do relógio para você voltar com um clique."
        }
        "Close Windows Explorer and start Gopher?\n\nOpen File Explorer windows will be closed." => "Fechar o Windows Explorer e iniciar o Gopher?\n\nAs janelas abertas do Explorador de Arquivos serão fechadas.",
        "Another program is running as the shell. Close it first." => "Outro programa está em execução como shell. Feche-o primeiro.",
        "gshell.exe was not found next to gcontrol.exe." => "gshell.exe não foi encontrado ao lado de gcontrol.exe.",
        "gupdate.exe was not found next to gcontrol.exe." => "gupdate.exe não foi encontrado ao lado de gcontrol.exe.",
        "gopen.exe was not found next to gcontrol.exe." => "gopen.exe não foi encontrado ao lado de gcontrol.exe.",
        // Gopher: taskbar
        "Taskbar" => "Barra de tarefas",
        "Clipboard history" => "Histórico da área de transferência",
        "Keeps what you copy and shows it with Win+V." => "Guarda o que você copia e mostra com Win+V.",
        "Do not disturb" => "Não incomodar",
        "Notifications go straight to the notification center, without pop-ups." => "As notificações vão direto para a central de notificações, sem pop-ups.",
        "Pinned apps" => "Aplicativos fixados",
        "No apps are pinned. Right-click an app on the taskbar to pin it." => "Nenhum aplicativo fixado. Clique com o botão direito em um aplicativo na barra de tarefas para fixá-lo.",
        "Notification area icons" => "Ícones da área de notificação",
        "All icons are in the overflow panel. Drag an icon from the panel onto the taskbar to keep it visible." => {
            "Todos os ícones estão no painel de ícones ocultos. Arraste um ícone do painel para a barra de tarefas para mantê-lo visível."
        }
        "Shown on the taskbar. Turn off to move it to the overflow panel." => "Mostrado na barra de tarefas. Desative para movê-lo ao painel de ícones ocultos.",
        "Updates" => "Atualizações",
        "Automatic updates" => "Atualizações automáticas",
        "Gopher checks once a day and installs new versions by itself." => "O Gopher verifica uma vez por dia e instala novas versões sozinho.",
        "Check for updates now" => "Verificar atualizações agora",
        "Check now" => "Verificar agora",
        // Gopher: default apps
        "Default apps" => "Aplicativos padrão",
        "Photos" => "Fotos",
        "Text" => "Texto",
        "Music & video" => "Música e vídeo",
        "Image editor" => "Editor de imagens",
        "Windows default" => "Padrão do Windows",
        "Custom" => "Personalizado",
        "Register Gopher apps with Windows" => "Registrar os aplicativos Gopher no Windows",
        "Adds the Gopher apps to \"Open with\" and to Windows' Default apps list." => "Adiciona os aplicativos Gopher ao \"Abrir com\" e à lista de Aplicativos padrão do Windows.",
        "Register" => "Registrar",
        // Gopher: about
        "About" => "Sobre",
        "Version" => "Versão",
        "Install folder" => "Pasta de instalação",
        "Open folder" => "Abrir pasta",
        "Gopher on GitHub" => "Gopher no GitHub",
        // System
        "Display" => "Vídeo",
        "Display settings" => "Configurações de vídeo",
        "Night light" => "Luz noturna",
        "Sound" => "Som",
        "Output device" => "Dispositivo de saída",
        "Volume" => "Volume",
        "Mute" => "Sem áudio",
        "No sound output device was found." => "Nenhum dispositivo de saída de som foi encontrado.",
        "Sound settings" => "Configurações de som",
        "Sound control panel" => "Painel de controle de som",
        "Power & sleep" => "Energia e suspensão",
        "Power plan" => "Plano de energia",
        "Battery" => "Bateria",
        " - plugged in" => " - na tomada",
        "Power & sleep settings" => "Configurações de energia e suspensão",
        "Power options" => "Opções de energia",
        "Storage" => "Armazenamento",
        "Local Disk" => "Disco Local",
        "{} free of {}" => "{} livres de {}",
        "Storage settings" => "Configurações de armazenamento",
        "Disk Management" => "Gerenciamento de disco",
        "About this PC" => "Sobre este computador",
        "Device name" => "Nome do dispositivo",
        "Windows edition" => "Edição do Windows",
        "Processor" => "Processador",
        "Installed memory" => "Memória instalada",
        "Advanced system settings" => "Configurações avançadas do sistema",
        "Device Manager" => "Gerenciador de Dispositivos",
        "Task Manager" => "Gerenciador de Tarefas",
        // Personalization
        "Colors" => "Cores",
        "App theme" => "Tema dos aplicativos",
        "Windows, dialogs and the Gopher apps." => "Janelas, caixas de diálogo e os aplicativos Gopher.",
        "Windows theme" => "Tema do Windows",
        "Taskbar, Start menu and notification center." => "Barra de tarefas, menu Iniciar e central de notificações.",
        "Light" => "Claro",
        "Dark" => "Escuro",
        "Accent color" => "Cor de destaque",
        "Color settings" => "Configurações de cores",
        "Background" => "Tela de fundo",
        "Desktop picture" => "Imagem da área de trabalho",
        "None" => "Nenhuma",
        "Choose a picture" => "Escolher uma imagem",
        "Fit" => "Ajuste",
        "Fill" => "Preencher",
        "Stretch" => "Estender",
        "Tile" => "Lado a lado",
        "Center" => "Centralizar",
        "Span" => "Expandir",
        "Background settings" => "Configurações da tela de fundo",
        "More" => "Mais",
        "Lock screen" => "Tela de bloqueio",
        "Themes" => "Temas",
        "Fonts" => "Fontes",
        "Screen saver" => "Proteção de tela",
        "Desktop icon settings" => "Configurações de ícones da área de trabalho",
        // Network
        "Status" => "Status",
        "Not connected to any network." => "Não conectado a nenhuma rede.",
        "Mobile" => "Celular",
        "Tunnel" => "Túnel",
        "Networks" => "Redes",
        "Wi-Fi networks and connections in the Gopher network panel." => "Redes Wi-Fi e conexões no painel de rede do Gopher.",
        "Settings" => "Configurações",
        "Network & Internet" => "Rede e Internet",
        "Airplane mode" => "Modo avião",
        "Mobile hotspot" => "Hotspot móvel",
        "Network connections" => "Conexões de rede",
        "Windows Firewall" => "Firewall do Windows",
        "Internet options" => "Opções da Internet",
        // Apps
        "Startup apps" => "Aplicativos de inicialização",
        "Apps that start when you sign in." => "Aplicativos que iniciam quando você entra.",
        "Apps & features" => "Aplicativos e recursos",
        "Uninstall or change installed apps." => "Desinstalar ou alterar aplicativos instalados.",
        "Which Gopher app opens photos, text, music and video." => "Qual aplicativo Gopher abre fotos, texto, música e vídeo.",
        "Windows default apps" => "Aplicativos padrão do Windows",
        "Browser, email and file types in Windows." => "Navegador, email e tipos de arquivo no Windows.",
        "Optional features" => "Recursos opcionais",
        "Programs and Features" => "Programas e Recursos",
        // Time & language
        "Date & time" => "Data e hora",
        "Region" => "Região",
        "Language" => "Idioma",
        "Typing" => "Digitação",
        "Speech" => "Fala",
        "Date and time (classic)" => "Data e hora (clássico)",
        "Region (classic)" => "Região (clássico)",
        // Accounts
        "Signed in as" => "Conectado como",
        "Your info" => "Suas informações",
        "Sign-in options" => "Opções de entrada",
        "Email & accounts" => "Email e contas",
        "Family & other users" => "Família e outros usuários",
        "Access work or school" => "Acessar trabalho ou escola",
        "Sync your settings" => "Sincronizar configurações",
        "User Accounts (classic)" => "Contas de Usuário (clássico)",
        // Devices
        "Bluetooth & other devices" => "Bluetooth e outros dispositivos",
        "Printers & scanners" => "Impressoras e scanners",
        "Mouse" => "Mouse",
        "Touchpad" => "Touchpad",
        "Pen & Windows Ink" => "Caneta e Windows Ink",
        "AutoPlay" => "Reprodução Automática",
        "Devices and Printers" => "Dispositivos e Impressoras",
        "Mouse properties" => "Propriedades do mouse",
        "Keyboard properties" => "Propriedades do teclado",
        "Game controllers" => "Controladores de jogo",
        // Privacy
        "General" => "Geral",
        "Location" => "Localização",
        "Camera" => "Câmera",
        "Microphone" => "Microfone",
        "Notifications" => "Notificações",
        "Diagnostics & feedback" => "Diagnóstico e comentários",
        "Activity history" => "Histórico de atividades",
        "Background apps" => "Aplicativos em segundo plano",
        "File system" => "Sistema de arquivos",
        // Update & security
        "Update history" => "Histórico de atualizações",
        "Windows Security" => "Segurança do Windows",
        "Backup" => "Backup",
        "Troubleshoot" => "Solução de problemas",
        "Recovery" => "Recuperação",
        "Activation" => "Ativação",
        "For developers" => "Para desenvolvedores",
        "Event Viewer" => "Visualizador de Eventos",
        "Services" => "Serviços",
        // Ease of access
        "Mouse pointer" => "Ponteiro do mouse",
        "Text cursor" => "Cursor de texto",
        "Magnifier" => "Lupa",
        "Color filters" => "Filtros de cor",
        "High contrast" => "Alto contraste",
        "Narrator" => "Narrador",
        "Audio" => "Áudio",
        "Closed captions" => "Legendas ocultas",
        "Keyboard" => "Teclado",
        "Mouse keys" => "Teclas do mouse",
        "On-Screen Keyboard" => "Teclado Virtual",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_kept_by_translations() {
        for s in ["Starts at sign-in: {}", "{} free of {}"] {
            let t = pt(s).unwrap_or("");
            assert_eq!(s.matches("{}").count(), t.matches("{}").count(), "{s}");
        }
    }

    #[test]
    fn page_names_are_translated() {
        for p in crate::pages::PAGES.iter().skip(1) {
            assert!(pt(p.0).is_some(), "{} has no translation", p.0);
        }
    }

    #[test]
    fn every_row_title_has_a_translation() {
        // Row keys start with the English source title; names that are the same in both
        // languages are listed in the table too, so a missing entry is a forgotten string.
        let same = ["Wi-Fi", "Ethernet", "VPN", "Proxy", "USB", "Windows Update", "Gopher"];
        for p in 0..crate::pages::PAGES.len() {
            for r in crate::pages::build(p) {
                if r.src.is_empty() || same.contains(&r.src) {
                    continue;
                }
                assert!(pt(r.src).is_some(), "no translation for {:?}", r.src);
            }
        }
    }
}
