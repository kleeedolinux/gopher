//! The pages: what each one lists. Rows are rebuilt from the live system state every time a
//! page is shown, so the app keeps no copy of any setting.
use crate::i18n::{tr, trf};
use crate::model::{cat_state, pin_name, Act, Choice, Kind, Row, CATS};
use crate::reg::{self, HKCU};
use crate::shell::{self, Running, SignIn};
use crate::sys;

pub const P_GOPHER: usize = 0;

/// (title, navigation glyph, command-line name)
pub const PAGES: [(&str, char, &str); 11] = [
    ("Gopher", '\u{E80F}', "gopher"),
    ("System", '\u{E770}', "system"),
    ("Personalization", '\u{E771}', "personalization"),
    ("Network", '\u{E774}', "network"),
    ("Apps", '\u{E71D}', "apps"),
    ("Time & language", '\u{E775}', "time"),
    ("Accounts", '\u{E77B}', "accounts"),
    ("Devices", '\u{E772}', "devices"),
    ("Privacy", '\u{E72E}', "privacy"),
    ("Update & security", '\u{E895}', "update"),
    ("Ease of access", '\u{E776}', "access"),
];

/// Page index for a command-line word (English or Portuguese page names, any case).
pub fn page_by_name(name: &str) -> Option<usize> {
    let n = crate::model::fold(name);
    let alias = |i: usize| -> &[&str] {
        match i {
            1 => &["sistema"],
            2 => &["personalizacao", "personalize"],
            3 => &["rede"],
            4 => &["aplicativos"],
            5 => &["hora", "language", "idioma"],
            6 => &["contas"],
            7 => &["dispositivos"],
            8 => &["privacidade"],
            9 => &["atualizacao", "security", "seguranca"],
            10 => &["ease", "facilidade", "acessibilidade", "accessibility"],
            _ => &[],
        }
    };
    PAGES.iter().enumerate().position(|(i, p)| p.2 == n || crate::model::fold(p.0) == n || alias(i).contains(&n.as_str()))
}

pub const K_SHELL: &str = "Software\\Gopher\\Shell";
pub const K_CLIP: &str = "Software\\Gopher\\Clipboard";
pub const K_UPDATE: &str = "Software\\Gopher\\Update";
pub const K_TASKBAR: &str = "Software\\Gopher\\Taskbar";
pub const K_TRAY: &str = "Software\\Gopher\\Tray";
pub const K_ASSOC: &str = "Software\\Gopher\\Assoc";
pub const REPO: &str = "https://github.com/kleeedolinux/gopher";

pub fn pins() -> Vec<String> {
    reg::multi(HKCU, K_TASKBAR, "Pins").unwrap_or_default()
}

/// Suite version: version.txt next to the exe (written by an update) wins, else the build's.
pub fn version() -> String {
    std::fs::read_to_string(gcore::sibling("version.txt"))
        .ok()
        .map(|t| t.trim().trim_start_matches('\u{feff}').trim_start_matches('v').to_string())
        .filter(|t| !t.is_empty() && t.len() < 32)
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string())
}

pub fn install_dir() -> String {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned())).unwrap_or_default()
}

pub fn build(page: usize) -> Vec<Row> {
    match page {
        0 => gopher(),
        1 => system(),
        2 => personalization(),
        3 => network(),
        4 => apps(),
        5 => links(TIME),
        6 => accounts(),
        7 => links(DEVICES),
        8 => links(PRIVACY),
        9 => links(UPDATE),
        _ => links(ACCESS),
    }
}

// ---------- Gopher ----------

fn gopher() -> Vec<Row> {
    let mut v = Vec::new();
    let st = shell::state();
    let signin = shell::signin();

    let mut hero = Row::new(
        Kind::Hero,
        match st.running {
            Running::Gopher => "Gopher is the running shell",
            Running::Explorer => "Windows Explorer is the running shell",
            Running::Other => "Another program is the running shell",
            Running::None => "No shell is running",
        },
    );
    let at = match &signin {
        SignIn::Gopher => "Gopher".to_string(),
        SignIn::Explorer => tr("Windows Explorer").to_string(),
        SignIn::Other(s) => s.clone(),
    };
    hero.desc = trf("Starts at sign-in: {}", &[&at]);
    hero.keys.push_str(" shell explorer");
    v.push(hero);
    match st.running {
        Running::Gopher => v.push(
            Row::button("Switch to Explorer now", "Closes Gopher and starts Windows Explorer. A Gopher icon next to the clock brings you back.", "Switch to Explorer", Act::ToExplorer)
                .glyph('\u{E8AB}')
                .keys("shell exit close sair fechar trocar alternar"),
        ),
        Running::Explorer => {
            v.push(Row::button("Switch to Gopher now", "Closes Windows Explorer and starts Gopher.", "Switch to Gopher", Act::ToGopher).glyph('\u{E8AB}').keys("shell explorer return voltar trocar alternar"));
            v.push(
                Row::button("Return to Gopher icon", "Shows a Gopher icon next to the clock while Explorer is the shell.", "Show icon", Act::ShowHelper).glyph('\u{E7C1}').keys("tray notification area helper"),
            );
        }
        Running::Other | Running::None => v.push(Row::button("Start Gopher", "Starts the Gopher shell.", "Start Gopher", Act::ToGopher).glyph('\u{E8AB}').keys("shell")),
    }
    v.push(Row::toggle("Use Gopher at sign-in", "Gopher replaces Windows Explorer as the shell of this user account.", signin == SignIn::Gopher, Act::SignIn).glyph('\u{E7E8}').keys("logon login winlogon shell install uninstall startup iniciar instalar"));

    v.push(Row::header("Taskbar"));
    v.push(Row::toggle("Clipboard history", "Keeps what you copy and shows it with Win+V.", reg::dword(HKCU, K_CLIP, "Enabled") != Some(0), Act::Clip).glyph('\u{E77F}').keys("clipboard paste gclip copiar colar"));
    v.push(Row::toggle("Do not disturb", "Notifications go straight to the notification center, without pop-ups.", reg::dword(HKCU, K_SHELL, "DoNotDisturb").is_some_and(|d| d != 0), Act::Dnd).glyph('\u{E708}').keys("notifications quiet focus assist dnd toasts notificacoes silencio foco"));

    v.push(Row::header("Pinned apps"));
    let pins = pins();
    if pins.is_empty() {
        v.push(Row::note("No apps are pinned. Right-click an app on the taskbar to pin it."));
    }
    for (i, p) in pins.iter().enumerate() {
        let mut r = Row::raw(Kind::Entry, pin_name(p));
        r.desc = p.clone();
        r.icon = p.clone();
        r.keys = "pinned apps taskbar pin fixar fixados barra de tarefas".to_string();
        r.btns = vec![('\u{E70E}', Act::PinMove(i, true), i > 0), ('\u{E70D}', Act::PinMove(i, false), i + 1 < pins.len()), ('\u{E74D}', Act::PinRemove(i), true)];
        v.push(r);
    }

    v.push(Row::header("Notification area icons"));
    let tray: Vec<String> = reg::value_names(HKCU, K_TRAY).into_iter().filter(|n| reg::dword(HKCU, K_TRAY, n).is_some_and(|d| d != 0)).collect();
    if tray.is_empty() {
        v.push(Row::note("All icons are in the overflow panel. Drag an icon from the panel onto the taskbar to keep it visible."));
    }
    for name in tray {
        let exe = name.split('|').next().unwrap_or(&name);
        let mut r = Row::raw(Kind::Toggle, pin_name(exe));
        r.desc = tr("Shown on the taskbar. Turn off to move it to the overflow panel.").to_string();
        r.keys = "tray notification area icons overflow bandeja icones".to_string();
        r.icon = exe.to_string();
        r.on = true;
        r.act = Act::TrayHide(name.clone());
        v.push(r);
    }

    v.push(Row::header("Updates"));
    v.push(Row::toggle("Automatic updates", "Gopher checks once a day and installs new versions by itself.", reg::dword(HKCU, K_UPDATE, "AutoUpdate") != Some(0), Act::AutoUpdate).glyph('\u{E895}').keys("update gupdate"));
    v.push(Row::button("Check for updates now", "", "Check now", Act::CheckUpdates).glyph('\u{E777}').keys("update gupdate version atualizar versao"));

    v.push(Row::header("Default apps"));
    let get = |name: &str| reg::string(HKCU, K_ASSOC, name);
    for (i, c) in CATS.iter().enumerate() {
        let state = cat_state(c.exts, &get);
        let mut opts = vec![(c.app.to_string(), Act::Assoc(i, true)), (tr("Windows default").to_string(), Act::Assoc(i, false))];
        let cur = match state {
            Choice::Gopher => 0,
            Choice::Windows => 1,
            Choice::Custom => {
                opts.push((tr("Custom").to_string(), Act::None));
                2
            }
        };
        let glyph = ['\u{E91B}', '\u{E8A5}', '\u{E8D6}', '\u{E790}'][i];
        v.push(Row::choice(c.title, "", cur, opts).glyph(glyph).keys("default apps open with association file types abrir com associacao tipos de arquivo"));
    }
    v.push(
        Row::button("Register Gopher apps with Windows", "Adds the Gopher apps to \"Open with\" and to Windows' Default apps list.", "Register", Act::RegisterApps)
            .glyph('\u{E8FB}')
            .keys("default apps association gopen"),
    );

    v.push(Row::header("About"));
    v.push(Row::info("Version", version()).glyph('\u{E946}').keys("about gopher"));
    let dir = install_dir();
    v.push(Row::button("Install folder", "", "Open folder", Act::OpenPath(dir.clone())).desc(&dir).glyph('\u{E8B7}').keys("about location path"));
    v.push(Row::link('\u{E774}', "Gopher on GitHub", "", Act::Open(REPO)).desc(REPO).keys("about repository source code website"));
    v
}

// ---------- System ----------

fn system() -> Vec<Row> {
    let mut v = vec![Row::header("Display")];
    v.push(Row::link('\u{E7F4}', "Display settings", "", Act::Open("ms-settings:display")).desc(&sys::display()).keys("resolution scale monitor screen brightness resolucao escala tela brilho"));
    v.push(Row::link('\u{E706}', "Night light", "", Act::Open("ms-settings:nightlight")).keys("blue light display"));

    v.push(Row::header("Sound"));
    match sys::audio() {
        Some(a) => {
            v.push(Row::info("Output device", a.name).glyph('\u{E7F5}').keys("sound speakers headphones audio"));
            let mut s = Row::new(Kind::Slider, "Volume").glyph('\u{E767}').keys("sound audio level som");
            s.level = a.level;
            v.push(s);
            v.push(Row::toggle("Mute", "", a.muted, Act::Mute).glyph('\u{E74F}').keys("sound audio silence som mudo silenciar"));
        }
        None => v.push(Row::note("No sound output device was found.")),
    }
    v.push(Row::link('\u{E713}', "Sound settings", "", Act::Open("ms-settings:sound")).keys("audio input microphone output microfone entrada saida"));
    v.push(Row::link('\u{E7F6}', "Sound control panel", "", Act::Open("mmsys.cpl")).keys("audio playback recording devices classic"));

    v.push(Row::header("Power & sleep"));
    let plan = sys::power_plan();
    if !plan.is_empty() {
        v.push(Row::info("Power plan", plan).glyph('\u{E945}').keys("energy battery performance"));
    }
    if let Some((pct, ac)) = sys::battery() {
        v.push(Row::info("Battery", format!("{pct}%{}", if ac { tr(" - plugged in") } else { "" })).glyph('\u{E83F}'));
    }
    v.push(Row::link('\u{E7E8}', "Power & sleep settings", "", Act::Open("ms-settings:powersleep")).keys("screen off timeout suspend hibernate energy tela suspender hibernar bateria"));
    v.push(Row::link('\u{E713}', "Power options", "", Act::Open("powercfg.cpl")).keys("power plan energy classic lid button"));

    v.push(Row::header("Storage"));
    for d in sys::drives() {
        let name = if d.label.is_empty() { tr("Local Disk").to_string() } else { d.label.clone() };
        let mut r = Row::raw(Kind::Bar, format!("{name} ({})", d.letter));
        r.glyph = '\u{EDA2}';
        r.value = trf("{} free of {}", &[&sys::size_text(d.free), &sys::size_text(d.total)]);
        r.level = (((d.total - d.free.min(d.total)) as f64 / d.total as f64) * 1000.0) as i32;
        r.keys = "storage disk drive space free armazenamento disco unidade espaco livre".to_string();
        r.act = Act::OpenPath(format!("{}\\", d.letter));
        v.push(r);
    }
    v.push(Row::link('\u{E713}', "Storage settings", "", Act::Open("ms-settings:storagesense")).keys("disk space cleanup storage sense disco espaco limpeza"));
    v.push(Row::link('\u{E74C}', "Disk Management", "", Act::Open("diskmgmt.msc")).keys("partition volume format drive"));

    v.push(Row::header("About this PC"));
    let pc = sys::pc();
    v.push(Row::info("Device name", pc.name).glyph('\u{E7F8}').keys("computer name pc about"));
    v.push(Row::info("Windows edition", pc.edition).glyph('\u{E782}').keys("about os"));
    v.push(Row::info("Version", pc.version).glyph('\u{E946}').keys("windows build about os"));
    v.push(Row::info("Processor", pc.cpu).glyph('\u{E950}').keys("cpu about"));
    v.push(Row::info("Installed memory", pc.ram).glyph('\u{E964}').keys("ram about"));
    v.push(Row::link('\u{E713}', "About", "", Act::Open("ms-settings:about")).keys("rename pc specifications system"));
    v.push(Row::link('\u{E90F}', "Advanced system settings", "", Act::Open("SystemPropertiesAdvanced.exe")).keys("environment variables performance virtual memory remote"));
    v.push(Row::link('\u{E772}', "Device Manager", "", Act::Open("devmgmt.msc")).keys("drivers hardware"));
    v.push(Row::link('\u{E9D9}', "Task Manager", "", Act::Sibling("gtask.exe", "", "taskmgr.exe")).keys("processes performance gtask processos desempenho"));
    v
}

// ---------- Personalization ----------

fn personalization() -> Vec<Row> {
    let (apps_dark, sys_dark) = sys::theme();
    let modes = |f: fn(bool) -> Act| vec![(tr("Light").to_string(), f(false)), (tr("Dark").to_string(), f(true))];
    let mut v = vec![Row::header("Colors")];
    v.push(Row::choice("App theme", "Windows, dialogs and the Gopher apps.", apps_dark as usize, modes(Act::AppTheme)).glyph('\u{E790}').keys("dark mode light mode theme color modo escuro claro cor"));
    v.push(Row::choice("Windows theme", "Taskbar, Start menu and notification center.", sys_dark as usize, modes(Act::SysTheme)).glyph('\u{E771}').keys("dark mode light mode theme color taskbar modo escuro claro cor"));
    let a = gcore::accent();
    let mut acc = Row::info("Accent color", format!("#{:02X}{:02X}{:02X}", a.0 & 255, (a.0 >> 8) & 255, (a.0 >> 16) & 255)).glyph('\u{E2B1}').keys("colour highlight");
    acc.swatch = a.0 as i64;
    v.push(acc);
    v.push(Row::link('\u{E713}', "Color settings", "", Act::Open("ms-settings:colors")).keys("accent transparency colour"));

    v.push(Row::header("Background"));
    let wp = sys::wallpaper();
    let shown = if wp.is_empty() { tr("None").to_string() } else { wp.rsplit(['\\', '/']).next().unwrap_or(&wp).to_string() };
    v.push(Row::button("Desktop picture", "", "Choose a picture", Act::PickWallpaper).desc(&shown).glyph('\u{E91B}').keys("wallpaper background image photo desktop papel de parede fundo foto"));
    let fits = sys::FITS.iter().enumerate().map(|(i, f)| (tr(f.0).to_string(), Act::Fit(i))).collect();
    v.push(Row::choice("Fit", "", sys::fit(), fits).glyph('\u{E740}').keys("wallpaper background fill stretch tile center span papel de parede fundo"));
    v.push(Row::link('\u{E713}', "Background settings", "", Act::Open("ms-settings:personalization-background")).keys("wallpaper slideshow solid color papel de parede apresentacao"));

    v.push(Row::header("More"));
    v.push(Row::link('\u{E72E}', "Lock screen", "", Act::Open("ms-settings:lockscreen")).keys("screen saver timeout"));
    v.push(Row::link('\u{E771}', "Themes", "", Act::Open("ms-settings:themes")).keys("sounds cursor desktop icons"));
    v.push(Row::link('\u{E8D2}', "Fonts", "", Act::Open("ms-settings:fonts")).keys("typeface text"));
    v.push(Row::link('\u{E7C4}', "Screen saver", "", Act::OpenArgs("control.exe", "desk.cpl,,1")).keys("screensaver"));
    v.push(Row::link('\u{E7F4}', "Desktop icon settings", "", Act::OpenArgs("control.exe", "desk.cpl,,0")).keys("recycle bin this pc icons"));
    v
}

// ---------- Network ----------

fn network() -> Vec<Row> {
    let mut v = vec![Row::header("Status")];
    let ads = sys::adapters();
    if ads.is_empty() {
        v.push(Row::note("Not connected to any network."));
    }
    for a in ads {
        let mut r = Row::raw(Kind::Info, a.name);
        r.glyph = match a.kind {
            "Wi-Fi" => '\u{E701}',
            "Ethernet" => '\u{E839}',
            _ => '\u{E774}',
        };
        r.desc = tr(a.kind).to_string();
        r.value = a.ip;
        r.keys = "network adapter ip address connection".to_string();
        v.push(r);
    }
    v.push(Row::button("Networks", "Wi-Fi networks and connections in the Gopher network panel.", "Open", Act::Sibling("gflyout.exe", "network", "ms-settings:network")).glyph('\u{E701}').keys("wifi wireless connect flyout"));

    v.push(Row::header("Settings"));
    for l in NETWORK {
        v.push(link(l));
    }
    v
}

// ---------- Apps ----------

fn apps() -> Vec<Row> {
    let mut v = vec![Row::header("Apps")];
    v.push(Row::link('\u{E7B5}', "Startup apps", "Apps that start when you sign in.", Act::Sibling("gtask.exe", "--tab 2", "ms-settings:startupapps")).keys("autostart boot run logon iniciar automaticamente"));
    v.push(Row::link('\u{E71D}', "Apps & features", "Uninstall or change installed apps.", Act::Open("ms-settings:appsfeatures")).keys("installed programs uninstall remove programas instalados remover"));
    v.push(Row::link('\u{E8FB}', "Default apps", "Which Gopher app opens photos, text, music and video.", Act::Goto(P_GOPHER, "Default apps")).keys("association open with file types"));
    v.push(Row::link('\u{E7AC}', "Windows default apps", "Browser, email and file types in Windows.", Act::Open("ms-settings:defaultapps")).keys("association browser email protocol"));
    v.push(Row::link('\u{E710}', "Optional features", "", Act::Open("ms-settings:optionalfeatures")).keys("windows features add"));
    v.push(Row::link('\u{E74C}', "Programs and Features", "", Act::Open("appwiz.cpl")).keys("uninstall classic control panel windows features"));
    v.push(Row::link('\u{E9D9}', "Task Manager", "", Act::Sibling("gtask.exe", "", "taskmgr.exe")).keys("processes performance gtask processos desempenho"));
    v
}

// ---------- Accounts ----------

fn accounts() -> Vec<Row> {
    let mut v = vec![Row::header("Accounts")];
    let user = std::env::var("USERNAME").unwrap_or_default();
    if !user.is_empty() {
        v.push(Row::info("Signed in as", user).glyph('\u{E77B}').keys("user name account"));
    }
    for l in ACCOUNTS {
        v.push(link(l));
    }
    v
}

// ---------- link pages ----------

/// (glyph, title, target, arguments, keywords)
type L = (char, &'static str, &'static str, &'static str, &'static str);

fn link(l: &L) -> Row {
    let act = if l.3.is_empty() { Act::Open(l.2) } else { Act::OpenArgs(l.2, l.3) };
    Row::link(l.0, l.1, "", act).keys(l.4)
}

fn links(list: &[L]) -> Vec<Row> {
    list.iter().map(link).collect()
}

const NETWORK: &[L] = &[
    ('\u{E774}', "Network & Internet", "ms-settings:network", "", "status internet"),
    ('\u{E701}', "Wi-Fi", "ms-settings:network-wifi", "", "wireless known networks sem fio redes conhecidas"),
    ('\u{E839}', "Ethernet", "ms-settings:network-ethernet", "", "cable lan"),
    ('\u{E705}', "VPN", "ms-settings:network-vpn", "", "virtual private network"),
    ('\u{E709}', "Airplane mode", "ms-settings:network-airplanemode", "", "flight wireless off"),
    ('\u{E88A}', "Mobile hotspot", "ms-settings:network-mobilehotspot", "", "tethering share internet"),
    ('\u{E968}', "Proxy", "ms-settings:network-proxy", "", "server"),
    ('\u{E8CE}', "Network connections", "ncpa.cpl", "", "adapters classic ip dns adaptadores"),
    ('\u{E83D}', "Windows Firewall", "firewall.cpl", "", "security block allow"),
    ('\u{E8D7}', "Internet options", "inetcpl.cpl", "", "proxy certificates classic"),
];

const TIME: &[L] = &[
    ('\u{E787}', "Date & time", "ms-settings:dateandtime", "", "clock time zone relogio fuso horario"),
    ('\u{E909}', "Region", "ms-settings:regionformatting", "", "format country currency"),
    ('\u{E775}', "Language", "ms-settings:regionlanguage", "", "display language keyboard layout teclado"),
    ('\u{E765}', "Typing", "ms-settings:typing", "", "keyboard autocorrect spelling"),
    ('\u{E720}', "Speech", "ms-settings:speech", "", "voice"),
    ('\u{E823}', "Date and time (classic)", "timedate.cpl", "", "clock time zone additional clocks internet time"),
    ('\u{E774}', "Region (classic)", "intl.cpl", "", "formats administrative"),
];

const ACCOUNTS: &[L] = &[
    ('\u{E77B}', "Your info", "ms-settings:yourinfo", "", "account picture microsoft account"),
    ('\u{E8D7}', "Sign-in options", "ms-settings:signinoptions", "", "password pin fingerprint windows hello senha impressao digital"),
    ('\u{E715}', "Email & accounts", "ms-settings:emailandaccounts", "", "mail"),
    ('\u{E716}', "Family & other users", "ms-settings:otherusers", "", "add user people"),
    ('\u{E821}', "Access work or school", "ms-settings:workplace", "", "domain azure"),
    ('\u{E895}', "Sync your settings", "ms-settings:sync", "", "synchronize"),
    ('\u{E7EF}', "User Accounts (classic)", "netplwiz.exe", "", "automatic logon users passwords"),
];

const DEVICES: &[L] = &[
    ('\u{E702}', "Bluetooth & other devices", "ms-settings:bluetooth", "", "pair wireless"),
    ('\u{E749}', "Printers & scanners", "ms-settings:printers", "", "print imprimir"),
    ('\u{E962}', "Mouse", "ms-settings:mousetouchpad", "", "pointer scroll buttons ponteiro rolagem botoes"),
    ('\u{EFA5}', "Touchpad", "ms-settings:devices-touchpad", "", "gestures"),
    ('\u{E765}', "Typing", "ms-settings:typing", "", "keyboard"),
    ('\u{EDC6}', "Pen & Windows Ink", "ms-settings:pen", "", "stylus"),
    ('\u{EC57}', "AutoPlay", "ms-settings:autoplay", "", "removable media"),
    ('\u{E88E}', "USB", "ms-settings:usb", "", ""),
    ('\u{E749}', "Devices and Printers", "control.exe", "printers", "classic"),
    ('\u{E962}', "Mouse properties", "main.cpl", "", "pointer speed cursor classic double-click"),
    ('\u{E765}', "Keyboard properties", "control.exe", "keyboard", "repeat rate classic"),
    ('\u{E7FC}', "Game controllers", "joy.cpl", "", "joystick gamepad"),
    ('\u{E772}', "Device Manager", "devmgmt.msc", "", "drivers hardware"),
];

const PRIVACY: &[L] = &[
    ('\u{E72E}', "General", "ms-settings:privacy", "", "privacy advertising id"),
    ('\u{E81D}', "Location", "ms-settings:privacy-location", "", "privacy gps"),
    ('\u{E722}', "Camera", "ms-settings:privacy-webcam", "", "privacy webcam"),
    ('\u{E720}', "Microphone", "ms-settings:privacy-microphone", "", "privacy"),
    ('\u{EA8F}', "Notifications", "ms-settings:privacy-notifications", "", "privacy"),
    ('\u{E9D9}', "Diagnostics & feedback", "ms-settings:privacy-feedback", "", "privacy telemetry"),
    ('\u{E81C}', "Activity history", "ms-settings:privacy-activityhistory", "", "privacy timeline"),
    ('\u{E71D}', "Background apps", "ms-settings:privacy-backgroundapps", "", "privacy"),
    ('\u{E8D4}', "Speech", "ms-settings:privacy-speech", "", "privacy voice online recognition"),
    ('\u{E8A5}', "File system", "ms-settings:privacy-broadfilesystemaccess", "", "privacy documents"),
];

const UPDATE: &[L] = &[
    ('\u{E895}', "Windows Update", "ms-settings:windowsupdate", "", "updates patches atualizacoes atualizar"),
    ('\u{E81C}', "Update history", "ms-settings:windowsupdate-history", "", "installed updates"),
    ('\u{E83D}', "Windows Security", "windowsdefender:", "", "defender antivirus virus firewall"),
    ('\u{E8F1}', "Backup", "ms-settings:backup", "", "file history"),
    ('\u{E90F}', "Troubleshoot", "ms-settings:troubleshoot", "", "fix problems"),
    ('\u{E777}', "Recovery", "ms-settings:recovery", "", "reset this pc advanced startup restaurar redefinir"),
    ('\u{E8D7}', "Activation", "ms-settings:activation", "", "product key license chave licenca"),
    ('\u{EC7A}', "For developers", "ms-settings:developers", "", "developer mode"),
    ('\u{E83D}', "Windows Firewall", "firewall.cpl", "", "security classic"),
    ('\u{E7C3}', "Event Viewer", "eventvwr.msc", "", "logs errors"),
    ('\u{E912}', "Services", "services.msc", "", "background services"),
];

const ACCESS: &[L] = &[
    ('\u{E7F4}', "Display", "ms-settings:easeofaccess-display", "", "text size accessibility bigger"),
    ('\u{E962}', "Mouse pointer", "ms-settings:easeofaccess-cursorandpointersize", "", "cursor size color accessibility"),
    ('\u{E8D2}', "Text cursor", "ms-settings:easeofaccess-cursor", "", "caret thickness accessibility"),
    ('\u{E71E}', "Magnifier", "ms-settings:easeofaccess-magnifier", "", "zoom accessibility"),
    ('\u{E790}', "Color filters", "ms-settings:easeofaccess-colorfilter", "", "grayscale color blind accessibility"),
    ('\u{E793}', "High contrast", "ms-settings:easeofaccess-highcontrast", "", "accessibility theme"),
    ('\u{ED4D}', "Narrator", "ms-settings:easeofaccess-narrator", "", "screen reader accessibility"),
    ('\u{E767}', "Audio", "ms-settings:easeofaccess-audio", "", "mono accessibility sound"),
    ('\u{E7F0}', "Closed captions", "ms-settings:easeofaccess-closedcaptioning", "", "subtitles accessibility"),
    ('\u{E765}', "Keyboard", "ms-settings:easeofaccess-keyboard", "", "sticky keys filter keys toggle keys accessibility"),
    ('\u{E962}', "Mouse keys", "ms-settings:easeofaccess-mouse", "", "numeric keypad pointer accessibility"),
    ('\u{E92E}', "On-Screen Keyboard", "osk.exe", "", "virtual keyboard accessibility"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_names_resolve() {
        assert_eq!(page_by_name("gopher"), Some(0));
        assert_eq!(page_by_name("System"), Some(1));
        assert_eq!(page_by_name("network"), Some(3));
        assert_eq!(page_by_name("rede"), Some(3));
        assert_eq!(page_by_name("personalização"), Some(2));
        assert_eq!(page_by_name("update"), Some(9));
        assert_eq!(page_by_name("access"), Some(10));
        assert_eq!(page_by_name("nope"), None);
    }

    #[test]
    fn every_page_builds_and_every_link_has_a_target() {
        for p in 0..PAGES.len() {
            let rows = build(p);
            assert!(!rows.is_empty(), "page {p} is empty");
            for r in &rows {
                assert!(!r.title.is_empty(), "page {p}: row without title");
                if r.kind == Kind::Link || r.kind == Kind::Button {
                    assert!(r.act != Act::None, "page {p}: {} does nothing", r.title);
                }
                match &r.act {
                    Act::Open(t) | Act::OpenArgs(t, _) => assert!(!t.is_empty()),
                    Act::Goto(pg, anchor) => assert!(build(*pg).iter().any(|h| h.kind == Kind::Header && h.keys == *anchor), "anchor {anchor} missing"),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn all_settings_uris_look_valid() {
        for list in [NETWORK, TIME, ACCOUNTS, DEVICES, PRIVACY, UPDATE, ACCESS] {
            for l in list {
                let t = l.2;
                assert!(t.starts_with("ms-settings:") || t.ends_with(".cpl") || t.ends_with(".msc") || t.ends_with(".exe") || t == "windowsdefender:", "{t}");
                assert!(!t.contains(' '));
            }
        }
    }

    #[test]
    fn gopher_page_as_explorer_offers_the_way_back() {
        shell::pretend_explorer();
        let rows = build(P_GOPHER);
        assert!(rows.iter().any(|r| r.act == Act::ToGopher));
        assert!(rows.iter().any(|r| r.act == Act::ShowHelper));
        assert!(!rows.iter().any(|r| r.act == Act::ToExplorer));
    }
}
