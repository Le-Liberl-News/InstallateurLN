//! Choosing a game's folder: the usual dialog, or Windows XP's "Browse for folder" (the usual one
//! appeared with Vista).

use std::path::PathBuf;

pub fn pick(title: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    // LN_XP_FOLDER: to see XP's dialog on a later Windows.
    if win::before_vista() || std::env::var_os("LN_XP_FOLDER").is_some() {
        return win::browse(title);
    }
    rfd::FileDialog::new().set_title(title).pick_folder()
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
