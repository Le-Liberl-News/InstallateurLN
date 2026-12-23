//! Choosing a game's folder or its discs: the usual dialogs, or Windows XP's (the usual ones appeared
//! with Vista).

use std::path::PathBuf;

pub fn pick(title: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    // LN_XP_FOLDER: to see XP's dialog on a later Windows.
    if win::before_vista() || std::env::var_os("LN_XP_FOLDER").is_some() {
        return win::browse(title);
    }
    rfd::FileDialog::new().set_title(title).pick_folder()
}

/// Files, by their extensions ("iso").
pub fn pick_files(title: &str, kind: &str, extensions: &[&str]) -> Vec<PathBuf> {
    #[cfg(windows)]
    if win::before_vista() || std::env::var_os("LN_XP_FOLDER").is_some() {
        return win::open(title, kind, extensions);
    }
    let both: Vec<String> = extensions.iter().flat_map(|extension| [extension.to_string(), extension.to_uppercase()]).collect();
    rfd::FileDialog::new().set_title(title).add_filter(kind, &both).pick_files().unwrap_or_default()
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    use std::path::PathBuf;

    #[repr(C)]
    struct OsVersion {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }

    #[repr(C)]
    struct BrowseInfo {
        owner: *mut c_void,
        root: *const c_void,
        display_name: *mut u16,
        title: *const u16,
        flags: u32,
        callback: *const c_void,
        param: isize,
        image: i32,
    }

    #[repr(C)]
    struct OpenFileName {
        size: u32,
        owner: *mut c_void,
        instance: *mut c_void,
        filter: *const u16,
        custom_filter: *mut u16,
        custom_filter_length: u32,
        filter_index: u32,
        file: *mut u16,
        file_length: u32,
        file_title: *mut u16,
        file_title_length: u32,
        initial_folder: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        default_extension: *const u16,
        custom_data: isize,
        hook: *const c_void,
        template: *const u16,
        reserved: *mut c_void,
        reserved_too: u32,
        more_flags: u32,
    }

    #[link(name = "comdlg32")]
    unsafe extern "system" {
        fn GetOpenFileNameW(info: *mut OpenFileName) -> i32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersion) -> i32;
    }
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHBrowseForFolderW(info: *mut BrowseInfo) -> *mut c_void;
        fn SHGetPathFromIDListW(list: *const c_void, path: *mut u16) -> i32;
    }
    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoTaskMemFree(memory: *const c_void);
    }

    pub fn before_vista() -> bool {
        let mut version = OsVersion { size: std::mem::size_of::<OsVersion>() as u32, major: 0, minor: 0, build: 0, platform: 0, service_pack: [0; 128] };
        let status = unsafe { RtlGetVersion(&mut version) };
        status == 0 && version.major < 6
    }

    pub fn open(title: &str, kind: &str, extensions: &[&str]) -> Vec<PathBuf> {
        const ALLOW_MULTI_SELECT: u32 = 0x0200;
        const HIDE_READ_ONLY: u32 = 0x0004;
        const NO_CHANGE_DIR: u32 = 0x0008;
        const PATH_MUST_EXIST: u32 = 0x0800;
        const FILE_MUST_EXIST: u32 = 0x1000;
        const EXPLORER: u32 = 0x0008_0000;
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let filter: Vec<u16> = format!("{kind}\0*.{}\0\0", extensions.join(";*.")).encode_utf16().collect();
        let mut path = vec![0u16; 32768];
        // Everything not set below is zero or null: the dialog's defaults.
        let mut info: OpenFileName = unsafe { std::mem::zeroed() };
        info.size = std::mem::size_of::<OpenFileName>() as u32;
        info.filter = filter.as_ptr();
        info.file = path.as_mut_ptr();
        info.file_length = path.len() as u32;
        info.title = title.as_ptr();
        info.flags = HIDE_READ_ONLY | NO_CHANGE_DIR | PATH_MUST_EXIST | FILE_MUST_EXIST | EXPLORER | ALLOW_MULTI_SELECT;
        if unsafe { GetOpenFileNameW(&mut info) } == 0 {
            return Vec::new();
        }
        // One file: its path. Several: their folder, then their names, each ended by a zero.
        let mut parts = path.split(|&unit| unit == 0).take_while(|part| !part.is_empty()).map(|part| PathBuf::from(std::ffi::OsString::from_wide(part)));
        let Some(first) = parts.next() else { return Vec::new() };
        let names: Vec<PathBuf> = parts.collect();
        if names.is_empty() { vec![first] } else { names.iter().map(|name| first.join(name)).collect() }
    }

    pub fn browse(title: &str) -> Option<PathBuf> {
        const RETURN_ONLY_FILE_SYSTEM: u32 = 0x0001;
        const NEW_DIALOG_STYLE: u32 = 0x0040;
        const NO_NEW_FOLDER_BUTTON: u32 = 0x0200;
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let mut name = [0u16; 260];
        let mut info = BrowseInfo {
            owner: std::ptr::null_mut(),
            root: std::ptr::null(),
            display_name: name.as_mut_ptr(),
            title: title.as_ptr(),
            flags: RETURN_ONLY_FILE_SYSTEM | NEW_DIALOG_STYLE | NO_NEW_FOLDER_BUTTON,
            callback: std::ptr::null(),
            param: 0,
            image: 0,
        };
        let list = unsafe { SHBrowseForFolderW(&mut info) };
        if list.is_null() {
            return None;
        }
        let mut path = [0u16; 260];
        let found = unsafe { SHGetPathFromIDListW(list, path.as_mut_ptr()) } != 0;
        unsafe { CoTaskMemFree(list) };
        let length = path.iter().position(|&unit| unit == 0).unwrap_or(path.len());
        (found && length > 0).then(|| PathBuf::from(std::ffi::OsString::from_wide(&path[..length])))
    }
}
