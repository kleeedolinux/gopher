//! Tags (title / artist / album) from the Media Foundation metadata of the opened item,
//! and cover art through the shell thumbnail of the file. Only used for audio.
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Media::MediaFoundation::IMFPMediaItem;
use gcore::windows::Win32::System::Com::CoTaskMemFree;
use gcore::windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use gcore::windows::Win32::System::Variant::VT_EMPTY;
use gcore::windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use gcore::windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY};
use gcore::{pcw, w};

const fn key(fmtid: u128, pid: u32) -> PROPERTYKEY {
    PROPERTYKEY { fmtid: gcore::windows::core::GUID::from_u128(fmtid), pid }
}
const PKEY_TITLE: PROPERTYKEY = key(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9, 2);
const PKEY_AUTHOR: PROPERTYKEY = key(0xf29f85e0_4ff9_1068_ab91_08002b27b3d9, 4);
const PKEY_MUSIC_ARTIST: PROPERTYKEY = key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 2);
const PKEY_MUSIC_ALBUM: PROPERTYKEY = key(0x56a3372e_ce9c_11d2_9f0e_006097c686f6, 4);

#[derive(Default)]
pub struct Meta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover: HBITMAP,
}

impl Meta {
    pub fn clear(&mut self) {
        if !self.cover.is_invalid() {
            unsafe {
                let _ = DeleteObject(self.cover.into());
            }
        }
        *self = Meta::default();
    }
}

unsafe fn prop(store: &IPropertyStore, k: &PROPERTYKEY) -> String {
    let Ok(v) = store.GetValue(k) else { return String::new() };
    if v.Anonymous.Anonymous.vt == VT_EMPTY {
        return String::new();
    }
    let Ok(p) = PropVariantToStringAlloc(&v) else { return String::new() };
    let s = gcore::from_pw(p.0);
    CoTaskMemFree(Some(p.0 as *const _));
    s.trim().to_string()
}

/// `cover_px` = 0 skips the cover lookup.
pub unsafe fn read(item: &IMFPMediaItem, path: &str, cover_px: i32) -> Meta {
    let mut m = Meta::default();
    if let Ok(store) = item.GetMetadata() {
        m.title = prop(&store, &PKEY_TITLE);
        m.artist = prop(&store, &PKEY_MUSIC_ARTIST);
        if m.artist.is_empty() {
            m.artist = prop(&store, &PKEY_AUTHOR);
        }
        m.album = prop(&store, &PKEY_MUSIC_ALBUM);
    }
    if cover_px > 0 {
        let p = w(path);
        if let Ok(f) = SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(pcw(&p), None) {
            // THUMBNAILONLY: embedded art or nothing - never the generic file-type icon.
            if let Ok(b) = f.GetImage(SIZE { cx: cover_px, cy: cover_px }, SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK) {
                m.cover = b;
            }
        }
    }
    m
}

/// Draw `bmp` scaled to fit inside `r`, centred, keeping its aspect ratio.
pub unsafe fn draw_cover(dc: HDC, bmp: HBITMAP, r: &RECT) -> bool {
    let mut bm = BITMAP::default();
    if GetObjectW(bmp.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut BITMAP as *mut _)) == 0
        || bm.bmWidth <= 0
        || bm.bmHeight <= 0
    {
        return false;
    }
    let (bw, bh) = (r.right - r.left, r.bottom - r.top);
    let (mut dw, mut dh) = (bw, bm.bmHeight * bw / bm.bmWidth);
    if dh > bh {
        dh = bh;
        dw = bm.bmWidth * bh / bm.bmHeight;
    }
    let mem = CreateCompatibleDC(Some(dc));
    let old = SelectObject(mem, bmp.into());
    SetStretchBltMode(dc, HALFTONE);
    let _ = SetBrushOrgEx(dc, 0, 0, None);
    let _ = StretchBlt(dc, r.left + (bw - dw) / 2, r.top + (bh - dh) / 2, dw, dh, Some(mem), 0, 0, bm.bmWidth, bm.bmHeight, SRCCOPY);
    SelectObject(mem, old);
    let _ = DeleteDC(mem);
    true
}
