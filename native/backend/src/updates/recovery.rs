//! Packaged Windows installations share this mutex with WindyUpdater.
//! Acquire and release on the same thread, outside the Slint event loop.
use super::*;
use std::os::windows::fs::MetadataExt;
use windows_sys::Win32::{Foundation::*, System::Threading::*};

pub struct Installation(HANDLE);
impl Drop for Installation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }
}
fn alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
        CloseHandle(handle);
        running
    }
}
fn regular(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        == 0
}
impl Installation {
    fn acquire(key: &str) -> Result<Self> {
        let name: Vec<_> = format!("Local\\WindyInstall-{key}\0")
            .encode_utf16()
            .collect();
        unsafe {
            let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
            ensure!(!h.is_null(), "无法锁定程序目录。");
            if !matches!(WaitForSingleObject(h, 0), WAIT_OBJECT_0 | WAIT_ABANDONED) {
                CloseHandle(h);
                bail!("该目录中的 WindyTranslator 仍在运行，请先关闭原窗口。");
            }
            Ok(Self(h))
        }
    }
    /// None means that a recovery helper has taken over this startup.
    pub fn start(root: &Path) -> Result<Option<Self>> {
        if !root.join(MANIFEST).is_file() {
            return Ok(Some(Self(std::ptr::null_mut())));
        }
        let key = lock_key(root);
        let guard = Self::acquire(&key)?;
        if std::env::var_os("WINDY_UPDATE_TASK").is_some() {
            return Ok(Some(guard));
        }
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            if !entry
                .file_name()
                .to_string_lossy()
                .starts_with(".windy-update-")
            {
                continue;
            }
            let work = entry.path();
            let file = work.join("task.json");
            if !entry.file_type()?.is_dir()
                || !regular(&work.symlink_metadata()?)
                || !file.is_file()
            {
                continue;
            }
            let meta = file.symlink_metadata()?;
            ensure!(regular(&meta) && meta.len() <= 16384, "更新任务记录无效");
            let task = object(&file)?;
            // Python 2026.12.4 derives its mutex name from install and does
            // not serialize lockKey. A supplied key must still match.
            ensure!(
                task["schemaVersion"] == 1
                    && task.get("lockKey").is_none_or(|v| *v == key)
                    && task["parentPid"].is_u64()
                    && Path::new(s(&task["install"])) == root,
                "更新任务路径无效"
            );
            let running = alive(task["helperPid"].as_u64().unwrap_or(0).try_into()?);
            match s(&task["state"]) {
                "complete" => {
                    // Both helpers write a startup receipt. Python may have
                    // removed backup/ and staged/ already before it exited.
                    if !running
                        && work.parent() == Some(root)
                        && task["buildId"].is_string()
                        && object(&work.join("started.json"))
                            .is_ok_and(|ack| ack["buildId"] == task["buildId"])
                    {
                        let _ = fs::remove_dir_all(&work);
                    }
                }
                "prepared" | "cancelled" | "restored" => {}
                "waiting" | "replacing" | "restarting" | "recovering" => {
                    ensure!(!running, "正在完成更新，请稍候。");
                    let current_hash = digest(&root.join(MANIFEST))?;
                    ensure!(
                        task["newManifestHash"] == current_hash
                            || task["oldManifestHash"] == current_hash,
                        "更新记录与安装目录不符，已保留备份。"
                    );
                    // Only launch the updater covered by the old manifest.
                    let backup = work.join("backup");
                    ensure!(
                        regular(&backup.symlink_metadata()?)
                            && digest(&backup.join(MANIFEST))? == task["oldManifestHash"],
                        "无法验证恢复清单，已保留备份。"
                    );
                    let old = manifest(&backup)?;
                    let source = if old["files"][HELPER].is_object() {
                        HELPER
                    } else {
                        "WindyUpdater.exe"
                    };
                    let helper = work.join("WindyUpdater.exe");
                    ensure!(
                        regular(&helper.symlink_metadata()?)
                            && digest(&helper)? == old["files"][source]["sha256"],
                        "恢复助手校验失败，已保留备份。"
                    );
                    engine::command(&helper)
                        .arg(&work)
                        .arg("--recover")
                        .current_dir(&work)
                        .env("WINDY_RECOVERY_PARENT_PID", std::process::id().to_string())
                        .env("PYINSTALLER_RESET_ENVIRONMENT", "1")
                        .env("WINDY_SKIP_UPDATE_CHECK", "1")
                        .spawn()?;
                    return Ok(None);
                }
                _ => bail!("未知更新状态，已保留恢复目录。"),
            }
        }
        Ok(Some(guard))
    }
}
