//! Opt-in per-user startup files. Never change the system or user PATH registry value.
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

const MARKER: &str = "# >>> GitBoost smart clone >>>";
const END: &str = "# <<< GitBoost smart clone <<<";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entries {
    desktop: PathBuf,
    profiles: Vec<PathBuf>,
    created: Vec<PathBuf>,
    root: PathBuf,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Enable,
    Explicit,
    Remove,
}

fn bash_profiles(home: &Path) -> Vec<PathBuf> {
    // Creating .bash_profile when .profile is present would mask the latter.
    let login = [".bash_profile", ".bash_login", ".profile"]
        .into_iter()
        .map(|file| home.join(file))
        .find(|p| p.symlink_metadata().is_ok())
        .unwrap_or_else(|| home.join(".bash_profile"));
    vec![login, home.join(".bashrc")]
}

impl Entries {
    pub fn current() -> Result<Self, String> {
        let desktop = env::current_exe().map_err(|e| e.to_string())?;
        let root = gitboost::desktop::profile_path(true)?;
        let owner = root.join("entrypoints.json");
        if owner.try_exists().map_err(|e| e.to_string())? {
            let existing: Self =
                serde_json::from_slice(&fs::read(owner).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            if existing.desktop != desktop || existing.root != root {
                return Err("终端接入属于另一份 GitBoost，请先在原应用中恢复。".into());
            }
            return Ok(existing);
        }
        let home = dirs::home_dir().ok_or("无法定位用户目录")?;
        let mut profiles = vec![];
        #[cfg(unix)]
        {
            let zdir = env::var_os("ZDOTDIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.clone());
            let bash = bash_profiles(&home);
            let zsh = [zdir.join(".zprofile"), zdir.join(".zshrc")];
            let default = env::var_os("SHELL").map(PathBuf::from).unwrap_or_default();
            if !default.ends_with("bash") || zsh.iter().any(|p| p.exists()) {
                profiles.extend(zsh);
            }
            if default.ends_with("bash") || bash.iter().any(|p| p.exists()) {
                profiles.extend(bash);
            }
        }
        #[cfg(windows)]
        {
            let docs = dirs::document_dir().ok_or("无法定位 PowerShell 配置")?;
            profiles.push(docs.join("WindowsPowerShell/Microsoft.PowerShell_profile.ps1"));
            if available("pwsh.exe") {
                profiles.push(docs.join("PowerShell/Microsoft.PowerShell_profile.ps1"));
            }
            if git_bash().is_some() {
                profiles.extend(bash_profiles(&home));
            }
        }
        let created = profiles
            .iter()
            .filter(|path| !path.exists())
            .cloned()
            .collect();
        Ok(Self {
            desktop,
            root,
            created,
            profiles,
        })
    }

    fn base(&self) -> &Path {
        if cfg!(windows) {
            self.desktop.parent().unwrap()
        } else {
            &self.root
        }
    }

    pub fn wrapper(&self) -> PathBuf {
        self.base().join(if cfg!(windows) {
            "wrapper/git.exe"
        } else {
            "wrapper/git"
        })
    }
    fn explicit(&self) -> PathBuf {
        self.base().join(if cfg!(windows) {
            "bin/gitboost.exe"
        } else {
            "bin/gitboost"
        })
    }

    #[cfg(unix)]
    fn helper(&self) -> PathBuf {
        let bin = self.desktop.parent().unwrap();
        if bin.ends_with("MacOS") {
            bin.parent().unwrap().join("Helpers/gitboost-cli")
        } else {
            bin.join("gitboost-cli")
        }
    }

    pub fn preview(&self) -> String {
        self.profiles
            .iter()
            .chain([&self.explicit(), &self.wrapper()])
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn block(&self, profile: &Path, mode: Mode) -> Result<String, String> {
        if mode == Mode::Remove {
            return Ok(String::new());
        }
        let base = self.base().to_str().ok_or("安装目录不是 Unicode")?;
        if base.contains(['\n', '\r']) {
            return Err("安装路径中不能包含换行".into());
        }
        let ps = profile.extension().is_some_and(|s| s == "ps1");
        let mut paths = vec!["bin"];
        if mode == Mode::Enable {
            paths.insert(0, "wrapper");
        }
        let body = if ps {
            let dirs = paths
                .iter()
                .map(|p| format!(r"{}\{}", base.replace('\'', "''"), p))
                .collect::<Vec<_>>()
                .join(";");
            // Windows PowerShell reads BOM-less profiles as ANSI. Keep the added code ASCII.
            let prefix = if dirs.is_ascii() {
                format!("'{dirs};'")
            } else {
                let codes = format!("{};", dirs.replace("''", "'"))
                    .encode_utf16()
                    .map(|u| u.to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                format!("(-join [char[]]({codes}))")
            };
            format!(
                "if (-not $env:Path.StartsWith({prefix})) {{ $env:Path = {prefix} + $env:Path }}"
            )
        } else {
            let base = base.replace('\'', "'\\''");
            let dirs = paths
                .iter()
                .map(|p| {
                    if cfg!(windows) {
                        format!(r#""$(cygpath -u '{base}/{p}')""#)
                    } else {
                        format!("'{base}/{p}'")
                    }
                })
                .collect::<Vec<_>>()
                .join(":");
            format!("case \"$PATH\" in {dirs}:*) ;; *) export PATH={dirs}:\"$PATH\" ;; esac")
        };
        Ok(format!("\n{MARKER}\n{body}\n{END}\n"))
    }

    fn update_profile(&self, path: &Path, bytes: &[u8], mode: Mode) -> Result<Vec<u8>, String> {
        let wide = bytes.starts_with(&[0xff, 0xfe]);
        let mut text = if wide {
            if !bytes.len().is_multiple_of(2) {
                return Err("UTF-16 文件损坏".into());
            }
            String::from_utf16(
                &bytes
                    .chunks_exact(2)
                    .map(|b| u16::from_le_bytes([b[0], b[1]]))
                    .collect::<Vec<_>>(),
            )
            .map_err(|e| e.to_string())?
        } else {
            String::from_utf8(bytes.to_vec()).map_err(|_| "不支持此启动文件的编码，未修改")?
        };
        if mode != Mode::Enable && !text.contains(MARKER) && !text.contains(END) {
            return Ok(bytes.to_vec());
        }
        let eol = match text.split_once(MARKER) {
            Some((_, rest)) if rest.starts_with("\r\n") => "\r\n",
            None if text.contains("\r\n") || (cfg!(windows) && text.is_empty()) => "\r\n",
            _ => "\n",
        };
        let mut range = text.len()..text.len();
        for old in [Mode::Enable, Mode::Explicit] {
            let block = self.block(path, old)?.replace('\n', eol);
            if let Some(i) = text.find(&block) {
                range = i..i + block.len();
                break;
            }
        }
        let (before, after) = (&text[..range.start], &text[range.end..]);
        if [before, after]
            .iter()
            .any(|s| s.contains(MARKER) || s.contains(END))
        {
            return Err("接入块已改动或属于其他安装".into());
        }
        if mode == Mode::Enable
            && before.lines().chain(after.lines()).any(|line| {
                let s = line.trim_start().to_ascii_lowercase();
                ["git", "gitboost"].iter().any(|name| {
                    s.starts_with(&format!("alias {name}="))
                        || s.starts_with(&format!("function {name} "))
                        || s.starts_with(&format!("function {name}("))
                        || s.starts_with(&format!("function global:{name} "))
                        || s.starts_with(&format!("{name}()"))
                        || s.starts_with(&format!("{name} ()"))
                        || s.starts_with(&format!("set-alias {name} "))
                })
            })
        {
            return Err("存在同名 Git 函数或别名".into());
        }
        // The block's leading newline may now separate two user commands.
        let replacement = if mode == Mode::Remove
            && !before.trim_start_matches('\u{feff}').is_empty()
            && !before.ends_with('\n')
            && !after.is_empty()
        {
            eol.to_owned()
        } else {
            self.block(path, mode)?.replace('\n', eol)
        };
        text.replace_range(range, &replacement);
        Ok(if wide {
            text.encode_utf16().flat_map(u16::to_le_bytes).collect()
        } else {
            text.into_bytes()
        })
    }

    pub fn apply(&self, mode: Mode) -> Result<(), String> {
        let owner = self.root.join("entrypoints.json");
        if mode != Mode::Enable && !owner.exists() {
            return Ok(());
        }
        if owner.exists() {
            let existing: Self =
                serde_json::from_slice(&fs::read(&owner).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            if existing.desktop != self.desktop || existing.root != self.root {
                return Err("另一份 GitBoost 已接入终端，未修改配置。".into());
            }
        }
        let mut changes = Vec::new();
        for path in &self.profiles {
            if let Ok(m) = path.symlink_metadata()
                && !m.is_file()
            {
                return Err(format!("启动文件被占用：{}", path.display()));
            }
            let before = match fs::read(path) {
                Ok(b) => Some(b),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(format!("{}：{e}", path.display())),
            };
            if mode != Mode::Enable && before.is_none() {
                continue;
            }
            let original = before.as_deref().unwrap_or_default();
            let after = self
                .update_profile(path, original, mode)
                .map_err(|e| format!("{}：{e}", path.display()))?;
            if original != after {
                changes.push((path, before, after))
            }
        }
        #[cfg(unix)]
        let mut links = vec![];
        #[cfg(unix)]
        {
            if mode == Mode::Enable && !self.helper().is_file() {
                return Err("未找到 gitboost-cli，请使用完整安装包。".into());
            }
            for (path, wanted) in [
                (self.explicit(), mode != Mode::Remove),
                (self.wrapper(), mode == Mode::Enable),
            ] {
                let exists = path.symlink_metadata().is_ok();
                if exists && fs::read_link(&path).ok() != Some(self.helper()) {
                    return Err(format!("命令路径已被占用：{}", path.display()));
                }
                if exists != wanted {
                    links.push((path, wanted));
                }
            }
        }
        #[cfg(windows)]
        if mode == Mode::Enable && (!self.wrapper().is_file() || !self.explicit().is_file()) {
            return Err("缺少控制台程序，请重新安装 GitBoost。".into());
        }
        let mut written = 0;
        #[cfg(unix)]
        let mut linked = 0;
        let result = (|| -> io::Result<()> {
            #[cfg(unix)]
            for (path, wanted) in &links {
                if *wanted {
                    fs::create_dir_all(path.parent().unwrap())?;
                    std::os::unix::fs::symlink(self.helper(), path)?;
                } else {
                    fs::remove_file(path)?;
                }
                linked += 1;
            }
            for (path, before, after) in &changes {
                if &fs::read(path).ok() != before {
                    return Err(io::Error::other("启动文件已被修改"));
                }
                if after.is_empty() && self.created.contains(path) {
                    fs::remove_file(path)?;
                } else {
                    replace(path, after)?;
                }
                written += 1;
            }
            if mode == Mode::Remove {
                fs::remove_file(owner)?
            } else {
                replace(&owner, &serde_json::to_vec(self)?)?
            }
            Ok(())
        })();
        if let Err(e) = result {
            for (path, before, _) in changes.iter().take(written).rev() {
                let _ = if let Some(bytes) = before {
                    replace(path, bytes)
                } else {
                    fs::remove_file(path)
                };
            }
            #[cfg(unix)]
            for (path, wanted) in links.iter().take(linked).rev() {
                let _ = if *wanted {
                    fs::remove_file(path)
                } else {
                    std::os::unix::fs::symlink(self.helper(), path)
                };
            }
            return Err(format!("无法更新终端接入：{e}"));
        }
        Ok(())
    }

    pub fn detect(&self) -> String {
        let mut statuses = vec![];
        let mut check = |name: &str, shell: &Path, args: &[&str]| {
            let mut cmd = Command::new(shell);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000);
            }
            let result = (|| -> io::Result<bool> {
                let mut child = cmd
                    .args(args)
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()?;
                if child.wait_timeout(Duration::from_secs(4))?.is_none() {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Ok(false);
                }
                let output = child.wait_with_output()?;
                let first = String::from_utf8_lossy(&output.stdout);
                let resolved = first
                    .lines()
                    .find_map(|s| s.strip_prefix("GBPATH="))
                    .unwrap_or_default();
                Ok(!resolved.is_empty()
                    && self.wrapper().is_file()
                    && self.wrapper().canonicalize().ok()
                        == Path::new(resolved).canonicalize().ok())
            })();
            statuses.push(format!(
                "{name} {}",
                if matches!(result, Ok(true)) {
                    "已生效（旧会话需重开终端）"
                } else {
                    "未接入"
                }
            ))
        };
        #[cfg(unix)]
        for (name, profile) in [("zsh", ".zshrc"), ("bash", ".bashrc")] {
            if self.profiles.iter().any(|p| p.ends_with(profile)) {
                check(
                    name,
                    Path::new(&format!("/bin/{name}")),
                    &[
                        "-lic",
                        r#"type -a git; printf 'GBPATH=%s\n' "$(command -v git)""#,
                    ],
                );
            }
        }
        #[cfg(windows)]
        {
            for ps in ["powershell.exe", "pwsh.exe"] {
                if available(ps) {
                    check(
                        ps,
                        Path::new(ps),
                        &[
                            "-NoLogo",
                            "-NonInteractive",
                            "-Command",
                            r#"[Console]::OutputEncoding=[Text.UTF8Encoding]::new(); 'GBPATH=' + (Get-Command git -All | Select-Object -First 1).Path"#,
                        ],
                    );
                }
            }
            if let Some(bash) = git_bash() {
                check(
                    "Git Bash",
                    &bash,
                    &[
                        "-lic",
                        r#"type -a git; printf 'GBPATH=%s\n' "$(cygpath -w "$(command -v git)")""#,
                    ],
                )
            }
            check(
                "CMD",
                Path::new("cmd.exe"),
                &["/d", "/c", "for %i in (git.exe) do @echo GBPATH=%~$PATH:i"],
            );
        }
        statuses.join(" · ")
    }
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    if let Ok(m) = path.metadata() {
        file.as_file().set_permissions(m.permissions())?
    }
    file.persist(path)?;
    Ok(())
}

#[cfg(windows)]
fn available(program: &str) -> bool {
    env::split_paths(&env::var_os("PATH").unwrap_or_default()).any(|p| p.join(program).is_file())
}

#[cfg(windows)]
fn git_bash() -> Option<PathBuf> {
    let git = gitboost::git::real_git().ok()?;
    git.ancestors()
        .map(|dir| dir.join("bin/bash.exe"))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_runs_commands_appended_after_smart_clone_during_disable_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let entries = Entries {
            desktop: env::current_exe().unwrap(),
            root: dir.path().into(),
            profiles: vec![],
            created: vec![],
        };
        #[cfg(unix)]
        let (profile, command, eol) = (dir.path().join(".bashrc"), "printf works", "\n");
        #[cfg(windows)]
        let (profile, command, eol) = (
            dir.path().join("profile.ps1"),
            "[Console]::Write('works')",
            "\r\n",
        );
        let edit = |mode| {
            let bytes = fs::read(&profile).unwrap();
            let updated = entries.update_profile(&profile, &bytes, mode).unwrap();
            replace(&profile, &updated).unwrap();
        };
        let check = || {
            #[cfg(unix)]
            let output = Command::new("/bin/bash")
                .args(["--noprofile", "--norc"])
                .arg(&profile)
                .output()
                .unwrap();
            #[cfg(windows)]
            let output = Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(fs::read_to_string(&profile).unwrap())
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert_eq!(output.stdout, b"works");
        };
        for ending in ["", eol] {
            let original = format!("# profile{eol}# existing{ending}");
            for disable in [true, false] {
                fs::write(&profile, &original).unwrap();
                edit(Mode::Enable);
                let enabled = fs::read_to_string(&profile).unwrap();
                if disable {
                    edit(Mode::Explicit);
                }
                edit(Mode::Remove);
                assert_eq!(fs::read(&profile).unwrap(), original.as_bytes());

                let appended = format!("{enabled}{command}{eol}");
                fs::write(&profile, &appended).unwrap();
                if disable {
                    edit(Mode::Explicit);
                    check();
                    edit(Mode::Enable);
                    assert_eq!(fs::read_to_string(&profile).unwrap(), appended);
                    edit(Mode::Explicit);
                }
                edit(Mode::Remove);
                assert_eq!(
                    fs::read_to_string(&profile).unwrap(),
                    format!("# profile{eol}# existing{eol}{command}{eol}")
                );
                check();
            }
        }
    }

    #[test]
    fn startup_edits_preserve_login_selection_encoding_and_user_changes() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let profile = home.join(".profile");
        fs::write(&profile, b"export USER_VAR=1\r\n").unwrap();
        let entries = Entries {
            desktop: home.join("GitBoost"),
            root: home.join("user data"),
            profiles: bash_profiles(home),
            created: vec![],
        };
        assert_eq!(entries.profiles[0], profile);
        let original = fs::read(&profile).unwrap();
        let enabled = entries
            .update_profile(&profile, &original, Mode::Enable)
            .unwrap();
        assert_eq!(
            entries
                .update_profile(&profile, &enabled, Mode::Enable)
                .unwrap(),
            enabled
        );
        let explicit = entries
            .update_profile(&profile, &enabled, Mode::Explicit)
            .unwrap();
        assert!(!String::from_utf8_lossy(&explicit).contains("wrapper"));
        assert_eq!(
            entries
                .update_profile(&profile, &explicit, Mode::Remove)
                .unwrap(),
            original
        );
        let edited = String::from_utf8(enabled)
            .unwrap()
            .replace("wrapper", "changed");
        assert!(entries
            .update_profile(&profile, edited.as_bytes(), Mode::Remove)
            .is_err());
        assert!(entries
            .update_profile(&profile, b"git() { echo x; }", Mode::Enable)
            .is_err());
        let ps = home.join("profile.ps1");
        let utf16: Vec<_> = "\u{feff}# 用户配置\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let saved = entries.update_profile(&ps, &utf16, Mode::Enable).unwrap();
        assert_eq!(
            entries.update_profile(&ps, &saved, Mode::Remove).unwrap(),
            utf16
        );
    }

    #[cfg(unix)]
    #[test]
    fn links_and_bash_profile_are_owned_and_reversible() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let bash = home.join(".bashrc");
        fs::write(&bash, b"# existing").unwrap();
        fs::set_permissions(&bash, fs::Permissions::from_mode(0o640)).unwrap();
        let entries = Entries {
            desktop: home.join("GitBoost"),
            root: home.join("user's data"),
            profiles: vec![bash.clone(), home.join(".zprofile"), home.join(".zshrc")],
            created: vec![home.join(".zprofile"), home.join(".zshrc")],
        };
        fs::copy("/bin/echo", entries.helper()).unwrap();
        entries.apply(Mode::Enable).unwrap();
        let mut other = entries.clone();
        other.desktop = home.join("other/GitBoost");
        assert!(other.apply(Mode::Remove).is_err());
        entries.apply(Mode::Enable).unwrap();
        assert_eq!(
            fs::metadata(&bash).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let output = Command::new("/bin/bash")
            .args(["--noprofile", "--rcfile"])
            .arg(&bash)
            .args(["-ic", "command -v git"])
            .env("HOME", home)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            entries.wrapper().to_str().unwrap()
        );
        if Path::new("/bin/zsh").is_file() {
            let output = Command::new("/bin/zsh")
                .args(["-lic", "command -v git"])
                .env("ZDOTDIR", home)
                .env("HOME", home)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                entries.wrapper().to_str().unwrap()
            );
        }
        entries.apply(Mode::Explicit).unwrap();
        assert!(!entries.wrapper().is_symlink() && entries.explicit().is_symlink());
        fs::write(entries.wrapper(), b"other app").unwrap();
        assert!(entries.apply(Mode::Enable).is_err());
        assert_eq!(fs::read(entries.wrapper()).unwrap(), b"other app");
        assert!(entries.apply(Mode::Remove).is_err());
        fs::remove_file(entries.wrapper()).unwrap();
        entries.apply(Mode::Remove).unwrap();
        assert_eq!(fs::read(&bash).unwrap(), b"# existing");
        assert!(!entries.explicit().is_symlink());
        assert!(!home.join(".zshrc").exists());
    }

    #[cfg(windows)]
    #[test]
    fn windows_profiles_resolve_separate_console_paths() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let entries = Entries {
            desktop: home.join("GitBoost.exe"),
            root: home.join("data"),
            profiles: vec![home.join("profile.ps1"), home.join(".bashrc")],
            created: vec![],
        };
        for path in [entries.wrapper(), entries.explicit()] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, []).unwrap()
        }
        entries.apply(Mode::Enable).unwrap();
        let script = fs::read_to_string(&entries.profiles[0]).unwrap();
        let probe = "[Console]::OutputEncoding=[Text.UTF8Encoding]::new(); (Get-Command git -All | Select-Object -First 1).Path";
        let output = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!("{script}\n{probe}"),
            ])
            .output()
            .unwrap();
        let resolved = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            Path::new(resolved.trim()).canonicalize().unwrap(),
            entries.wrapper().canonicalize().unwrap()
        );
        if let Some(bash) = git_bash() {
            let probe = r#"export PATH="/usr/bin:$PATH"; . ~/.bashrc; type -a git; cygpath -w "$(command -v git)""#;
            let output = Command::new(bash)
                .args(["--noprofile", "--norc", "-c", probe])
                .env("HOME", home)
                .output()
                .unwrap();
            let resolved = String::from_utf8_lossy(&output.stdout);
            assert_eq!(
                Path::new(resolved.lines().last().unwrap())
                    .canonicalize()
                    .unwrap(),
                entries.wrapper().canonicalize().unwrap()
            );
        }
        entries.apply(Mode::Explicit).unwrap();
        assert!(!fs::read_to_string(&entries.profiles[0])
            .unwrap()
            .contains("wrapper"));
        entries.apply(Mode::Remove).unwrap();
        assert!(entries.wrapper().is_file() && entries.explicit().is_file());
    }
}
