//! Keep the AppUserModelID used by the original Windows release.
use super::*;
use windows::{
    core::{Interface, HSTRING},
    Data::Xml::Dom::XmlDocument,
    Win32::{
        Storage::EnhancedStorage::PKEY_AppUserModel_ID,
        System::Com::{
            CoCreateInstance, IPersistFile, StructuredStorage::PROPVARIANT, CLSCTX_INPROC_SERVER,
            STGM_READ,
        },
        UI::{
            Shell::{PropertiesSystem::IPropertyStore, *},
            WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
        },
    },
    UI::Notifications::{ToastNotification, ToastNotificationManager},
};
const APP_ID: &str = "WindyTranslator.RPGRewriterOwnuse";

fn registered(path: &Path) -> Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let file: IPersistFile = link.cast()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)?;
        let props: IPropertyStore = link.cast()?;
        Ok(props.GetValue(&PKEY_AppUserModel_ID)?.to_string() == APP_ID)
    }
}
pub fn register(ask: bool) -> Result<bool> {
    let _apartment = shell::Apartment::new()?;
    let dir = unsafe {
        SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID))?;
        shell::take_path(SHGetKnownFolderPath(
            &FOLDERID_Programs,
            KF_FLAG_DEFAULT,
            None,
        )?)
    };
    let path = dir.join("WindyTranslator.lnk");
    if registered(&path)? {
        return Ok(true);
    }
    if ask
        && !engine::confirm(
            "注册提醒",
            "Windows 通知需要先注册应用通知身份。\n会在开始菜单添加快捷方式。\n是否现在注册？",
        )
    {
        return Ok(false);
    }
    ensure!(!path.exists(), "开始菜单中已存在其他同名快捷方式。");
    std::fs::create_dir_all(&dir)?;
    let exe = std::env::current_exe()?;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe.as_os_str()))?;
        link.SetWorkingDirectory(&HSTRING::from(
            exe.parent().context("缺少程序目录")?.as_os_str(),
        ))?;
        let props: IPropertyStore = link.cast()?;
        props.SetValue(&PKEY_AppUserModel_ID, &PROPVARIANT::from(APP_ID))?;
        props.Commit()?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(path.as_os_str()), true)?;
    }
    ensure!(registered(&path)?, "未能注册 Windows 通知身份");
    Ok(true)
}

pub fn send(success: bool) -> Result<()> {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
    }
    if pid == std::process::id() {
        return Ok(());
    }
    let _apartment = shell::Apartment::new()?;
    let title = if success {
        "当前任务已完成"
    } else {
        "当前任务出现问题"
    };
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(r#"<toast><visual><binding template="ToastGeneric"><text>{title}</text><text>WindyTranslator</text></binding></visual></toast>"#)))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?.Show(&toast)?;
    Ok(())
}
