//! Windows shell dialogs run on the session thread. Resolve the owner on
//! Slint's UI thread, including secondary windows, never the foreground app.
use anyhow::Result;
use std::{
    cell::Cell,
    path::{Path, PathBuf},
};

thread_local! {static UI_THREAD: Cell<u32> = const {Cell::new(0)};}
pub fn attach_desktop(thread: u32) {
    UI_THREAD.set(thread);
}
pub fn interactive() -> bool {
    UI_THREAD.get() != 0
}
pub fn thread_id() -> u32 {
    #[cfg(windows)]
    unsafe {
        windows_sys::Win32::System::Threading::GetCurrentThreadId()
    }
    #[cfg(not(windows))]
    {
        1
    }
}

#[cfg(windows)]
pub(crate) fn owner() -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::GetActiveWindow, WindowsAndMessaging::*,
    };
    let id = UI_THREAD.get();
    // Built-in tools call dialogs directly on their own UI thread.
    unsafe {
        if id == 0 {
            return GetActiveWindow();
        }
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if GetGUIThreadInfo(id, &mut info) != 0 {
            return info.hwndActive;
        }
    }
    std::ptr::null_mut()
}

#[derive(Clone, Copy)]
pub(crate) enum Picker<'a> {
    Folder,
    Open,
    Save(&'a Path),
    PictureReport,
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::{
        core::{w, HSTRING, PWSTR},
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::*,
            UI::{
                Shell::{Common::COMDLG_FILTERSPEC, *},
                WindowsAndMessaging::SW_SHOWNORMAL,
            },
        },
    };

    pub(crate) struct Apartment;
    impl Apartment {
        pub fn new() -> Result<Self> {
            unsafe {
                CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            }
            Ok(Self)
        }
    }
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    // The shell returns a null-terminated string allocated with CoTaskMemAlloc.
    pub(crate) unsafe fn take_path(raw: PWSTR) -> PathBuf {
        let name = OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.as_ptr().cast()));
        name.into()
    }
    fn parent() -> Option<HWND> {
        let handle = owner();
        (!handle.is_null()).then_some(HWND(handle))
    }
    pub fn open(target: &std::ffi::OsStr) -> Result<()> {
        let _apartment = Apartment::new()?;
        let result = unsafe {
            ShellExecuteW(
                parent(),
                w!("open"),
                &HSTRING::from(target),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        anyhow::ensure!(
            result.0 as isize > 32,
            "无法打开 {}（系统错误 {}）",
            target.to_string_lossy(),
            result.0 as isize
        );
        Ok(())
    }
    pub(crate) fn pick(mode: Picker<'_>) -> Result<Option<PathBuf>> {
        let _apartment = Apartment::new()?;
        let save = match mode {
            Picker::Save(path) => Some(path),
            Picker::PictureReport => Some(Path::new("图片处理清单.json")),
            _ => None,
        };
        // Keep the COM apartment and all filter strings alive through Show.
        unsafe {
            let class = if save.is_some() {
                FileSaveDialog
            } else {
                FileOpenDialog
            };
            let dialog: IFileDialog = CoCreateInstance(&class, None, CLSCTX_INPROC_SERVER)?;
            let mut flags =
                dialog.GetOptions()? | FOS_NOCHANGEDIR | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST;
            if matches!(mode, Picker::Folder) {
                flags |= FOS_PICKFOLDERS;
                dialog.SetTitle(w!("选择游戏目录"))?;
            } else {
                let kinds = [
                    COMDLG_FILTERSPEC {
                        pszName: w!("JSON"),
                        pszSpec: w!("*.json"),
                    },
                    COMDLG_FILTERSPEC {
                        pszName: w!("所有文件"),
                        pszSpec: w!("*.*"),
                    },
                ];
                dialog.SetFileTypes(if matches!(mode, Picker::PictureReport) {
                    &kinds[..1]
                } else {
                    &kinds
                })?;
                if let Some(path) = save {
                    flags |= FOS_OVERWRITEPROMPT;
                    dialog.SetTitle(w!("另存为"))?;
                    dialog.SetDefaultExtension(w!("json"))?;
                    if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        let item: IShellItem =
                            SHCreateItemFromParsingName(&HSTRING::from(dir.as_os_str()), None)?;
                        dialog.SetFolder(&item)?;
                    }
                    if let Some(name) = path.file_name() {
                        dialog.SetFileName(&HSTRING::from(name))?;
                    }
                } else {
                    flags |= FOS_FILEMUSTEXIST;
                    dialog.SetTitle(w!("选择翻译 JSON 文件"))?;
                }
            }
            dialog.SetOptions(flags)?;
            if let Err(error) = dialog.Show(parent()) {
                if error.code() == ERROR_CANCELLED.to_hresult() {
                    return Ok(None);
                }
                return Err(error.into());
            }
            let raw = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            Ok(Some(take_path(raw)))
        }
    }
}

#[cfg(windows)]
pub(crate) use platform::{open, pick, take_path, Apartment};
#[cfg(not(windows))]
pub(crate) fn pick(_: Picker<'_>) -> Result<Option<PathBuf>> {
    Ok(None)
}
#[cfg(not(windows))]
pub fn open(_: &std::ffi::OsStr) -> Result<()> {
    anyhow::bail!("当前平台不支持此操作")
}

pub fn choose_json(save: Option<&Path>) -> Result<Option<PathBuf>> {
    pick(save.map_or(Picker::Open, Picker::Save))
}
