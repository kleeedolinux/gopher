//! Tiny string table: English source strings, Portuguese (Brazil) translations.
//! `tr("Copy")` returns the text for the UI language picked at startup.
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
        // app / window
        "Files" => "Arquivos",
        "Open" => "Abrir",
        "Save" => "Salvar",
        "Save As" => "Salvar como",
        "Cancel" => "Cancelar",
        "File name:" => "Nome:",
        "All files" => "Todos os arquivos",
        "Supported files" => "Arquivos compatíveis",
        "files" => "arquivos",
        // places
        "This PC" => "Este Computador",
        "Quick access" => "Acesso rápido",
        "Network" => "Rede",
        "Folders" => "Pastas",
        "Devices and drives" => "Dispositivos e unidades",
        "Local Disk" => "Disco Local",
        "Removable Disk" => "Disco Removível",
        "Network Drive" => "Unidade de Rede",
        "CD Drive" => "Unidade de CD",
        "{} free of {}" => "{} livre(s) de {}",
        "{} free" => "{} livres",
        // columns
        "Name" => "Nome",
        "Date modified" => "Data de modificação",
        "Type" => "Tipo",
        "Size" => "Tamanho",
        "Folder path" => "Caminho da pasta",
        // status
        "{} items" => "{} itens",
        "1 item" => "1 item",
        "{} items selected" => "{} itens selecionados",
        "1 item selected" => "1 item selecionado",
        "Loading..." => "Carregando...",
        "Searching..." => "Pesquisando...",
        "Searching... {} found" => "Pesquisando... {} encontrados",
        "This folder is empty." => "Esta pasta está vazia.",
        "No items match your search." => "Nenhum item corresponde à pesquisa.",
        "Access is denied" => "Acesso negado",
        "The device is not ready" => "O dispositivo não está pronto",
        "The path was not found" => "O caminho não foi encontrado",
        "error {}" => "erro {}",
        "Cannot read this folder: {}" => "Não é possível ler esta pasta: {}",
        // search / address
        "Search {}" => "Pesquisar em {}",
        "Search" => "Pesquisar",
        "Search results in {}" => "Resultados da pesquisa em {}",
        "Clear" => "Limpar",
        "Previous locations" => "Locais anteriores",
        // navigation tooltips
        "Back (Alt+Left)" => "Voltar (Alt+Seta para a Esquerda)",
        "Forward (Alt+Right)" => "Avançar (Alt+Seta para a Direita)",
        "Recent locations" => "Locais recentes",
        "Up (Alt+Up)" => "Acima (Alt+Seta para Cima)",
        "Refresh (F5)" => "Atualizar (F5)",
        // command bar
        "New" => "Novo",
        "Folder" => "Pasta",
        "Text Document" => "Documento de Texto",
        "New folder" => "Nova pasta",
        "New Text Document" => "Novo Documento de Texto",
        "Cut" => "Recortar",
        "Copy" => "Copiar",
        "Paste" => "Colar",
        "Rename" => "Renomear",
        "Delete" => "Excluir",
        "Sort" => "Classificar",
        "View" => "Exibir",
        "More" => "Mais",
        "Cut (Ctrl+X)" => "Recortar (Ctrl+X)",
        "Copy (Ctrl+C)" => "Copiar (Ctrl+C)",
        "Paste (Ctrl+V)" => "Colar (Ctrl+V)",
        "Rename (F2)" => "Renomear (F2)",
        "Delete (Del)" => "Excluir (Del)",
        "New folder (Ctrl+Shift+N)" => "Nova pasta (Ctrl+Shift+N)",
        // menus
        "Extra large icons" => "Ícones extra grandes",
        "Large icons" => "Ícones grandes",
        "Medium icons" => "Ícones médios",
        "Small icons" => "Ícones pequenos",
        "List" => "Lista",
        "Details" => "Detalhes",
        "Preview pane" => "Painel de visualização",
        "Show hidden items" => "Mostrar itens ocultos",
        "Sort by" => "Classificar por",
        "Ascending" => "Crescente",
        "Descending" => "Decrescente",
        "Refresh" => "Atualizar",
        "Select all" => "Selecionar tudo",
        "Select none" => "Limpar seleção",
        "Invert selection" => "Inverter seleção",
        "Open in Terminal" => "Abrir no Terminal",
        "Properties" => "Propriedades",
        "Copy as path" => "Copiar como caminho",
        "Open in new tab" => "Abrir em nova guia",
        "Open in new window" => "Abrir em nova janela",
        "Open file location" => "Abrir local do arquivo",
        "Open with..." => "Abrir com...",
        "Edit" => "Editar",
        "New tab" => "Nova guia",
        "New window" => "Nova janela",
        "Close tab" => "Fechar guia",
        "Close other tabs" => "Fechar outras guias",
        "Reopen closed tab" => "Reabrir guia fechada",
        "Duplicate tab" => "Duplicar guia",
        "Pin to Quick access" => "Fixar no Acesso rápido",
        "Unpin from Quick access" => "Desafixar do Acesso rápido",
        "Expand" => "Expandir",
        "Collapse" => "Recolher",
        "Edit address" => "Editar endereço",
        "Copy address" => "Copiar endereço",
        // preview pane
        "Select a file to preview." => "Selecione um arquivo para visualizar.",
        "Size: {}" => "Tamanho: {}",
        "Modified: {}" => "Modificado em: {}",
        "Created: {}" => "Criado em: {}",
        // messages
        "Cannot open '{}'.\nThe location does not exist or is not accessible." => "Não é possível abrir '{}'.\nO local não existe ou não está acessível.",
        "Cannot create a new item here." => "Não é possível criar um novo item aqui.",
        "A file name can't contain any of these characters:\n\\ / : * ? \" < > |" => "Um nome de arquivo não pode conter nenhum destes caracteres:\n\\ / : * ? \" < > |",
        "The folder for '{}' does not exist." => "A pasta de '{}' não existe.",
        "'{}'\nFile not found." => "'{}'\nArquivo não encontrado.",
        "'{}' already exists.\nDo you want to replace it?" => "'{}' já existe.\nDeseja substituí-lo?",
        // status bar buttons
        "Details view" => "Exibição em detalhes",
        "Large icons view" => "Exibição em ícones grandes",
        "Details view (Ctrl+Shift+6)" => "Detalhes (Ctrl+Shift+6)",
        "Large icons view (Ctrl+Shift+2)" => "Ícones grandes (Ctrl+Shift+2)",
        "New tab (Ctrl+T)" => "Nova guia (Ctrl+T)",
        "Close tab (Ctrl+W)" => "Fechar guia (Ctrl+W)",
        _ => s,
    }
}

/// `tr` with one `{}` placeholder filled in.
pub fn tr1(s: &'static str, a: &str) -> String {
    tr(s).replacen("{}", a, 1)
}

/// `tr` with two `{}` placeholders filled in, in order.
pub fn tr2(s: &'static str, a: &str, b: &str) -> String {
    tr(s).replacen("{}", a, 1).replacen("{}", b, 1)
}
