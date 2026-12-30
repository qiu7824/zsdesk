//! WebDAV credentials belong to the current Windows user and this machine.
//! No secret, credential reference or account metadata enters a sync snapshot.
use super::{dav::Password, tr, Account};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{path::Path, ptr};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_NOT_FOUND},
    Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    },
};

pub(super) fn target(profile: &Path, account: &Account) -> Option<String> {
    if account.folder.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    // Keep case-sensitive paths and user names distinct. A changed address
    // must never silently receive a previously saved password.
    for part in [
        crate::quick_search::control::key(profile).as_bytes(),
        account.folder.trim_end_matches('/').as_bytes(),
        account.user.as_bytes(),
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    Some(format!("ZSDesk/WebDAV/{:x}", hash.finalize()))
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

struct Owned(*mut CREDENTIALW);
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let cred = &*self.0;
            if !cred.CredentialBlob.is_null()
                && cred.CredentialBlobSize <= CRED_MAX_CREDENTIAL_BLOB_SIZE
            {
                for i in 0..cred.CredentialBlobSize as usize {
                    ptr::write_volatile(cred.CredentialBlob.add(i), 0);
                }
            }
            CredFree(self.0.cast());
        }
    }
}
pub(super) fn read(key: &str) -> Result<Option<Password>> {
    let mut raw = ptr::null_mut();
    let name = wide(key);
    if unsafe { CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
        if unsafe { GetLastError() } == ERROR_NOT_FOUND {
            return Ok(None);
        }
        anyhow::bail!("{}", tr("无法读取 Windows 凭据，请重新输入应用密码"));
    }
    let invalid = tr("已保存的凭据不可用，请重新输入应用密码");
    ensure!(!raw.is_null(), "{invalid}");
    let owned = Owned(raw);
    let c = unsafe { &*owned.0 };
    let len = c.CredentialBlobSize;
    ensure!(
        c.Type == CRED_TYPE_GENERIC
            && !c.CredentialBlob.is_null()
            && (2..=CRED_MAX_CREDENTIAL_BLOB_SIZE).contains(&len)
            && len % 2 == 0,
        "{invalid}"
    );
    let mut password = Password(vec![0u16; len as usize / 2 + 1]);
    unsafe {
        ptr::copy_nonoverlapping(
            c.CredentialBlob,
            password.0.as_mut_ptr().cast(),
            len as usize,
        );
    }
    ensure!(
        !password.0[..password.0.len() - 1].contains(&0),
        "{invalid}"
    );
    Ok(Some(password))
}
fn write(key: &str, password: &Password) -> Result<()> {
    let mut name = wide(key);
    let mut user = wide("ZSDesk WebDAV");
    let units = password
        .0
        .strip_suffix(&[0])
        .context(tr("请填写应用密码"))?;
    ensure!(
        !units.is_empty() && !units.contains(&0),
        "{}",
        tr("请填写应用密码")
    );
    let size = std::mem::size_of_val(units);
    ensure!(
        size <= CRED_MAX_CREDENTIAL_BLOB_SIZE as usize,
        "{}",
        tr("应用密码过长，无法保存到 Windows 凭据管理器")
    );
    let mut c: CREDENTIALW = unsafe { std::mem::zeroed() };
    c.Type = CRED_TYPE_GENERIC;
    c.Persist = CRED_PERSIST_LOCAL_MACHINE;
    c.TargetName = name.as_mut_ptr();
    c.UserName = user.as_mut_ptr();
    c.CredentialBlobSize = size as u32;
    c.CredentialBlob = units.as_ptr().cast_mut().cast();
    ensure!(
        unsafe { CredWriteW(&c, 0) } != 0,
        "{}",
        tr("无法保存到 Windows 凭据管理器，请取消勾选后重试")
    );
    Ok(())
}
pub(super) fn remove(key: &str) -> Result<()> {
    let name = wide(key);
    ensure!(
        unsafe { CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0
            || unsafe { GetLastError() } == ERROR_NOT_FOUND,
        "{}",
        tr("无法清除已保存的 WebDAV 凭据")
    );
    Ok(())
}

/// Return the password for this operation. Only a matching, unchanged
/// account may reuse a blank edit. Never put the saved value in the edit.
pub(super) fn resolve(
    previous: Option<&str>,
    current: Option<&str>,
    remember: bool,
    entered: Password,
) -> Result<Password> {
    if !remember || entered.0.len() > 1 {
        return Ok(entered);
    }
    let key = current
        .filter(|key| Some(*key) == previous)
        .context(tr("请填写应用密码"))?;
    read(key)?.context(tr("已保存的凭据不可用，请重新输入应用密码"))
}

pub(super) fn save(
    profile: &Path,
    account: &Account,
    previous: Option<&str>,
    remember: bool,
    entered: Password,
) -> Result<(Option<String>, Password)> {
    super::validate_account(account)?;
    let key = target(profile, account).filter(|_| remember);
    let replacing = entered.0.len() > 1;
    if remember {
        ensure!(key.is_some(), "{}", tr("请填写 WebDAV 文件夹地址"));
    }
    let password = resolve(previous, key.as_deref(), remember, entered)?;
    // If a portable profile becomes read-only, a failed settings save
    // must not silently replace the working credential for that account.
    let backup = if replacing && key.is_some() && key.as_deref() == previous {
        read(key.as_deref().unwrap())?
    } else {
        None
    };
    if let Some(name) = key.as_deref().filter(|_| replacing) {
        write(name, &password)?;
    }
    if let Err(error) = super::store_account(profile, account) {
        if let Some(new) = key.as_deref().filter(|_| replacing) {
            if let Some(backup) = backup {
                write(new, &backup)?;
            } else {
                remove(new)?;
            }
        }
        return Err(error);
    }
    if let Some(old) = previous.filter(|&old| Some(old) != key.as_deref()) {
        remove(old)?;
    }
    Ok((key, password))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secrets_are_bound_to_endpoint_profile_and_exact_user() {
        let profile = Path::new(r"C:\fixture\explorer-session.json");
        let mut a = Account {
            enabled: true,
            user: "Alice".into(),
            folder: "https://server.invalid/Team".into(),
        };
        let key = target(profile, &a).unwrap();
        assert!(!key.contains("Alice") && !key.contains("server"));
        a.folder.push('/');
        assert_eq!(target(profile, &a).as_deref(), Some(key.as_str()));
        for (p, url, user) in [
            (profile, "https://server.invalid/team", "Alice"),
            (profile, "https://second.invalid/Team", "Alice"),
            (profile, "https://server.invalid/Team", "alice"),
            (
                Path::new(r"D:\other\explorer-session.json"),
                "https://server.invalid/Team",
                "Alice",
            ),
        ] {
            a.folder = url.into();
            a.user = user.into();
            let next = target(p, &a);
            assert_ne!(Some(key.as_str()), next.as_deref());
            assert!(resolve(Some(&key), next.as_deref(), true, Password(vec![0])).is_err());
        }
    }
    #[test]
    #[ignore = "Temporary, unique ZSDesk Windows credential only, removed by the fixture"]
    fn native_webdav_credential_round_trip() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "zsdesk-webdav-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir(&dir)?;
        let profile = dir.join("explorer-session.json");
        let a = Account {
            enabled: true,
            folder: "https://fixture.invalid/目录".into(),
            user: "test".into(),
        };
        let key = target(&profile, &a).unwrap();
        ensure!(read(&key)?.is_none());
        struct Guard(String, std::path::PathBuf);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = remove(&self.0);
                let _ = std::fs::remove_file(self.1.join(super::super::CONFIG));
                let _ = std::fs::remove_dir(&self.1);
            }
        }
        let _guard = Guard(key.clone(), dir.clone());
        let password = " 测试-only 密码🚀 ";
        let (saved, _) = save(&profile, &a, None, true, Password(wide(password)))?;
        ensure!(saved == Some(key.clone()));
        let opened = super::super::load_account(&profile)?;
        let identity = target(&profile, &opened);
        let (second, used) = save(
            &profile,
            &opened,
            identity.as_deref(),
            true,
            Password(vec![0]),
        )?;
        ensure!(used.0 == wide(password) && second == saved);
        let json = std::fs::read_to_string(dir.join(super::super::CONFIG))?;
        ensure!(!json.contains(password) && !json.contains(&key) && !json.contains("password"));
        save(
            &profile,
            &opened,
            identity.as_deref(),
            true,
            Password(wide("replacement")),
        )?;
        ensure!(read(&key)?.unwrap().0 == wide("replacement"));
        save(
            &profile,
            &opened,
            identity.as_deref(),
            false,
            Password(vec![0]),
        )?;
        ensure!(read(&key)?.is_none());
        Ok(())
    }
}
