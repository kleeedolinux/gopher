//! Navigation tree: Quick access (pinned folders), This PC (known folders + drives) and, below every
//! folder, its sub-folders - listed lazily on a worker thread when a node is expanded.
use super::*;
use gcore::windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

pub const K_QUICK: u8 = 0;
pub const K_PC: u8 = 1;
pub const K_PIN: u8 = 2;
pub const K_DIR: u8 = 3;
pub const K_DRIVE: u8 = 4;
pub const K_KNOWN: u8 = 5;
pub const K_LINUX: u8 = 6;

const TVI_FIRST_: HTREEITEM = HTREEITEM(-0x0FFFF);

/// Data behind one tree item (owned by the item: freed on TVN_DELETEITEM).
pub struct Node {
    pub id: u32,
    pub path: String,
    pub kind: u8,
    /// Children are in the tree.
    pub loaded: bool,
    /// A worker is listing the children.
    pub loading: bool,
}

pub struct TreeKid {
    pub name: String,
    /// Localized display name when the folder has one ("Usuários" for "Users").
    pub label: String,
    /// System icon index, -1 = plain folder.
    pub icon: i32,
    pub kids: bool,
}

pub struct TreeKids {
    pub id: u32,
    pub kids: Vec<TreeKid>,
}

/// List the sub-folders of `path` on a worker thread; the result arrives as WM_TREEKIDS.
fn spawn_kids(hwnd: HWND, id: u32, path: String, hidden: bool) {
    let hw = hwnd.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let kids = list_dirs(&path, hidden)
            .into_iter()
            .map(|k| {
                let (mut label, mut icon) = (k.name.clone(), -1);
                // Only folders flagged read-only / system can have a custom name or icon (desktop.ini).
                if k.attr & (A_RO | A_SYSTEM) != 0 && k.attr & A_REPARSE == 0 {
                    let (n, i) = shell::name_icon(&join(&path, &k.name));
                    if !n.is_empty() {
                        label = n;
                    }
                    icon = i;
                }
                TreeKid { name: k.name, label, icon, kids: k.kids }
            })
            .collect();
        let b = Box::into_raw(Box::new(TreeKids { id, kids }));
        if PostMessageW(Some(HWND(hw as *mut c_void)), WM_TREEKIDS, WPARAM(0), LPARAM(b as isize)).is_err() {
            drop(Box::from_raw(b));
        }
        CoUninitialize();
    });
}

fn drive_kind_name(kind: u32) -> &'static str {
    match kind {
        DRIVE_REMOVABLE => "Removable Disk",
        DRIVE_REMOTE => "Network Drive",
        DRIVE_CDROM => "CD Drive",
        _ => "Local Disk",
    }
}

impl App {
    pub unsafe fn tree_create(&mut self) {
        let style = WS_VISIBLE.0 | WS_TABSTOP.0 | TVS_HASBUTTONS | TVS_SHOWSELALWAYS | TVS_FULLROWSELECT | TVS_TRACKSELECT | TVS_INFOTIP;
        self.tree = self.child("SysTreeView32", "", style, WINDOW_EX_STYLE(0), ID_TREE);
        let ex = TVS_EX_DOUBLEBUFFER | TVS_EX_AUTOHSCROLL;
        sm(self.tree, TVM_SETEXTENDEDSTYLE, ex as usize, ex as isize);
    }

    // ---------- places: pins, known folders, drives ----------

    /// Names and icons of the fixed places. Called once at startup.
    pub unsafe fn places_load(&mut self) {
        let (name, icon) = shell::virtual_folder("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
        self.pc_name = if name.is_empty() { tr("This PC").to_string() } else { name };
        self.pc_icon = icon;
        // The blue star of Quick access (imageres.dll, resource 1024).
        let star = w("imageres.dll");
        self.quick_icon = Shell_GetCachedImageIndexW(pcw(&star), -1024, 0);
        if self.quick_icon < 0 {
            self.quick_icon = self.folder_icon;
        }
        self.net_icon = shell::virtual_folder("::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}").1;
        if self.net_icon < 0 {
            self.net_icon = self.folder_icon;
        }
        let ids = [&FOLDERID_Desktop, &FOLDERID_Documents, &FOLDERID_Downloads, &FOLDERID_Pictures, &FOLDERID_Music, &FOLDERID_Videos];
        self.known.clear();
        for id in ids {
            let p = shell::known_folder(id);
            if p.is_empty() || attrs(&p).is_none() {
                continue;
            }
            let (n, i) = shell::name_icon(&p);
            let name = if n.is_empty() { leaf(&p).to_string() } else { n };
            self.known.push((p, name, if i >= 0 { i } else { self.folder_icon }));
        }
        // Pinned folders; the first run seeds them like Explorer does.
        match settings::get_str("Pins") {
            Some(s) => self.pins = s.split('|').filter(|p| !p.trim().is_empty()).map(String::from).collect(),
            None => {
                self.pins = self.known.iter().take(4).map(|k| k.0.clone()).collect();
                self.pins_save();
            }
        }
        self.known.sort_by(|a, b| {
            let (x, y) = (w(&a.1), w(&b.1));
            StrCmpLogicalW(pcw(&x), pcw(&y)).cmp(&0)
        });
        self.drives_scan();
    }

    fn pins_save(&self) {
        if !self.test {
            settings::set_str("Pins", &self.pins.join("|"));
        }
    }

    pub fn is_pinned(&self, p: &str) -> bool {
        self.pins.iter().any(|q| eq_ci(q, p))
    }

    pub unsafe fn pin(&mut self, p: &str) {
        if !self.is_pinned(p) && !is_pc(p) && !p.is_empty() {
            self.pins.push(p.to_string());
            self.pins_save();
            self.tree_pins();
        }
    }

    pub unsafe fn unpin(&mut self, p: &str) {
        self.pins.retain(|q| !eq_ci(q, p));
        self.pins_save();
        self.tree_pins();
    }

    /// Read the drive list. Local drives are asked for label and space right away; slow kinds
    /// (network, CD, floppy) get a generic label now and are resolved on a worker thread.
    unsafe fn drives_scan(&mut self) {
        let mut v = Vec::new();
        let mut slow = Vec::new();
        for (root, kind) in drive_roots() {
            let mut d = Drive { root: root.clone(), kind, icon: -1, ..Default::default() };
            if drive_is_quick(&root, kind) {
                let (n, i) = shell::name_icon(&root);
                d.label = n;
                d.icon = i;
                if let Some((t, f)) = disk_space(&root) {
                    d.total = t;
                    d.free = f;
                }
            } else {
                if let Some(old) = self.drives.iter().find(|o| o.root == root && o.kind == kind) {
                    d = old.clone();
                }
                slow.push(d.clone());
            }
            if d.label.is_empty() {
                d.label = format!("{} ({})", tr(drive_kind_name(kind)), root.trim_end_matches('\\'));
            }
            if d.icon < 0 {
                d.icon = shell::icon_index(&root, false);
            }
            v.push(d);
        }
        self.drives = v;
        if !slow.is_empty() {
            let hw = self.hwnd.0 as isize;
            std::thread::spawn(move || {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                for d in slow.iter_mut() {
                    let (n, i) = shell::name_icon(&d.root);
                    if !n.is_empty() {
                        d.label = n;
                    }
                    if i >= 0 {
                        d.icon = i;
                    }
                    if let Some((t, f)) = disk_space(&d.root) {
                        d.total = t;
                        d.free = f;
                    }
                }
                let b = Box::into_raw(Box::new(slow));
                if PostMessageW(Some(HWND(hw as *mut c_void)), WM_DRIVES, WPARAM(0), LPARAM(b as isize)).is_err() {
                    drop(Box::from_raw(b));
                }
                CoUninitialize();
            });
        }
    }

    /// Slow drives answered.
    pub unsafe fn on_drives(&mut self, v: Box<Vec<Drive>>) {
        let mut changed = false;
        for n in v.iter() {
            if let Some(d) = self.drives.iter_mut().find(|d| d.root == n.root) {
                if !n.label.is_empty() && (d.label != n.label || d.icon != n.icon || d.total != n.total || d.free != n.free) {
                    d.label = n.label.clone();
                    d.icon = n.icon;
                    d.total = n.total;
                    d.free = n.free;
                    changed = true;
                }
            }
        }
        if changed {
            self.tree_drives();
            if is_pc(&self.t.path) {
                self.home_build();
            }
        }
    }

    /// F5 / a device arrived or left: re-read drives and refresh what shows them.
    pub unsafe fn places_refresh(&mut self) {
        self.drives_scan();
        self.tree_drives();
        if is_pc(&self.t.path) {
            self.home_build();
            self.update_status();
        }
        let _ = InvalidateRect(Some(self.tree), None, false);
    }

    // ---------- items ----------

    unsafe fn node<'a>(&self, item: HTREEITEM) -> Option<&'a mut Node> {
        if item.0 == 0 {
            return None;
        }
        let mut it = TVITEMW { mask: TVIF_PARAM | TVIF_HANDLE, hItem: item, ..Default::default() };
        if sm(self.tree, TVM_GETITEMW, 0, &mut it as *mut _ as isize) == 0 {
            return None;
        }
        (it.lParam.0 as *mut Node).as_mut()
    }

    unsafe fn next(&self, flag: u32, item: HTREEITEM) -> HTREEITEM {
        HTREEITEM(sm(self.tree, TVM_GETNEXTITEM, flag as usize, item.0))
    }

    unsafe fn children(&self, parent: HTREEITEM) -> Vec<HTREEITEM> {
        let mut v = Vec::new();
        let mut c = self.next(TVGN_CHILD, parent);
        while c.0 != 0 {
            v.push(c);
            c = self.next(TVGN_NEXT, c);
        }
        v
    }

    unsafe fn tree_add(&mut self, parent: HTREEITEM, after: HTREEITEM, text: &str, path: &str, kind: u8, icon: i32, kids: bool) -> HTREEITEM {
        self.tnext += 1;
        let id = self.tnext;
        let node = Box::into_raw(Box::new(Node { id, path: path.to_string(), kind, loaded: false, loading: false }));
        let mut t = w(text);
        let mut ins = TVINSERTSTRUCTW { hParent: parent, hInsertAfter: after, ..Default::default() };
        ins.Anonymous.itemex = TVITEMEXW {
            mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_PARAM | TVIF_CHILDREN,
            pszText: PWSTR(t.as_mut_ptr()),
            iImage: icon,
            iSelectedImage: icon,
            cChildren: TVITEMEXW_CHILDREN(kids as i32),
            lParam: LPARAM(node as isize),
            ..Default::default()
        };
        let h = HTREEITEM(sm(self.tree, TVM_INSERTITEMW, 0, &ins as *const _ as isize));
        if h.0 == 0 {
            drop(Box::from_raw(node));
        } else {
            self.tnodes.insert(id, h.0);
        }
        h
    }

    unsafe fn set_kids(&self, item: HTREEITEM, kids: bool) {
        let it = TVITEMW { mask: TVIF_CHILDREN | TVIF_HANDLE, hItem: item, cChildren: TVITEMEXW_CHILDREN(kids as i32), ..Default::default() };
        sm(self.tree, TVM_SETITEMW, 0, &it as *const _ as isize);
    }

    unsafe fn expand(&self, item: HTREEITEM) {
        sm(self.tree, TVM_EXPAND, TVE_EXPAND.0 as usize, item.0);
    }

    /// Label and icon of a pinned folder, without touching slow locations.
    unsafe fn pin_label(&self, path: &str) -> (String, i32) {
        let local = self.drives.iter().any(|d| is_under(path, &d.root) && drive_is_quick(&d.root, d.kind));
        if local {
            let (n, i) = shell::name_icon(path);
            if !n.is_empty() {
                return (n, if i >= 0 { i } else { self.folder_icon });
            }
        }
        (leaf(path).to_string(), self.folder_icon)
    }

    /// Build the root structure (once).
    pub unsafe fn tree_build(&mut self) {
        sm(self.tree, WM_SETREDRAW, 0, 0);
        self.t_quick = self.tree_add(TVI_ROOT, TVI_LAST, tr("Quick access"), "", K_QUICK, self.quick_icon, true);
        if let Some(n) = self.node(self.t_quick) {
            n.loaded = true;
        }
        let name = self.pc_name.clone();
        self.t_pc = self.tree_add(TVI_ROOT, TVI_LAST, &name, PC, K_PC, self.pc_icon, true);
        if let Some(n) = self.node(self.t_pc) {
            n.loaded = true;
        }
        for (p, name, icon) in self.known.clone() {
            self.tree_add(self.t_pc, TVI_LAST, &name, &p, K_KNOWN, icon, true);
        }
        let distros = settings::wsl_distros();
        if !distros.is_empty() {
            let lx = self.tree_add(TVI_ROOT, TVI_LAST, "Linux", "", K_LINUX, self.net_icon, true);
            if let Some(n) = self.node(lx) {
                n.loaded = true;
            }
            for d in distros {
                self.tree_add(lx, TVI_LAST, &d, &format!("\\\\wsl$\\{d}"), K_DIR, self.folder_icon, true);
            }
        }
        sm(self.tree, WM_SETREDRAW, 1, 0);
        self.tree_pins();
        self.tree_drives();
        self.expand(self.t_pc);
    }

    /// (Re)create the items under Quick access.
    unsafe fn tree_pins(&mut self) {
        sm(self.tree, WM_SETREDRAW, 0, 0);
        for c in self.children(self.t_quick) {
            sm(self.tree, TVM_DELETEITEM, 0, c.0);
        }
        for p in self.pins.clone() {
            let (name, icon) = self.pin_label(&p);
            self.tree_add(self.t_quick, TVI_LAST, &name, &p, K_PIN, icon, true);
        }
        self.set_kids(self.t_quick, !self.pins.is_empty());
        self.expand(self.t_quick);
        sm(self.tree, WM_SETREDRAW, 1, 0);
        let _ = InvalidateRect(Some(self.tree), None, true);
        if !self.t.path.is_empty() {
            self.tree_sync();
        }
    }

    /// Bring the drive items under This PC in line with `self.drives`.
    unsafe fn tree_drives(&mut self) {
        let have: Vec<(HTREEITEM, String)> = self.children(self.t_pc).into_iter().filter_map(|c| self.node(c).filter(|n| n.kind == K_DRIVE).map(|n| (c, n.path.clone()))).collect();
        let same = have.len() == self.drives.len() && have.iter().zip(&self.drives).all(|(h, d)| h.1 == d.root);
        if same {
            // Same drives: only labels and icons may have changed.
            for ((item, _), d) in have.iter().zip(&self.drives) {
                let mut t = w(&d.label);
                let it = TVITEMW { mask: TVIF_TEXT | TVIF_IMAGE | TVIF_SELECTEDIMAGE | TVIF_HANDLE, hItem: *item, pszText: PWSTR(t.as_mut_ptr()), iImage: d.icon, iSelectedImage: d.icon, ..Default::default() };
                sm(self.tree, TVM_SETITEMW, 0, &it as *const _ as isize);
            }
            return;
        }
        sm(self.tree, WM_SETREDRAW, 0, 0);
        for (item, _) in have {
            sm(self.tree, TVM_DELETEITEM, 0, item.0);
        }
        for d in self.drives.clone() {
            self.tree_add(self.t_pc, TVI_LAST, &d.label, &d.root, K_DRIVE, d.icon, true);
        }
        sm(self.tree, WM_SETREDRAW, 1, 0);
        let _ = InvalidateRect(Some(self.tree), None, true);
        if !self.t.path.is_empty() {
            self.tree_sync();
        }
    }

    // ---------- lazy children ----------

    unsafe fn tree_load(&mut self, item: HTREEITEM) {
        let hidden = self.show_hidden;
        if let Some(n) = self.node(item) {
            if !n.loaded && !n.loading && !n.path.is_empty() {
                n.loading = true;
                spawn_kids(self.hwnd, n.id, n.path.clone(), hidden);
            }
        }
    }

    /// A worker listed the sub-folders of a node.
    pub unsafe fn on_tree_kids(&mut self, k: Box<TreeKids>) {
        let Some(&h) = self.tnodes.get(&k.id) else { return };
        let item = HTREEITEM(h);
        let Some(n) = self.node(item) else { return };
        if !n.loading {
            return;
        }
        n.loading = false;
        n.loaded = true;
        let base = n.path.clone();
        sm(self.tree, WM_SETREDRAW, 0, 0);
        for kid in &k.kids {
            let icon = if kid.icon >= 0 { kid.icon } else { self.folder_icon };
            self.tree_add(item, TVI_LAST, &kid.label, &join(&base, &kid.name), K_DIR, icon, kid.kids);
        }
        sm(self.tree, WM_SETREDRAW, 1, 0);
        if k.kids.is_empty() {
            self.set_kids(item, false);
        } else {
            self.expand(item);
        }
        let _ = InvalidateRect(Some(self.tree), None, false);
        if self.tree_want {
            self.tree_sync();
        }
        let pending = std::mem::take(&mut self.tree_key);
        if !pending.is_empty() {
            self.tree_expand_path(&pending);
        }
    }

    /// A collapsed folder forgets its children: memory stays proportional to what is open,
    /// and the next expand shows the folder as it is then.
    pub unsafe fn tree_reset(&mut self, item: HTREEITEM) {
        if !self.tnodes.values().any(|&h| h == item.0) {
            return;
        }
        let Some(n) = self.node(item) else { return };
        if !matches!(n.kind, K_PIN | K_DIR | K_DRIVE | K_KNOWN) {
            return;
        }
        let state = sm(self.tree, TVM_GETITEMSTATE, item.0 as usize, TVIS_EXPANDED.0 as isize) as u32;
        if state & TVIS_EXPANDED.0 != 0 {
            return; // expanded again in the meantime
        }
        sm(self.tree, TVM_EXPAND, (TVE_COLLAPSE.0 | TVE_COLLAPSERESET.0) as usize, item.0);
        n.loaded = false;
        n.loading = false;
        self.set_kids(item, true);
    }

    // ---------- selection follows the current folder ----------

    /// Child of `parent` that is `target` or contains it (the deepest such child).
    unsafe fn child_for(&self, parent: HTREEITEM, target: &str, exact: bool) -> HTREEITEM {
        let mut best = (HTREEITEM(0), 0usize);
        for c in self.children(parent) {
            if let Some(n) = self.node(c) {
                let hit = if exact { eq_ci(&n.path, target) } else { is_under(target, &n.path) };
                if !n.path.is_empty() && !is_pc(&n.path) && hit && n.path.len() >= best.1 {
                    best = (c, n.path.len());
                }
            }
        }
        best.0
    }

    unsafe fn tree_select(&self, item: HTREEITEM) {
        if self.next(TVGN_CARET, HTREEITEM(0)) != item {
            sm(self.tree, TVM_SELECTITEM, TVGN_CARET as usize, item.0);
        }
        if item.0 != 0 {
            sm(self.tree, TVM_ENSUREVISIBLE, 0, item.0);
        }
    }

    /// Select the node of the current folder, expanding the way down to it (asynchronously, level by level).
    pub unsafe fn tree_sync(&mut self) {
        self.tree_want = false;
        let target = self.t.path.clone();
        if is_pc(&target) {
            self.tree_select(self.t_pc);
            return;
        }
        let cur = self.next(TVGN_CARET, HTREEITEM(0));
        if self.node(cur).is_some_and(|n| eq_ci(&n.path, &target)) {
            sm(self.tree, TVM_ENSUREVISIBLE, 0, cur.0);
            return;
        }
        // Stay in the branch the selection is in (a pinned folder's subtree, say) when it holds the target.
        let mut start = HTREEITEM(0);
        let mut it = cur;
        while it.0 != 0 {
            if self.node(it).is_some_and(|n| !n.path.is_empty() && !is_pc(&n.path) && is_under(&target, &n.path)) {
                start = it;
                break;
            }
            it = self.next(TVGN_PARENT, it);
        }
        if start.0 == 0 {
            start = self.child_for(self.t_quick, &target, true);
        }
        if start.0 == 0 {
            start = self.child_for(self.t_pc, &target, false);
        }
        if start.0 == 0 {
            // WSL distributions hang under the third root.
            let mut root = self.next(TVGN_ROOT, HTREEITEM(0));
            while root.0 != 0 && start.0 == 0 {
                if self.node(root).is_some_and(|n| n.kind == K_LINUX) {
                    start = self.child_for(root, &target, false);
                }
                root = self.next(TVGN_NEXT, root);
            }
        }
        if start.0 == 0 {
            sm(self.tree, TVM_SELECTITEM, TVGN_CARET as usize, 0);
            return;
        }
        let mut it = start;
        loop {
            let Some(n) = self.node(it) else { break };
            if eq_ci(&n.path, &target) {
                break;
            }
            if !n.loaded {
                // Continue when the children arrive (on_tree_kids calls back).
                self.tree_want = true;
                self.tree_load(it);
                break;
            }
            self.expand(it);
            let c = self.child_for(it, &target, false);
            if c.0 == 0 {
                break;
            }
            it = c;
        }
        self.tree_select(it);
    }

    /// The current folder was (re)listed: keep its node's children in step with the folders it really has.
    pub unsafe fn tree_reconcile(&mut self) {
        let cur = self.next(TVGN_CARET, HTREEITEM(0));
        let Some(n) = self.node(cur) else { return };
        if !eq_ci(&n.path, &self.t.shown) || self.t.smode || n.loading {
            return;
        }
        let hidden = self.show_hidden;
        let mut dirs: Vec<String> = Vec::new();
        for (i, e) in self.t.entries.iter().enumerate() {
            if !e.is_dir() {
                break; // folders come first
            }
            if hidden || e.attr & A_HIDDEN == 0 {
                dirs.push(String::from_utf16_lossy(self.name_w(i)));
            }
            if dirs.len() > 3000 {
                return;
            }
        }
        if !n.loaded {
            self.set_kids(cur, !dirs.is_empty());
            return;
        }
        let have: Vec<(HTREEITEM, String)> = self.children(cur).into_iter().filter_map(|c| self.node(c).map(|n| (c, leaf(&n.path).to_lowercase()))).collect();
        let want: HashSet<String> = dirs.iter().map(|d| d.to_lowercase()).collect();
        let mut map: HashMap<String, HTREEITEM> = HashMap::new();
        for (c, name) in have {
            if want.contains(&name) {
                map.insert(name, c);
            } else {
                sm(self.tree, TVM_DELETEITEM, 0, c.0);
            }
        }
        let base = self.t.shown.clone();
        let (mut prev, mut added) = (TVI_FIRST_, 0);
        for d in &dirs {
            match map.get(&d.to_lowercase()) {
                Some(&c) => prev = c,
                None => {
                    let path = join(&base, d);
                    let kids = added >= 8 || has_subdir(&path, hidden);
                    prev = self.tree_add(cur, prev, d, &path, K_DIR, self.folder_icon, kids);
                    added += 1;
                }
            }
        }
        if dirs.is_empty() {
            self.set_kids(cur, false);
        }
    }

    // ---------- interaction ----------

    /// Navigate to the selected node.
    pub unsafe fn tree_go_selected(&mut self) {
        let cur = self.next(TVGN_CARET, HTREEITEM(0));
        let Some(path) = self.node(cur).map(|n| n.path.clone()) else { return };
        if path.is_empty() || (eq_ci(&path, &self.t.path) && !self.t.smode) {
            return;
        }
        if !self.go(&path, true) {
            self.tree_sync();
        }
    }

    unsafe fn item_at(&self, pt: POINT) -> (HTREEITEM, u32) {
        let mut ht = TVHITTESTINFO { pt, ..Default::default() };
        sm(self.tree, TVM_HITTEST, 0, &mut ht as *mut _ as isize);
        (ht.hItem, ht.flags.0)
    }

    /// Path of the node under a client point ("" for none / section headers).
    pub unsafe fn tree_path_at(&self, pt: POINT) -> String {
        let (item, _) = self.item_at(pt);
        self.node(item).map(|n| n.path.clone()).filter(|p| !is_pc(p)).unwrap_or_default()
    }

    /// Node under a screen point, for drag and drop: (item, path, is the Quick access header or a pin).
    pub unsafe fn tree_drop_at(&self, screen: POINT) -> (HTREEITEM, String, bool) {
        let mut pt = screen;
        let _ = ScreenToClient(self.tree, &mut pt);
        let (item, _) = self.item_at(pt);
        match self.node(item) {
            Some(n) if n.kind == K_QUICK => (item, String::new(), true),
            Some(n) if !n.path.is_empty() && !is_pc(&n.path) => (item, n.path.clone(), false),
            _ => (HTREEITEM(0), String::new(), false),
        }
    }

    pub unsafe fn tree_hilite(&self, item: HTREEITEM) {
        sm(self.tree, TVM_SELECTITEM, TVGN_DROPHILITE as usize, item.0);
    }

    pub unsafe fn tree_selected_path(&self) -> String {
        self.node(self.next(TVGN_CARET, HTREEITEM(0))).map(|n| n.path.clone()).unwrap_or_default()
    }

    /// Test hook: select the node of `path` and navigate, as a click on it does.
    pub unsafe fn tree_click_path(&mut self, path: &str) {
        let found = self.tnodes.values().map(|&h| HTREEITEM(h)).find(|&h| self.node(h).is_some_and(|n| eq_ci(&n.path, path)));
        if let Some(item) = found {
            sm(self.tree, TVM_SELECTITEM, TVGN_CARET as usize, item.0);
            self.tree_go_selected();
        }
    }

    /// Test switch `--expand <path>`: expand the node of `path` (waits for it to appear).
    pub unsafe fn tree_expand_path(&mut self, path: &str) {
        let found = self.tnodes.values().map(|&h| HTREEITEM(h)).find(|&h| self.node(h).is_some_and(|n| eq_ci(&n.path, path) && n.kind != K_PIN));
        match found {
            Some(item) => {
                self.expand(item);
            }
            None => self.tree_key = path.to_string(),
        }
    }

    unsafe fn tree_draw(&self, lp: LPARAM) -> LRESULT {
        let cd = &*(lp.0 as *const NMTVCUSTOMDRAW);
        match cd.nmcd.dwDrawStage.0 {
            1 => LRESULT(0x20),       // CDDS_PREPAINT -> CDRF_NOTIFYITEMDRAW
            0x10001 => LRESULT(0x10), // CDDS_ITEMPREPAINT -> CDRF_NOTIFYPOSTPAINT
            0x10002 => {
                let Some(n) = (cd.nmcd.lItemlParam.0 as *const Node).as_ref() else { return LRESULT(0) };
                if n.kind != K_PIN && n.kind != K_DRIVE {
                    return LRESULT(0);
                }
                let (dc, rc, p) = (cd.nmcd.hdc, cd.nmcd.rc, self.pal);
                // Where the label ends: extras are drawn only in the free space right of it.
                let mut tr_ = RECT::default();
                *(&mut tr_ as *mut RECT as *mut isize) = cd.nmcd.dwItemSpec as isize;
                sm(self.tree, TVM_GETITEMRECT, 1, &mut tr_ as *mut _ as isize);
                let right = gcore::client(self.tree).right;
                let cy = (rc.top + rc.bottom) / 2;
                if n.kind == K_PIN {
                    let gr = rect(right - self.s(26), rc.top, right - self.s(6), rc.bottom);
                    if tr_.right + self.s(4) < gr.left {
                        theme::glyph(dc, self.ifont_s, "\u{E718}", &gr, p.dim);
                    }
                } else if let Some(d) = self.drives.iter().find(|d| d.root == n.path).filter(|d| d.total > 0) {
                    // Thin capacity gauge.
                    let br = rect(right - self.s(8 + 38), cy - self.s(2), right - self.s(8), cy + self.s(2));
                    if tr_.right + self.s(6) < br.left {
                        let used = (d.total - d.free.min(d.total)) as f64 / d.total as f64;
                        gcore::fill(dc, &br, p.bar_bg);
                        let fill = rect(br.left, br.top, br.left + ((br.right - br.left) as f64 * used) as i32, br.bottom);
                        gcore::fill(dc, &fill, if used > 0.9 { p.bar_full } else { p.bar_fill });
                    }
                }
                LRESULT(0)
            }
            _ => LRESULT(0),
        }
    }

    pub unsafe fn tree_notify(&mut self, code: u32, lp: LPARAM) -> LRESULT {
        match code {
            NM_CUSTOMDRAW => return self.tree_draw(lp),
            TVN_ITEMEXPANDINGW => {
                let nm = &*(lp.0 as *const NMTREEVIEWW);
                if nm.action == TVE_EXPAND {
                    if let Some(n) = (nm.itemNew.lParam.0 as *mut Node).as_mut() {
                        if !n.loaded {
                            self.tree_load(nm.itemNew.hItem);
                            return LRESULT(1); // not yet: expanded when the children arrive
                        }
                    }
                }
            }
            TVN_ITEMEXPANDEDW => {
                let nm = &*(lp.0 as *const NMTREEVIEWW);
                if nm.action == TVE_COLLAPSE {
                    let _ = PostMessageW(Some(self.hwnd), WM_TREERESET, WPARAM(0), LPARAM(nm.itemNew.hItem.0));
                }
            }
            TVN_SELCHANGEDW => {
                let nm = &*(lp.0 as *const NMTREEVIEWW);
                if nm.action == TVC_BYMOUSE {
                    self.tree_go_selected();
                } else if nm.action == TVC_BYKEYBOARD {
                    // Arrowing through the tree should not load every folder on the way.
                    SetTimer(Some(self.hwnd), T_TREESEL, 400, None);
                }
            }
            TVN_DELETEITEMW => {
                let nm = &*(lp.0 as *const NMTREEVIEWW);
                let p = nm.itemOld.lParam.0 as *mut Node;
                if !p.is_null() {
                    let n = Box::from_raw(p);
                    self.tnodes.remove(&n.id);
                }
            }
            TVN_GETINFOTIPW => {
                let tip = &mut *(lp.0 as *mut NMTVGETINFOTIPW);
                if let Some(n) = (tip.lParam.0 as *const Node).as_ref() {
                    let text = match self.drives.iter().find(|d| n.kind == K_DRIVE && d.root == n.path) {
                        Some(d) if d.total > 0 => i18n::tr2("{} free of {}", &fmt_bytes(d.free), &fmt_bytes(d.total)),
                        _ if is_pc(&n.path) => String::new(),
                        _ => n.path.clone(),
                    };
                    if !tip.pszText.is_null() && tip.cchTextMax > 1 {
                        let wt: Vec<u16> = text.encode_utf16().take(tip.cchTextMax as usize - 1).collect();
                        std::ptr::copy_nonoverlapping(wt.as_ptr(), tip.pszText.0, wt.len());
                        *tip.pszText.0.add(wt.len()) = 0;
                    }
                }
            }
            TVN_BEGINDRAGW | TVN_BEGINRDRAGW => {
                let nm = &*(lp.0 as *const NMTREEVIEWW);
                if let Some(n) = (nm.itemNew.lParam.0 as *const Node).as_ref() {
                    if !n.path.is_empty() && !is_pc(&n.path) && n.kind != K_DRIVE {
                        let p = n.path.clone();
                        dnd::drag_out(self, vec![p]);
                    }
                }
            }
            NM_CLICK => {
                // Clicking the node that is already selected navigates back to it.
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(self.tree, &mut pt);
                let (item, flags) = self.item_at(pt);
                if item.0 != 0 && flags & TVHT_ONITEMBUTTON.0 == 0 && item == self.next(TVGN_CARET, HTREEITEM(0)) {
                    self.tree_go_selected();
                }
            }
            NM_RCLICK => {
                let mut screen = POINT::default();
                let _ = GetCursorPos(&mut screen);
                let mut pt = screen;
                let _ = ScreenToClient(self.tree, &mut pt);
                let (item, _) = self.item_at(pt);
                let path = self.node(item).map(|n| n.path.clone()).unwrap_or_default();
                if !path.is_empty() && !is_pc(&path) {
                    self.tree_hilite(item);
                    self.item_menu(&[path], screen.x, screen.y, true);
                    self.tree_hilite(HTREEITEM(0));
                }
                return LRESULT(1);
            }
            _ => {}
        }
        LRESULT(0)
    }
}
